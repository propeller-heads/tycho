use std::{
    collections::{BTreeMap, HashMap},
    str::FromStr,
    sync::Arc,
};

use alloy::{
    primitives::{
        keccak256,
        map::{AddressHashMap, B256HashMap},
        Address, FixedBytes, Keccak256, B256, U256,
    },
    providers::Provider,
    rpc::types::{state::AccountOverride, Block, BlockId, TransactionRequest},
    sol_types::SolValue,
};
use miette::{miette, IntoDiagnostic, WrapErr};
use num_bigint::BigUint;
use serde::Serialize;
use tracing::{debug, warn};
use tycho_common::{
    models::{token::Token, Chain, NativeAsset},
    simulation::protocol_sim::ProtocolSim,
    traits::{AllowanceSlotDetector, BalanceSlotDetector},
    Bytes,
};
use tycho_execution::encoding::{
    evm::{
        encoder_builders::TychoRouterEncoderBuilder,
        swap_encoder::swap_encoder_registry::SwapEncoderRegistry, ROUTER_ETH_ADDRESS,
    },
    models::{ClientFeeParams, EncodedSolution, Solution, Swap},
};
use tycho_simulation::{
    evm::protocol::u256_num::biguint_to_uint,
    price_level_stream::overrides::{
        AccountOverride as PammAccountOverride, PammSimulationOverrides,
    },
    protocol::models::ProtocolComponent,
};

use crate::{
    execution::{
        models::{RouterOverwritesData, Transaction},
        tenderly::OverwriteMetadata,
    },
    rpc_tools::RPCTools,
};

/// Simulated end-user EOA used as sender/receiver of encoded test solutions.
pub const USER_ADDR: &str = "0xf847a638E44186F3287ee9F8cAF73FF4d4B80784";
const GAS_LIMIT: u64 = 100_000_000;
// 1_000 native tokens (10^21 wei): covers 100M gas at up to ~10_000 gwei
const GAS_RESERVE: U256 = alloy::uint!(1_000_000_000_000_000_000_000_U256);
// RuntimeBytecodeFixtures.sol deploys executor fixtures here so immutable self-calls work.
// Keep the generator and its execution regression tests aligned when changing this address.
pub const EXECUTOR_ADDRESS: &str = "0xaE04CA7E9Ed79cBD988f6c536CE11C621166f41B";
// Fixed address used to plant FeeCalculator bytecode in state overrides.
pub const FEE_CALCULATOR_ADDRESS: &str = "0xfEEcA1C0fEEcA1C0fEEcA1C0fEEcA1C0fEEcA1C0";

/// `TychoRouterV3`'s storage slot of the `executorsActivationTimestamp` mapping, from
/// `forge inspect TychoRouterV3 storageLayout`.
/// `TychoRouterTest.testStorageSlotsOfTychoTestOverrides` checks it against the router, so a layout
/// change fails there rather than reverting every execution the harness simulates.
pub const ROUTER_EXECUTORS_ACTIVATION_SLOT: u64 = 7;

/// `TychoRouterV3`'s storage slot of `_feeCalculator`, checked the same way.
pub const ROUTER_FEE_CALCULATOR_SLOT: u64 = 10;
const FERMISWAP_REGISTRY_ADDRESS: &str = "0xDA7AFeEd01fe625cF15D187A19F94B45F00b8C5f";
// The Fermi engine currently pointed at by the swapper's storage slot 2. Fermi migrates engines
// by re-pointing the swapper (last: 2026-07-21, block 25581704); update this together with
// `engine_address` in the fermiswap substreams params, or lane overwrites patch a dead slot.
const FERMISWAP_TARGET_ADDRESS: &str = "0x90f73fEA1Ee2Dc514d4dbAc0bfF7ff04b933767f";
// BopAMM prices its books from the same PrioUpdateRegistry as FermiSwap; only the registry
// `target` differs — it is the pricing module, and the lane index is the book's `assetId`.
const BOPAMM_REGISTRY_ADDRESS: &str = "0xDA7AFeEd01fe625cF15D187A19F94B45F00b8C5f";
const BOPAMM_MODULE_ADDRESS: &str = "0xbc60639345dfa607d73b74e88c2d54d8b8ad7cc3";

/// Where the sender's sell-token balance lives.
#[derive(Debug, Clone)]
pub enum BalanceSlot {
    /// The token stores balances in `slot` of the contract at `storage_addr`.
    Storage { storage_addr: Address, slot: B256 },
    /// The token reports the sender's native balance divided by `native_per_unit`, so the balance
    /// is set on the account itself.
    Native { native_per_unit: U256 },
}

/// Contains the detected storage slots for a token.
#[derive(Debug, Clone)]
pub struct TokenSlots {
    pub balance: BalanceSlot,
    pub allowance_storage_addr: Address,
    pub allowance_slot: B256,
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is an independent input of one swap encoding"
)]
pub fn encode_swap(
    component: &ProtocolComponent,
    state: Option<Arc<dyn ProtocolSim>>,
    sell_token: &Token,
    buy_token: &Token,
    amount_in: BigUint,
    chain: Chain,
    executors_json: Option<String>,
    gas_usage: BigUint,
    expected_amount_out: BigUint,
) -> miette::Result<(Solution, Transaction)> {
    let solution = create_solution(
        component.clone(),
        state,
        sell_token.clone(),
        buy_token.clone(),
        amount_in,
        gas_usage,
        expected_amount_out,
    )?;
    encode_solution(solution, chain, executors_json)
}

/// [`encode_swap`] with the router's `expectedAmountOut` at its maximum, for a check that the
/// execution pays exactly `quote`.
///
/// The deployed router's fee calculator takes any output above `expectedAmountOut` as positive
/// slippage, so a swap encoded with its quote never pays the receiver more than the quote, and a
/// simulation that underquotes would pass. Above the maximum nothing is taken, and the receiver
/// gets all the venue pays, less the router fee. The minimum output stays 80% of `quote`.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is an independent input of one swap encoding"
)]
pub fn encode_swap_without_surplus_capture(
    component: &ProtocolComponent,
    state: Option<Arc<dyn ProtocolSim>>,
    sell_token: &Token,
    buy_token: &Token,
    amount_in: BigUint,
    chain: Chain,
    executors_json: Option<String>,
    gas_usage: BigUint,
    quote: BigUint,
) -> miette::Result<(Solution, Transaction)> {
    let solution = solution(
        component.clone(),
        state,
        sell_token.clone(),
        buy_token.clone(),
        amount_in,
        gas_usage,
        quote,
        Some(BigUint::from_bytes_be(&U256::MAX.to_be_bytes::<32>())),
    )?;
    encode_solution(solution, chain, executors_json)
}

/// Encodes `solution` for the router, as one transaction.
fn encode_solution(
    solution: Solution,
    chain: Chain,
    executors_json: Option<String>,
) -> miette::Result<(Solution, Transaction)> {
    let swap_encoder_registry = SwapEncoderRegistry::new(chain)
        .add_default_encoders(executors_json)
        .into_diagnostic()?;
    let encoded_solution = {
        let builder = TychoRouterEncoderBuilder::new()
            .chain(chain)
            .swap_encoder_registry(swap_encoder_registry);

        builder
            .build()
            .into_diagnostic()
            .wrap_err("Failed to build encoder")?
            .encode_solutions(vec![solution.clone()])
            .into_diagnostic()
            .wrap_err("Failed to encode router calldata")?
            .into_iter()
            .next()
            .ok_or_else(|| miette!("Missing solution"))?
    };
    let transaction =
        encoded_transaction(&encoded_solution, &solution, &chain.native_token().address)?;
    Ok((solution, transaction))
}

pub fn create_solution(
    component: ProtocolComponent,
    state: Option<Arc<dyn ProtocolSim>>,
    sell_token: Token,
    buy_token: Token,
    amount_in: BigUint,
    gas_usage: BigUint,
    expected_amount_out: BigUint,
) -> miette::Result<Solution> {
    solution(
        component,
        state,
        sell_token,
        buy_token,
        amount_in,
        gas_usage,
        expected_amount_out,
        None,
    )
}

/// The minimum output of a test swap: 80% of `quote`, and at least 1 wei.
///
/// These tests check whether the swap executes; the execution slippage is measured separately, so
/// the bound is loose. The router rejects a zero `minAmountOut`, which 80% of a 1-wei quote rounds
/// down to.
pub fn min_amount_out(quote: &BigUint) -> BigUint {
    let floor = quote * 8000u32 / 10_000u32;
    floor.max(BigUint::from(1u32))
}

/// A one-swap solution whose minimum output is [`min_amount_out`] of `quote`, with
/// `router_expected` as the router's `expectedAmountOut`, or `quote` without it.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is an independent input of one swap encoding"
)]
fn solution(
    component: ProtocolComponent,
    state: Option<Arc<dyn ProtocolSim>>,
    sell_token: Token,
    buy_token: Token,
    amount_in: BigUint,
    gas_usage: BigUint,
    quote: BigUint,
    router_expected: Option<BigUint>,
) -> miette::Result<Solution> {
    let user_address = Bytes::from_str(USER_ADDR).into_diagnostic()?;

    // Prepare data to encode. First we need to create a swap object
    let simple_swap = {
        let mut swap = Swap::new(component, sell_token.clone(), buy_token.clone(), gas_usage)
            .with_estimated_amount_in(amount_in.clone());

        if let Some(state) = state {
            swap = swap.with_protocol_state(state);
        }
        swap
    };

    let min_amount_out = min_amount_out(&quote);

    Ok(Solution::new(
        user_address.clone(),
        user_address,
        sell_token.address,
        buy_token.address,
        amount_in,
        router_expected.unwrap_or(quote),
        min_amount_out,
        vec![simple_swap],
    ))
}

fn encoded_transaction(
    encoded_solution: &EncodedSolution,
    solution: &Solution,
    native_address: &Bytes,
) -> miette::Result<Transaction> {
    let amount_in: U256 = biguint_to_uint(solution.amount_in()).into_diagnostic()?;
    let amount_out: U256 = biguint_to_uint(solution.expected_amount_out()).into_diagnostic()?;
    let min_amount_out: U256 = biguint_to_uint(solution.min_amount_out()).into_diagnostic()?;
    let router_eth = Address::from_slice(ROUTER_ETH_ADDRESS.as_ref());
    let to_router_address = |raw: Address| {
        if raw.as_slice() == native_address.as_ref() {
            router_eth
        } else {
            raw
        }
    };

    let token_in = to_router_address(Address::from_slice(solution.token_in()));
    let token_out = to_router_address(Address::from_slice(solution.token_out()));
    let receiver = Address::from_slice(solution.receiver());
    let client_fee_params = ClientFeeParams::default().into_abi_params();

    let method_calldata = (
        amount_in,
        token_in,
        token_out,
        amount_out,
        min_amount_out,
        receiver,
        client_fee_params,
        encoded_solution.swaps(),
    )
        .abi_encode();

    let contract_interaction = encode_input(encoded_solution.function_signature(), method_calldata);
    let value = if solution.token_in() == native_address {
        solution.amount_in().clone()
    } else {
        BigUint::ZERO
    };
    Ok(Transaction::new(
        encoded_solution
            .interacting_with()
            .clone(),
        value,
        contract_interaction,
        encoded_solution.estimated_gas().clone(),
    ))
}

/// Encodes the input data for a function call to the given function selector.
fn encode_input(selector: &str, mut encoded_args: Vec<u8>) -> Vec<u8> {
    let mut hasher = Keccak256::new();
    hasher.update(selector.as_bytes());
    let selector_bytes = &hasher.finalize()[..4];
    let mut call_data = selector_bytes.to_vec();
    // Remove extra prefix if present (32 bytes for dynamic data)
    // Alloy encoding is including a prefix for dynamic data indicating the offset or length
    // but at this point we don't want that
    if encoded_args.len() > 32 &&
        encoded_args[..32] ==
            [0u8; 31]
                .into_iter()
                .chain([32].to_vec())
                .collect::<Vec<u8>>()
    {
        encoded_args = encoded_args[32..].to_vec();
    }
    call_data.extend(encoded_args);
    call_data
}

/// Returns the routable token and how many native base units make one of its base units, when the
/// routable token reads the native balance instead of storing its own.
fn shared_balance_routable(native_asset: &NativeAsset) -> Option<(Bytes, U256)> {
    let NativeAsset::SharedBalance { native, routable } = native_asset else {
        return None;
    };
    let decimals_gap = native
        .decimals
        .checked_sub(routable.decimals)?;
    let native_per_unit = U256::from(10).pow(U256::from(decimals_gap));
    Some((routable.address.clone(), native_per_unit))
}

/// Detects balance and allowance storage slots for all given tokens in a single batch operation.
///
/// Returns a mapping from token address to their detected storage slots. The native token needs
/// no slots. A routable token that shares the native balance gets [`BalanceSlot::Native`] and only
/// its allowance slot is detected. Tokens that fail slot detection are logged and left out.
pub(crate) async fn detect_token_slots(
    rpc_tools: &RPCTools,
    token_addresses: &[Bytes],
    to_address: &Bytes,
) -> HashMap<Bytes, TokenSlots> {
    let user_address = Address::from_str(USER_ADDR).expect("Valid user address");
    let shared_balance = shared_balance_routable(&rpc_tools.native_asset);

    let erc20_tokens: Vec<Bytes> = token_addresses
        .iter()
        .filter(|&addr| addr != &Bytes::zero(20))
        .cloned()
        .collect();
    if erc20_tokens.is_empty() {
        return HashMap::new();
    }
    let shared_balance_token = shared_balance
        .as_ref()
        .map(|(routable, _)| routable);
    let balance_tokens: Vec<Bytes> = erc20_tokens
        .iter()
        .filter(|&addr| shared_balance_token != Some(addr))
        .cloned()
        .collect();

    let balance_results = rpc_tools
        .evm_balance_slot_detector
        .detect_balance_slots(&balance_tokens, (**user_address).into())
        .await;

    let allowance_results = rpc_tools
        .evm_allowance_slot_detector
        .detect_allowance_slots(&erc20_tokens, (**user_address).into(), to_address.clone())
        .await;

    let mut token_slots = HashMap::new();
    for token_address in &erc20_tokens {
        let balance = match (&shared_balance, balance_results.get(token_address)) {
            (Some((routable, native_per_unit)), _) if routable == token_address => {
                BalanceSlot::Native { native_per_unit: *native_per_unit }
            }
            (_, Some(Ok((storage_addr, slot)))) => BalanceSlot::Storage {
                storage_addr: Address::from_slice(&storage_addr[..20]),
                slot: B256::from_slice(slot),
            },
            (_, Some(Err(e))) => {
                tracing::warn!(token=%token_address, error=?e, "Balance slot detection failed");
                continue;
            }
            (_, None) => {
                tracing::warn!(token=%token_address, "Balance slot detection returned no result");
                continue;
            }
        };

        let (allowance_storage_addr, allowance_slot) = match allowance_results.get(token_address) {
            Some(Ok((storage_addr, slot))) => {
                (Address::from_slice(&storage_addr[..20]), B256::from_slice(slot))
            }
            Some(Err(e)) => {
                tracing::warn!(token=%token_address, error=?e, "Allowance slot detection failed");
                continue;
            }
            None => {
                tracing::warn!(token=%token_address, "Allowance slot detection returned no result");
                continue;
            }
        };

        token_slots.insert(
            token_address.clone(),
            TokenSlots { balance, allowance_storage_addr, allowance_slot },
        );
    }

    token_slots
}

/// Overwrites the sender's native balance so it covers `amount` sent as tx value plus gas.
pub(crate) fn setup_native_user_overwrites(
    amount: &BigUint,
) -> miette::Result<AddressHashMap<AccountOverride>> {
    let user_address = Address::from_str(USER_ADDR).into_diagnostic()?;
    let native_balance = biguint_to_uint(amount)
        .into_diagnostic()?
        .checked_add(GAS_RESERVE)
        .ok_or_else(|| miette!("{amount} plus the gas reserve exceeds uint256"))?;
    Ok(AddressHashMap::from_iter([(
        user_address,
        AccountOverride::default().with_balance(native_balance),
    )]))
}

/// Set up all state overrides needed for simulation using pre-computed token slots.
///
/// This includes balance overrides and allowance overrides of the sell token for the sender, and
/// a native balance that pays for gas. Returns both the overwrites and metadata for human-readable
/// logging.
pub(crate) fn setup_user_overwrites(
    to_address: &Bytes,
    token_address: &Bytes,
    amount: &BigUint,
    token_slots: &TokenSlots,
) -> miette::Result<(AddressHashMap<AccountOverride>, OverwriteMetadata)> {
    let mut overwrites: AddressHashMap<AccountOverride> = AddressHashMap::default();
    let mut metadata = OverwriteMetadata::new();
    let user_address = Address::from_str(USER_ADDR).into_diagnostic()?;
    let spender_address = Address::from_slice(&to_address[..20]);
    let token_amount = biguint_to_uint(amount).into_diagnostic()?;
    let amount_slot_value = B256::from(token_amount.to_be_bytes::<32>());

    debug!(
        token = %token_address,
        balance = ?token_slots.balance,
        allowance_storage = %token_slots.allowance_storage_addr,
        "Setting token override: amount={token_amount}"
    );

    metadata.add_allowance(
        token_slots.allowance_storage_addr,
        user_address,
        spender_address,
        token_slots.allowance_slot,
    );
    let mut native_balance = GAS_RESERVE;
    let mut storage_diffs =
        vec![(token_slots.allowance_storage_addr, token_slots.allowance_slot, amount_slot_value)];
    match &token_slots.balance {
        BalanceSlot::Storage { storage_addr, slot } => {
            metadata.add_balance(*storage_addr, user_address, *slot);
            storage_diffs.push((*storage_addr, *slot, amount_slot_value));
        }
        BalanceSlot::Native { native_per_unit } => {
            native_balance += token_amount * *native_per_unit;
        }
    }

    for (storage_addr, slot, value) in storage_diffs {
        overwrites
            .entry(storage_addr)
            .or_default()
            .state_diff
            .get_or_insert_with(Default::default)
            .insert(slot, value);
    }
    overwrites.insert(user_address, AccountOverride::default().with_balance(native_balance));

    Ok((overwrites, metadata))
}

pub(crate) fn swap_request(
    transaction: &Transaction,
    block: &Block,
) -> miette::Result<TransactionRequest> {
    let (max_fee_per_gas, max_priority_fee_per_gas) = calculate_gas_fees(block)?;
    let user_address = Address::from_str(USER_ADDR)
        .map_err(|e| miette!("Invalid user address {USER_ADDR}: {e}"))?;
    Ok(TransactionRequest::default()
        .to(Address::from_slice(&transaction.to()[..20]))
        .input(transaction.data().clone().into())
        .value(U256::from_str(&transaction.value().to_string()).unwrap_or_default())
        .from(user_address)
        .gas_limit(GAS_LIMIT)
        .max_fee_per_gas(
            max_fee_per_gas
                .try_into()
                .unwrap_or(u128::MAX),
        )
        .max_priority_fee_per_gas(
            max_priority_fee_per_gas
                .try_into()
                .unwrap_or(u128::MAX),
        ))
}

/// Calculate gas fees based on block base fee
fn calculate_gas_fees(block: &Block) -> miette::Result<(U256, U256)> {
    let base_fee = block
        .header
        .base_fee_per_gas
        .ok_or_else(|| miette::miette!("Block does not have base fee (pre-EIP-1559)"))?;
    // A simulated swap competes for no block space, so it pays no priority fee. Contracts that
    // read the priority fee then see the conditions the off-chain quote assumed: some Metric pools
    // on OP Stack chains revert swaps whose priority fee exceeds a small cap.
    let max_priority_fee_per_gas = U256::ZERO;
    // Set max_fee_per_gas to base_fee * 2 to handle fee fluctuations
    let max_fee_per_gas = U256::from(base_fee) * U256::from(2u64);
    debug!(
        "Gas pricing: base_fee={}, max_priority_fee_per_gas={}, max_fee_per_gas={}",
        base_fee, max_priority_fee_per_gas, max_fee_per_gas
    );
    Ok((max_fee_per_gas, max_priority_fee_per_gas))
}

/// Calculate storage slot for Solidity mapping.
///
/// The solidity code:
/// keccak256(abi.encodePacked(bytes32(key), bytes32(slot)))
pub fn calculate_executor_storage_slot(key: Address) -> FixedBytes<32> {
    // Convert key (20 bytes) to 32-byte left-padded array (uint256)
    let mut key_bytes = [0u8; 32];
    key_bytes[12..].copy_from_slice(key.as_slice());

    let slot = U256::from(ROUTER_EXECUTORS_ACTIVATION_SLOT);

    // Convert U256 slot to 32-byte big-endian array
    let slot_bytes = slot.to_be_bytes::<32>();

    // Concatenate key_bytes + slot_bytes, then keccak hash
    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(&key_bytes);
    buf[32..].copy_from_slice(&slot_bytes);
    keccak256(buf)
}

/// Sets up Angstrom-specific storage overwrites for simulation.
///
/// This function creates storage overwrites specifically for Angstrom hooks to ensure
/// proper simulation behavior. It sets the _lastBlockUpdated storage parameter to
/// unlock the pool in the simulator.
///
/// # Arguments
/// * `angstrom_address` - The address of the Angstrom hook contract
///   (0x0000000aa232009084Bd71A5797d089AA4Edfad4)
/// * `current_block_number` - The current block number to set as _lastBlockUpdated
///
/// # Returns
/// A HashMap containing account overwrites for the Angstrom contract.
/// The override includes:
///   - Storage slot 3, offset 0, bytes 8: Sets _lastBlockUpdated to current block number
pub fn setup_angstrom_overwrites(
    angstrom_address: Address,
    current_block_number: u64,
) -> AddressHashMap<AccountOverride> {
    let mut overwrites = AddressHashMap::default();

    // Angstrom storage slot 3, offset 0, 8 bytes for _lastBlockUpdated
    let storage_slot = alloy::primitives::B256::from([
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 3,
    ]);

    // Use the actual storage pattern and only update the block number at the end
    // Pattern: 0x00000000e40df67976149fe316ca8437300da6fec92629ea00000000016d620b
    let mut storage_value =
        hex::decode("00000000e40df67976149fe316ca8437300da6fec92629ea00000000016d620b").unwrap();
    storage_value[24..32].copy_from_slice(&current_block_number.to_be_bytes());

    let storage_value_b256 = alloy::primitives::B256::from_slice(&storage_value);
    overwrites.insert(
        angstrom_address,
        AccountOverride::default().with_state_diff(vec![(storage_slot, storage_value_b256)]),
    );

    overwrites
}

/// Sets up FermiSwap registry storage overwrites for simulation.
///
/// FermiSwap reads oracle state from PrioUpdateRegistry using a lane keyed by
/// `keccak256(abi.encode(target, laneIndex))`. The first 4 bytes of that lane's
/// slot store the update timestamp. To keep the lane payload intact, this reads
/// each current slot value at `state_block`, the block whose state the simulation
/// runs on, and only replaces the timestamp prefix with `block.timestamp`.
pub async fn setup_fermiswap_overwrites(
    rpc_tools: &RPCTools,
    block: &Block,
    state_block: BlockId,
    pairs: &[(Address, Address)],
) -> miette::Result<AddressHashMap<AccountOverride>> {
    let registry_address = Address::from_str(FERMISWAP_REGISTRY_ADDRESS).into_diagnostic()?;
    let target_address = Address::from_str(FERMISWAP_TARGET_ADDRESS).into_diagnostic()?;
    let timestamp = u32::try_from(block.header.timestamp).map_err(|_out_of_range| {
        miette!("Block timestamp {} exceeds uint32", block.header.timestamp)
    })?;

    let mut state_diff = Vec::new();
    for &(base_asset, quote_asset) in pairs {
        let lane_index = calculate_fermiswap_lane_index(base_asset, quote_asset);
        let storage_slot = calculate_fermiswap_registry_storage_slot(target_address, lane_index);
        let stored_value = rpc_tools
            .provider
            .get_storage_at(registry_address, U256::from_be_slice(storage_slot.as_slice()))
            .block_id(state_block)
            .await
            .into_diagnostic()
            .wrap_err_with(|| {
                format!(
                    "Failed to fetch FermiSwap registry storage slot 0x{storage_slot:x} for pair {base_asset:?}/{quote_asset:?}"
                )
            })?;
        let storage_value = overwrite_fermiswap_lane_timestamp(
            B256::from_slice(&stored_value.to_be_bytes::<32>()),
            timestamp,
        );

        state_diff.push((storage_slot, storage_value));
    }

    let mut overwrites = AddressHashMap::default();
    if !state_diff.is_empty() {
        overwrites.insert(registry_address, AccountOverride::default().with_state_diff(state_diff));
    }
    Ok(overwrites)
}

fn calculate_fermiswap_lane_index(base_asset: Address, quote_asset: Address) -> B256 {
    // Mirrors `keccak256(abi.encode(baseAsset, quoteAsset))`.
    let mut encoded = [0u8; 64];
    encoded[12..32].copy_from_slice(base_asset.as_slice());
    encoded[44..64].copy_from_slice(quote_asset.as_slice());
    keccak256(encoded)
}

fn calculate_fermiswap_registry_storage_slot(target: Address, lane_index: B256) -> B256 {
    // Mirrors `keccak256(abi.encode(target, laneIndex))`.
    let mut encoded = [0u8; 64];
    encoded[12..32].copy_from_slice(target.as_slice());
    encoded[32..64].copy_from_slice(lane_index.as_slice());
    keccak256(encoded)
}

fn overwrite_fermiswap_lane_timestamp(stored_value: B256, timestamp: u32) -> B256 {
    let mut value = [0u8; 32];
    value.copy_from_slice(stored_value.as_slice());
    value[..4].copy_from_slice(&timestamp.to_be_bytes());
    B256::from(value)
}

/// Sets up BopAMM registry storage overwrites for simulation.
///
/// BopAMM prices each book from the same PrioUpdateRegistry as FermiSwap, but its lane is keyed
/// by `keccak256(abi.encode(module, assetId))` — the pricing module is the registry `target` and
/// the book's `assetId` is the lane index. The first 4 bytes of that lane's slot store the update
/// timestamp; the registry's exact-window `getState` gate reverts (`StaleUpdate`) unless
/// `block.timestamp` matches it. This reads each lane's current value at `state_block`, the block
/// whose state the simulation runs on, and only replaces the timestamp prefix with
/// `block.timestamp`, leaving the quote payload intact.
pub async fn setup_bopamm_overwrites(
    rpc_tools: &RPCTools,
    block: &Block,
    state_block: BlockId,
    asset_ids: &[U256],
) -> miette::Result<AddressHashMap<AccountOverride>> {
    let registry_address = Address::from_str(BOPAMM_REGISTRY_ADDRESS).into_diagnostic()?;
    let module_address = Address::from_str(BOPAMM_MODULE_ADDRESS).into_diagnostic()?;
    let timestamp = u32::try_from(block.header.timestamp).map_err(|_out_of_range| {
        miette!("Block timestamp {} exceeds uint32", block.header.timestamp)
    })?;

    let mut state_diff = Vec::new();
    for asset_id in asset_ids {
        let storage_slot = calculate_bopamm_registry_storage_slot(module_address, *asset_id);
        let stored_value = rpc_tools
            .provider
            .get_storage_at(registry_address, U256::from_be_slice(storage_slot.as_slice()))
            .block_id(state_block)
            .await
            .into_diagnostic()
            .wrap_err_with(|| {
                format!(
                    "Failed to fetch BopAMM registry storage slot 0x{storage_slot:x} for asset id {asset_id}"
                )
            })?;
        let storage_value = overwrite_bopamm_lane_timestamp(
            B256::from_slice(&stored_value.to_be_bytes::<32>()),
            timestamp,
        );

        state_diff.push((storage_slot, storage_value));
    }

    let mut overwrites = AddressHashMap::default();
    if !state_diff.is_empty() {
        overwrites.insert(registry_address, AccountOverride::default().with_state_diff(state_diff));
    }
    Ok(overwrites)
}

fn calculate_bopamm_registry_storage_slot(target: Address, asset_id: U256) -> B256 {
    // Mirrors `keccak256(abi.encode(target, laneIndex))` where `laneIndex == assetId`.
    let mut encoded = [0u8; 64];
    encoded[12..32].copy_from_slice(target.as_slice());
    encoded[32..64].copy_from_slice(&asset_id.to_be_bytes::<32>());
    keccak256(encoded)
}

fn overwrite_bopamm_lane_timestamp(stored_value: B256, timestamp: u32) -> B256 {
    let mut value = [0u8; 32];
    value.copy_from_slice(stored_value.as_slice());
    value[..4].copy_from_slice(&timestamp.to_be_bytes());
    B256::from(value)
}

/// Builds the state overwrites described by `data` for the router at `router_address`.
///
/// Every executor in `data.executors` gets its `executorsActivationTimestamp` slot set to `1` on
/// the router, so `Dispatcher._validateExecutor` accepts it even when it is unapproved or still
/// inside its 3-day activation timelock. Executors mapped to `Some(bytecode)` additionally get
/// that bytecode planted at their address; the others keep their deployed code. Router and fee
/// calculator bytecode are planted only when present, and the fee calculator additionally gets the
/// router's `_feeCalculator` slot pointed at it.
///
/// Returns an empty map for `RouterOverwritesData::default()`, i.e. the deployed contracts are
/// simulated unchanged.
///
/// Intended for read-only simulation (`eth_call`/`debug_traceCall`) — a real transaction cannot
/// carry state overwrites.
pub fn setup_router_overwrites(
    router_address: Address,
    data: RouterOverwritesData,
) -> miette::Result<AddressHashMap<AccountOverride>> {
    let mut state_overwrites = AddressHashMap::default();
    if data.is_empty() {
        return Ok(state_overwrites);
    }

    let mut router_override = AccountOverride::default();
    let mut router_state_diff: Vec<(FixedBytes<32>, FixedBytes<32>)> = Vec::new();

    if let Some(router_bytecode) = data.router_bytecode {
        router_override = router_override.with_code(router_bytecode);
    }

    for (executor_address, executor_bytecode) in data.executors {
        router_state_diff.push((
            calculate_executor_storage_slot(executor_address),
            FixedBytes::<32>::from(U256::ONE),
        ));
        if let Some(executor_bytecode) = executor_bytecode {
            state_overwrites
                .insert(executor_address, AccountOverride::default().with_code(executor_bytecode));
        }
    }

    // The FeeCalculator override returns zero fees for all clients, so it acts as a no-op.
    if let Some(fee_calculator_bytecode) = data.fee_calculator_bytecode {
        let fee_calculator_address = Address::from_str(FEE_CALCULATOR_ADDRESS).into_diagnostic()?;
        let fee_calculator_slot = FixedBytes::<32>::from(U256::from(ROUTER_FEE_CALCULATOR_SLOT));
        let mut fee_calculator_slot_value = [0u8; 32];
        fee_calculator_slot_value[12..].copy_from_slice(fee_calculator_address.as_slice());
        router_state_diff
            .push((fee_calculator_slot, FixedBytes::<32>::from(fee_calculator_slot_value)));
        state_overwrites.insert(
            fee_calculator_address,
            AccountOverride::default().with_code(fee_calculator_bytecode),
        );
    }

    state_overwrites.insert(router_address, router_override.with_state_diff(router_state_diff));
    Ok(state_overwrites)
}

/// What a contract is whose code [`setup_router_overwrites`] plants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlantedContract {
    Router,
    Executor,
    FeeCalculator,
}

/// The contracts `overwrites` plants code at, where `overwrites` is what
/// [`setup_router_overwrites`] built for the router at `router_address`: the router, the fee
/// calculator at [`FEE_CALCULATOR_ADDRESS`], and an executor at every other address.
pub(crate) fn planted_contracts(
    router_address: Address,
    overwrites: &AddressHashMap<AccountOverride>,
) -> miette::Result<BTreeMap<Address, PlantedContract>> {
    let fee_calculator_address = Address::from_str(FEE_CALCULATOR_ADDRESS).into_diagnostic()?;
    Ok(overwrites
        .iter()
        .filter(|(_, account)| account.code.is_some())
        .map(|(address, _)| {
            let contract = if *address == router_address {
                PlantedContract::Router
            } else if *address == fee_calculator_address {
                PlantedContract::FeeCalculator
            } else {
                PlantedContract::Executor
            };
            (*address, contract)
        })
        .collect())
}

/// A pAMM quote's simulation overrides as account overwrites for
/// [`TychoExecutionInput::account_overwrites`](crate::execution::models::TychoExecutionInput):
/// each overridden account with its balance, nonce and storage slots, in the shape `eth_call`
/// takes. The price level stream validated every address, slot and value, so an account that does
/// not convert is a bug: it is logged and left out.
pub fn pamm_account_overwrites(
    overrides: &PammSimulationOverrides,
) -> AddressHashMap<AccountOverride> {
    overrides
        .accounts
        .iter()
        .filter_map(|(address, account)| {
            let converted = pamm_account_overwrite(address, account);
            if converted.is_none() {
                warn!(%address, "A simulation override account does not convert; leaving it out");
            }
            converted
        })
        .collect()
}

fn pamm_account_overwrite(
    address: &Bytes,
    account: &PammAccountOverride,
) -> Option<(Address, AccountOverride)> {
    let address = Address::try_from(address.as_ref()).ok()?;
    let balance = match &account.balance {
        Some(balance) => Some(U256::try_from_be_slice(balance)?),
        None => None,
    };
    let state_diff = account
        .state_diff
        .iter()
        .map(|(slot, value)| {
            Some((B256::try_from(slot.as_ref()).ok()?, B256::try_from(value.as_ref()).ok()?))
        })
        .collect::<Option<B256HashMap<B256>>>()?;
    let overwrite = AccountOverride {
        balance,
        nonce: account.nonce,
        state_diff: (!state_diff.is_empty()).then_some(state_diff),
        ..Default::default()
    };
    Some((address, overwrite))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::tenderly::SlotMetadata;

    fn word(byte: u8) -> Bytes {
        Bytes::from(vec![byte; 32])
    }

    fn pamm_overrides(accounts: Vec<(Bytes, PammAccountOverride)>) -> PammSimulationOverrides {
        PammSimulationOverrides {
            accounts: accounts.into_iter().collect(),
            block_number: Some(1),
            block_timestamp: Some(12),
            built_at_ns: 0,
        }
    }

    /// The minimum output is 80% of the quote, rounded down, and never below 1 wei.
    #[test]
    fn test_min_amount_out_is_80_percent_of_the_quote_and_at_least_one_wei() {
        for (quote, expected) in [(1u32, 1u32), (2, 1), (4, 3), (5, 4), (1_000_000, 800_000)] {
            assert_eq!(
                min_amount_out(&BigUint::from(quote)),
                BigUint::from(expected),
                "quote {quote}"
            );
        }
    }

    /// An account converts with its balance, its nonce and its storage slots.
    #[test]
    fn a_pamm_override_account_converts_with_its_balance_nonce_and_slots() {
        let overrides = pamm_overrides(vec![(
            Bytes::from(vec![0xaa; 20]),
            PammAccountOverride {
                balance: Some(Bytes::from(vec![0x01, 0x00])),
                nonce: Some(5),
                state_diff: [(word(0x01), word(0x02))]
                    .into_iter()
                    .collect(),
            },
        )]);

        let overwrites = pamm_account_overwrites(&overrides);

        let account = &overwrites[&Address::repeat_byte(0xaa)];
        assert_eq!((account.balance, account.nonce), (Some(U256::from(256)), Some(5)));
        assert_eq!(
            account.state_diff,
            Some(B256HashMap::from_iter([(B256::repeat_byte(0x01), B256::repeat_byte(0x02))]))
        );
    }

    /// An account that overrides no storage carries no storage overwrite, so it never replaces the
    /// slots another overwrite set for it.
    #[test]
    fn a_pamm_override_account_without_slots_carries_no_storage() {
        let overrides = pamm_overrides(vec![(
            Bytes::from(vec![0xaa; 20]),
            PammAccountOverride {
                balance: Some(Bytes::from(vec![0x01])),
                nonce: None,
                state_diff: Default::default(),
            },
        )]);

        let overwrites = pamm_account_overwrites(&overrides);

        assert_eq!(overwrites[&Address::repeat_byte(0xaa)].state_diff, None);
    }

    /// An account that does not convert is left out, and the others are kept.
    #[test]
    fn a_pamm_override_account_that_does_not_convert_is_left_out() {
        let account =
            PammAccountOverride { balance: None, nonce: Some(1), state_diff: Default::default() };
        let overrides = pamm_overrides(vec![
            (Bytes::from(vec![0xaa; 19]), account.clone()),
            (Bytes::from(vec![0xbb; 20]), account),
        ]);

        let overwrites = pamm_account_overwrites(&overrides);

        assert_eq!(overwrites.keys().collect::<Vec<_>>(), vec![&Address::repeat_byte(0xbb)]);
    }

    const ROUTER: &str = "0x72C452506a551C7fe069f1F66Beb671AC58909E9";
    const TOKEN: &str = "0x3600000000000000000000000000000000000000";
    const ALLOWANCE_SLOT: B256 = B256::with_last_byte(0x0a);
    const BALANCE_SLOT: B256 = B256::with_last_byte(0x09);

    fn user() -> Address {
        Address::from_str(USER_ADDR).expect("valid user address")
    }

    fn token_slots(balance: BalanceSlot) -> TokenSlots {
        TokenSlots {
            balance,
            allowance_storage_addr: Address::from_str(TOKEN).expect("valid token address"),
            allowance_slot: ALLOWANCE_SLOT,
        }
    }

    fn user_overwrites(slots: &TokenSlots) -> (AddressHashMap<AccountOverride>, OverwriteMetadata) {
        setup_user_overwrites(
            &Bytes::from_str(ROUTER).expect("valid router address"),
            &Bytes::from_str(TOKEN).expect("valid token address"),
            &BigUint::from(5_000_000u64),
            slots,
        )
        .expect("5,000,000 fits uint256")
    }

    #[test]
    fn test_arc_usdc_shares_the_native_balance_at_6_decimals() {
        let (routable, native_per_unit) =
            shared_balance_routable(&Chain::Arc.native_asset()).expect("Arc shares its balance");

        assert_eq!(routable, Bytes::from_str(TOKEN).expect("valid token address"));
        assert_eq!(native_per_unit, U256::from(10).pow(U256::from(12)));
        assert!(shared_balance_routable(&Chain::Ethereum.native_asset()).is_none());
    }

    #[test]
    fn test_native_balance_token_funds_the_sender_account() {
        let native_per_unit = U256::from(10).pow(U256::from(12));
        let slots = token_slots(BalanceSlot::Native { native_per_unit });

        let (overwrites, metadata) = user_overwrites(&slots);

        let expected_balance = U256::from(5_000_000u64) * native_per_unit + GAS_RESERVE;
        assert_eq!(overwrites[&user()].balance, Some(expected_balance));
        let token_diff = overwrites[&slots.allowance_storage_addr]
            .state_diff
            .as_ref()
            .expect("allowance is overwritten");
        assert_eq!(token_diff.len(), 1);
        assert_eq!(token_diff[&ALLOWANCE_SLOT], B256::from(U256::from(5_000_000u64)));
        assert_eq!(
            metadata.slots[&slots.allowance_storage_addr].len(),
            1,
            "only the allowance slot is overwritten"
        );
    }

    #[test]
    fn test_storage_balance_token_overwrites_both_slots_of_one_contract() {
        let token = Address::from_str(TOKEN).expect("valid token address");
        let slots = token_slots(BalanceSlot::Storage { storage_addr: token, slot: BALANCE_SLOT });

        let (overwrites, metadata) = user_overwrites(&slots);

        assert_eq!(overwrites[&user()].balance, Some(GAS_RESERVE));
        let token_diff = overwrites[&token]
            .state_diff
            .as_ref()
            .expect("token slots are overwritten");
        assert_eq!(token_diff[&ALLOWANCE_SLOT], B256::from(U256::from(5_000_000u64)));
        assert_eq!(token_diff[&BALANCE_SLOT], B256::from(U256::from(5_000_000u64)));
        assert!(metadata.slots[&token]
            .iter()
            .any(|slot| match slot {
                SlotMetadata::Balance { owner: _, slot } => *slot == BALANCE_SLOT,
                SlotMetadata::Allowance { owner: _, spender: _, slot: _ } => false,
            }));
    }

    fn block_with_base_fee(base_fee: Option<u64>) -> Block {
        let mut block: Block = Block::empty(Default::default());
        block.header.inner.base_fee_per_gas = base_fee;
        block
    }

    #[test]
    fn test_gas_fees_pay_no_priority_fee() {
        let (max_fee_per_gas, max_priority_fee_per_gas) =
            calculate_gas_fees(&block_with_base_fee(Some(5_000_000))).unwrap();

        assert_eq!(max_priority_fee_per_gas, U256::ZERO);
        assert_eq!(max_fee_per_gas, U256::from(10_000_000u64));
    }

    #[test]
    fn test_gas_fees_require_a_base_fee() {
        assert!(calculate_gas_fees(&block_with_base_fee(None)).is_err());
    }

    #[test]
    fn test_fermiswap_lane_timestamp_preserves_payload() {
        let stored_value = B256::from_slice(
            &hex::decode("1111111122222222333333334444444455555555666666667777777788888888")
                .unwrap(),
        );
        let updated = overwrite_fermiswap_lane_timestamp(stored_value, 0x01020304);

        let updated_bytes = updated.as_slice();
        assert_eq!(&updated_bytes[..4], &[0x01, 0x02, 0x03, 0x04]);
        assert_eq!(&updated_bytes[4..], &stored_value.as_slice()[4..]);
    }

    #[test]
    fn test_fermiswap_storage_slot_matches_solidity_layout() {
        let target = Address::from_str(FERMISWAP_TARGET_ADDRESS).unwrap();
        let weth = Address::from_str("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").unwrap();
        let usdc = Address::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap();

        let lane_index = calculate_fermiswap_lane_index(weth, usdc);
        let storage_slot = calculate_fermiswap_registry_storage_slot(target, lane_index);

        let expected_lane_index = keccak256((weth, usdc).abi_encode());
        let expected_storage_slot =
            keccak256((target, U256::from_be_slice(lane_index.as_slice())).abi_encode());

        assert_eq!(lane_index, expected_lane_index);
        assert_eq!(storage_slot, expected_storage_slot);
    }

    #[test]
    fn test_bopamm_lane_timestamp_preserves_payload() {
        let stored_value = B256::from_slice(
            &hex::decode("1111111122222222333333334444444455555555666666667777777788888888")
                .unwrap(),
        );
        let updated = overwrite_bopamm_lane_timestamp(stored_value, 0x01020304);

        let updated_bytes = updated.as_slice();
        assert_eq!(&updated_bytes[..4], &[0x01, 0x02, 0x03, 0x04]);
        assert_eq!(&updated_bytes[4..], &stored_value.as_slice()[4..]);
    }

    #[test]
    fn test_bopamm_storage_slot_matches_solidity_layout() {
        let module = Address::from_str(BOPAMM_MODULE_ADDRESS).unwrap();
        let asset_id = U256::from(2);

        let storage_slot = calculate_bopamm_registry_storage_slot(module, asset_id);
        let expected_storage_slot = keccak256((module, asset_id).abi_encode());

        assert_eq!(storage_slot, expected_storage_slot);
    }

    #[test]
    fn test_router_overwrites_activate_executors_without_touching_bytecode() {
        let router = Address::from_str("0x1234567890123456789012345678901234567890").unwrap();
        let executors = [
            Address::from_str("0x0017c8351b0e79ae4c0eeaa1c14dcdbc2b6f7e91").unwrap(),
            Address::from_str("0x667cb0d1e2c48d4b1d2a1f6e9c8f0a3b5d7e9f11").unwrap(),
        ];
        let data = RouterOverwritesData {
            executors: executors
                .iter()
                .map(|executor| (*executor, None))
                .collect(),
            ..Default::default()
        };

        let overwrites = setup_router_overwrites(router, data).unwrap();

        assert_eq!(overwrites.len(), 1, "only the router account must be overwritten");
        let router_override = overwrites
            .get(&router)
            .expect("router override");
        assert!(router_override.code.is_none(), "the router must keep its deployed bytecode");
        let state_diff = router_override
            .state_diff
            .as_ref()
            .expect("activation slots");
        assert_eq!(state_diff.len(), executors.len(), "one slot per executor");
        for executor in executors {
            assert_eq!(
                state_diff.get(&calculate_executor_storage_slot(executor)),
                Some(&FixedBytes::<32>::from(U256::ONE)),
                "executor {executor} is not activated"
            );
        }
    }

    #[test]
    fn test_router_overwrites_plant_bytecode_and_activate_the_executor() {
        let router = Address::from_str("0x1234567890123456789012345678901234567890").unwrap();
        let executor = Address::from_str(EXECUTOR_ADDRESS).unwrap();
        let fee_calculator = Address::from_str(FEE_CALCULATOR_ADDRESS).unwrap();
        let data = RouterOverwritesData {
            router_bytecode: Some(vec![0x60, 0x01]),
            executors: HashMap::from([(executor, Some(vec![0x60, 0x02]))]),
            fee_calculator_bytecode: Some(vec![0x60, 0x03]),
        };

        let overwrites = setup_router_overwrites(router, data).unwrap();

        assert_eq!(overwrites.len(), 3);
        assert_eq!(
            overwrites
                .get(&executor)
                .and_then(|o| o.code.as_ref()),
            Some(&alloy::primitives::Bytes::from(vec![0x60, 0x02]))
        );
        assert_eq!(
            overwrites
                .get(&fee_calculator)
                .and_then(|o| o.code.as_ref()),
            Some(&alloy::primitives::Bytes::from(vec![0x60, 0x03]))
        );

        let router_override = overwrites
            .get(&router)
            .expect("router override");
        assert_eq!(router_override.code, Some(alloy::primitives::Bytes::from(vec![0x60, 0x01])));
        let state_diff = router_override
            .state_diff
            .as_ref()
            .expect("state diff");
        assert_eq!(
            state_diff.get(&calculate_executor_storage_slot(executor)),
            Some(&FixedBytes::<32>::from(U256::ONE)),
            "the executor is not activated"
        );
        let mut fee_calculator_slot_value = [0u8; 32];
        fee_calculator_slot_value[12..].copy_from_slice(fee_calculator.as_slice());
        assert_eq!(
            state_diff.get(&FixedBytes::<32>::from(U256::from(ROUTER_FEE_CALCULATOR_SLOT))),
            Some(&FixedBytes::<32>::from(fee_calculator_slot_value)),
            "the router does not point at the overwritten fee calculator"
        );
    }

    #[test]
    fn test_default_router_overwrites_leave_every_contract_deployed() {
        let router = Address::from_str("0x1234567890123456789012345678901234567890").unwrap();

        let overwrites = setup_router_overwrites(router, RouterOverwritesData::default()).unwrap();

        assert!(overwrites.is_empty());
    }
}
