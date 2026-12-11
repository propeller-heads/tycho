use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
};

use alloy::{
    primitives::{map::AddressHashMap, Address, U256},
    rpc::types::{state::AccountOverride, Block},
    sol_types::SolValue,
};
use futures::{stream, StreamExt};
use miette::miette;
use tokio_retry2::{
    strategy::{jitter, ExponentialFactorBackoff},
    Retry, RetryError,
};
use tycho_common::{models::Chain, Bytes};
use tycho_execution::encoding::evm::utils::bytes_to_address;
use tycho_simulation::evm::protocol::u256_num::u256_to_biguint;

use crate::{
    execution::{
        encoding::{detect_token_slots, setup_router_overwrites},
        execution_simulator::{ExecutionSimulator, SimulationBase},
        models::{
            RouterOverwritesData, SimulationInput, SimulationResult, TychoExecutionInput,
            TychoExecutionResult,
        },
    },
    RPCTools,
};

pub mod encoding;
mod execution_simulator;
mod four_byte_client;
pub mod models;
pub mod tenderly;
mod traces;

/// Every `debug_traceCall` carries its full state overwrites, so one unbounded JSON-RPC batch per
/// block outgrows the request size limit of the RPC (HTTP 413) and loses every simulation.
const MAX_CALLS_PER_BATCH: usize = 30;
/// Keeps the per-block throughput of a single batch without flooding the RPC.
const MAX_CONCURRENT_BATCHES: usize = 4;

/// Protocol systems whose quotes move with the block they execute in and that the decoder prices
/// for the block after the update's, via `ProtocolSim::apply_block`. The v4 families whose pools
/// can carry VM hooks stay out although the `pancakeswap_clalpha` hook implements it: their pools
/// with VM hooks are priced on the update's block. `dollarstore` stays out although its
/// `apply_block` moves the feed staleness clock: a next-block protocol's swaps are not probed
/// (`unprobeable` in `tycho-integration-test`), and its limits are strict. Out of the list, the
/// simulation can refuse a feed within about one block of `max_staleness` that execution still
/// accepts, which skips a swap but never fails one. Until its executor is deployed and in the
/// default `executor_addresses.json`, `--protocols dollarstore` executes nothing: `encode_swap`
/// finds no swap encoder, so each swap is skipped with a warning and the execution limit probes end
/// as `NotRun(Encoding)`. Only the simulation side is checked then.
pub const NEXT_BLOCK_PROTOCOLS: [&str; 6] =
    ["aerodrome_slipstreams", "biconomy", "etherfi", "lido_v4", "lunarbase", "unipool_v3"];

/// Protocol systems that execute in the next block on one chain only. A protocol whose state
/// implements `apply_block` on every chain, and whose pools carry no VM hooks, belongs in
/// `NEXT_BLOCK_PROTOCOLS`. `uniswap_v4_hooks` on Elysium is in, which holds while two facts of
/// `tycho-simulation` do: Elysium is not in its `GENERIC_VM_HOOK_CHAINS`, and the hooks there are
/// the native handlers registered for Elysium in `hook_handler_creator.rs`, whose quotes depend on
/// the block timestamp. Revisit the entry when either changes.
pub const NEXT_BLOCK_CHAIN_PROTOCOLS: [(Chain, &str); 1] = [(Chain::Elysium, "uniswap_v4_hooks")];

/// Whether a swap of `protocol_system` from a full block's update is simulated in the next block's
/// context, the block its quote priced.
pub fn executes_in_next_block(chain: Chain, protocol_system: &str) -> bool {
    NEXT_BLOCK_PROTOCOLS.contains(&protocol_system) ||
        NEXT_BLOCK_CHAIN_PROTOCOLS.contains(&(chain, protocol_system))
}

/// Simulates every encoded swap in `execution_info` on the state after `block`, in `block`'s own
/// context, via `debug_traceCall`, and returns one result per simulation id. A pending block, whose
/// hash is zero, simulates on the pending state instead.
///
/// `router_overwrites_data` decides which contracts are simulated as deployed and which are
/// overwritten — see [`RouterOverwritesData`]; its default simulates everything as deployed.
///
/// The balance, allowance, router and FermiSwap/BopAMM overwrites apply first; an Angstrom hook's
/// overwrites come after them and replace that account's entry whole. Each input's own
/// [`account_overwrites`](TychoExecutionInput::account_overwrites) are merged in last, to that
/// simulation only. An empty `execution_info` returns no results.
///
/// # Errors
/// Per-simulation failures are reported as `TychoExecutionResult::Failed`/`Revert`; an input whose
/// `account_overwrites` set an unsupported field is `Failed` without being simulated. An `Err`
/// signals that the whole batch could not be simulated; its overwrites and metadata are always
/// `None`.
pub async fn simulate_swap_transaction(
    rpc_tools: &RPCTools,
    execution_info: HashMap<String, TychoExecutionInput>,
    block: &Block,
    router_overwrites_data: RouterOverwritesData,
) -> SwapSimulationResult {
    simulate_swap_transaction_on(
        rpc_tools,
        execution_info,
        block,
        router_overwrites_data,
        SimulationBase::AfterBlock,
    )
    .await
}

/// [`simulate_swap_transaction`], but on the state `block` was built on — its parent's — with
/// `block`'s number and timestamp: the call a client makes before `block` exists, such as one
/// simulating a quote for the block a builder is building. The FermiSwap and BopAMM registry lanes
/// are read from the parent's state too. A pending block, whose hash is zero, simulates on the
/// pending state as [`simulate_swap_transaction`] does.
pub async fn simulate_swap_transaction_before_block(
    rpc_tools: &RPCTools,
    execution_info: HashMap<String, TychoExecutionInput>,
    block: &Block,
    router_overwrites_data: RouterOverwritesData,
) -> SwapSimulationResult {
    simulate_swap_transaction_on(
        rpc_tools,
        execution_info,
        block,
        router_overwrites_data,
        SimulationBase::BeforeBlock,
    )
    .await
}

/// [`simulate_swap_transaction`], but in the context of the block after `block`: the next number,
/// and a timestamp `block_time_secs` later. A swap quoted on `block`'s state executes there at the
/// earliest, and the tycho-simulation decoder prices states that implement
/// `ProtocolSim::apply_block` for that block, so their time-dependent quotes are compared against
/// the execution they predict. A pending block, whose hash is zero, simulates on the pending state
/// as [`simulate_swap_transaction`] does.
pub async fn simulate_swap_transaction_next_block(
    rpc_tools: &RPCTools,
    execution_info: HashMap<String, TychoExecutionInput>,
    block: &Block,
    router_overwrites_data: RouterOverwritesData,
    block_time_secs: u64,
) -> SwapSimulationResult {
    simulate_swap_transaction_on(
        rpc_tools,
        execution_info,
        block,
        router_overwrites_data,
        SimulationBase::NextBlock { block_time_secs },
    )
    .await
}

/// What [`simulate_swap_transaction`] returns: one result per simulation id, or the error that
/// failed the whole batch. The error's overwrites and metadata are slots for a Tenderly link;
/// every path that returns an error leaves them `None`.
pub type SwapSimulationResult = Result<
    HashMap<String, TychoExecutionResult>,
    (miette::Error, Option<AddressHashMap<AccountOverride>>, Option<tenderly::OverwriteMetadata>),
>;

async fn simulate_swap_transaction_on(
    rpc_tools: &RPCTools,
    execution_info: HashMap<String, TychoExecutionInput>,
    block: &Block,
    router_overwrites_data: RouterOverwritesData,
    base: SimulationBase,
) -> SwapSimulationResult {
    let mut inputs: HashMap<String, SimulationInput> = HashMap::new();
    let mut tycho_execution_results: HashMap<String, TychoExecutionResult> = HashMap::new();

    // Get to_address from the first transaction (same for all transactions - tycho router)
    let Some(to_address) = execution_info
        .values()
        .next()
        .map(|info| info.transaction.to().clone())
    else {
        return Ok(HashMap::new());
    };

    // Gather all unique token addresses for batch slot detection
    let token_addresses: Vec<_> = execution_info
        .values()
        .map(|info| info.solution.token_in().clone())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();

    let token_slots = detect_token_slots(rpc_tools, &token_addresses, &to_address).await;

    let router_overwrites = setup_router_overwrites(
        bytes_to_address(&to_address).map_err(|e| (miette!("{e}"), None, None))?,
        router_overwrites_data,
    )
    .map_err(|e| (e, None, None))?;

    let fermiswap_pairs = collect_fermiswap_pairs(&execution_info).map_err(|e| (e, None, None))?;
    let fermiswap_overwrites = if fermiswap_pairs.is_empty() {
        None
    } else {
        Some(
            encoding::setup_fermiswap_overwrites(
                rpc_tools,
                block,
                base.state_block_id(block),
                &fermiswap_pairs,
            )
            .await
            .map_err(|e| (e, None, None))?,
        )
    };

    let bopamm_asset_ids =
        collect_bopamm_asset_ids(&execution_info).map_err(|e| (e, None, None))?;
    let bopamm_overwrites = if bopamm_asset_ids.is_empty() {
        None
    } else {
        Some(
            encoding::setup_bopamm_overwrites(
                rpc_tools,
                block,
                base.state_block_id(block),
                &bopamm_asset_ids,
            )
            .await
            .map_err(|e| (e, None, None))?,
        )
    };

    for (simulation_id, info) in &execution_info {
        let request = match encoding::swap_request(&info.transaction, block) {
            Ok(request) => request,
            Err(e) => {
                tycho_execution_results.insert(
                    simulation_id.clone(),
                    TychoExecutionResult::Failed {
                        error_msg: format!("Failed to create swap request: {}", e),
                    },
                );
                continue;
            }
        };

        let token_in = info.solution.token_in();
        let sells_native = token_in == &Bytes::zero(20);
        let overwrites = match token_slots.get(token_in) {
            None if sells_native => {
                encoding::setup_native_user_overwrites(info.solution.amount_in())
                    .map(|overwrites| (overwrites, tenderly::OverwriteMetadata::new()))
            }
            Some(slots) => encoding::setup_user_overwrites(
                &to_address,
                token_in,
                info.solution.amount_in(),
                slots,
            ),
            None => {
                tycho_execution_results.insert(
                    simulation_id.clone(),
                    TychoExecutionResult::Failed {
                        error_msg: format!("Couldn't find storage slots for token {token_in}"),
                    },
                );
                continue;
            }
        };
        let (user_overwrites, metadata) = match overwrites {
            Ok(overwrites) => overwrites,
            Err(e) => {
                tycho_execution_results.insert(
                    simulation_id.clone(),
                    TychoExecutionResult::Failed {
                        error_msg: format!("Failed to override the user's balances: {e}"),
                    },
                );
                continue;
            }
        };
        // Add protocol-specific overwrites for Angstrom hooks
        let mut angstrom_overwrites = None;
        if let Some(first_swap) = info.solution.swaps().first() {
            if let Some(hook_identifier) = first_swap
                .component()
                .static_attributes
                .get("hook_identifier")
            {
                if let Ok(hook_id_str) = std::str::from_utf8(hook_identifier) {
                    if hook_id_str == "angstrom_v1" {
                        let angstrom_address =
                            Address::from_str("0x0000000aa232009084Bd71A5797d089AA4Edfad4")
                                .map_err(|e| {
                                    (miette!("Invalid Angstrom address: {e}"), None, None)
                                })?;
                        angstrom_overwrites = Some(encoding::setup_angstrom_overwrites(
                            angstrom_address,
                            block.header.number,
                        ));
                    }
                }
            }
        }
        let state_overwrites = match state_overwrites(
            user_overwrites,
            [
                Some(&router_overwrites),
                fermiswap_overwrites.as_ref(),
                bopamm_overwrites.as_ref(),
                angstrom_overwrites.as_ref(),
            ]
            .into_iter()
            .flatten(),
            info.account_overwrites.as_ref(),
        ) {
            Ok(state_overwrites) => state_overwrites,
            Err(error_msg) => {
                tycho_execution_results
                    .insert(simulation_id.clone(), TychoExecutionResult::Failed { error_msg });
                continue;
            }
        };

        inputs.insert(
            simulation_id.clone(),
            SimulationInput {
                tx: request,
                state_overwrites: Some(state_overwrites),
                overwrite_metadata: Some(metadata),
            },
        );
    }

    // If no transactions left to simulate, return early
    if inputs.is_empty() {
        return Ok(tycho_execution_results);
    }

    let execution_results = simulate_in_batches(&rpc_tools.rpc_url, &inputs, block, base)
        .await
        .map_err(|e| (e, None, None))?;

    // Process simulation results and add successful simulations to tycho_execution_results
    for (simulation_id, result) in execution_results {
        match result {
            SimulationResult::Success { return_data, gas_used } => {
                match U256::abi_decode(&return_data) {
                    Ok(amount_out) => {
                        let simulation_input = inputs
                            .get(&simulation_id)
                            .expect("Simulation must be present in inputs HashMap")
                            .clone();
                        let overwrite_metadata = simulation_input.overwrite_metadata;
                        let state_overwrites = simulation_input.state_overwrites;
                        tycho_execution_results.insert(
                            simulation_id,
                            TychoExecutionResult::Success {
                                amount_out: u256_to_biguint(amount_out),
                                gas_used,
                                state_overwrites,
                                overwrite_metadata,
                            },
                        );
                    }
                    Err(e) => {
                        tycho_execution_results.insert(
                            simulation_id,
                            TychoExecutionResult::Failed {
                                error_msg: format!("Failed to decode swap amount: {e:?}"),
                            },
                        );
                    }
                }
            }
            SimulationResult::Revert { reason } => {
                let simulation_input = inputs
                    .get(&simulation_id)
                    .expect("Simulation must be present in inputs HashMap")
                    .clone();
                let overwrite_metadata = simulation_input.overwrite_metadata;
                let state_overwrites = simulation_input.state_overwrites;
                tycho_execution_results.insert(
                    simulation_id,
                    TychoExecutionResult::Revert { reason, state_overwrites, overwrite_metadata },
                );
            }
            SimulationResult::Failed { error_msg } => {
                tycho_execution_results
                    .insert(simulation_id, TychoExecutionResult::Failed { error_msg });
            }
        }
    }

    Ok(tycho_execution_results)
}

/// Simulates `inputs` against `block` in JSON-RPC batches of at most [`MAX_CALLS_PER_BATCH`]
/// calls, [`MAX_CONCURRENT_BATCHES`] of them in flight at once, and returns one result per
/// simulation id.
///
/// # Errors
/// Returns an error naming the failed batch when any batch still fails after its retries; the
/// results of the other batches are discarded.
async fn simulate_in_batches(
    rpc_url: &str,
    inputs: &HashMap<String, SimulationInput>,
    block: &Block,
    base: SimulationBase,
) -> miette::Result<HashMap<String, SimulationResult>> {
    let batches = split_into_batches(inputs, MAX_CALLS_PER_BATCH);
    let n_batches = batches.len();

    let mut pending = stream::iter(batches.into_iter().enumerate())
        .map(|(index, batch)| async move {
            (index, simulate_batch_with_retry(rpc_url, batch, block, base).await)
        })
        .buffer_unordered(MAX_CONCURRENT_BATCHES);

    let mut results = HashMap::with_capacity(inputs.len());
    while let Some((index, batch_results)) = pending.next().await {
        let batch_results = batch_results.map_err(|e| {
            miette!("{e}").wrap_err(format!(
                "Failed to simulate batch {} of {n_batches} after retries",
                index + 1
            ))
        })?;
        results.extend(batch_results);
    }
    Ok(results)
}

/// Sends one JSON-RPC batch of `debug_traceCall`s, retrying the whole batch on any error.
/// Worst case this takes ~100s (20 retries with at most 5s delay).
async fn simulate_batch_with_retry(
    rpc_url: &str,
    inputs: HashMap<String, SimulationInput>,
    block: &Block,
    base: SimulationBase,
) -> Result<HashMap<String, SimulationResult>, String> {
    let retry_strategy = ExponentialFactorBackoff::from_millis(1000, 2.)
        .max_delay_millis(5000)
        .map(jitter)
        .take(20);

    Retry::spawn(retry_strategy, || {
        let mut simulator = ExecutionSimulator::new(rpc_url.to_string());
        let inputs = inputs.clone();
        async move {
            simulator
                .batch_simulate_with_trace(inputs, block, base)
                .await
                .map_err(|e| RetryError::transient(e.to_string()))
        }
    })
    .await
}

fn split_into_batches(
    inputs: &HashMap<String, SimulationInput>,
    batch_size: usize,
) -> Vec<HashMap<String, SimulationInput>> {
    let mut batches = Vec::with_capacity(inputs.len().div_ceil(batch_size));
    let mut batch = HashMap::with_capacity(batch_size);
    for (simulation_id, input) in inputs {
        batch.insert(simulation_id.clone(), input.clone());
        if batch.len() == batch_size {
            batches.push(std::mem::replace(&mut batch, HashMap::with_capacity(batch_size)));
        }
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

/// One simulation's state overwrites: `user`'s, then each map of `earlier` in order, each replacing
/// the accounts set before it, then the simulation's own `accounts`, merged in last as
/// [`merge_account_overwrites`] does.
///
/// # Errors
/// The message of [`merge_account_overwrites`]'s error.
fn state_overwrites<'a>(
    user: AddressHashMap<AccountOverride>,
    earlier: impl IntoIterator<Item = &'a AddressHashMap<AccountOverride>>,
    accounts: Option<&AddressHashMap<AccountOverride>>,
) -> Result<AddressHashMap<AccountOverride>, String> {
    let mut overwrites = user;
    for earlier_overwrites in earlier {
        overwrites.extend(earlier_overwrites.clone());
    }
    if let Some(accounts) = accounts {
        merge_account_overwrites(&mut overwrites, accounts)?;
    }
    Ok(overwrites)
}

/// Merges `accounts` into one simulation's overwrites by the rules of
/// [`TychoExecutionInput::account_overwrites`].
///
/// # Errors
/// A message naming the account, when an account sets `code`, `state` or `move_precompile_to`:
/// pAMM simulation overrides set none of them, and merging them needs rules this function does not
/// have. `overwrites` is left unchanged then.
fn merge_account_overwrites(
    overwrites: &mut AddressHashMap<AccountOverride>,
    accounts: &AddressHashMap<AccountOverride>,
) -> Result<(), String> {
    for (address, account) in accounts {
        let AccountOverride { code, state, move_precompile_to, .. } = account;
        if code.is_some() || state.is_some() || move_precompile_to.is_some() {
            return Err(format!(
                "Account overwrite of {address} sets code, state or move_precompile_to, which are \
                 not supported"
            ));
        }
    }
    for (address, account) in accounts {
        let AccountOverride {
            balance,
            nonce,
            state_diff,
            code: _,
            state: _,
            move_precompile_to: _,
        } = account;
        let merged = overwrites.entry(*address).or_default();
        if balance.is_some() {
            merged.balance = *balance;
        }
        if nonce.is_some() {
            merged.nonce = *nonce;
        }
        if let Some(state_diff) = state_diff {
            merged
                .state_diff
                .get_or_insert_with(Default::default)
                .extend(
                    state_diff
                        .iter()
                        .map(|(slot, value)| (*slot, *value)),
                );
        }
    }
    Ok(())
}

fn collect_fermiswap_pairs(
    execution_info: &HashMap<String, TychoExecutionInput>,
) -> miette::Result<Vec<(Address, Address)>> {
    let mut pairs = HashSet::new();

    for info in execution_info.values() {
        for swap in info.solution.swaps() {
            let component = swap.component();
            if component.protocol_system != "vm:fermiswap" {
                continue;
            }

            if component.tokens.len() < 2 {
                return Err(miette!(
                    "FermiSwap component {:?} has {} tokens; expected at least 2",
                    component.id,
                    component.tokens.len()
                ));
            }

            let base_asset = bytes_to_address(&component.tokens[0])
                .map_err(|e| miette!("Invalid FermiSwap base asset address: {e}"))?;
            let quote_asset = bytes_to_address(&component.tokens[1])
                .map_err(|e| miette!("Invalid FermiSwap quote asset address: {e}"))?;
            pairs.insert((base_asset, quote_asset));
        }
    }

    Ok(pairs.into_iter().collect())
}

fn collect_bopamm_asset_ids(
    execution_info: &HashMap<String, TychoExecutionInput>,
) -> miette::Result<Vec<U256>> {
    let mut asset_ids = HashSet::new();

    for info in execution_info.values() {
        for swap in info.solution.swaps() {
            let component = swap.component();
            if component.protocol_system != "vm:bopamm" {
                continue;
            }

            let asset_id = component
                .static_attributes
                .get("asset_id")
                .ok_or_else(|| {
                    miette!(
                        "BopAMM component {:?} is missing the asset_id static attribute",
                        component.id
                    )
                })?;
            asset_ids.insert(U256::from_be_slice(asset_id.as_ref()));
        }
    }

    Ok(asset_ids.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use alloy::{
        eips::BlockNumberOrTag,
        primitives::{address, b256, B256},
        rpc::types::{BlockId, BlockOverrides, TransactionRequest},
    };
    use alloy_rpc_types_trace::geth::GethDebugTracingCallOptions;
    use mockito::{Mock, Request, ServerGuard};
    use rstest::rstest;
    use serde_json::{json, Value};

    use super::*;

    const REGISTRY: Address = address!("da7afeed01fe625cf15d187a19f94b45f00b8c5f");
    const LANE: B256 = b256!("0000000000000000000000000000000000000000000000000000000000000001");
    const OTHER_LANE: B256 =
        b256!("0000000000000000000000000000000000000000000000000000000000000002");
    const VALUE: B256 = b256!("00000000000000000000000000000000000000000000000000000000000000ff");

    /// A simulation's own account replaces the balance and nonce set before it, and adds its
    /// slots to the ones set before it.
    #[test]
    fn an_input_account_replaces_the_balance_and_nonce_and_adds_its_slots() {
        let mut overwrites = AddressHashMap::from_iter([(
            REGISTRY,
            AccountOverride::default()
                .with_balance(U256::from(1))
                .with_nonce(1)
                .with_state_diff(vec![(LANE, VALUE)]),
        )]);
        let accounts = AddressHashMap::from_iter([(
            REGISTRY,
            AccountOverride::default()
                .with_balance(U256::from(2))
                .with_nonce(2)
                .with_state_diff(vec![(OTHER_LANE, VALUE)]),
        )]);

        merge_account_overwrites(&mut overwrites, &accounts).expect("only supported fields");

        let merged = &overwrites[&REGISTRY];
        assert_eq!((merged.balance, merged.nonce), (Some(U256::from(2)), Some(2)));
        let state_diff = merged
            .state_diff
            .as_ref()
            .expect("state diff is set");
        assert_eq!(state_diff.get(&LANE), Some(&VALUE));
        assert_eq!(state_diff.get(&OTHER_LANE), Some(&VALUE));
    }

    /// A simulation's own account that sets only storage keeps the balance set before it.
    #[test]
    fn an_input_account_without_a_balance_keeps_the_balance_set_before() {
        let mut overwrites = AddressHashMap::from_iter([(
            REGISTRY,
            AccountOverride::default().with_balance(U256::from(1)),
        )]);
        let accounts = AddressHashMap::from_iter([(
            REGISTRY,
            AccountOverride::default().with_state_diff(vec![(LANE, VALUE)]),
        )]);

        merge_account_overwrites(&mut overwrites, &accounts).expect("only supported fields");

        assert_eq!(overwrites[&REGISTRY].balance, Some(U256::from(1)));
    }

    /// A simulation's own account is applied after the registry lanes read from the chain, so its
    /// slot wins where both set one, and the registry's other slots stay.
    #[test]
    fn an_input_account_overrides_the_registry_lanes() {
        let user = AddressHashMap::default();
        let registry = AddressHashMap::from_iter([(
            REGISTRY,
            AccountOverride::default()
                .with_state_diff(vec![(LANE, B256::ZERO), (OTHER_LANE, VALUE)]),
        )]);
        let accounts = AddressHashMap::from_iter([(
            REGISTRY,
            AccountOverride::default().with_state_diff(vec![(LANE, VALUE)]),
        )]);

        let overwrites =
            state_overwrites(user, [&registry], Some(&accounts)).expect("only supported fields");

        let state_diff = overwrites[&REGISTRY]
            .state_diff
            .as_ref()
            .expect("state diff is set");
        assert_eq!(state_diff.get(&LANE), Some(&VALUE));
        assert_eq!(state_diff.get(&OTHER_LANE), Some(&VALUE));
    }

    /// A simulation's own account that sets code is refused, and the overwrites set before it
    /// stay as they were.
    #[test]
    fn an_input_account_with_code_is_refused() {
        let before = AccountOverride::default().with_balance(U256::from(1));
        let mut overwrites = AddressHashMap::from_iter([(REGISTRY, before.clone())]);
        let accounts = AddressHashMap::from_iter([(
            REGISTRY,
            AccountOverride::default()
                .with_balance(U256::from(2))
                .with_code(vec![0x60, 0x01]),
        )]);

        let error = merge_account_overwrites(&mut overwrites, &accounts)
            .expect_err("code is not supported");

        assert!(error.contains(&REGISTRY.to_string()), "error names the account: {error}");
        assert_eq!(overwrites[&REGISTRY], before);
    }

    fn simulation_inputs(n: usize) -> HashMap<String, SimulationInput> {
        (0..n)
            .map(|i| {
                let input = SimulationInput {
                    tx: TransactionRequest::default(),
                    state_overwrites: None,
                    overwrite_metadata: None,
                };
                (format!("simulation-{i}"), input)
            })
            .collect()
    }

    fn request_json(request: &Request) -> Value {
        serde_json::from_slice(
            request
                .body()
                .expect("request has a body"),
        )
        .expect("request body is JSON")
    }

    fn batch_len(request: &Request) -> usize {
        request_json(request)
            .as_array()
            .map_or(1, Vec::len)
    }

    /// Answers every call of a JSON-RPC batch with a successful call trace returning `1`.
    fn successful_traces(request: &Request) -> Vec<u8> {
        let body = request_json(request);
        let calls = body
            .as_array()
            .expect("request is a JSON-RPC batch");
        let responses: Vec<Value> = calls
            .iter()
            .map(|call| {
                json!({
                    "jsonrpc": "2.0",
                    "id": call["id"],
                    "result": {
                        "type": "CALL",
                        "gasUsed": "0x5208",
                        "output": format!("0x{:064x}", 1),
                    },
                })
            })
            .collect();
        serde_json::to_vec(&responses).expect("responses serialize")
    }

    async fn rpc_rejecting_batches_over(
        server: &mut ServerGuard,
        max_calls: usize,
    ) -> (Mock, Mock) {
        let rejected = server
            .mock("POST", "/")
            .match_request(move |request| batch_len(request) > max_calls)
            .with_status(413)
            .create_async()
            .await;
        let answered = server
            .mock("POST", "/")
            .match_request(move |request| batch_len(request) <= max_calls)
            .with_header("content-type", "application/json")
            .with_body_from_request(successful_traces)
            .expect_at_least(1)
            .create_async()
            .await;
        (rejected, answered)
    }

    #[test]
    fn no_batches_for_no_inputs() {
        assert!(split_into_batches(&simulation_inputs(0), 30).is_empty());
    }

    #[test]
    fn batches_cover_every_input_once() {
        let inputs = simulation_inputs(70);

        let batches = split_into_batches(&inputs, 30);

        let mut sizes: Vec<usize> = batches
            .iter()
            .map(HashMap::len)
            .collect();
        sizes.sort_unstable();
        assert_eq!(sizes, vec![10, 30, 30]);
        let mut ids: Vec<&String> = batches
            .iter()
            .flat_map(HashMap::keys)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), inputs.len());
    }

    #[test]
    fn inputs_filling_whole_batches_leave_no_empty_batch() {
        let batches = split_into_batches(&simulation_inputs(60), 30);

        assert_eq!(
            batches
                .iter()
                .map(HashMap::len)
                .collect::<Vec<_>>(),
            vec![30, 30]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn simulations_beyond_the_rpc_batch_limit_all_get_results() {
        let mut server = mockito::Server::new_async().await;
        let (rejected, answered) = rpc_rejecting_batches_over(&mut server, 30).await;
        let inputs = simulation_inputs(70);

        let results = simulate_in_batches(
            &server.url(),
            &inputs,
            &Block::default(),
            SimulationBase::AfterBlock,
        )
        .await
        .expect("every batch fits the RPC limit");

        assert_eq!(results.len(), inputs.len());
        for simulation_id in inputs.keys() {
            let Some(SimulationResult::Success { return_data, gas_used }) =
                results.get(simulation_id)
            else {
                panic!(
                    "{simulation_id} has no successful result: {:?}",
                    results.get(simulation_id)
                );
            };
            assert_eq!(U256::abi_decode(return_data).expect("amount out"), U256::ONE);
            assert_eq!(*gas_used, 21_000);
        }
        rejected.expect(0).assert_async().await;
        answered.expect(3).assert_async().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_batch_the_rpc_keeps_rejecting_fails_the_simulation() {
        let mut server = mockito::Server::new_async().await;
        let (_rejected, _answered) = rpc_rejecting_batches_over(&mut server, 0).await;

        let error = simulate_in_batches(
            &server.url(),
            &simulation_inputs(5),
            &Block::default(),
            SimulationBase::AfterBlock,
        )
        .await
        .expect_err("the RPC rejects every batch");

        assert!(
            format!("{error:?}").contains("Failed to simulate batch 1 of 1 after retries"),
            "unexpected error: {error:?}"
        );
    }

    const PARENT_HASH: B256 =
        b256!("00000000000000000000000000000000000000000000000000000000000000bb");
    const NUMBER: u64 = 26_201_954;
    const TIMESTAMP: u64 = 1_792_115_927;

    /// A block numbered [`NUMBER`] at [`TIMESTAMP`], built on [`PARENT_HASH`]: mined when it has a
    /// hash, pending when its hash is zero, as for a flashblock.
    fn block(mined: bool) -> Block {
        let mut block: Block = Block::default();
        if mined {
            block.header.hash =
                b256!("00000000000000000000000000000000000000000000000000000000000000aa");
        }
        block.header.parent_hash = PARENT_HASH;
        block.header.number = NUMBER;
        block.header.timestamp = TIMESTAMP;
        block
    }

    /// The block's number and timestamp, the overrides of a simulation before a mined block.
    fn number_and_time() -> BlockOverrides {
        BlockOverrides {
            number: Some(U256::from(NUMBER)),
            time: Some(TIMESTAMP),
            ..Default::default()
        }
    }

    /// Simulates one input for `block(mined)` on `base` against a mock RPC, and returns the block
    /// id and the block overrides the `debug_traceCall` request carried.
    async fn traced_call(base: SimulationBase, mined: bool) -> (BlockId, Option<BlockOverrides>) {
        let mut server = mockito::Server::new_async().await;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let _answered = server
            .mock("POST", "/")
            .with_header("content-type", "application/json")
            .with_body_from_request(move |request| {
                recorded
                    .lock()
                    .expect("the lock is not poisoned")
                    .push(request_json(request));
                successful_traces(request)
            })
            .create_async()
            .await;

        simulate_in_batches(&server.url(), &simulation_inputs(1), &block(mined), base)
            .await
            .expect("the batch simulates");

        let requests = requests
            .lock()
            .expect("the lock is not poisoned");
        let params = &requests[0][0]["params"];
        let block_id: BlockId = serde_json::from_value(params[1].clone()).expect("a block id");
        let options: GethDebugTracingCallOptions =
            serde_json::from_value(params[2].clone()).expect("tracing call options");
        (block_id, options.block_overrides)
    }

    /// After a mined block, a simulation reads that block's state as it is.
    #[tokio::test]
    async fn after_a_mined_block_the_simulation_reads_its_state() {
        let call = traced_call(SimulationBase::AfterBlock, true).await;

        assert_eq!(call, (BlockId::from(NUMBER), None));
    }

    /// Before a mined block, a simulation reads the parent's state, named by its hash, with the
    /// block's number and timestamp.
    #[tokio::test]
    async fn before_a_mined_block_the_simulation_reads_the_parent_in_its_context() {
        let call = traced_call(SimulationBase::BeforeBlock, true).await;

        assert_eq!(call, (BlockId::from(PARENT_HASH), Some(number_and_time())));
    }

    /// In the block after a mined block, a simulation reads the mined block's state with the next
    /// number and a timestamp one block time later.
    #[tokio::test]
    async fn in_the_next_block_the_simulation_reads_the_state_one_block_time_later() {
        let call = traced_call(SimulationBase::NextBlock { block_time_secs: 2 }, true).await;

        let next_block = BlockOverrides {
            number: Some(U256::from(NUMBER + 1)),
            time: Some(TIMESTAMP + 2),
            ..Default::default()
        };
        assert_eq!(call, (BlockId::from(NUMBER), Some(next_block)));
    }

    /// A pending block reads the pending state, with no block overrides, whatever the base.
    #[tokio::test]
    async fn a_pending_block_reads_the_pending_state_whatever_the_base() {
        let after = traced_call(SimulationBase::AfterBlock, false).await;
        let before = traced_call(SimulationBase::BeforeBlock, false).await;
        let next = traced_call(SimulationBase::NextBlock { block_time_secs: 2 }, false).await;

        let pending = (BlockId::from(BlockNumberOrTag::Pending), None);
        assert_eq!(after, pending);
        assert_eq!(before, pending);
        assert_eq!(next, pending);
    }

    #[rstest]
    #[case::aerodrome_slipstreams(Chain::Ethereum, "aerodrome_slipstreams", true)]
    #[case::biconomy(Chain::Ethereum, "biconomy", true)]
    #[case::dollarstore(Chain::Ethereum, "dollarstore", false)]
    #[case::etherfi(Chain::Ethereum, "etherfi", true)]
    #[case::lido_v4(Chain::Ethereum, "lido_v4", true)]
    #[case::lunarbase(Chain::Ethereum, "lunarbase", true)]
    #[case::unipool_v3(Chain::Arbitrum, "unipool_v3", true)]
    #[case::uniswap_v4_hooks_on_elysium(Chain::Elysium, "uniswap_v4_hooks", true)]
    #[case::uniswap_v4_hooks_on_ethereum(Chain::Ethereum, "uniswap_v4_hooks", false)]
    #[case::uniswap_v4_hooks_on_robinhood(Chain::Robinhood, "uniswap_v4_hooks", false)]
    #[case::uniswap_v4_on_elysium(Chain::Elysium, "uniswap_v4", false)]
    #[case::uniswap_v4(Chain::Ethereum, "uniswap_v4", false)]
    #[case::unlisted_native(Chain::Ethereum, "uniswap_v3", false)]
    #[case::vm(Chain::Ethereum, "vm:curve", false)]
    fn only_listed_protocols_execute_in_the_next_block(
        #[case] chain: Chain,
        #[case] protocol_system: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(executes_in_next_block(chain, protocol_system), expected);
    }

    /// The `uniswap_v4_hooks` entries of `NEXT_BLOCK_CHAIN_PROTOCOLS` hold only while their chain
    /// prices hook pools with native handlers alone: a chain the generic VM hook handler serves
    /// prices its VM hook pools on the update's block.
    #[test]
    fn next_block_hook_chains_have_no_generic_vm_hooks() {
        use tycho_simulation::evm::protocol::uniswap_v4::hooks::hook_handler_creator::GENERIC_VM_HOOK_CHAINS;
        for (chain, protocol_system) in NEXT_BLOCK_CHAIN_PROTOCOLS {
            assert!(
                protocol_system != "uniswap_v4_hooks" || !GENERIC_VM_HOOK_CHAINS.contains(&chain),
                "{chain} serves generic VM hooks, so its uniswap_v4_hooks pools are not all \
                 priced for the next block"
            );
        }
    }
}
