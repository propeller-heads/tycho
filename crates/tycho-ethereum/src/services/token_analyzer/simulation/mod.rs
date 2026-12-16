//! Simulates buying, forwarding and selling a token against the pool it was found in.
//!
//! One analysis goes through these steps:
//!
//! 1. Read the block, and check whether the pool is a Uniswap V2 style pair against the wrapped
//!    native token. When the pool holds too little to trade against, write it a balance that only
//!    the simulations see.
//! 2. Simulate the buy, the transfer and the sell: as a small trade, as a large one, and 30 days
//!    later. Trace the small trade, to see which contracts and storage it uses. At the same time,
//!    read the token's code and owner, and find out who may call its privileged functions.
//! 3. Try what a privileged caller could do. Every token is checked for calls that take tokens out
//!    of the pool. The other attempts depend on step 2:
//!    - the trade failed, and not only at the sell: calls that may open trading;
//!    - the token charges a fee: 0 in the number fields its transfer reads, to find the fields that
//!      hold the fee;
//!    - the token charges no fee: new values in the fields its transfer reads, which may start one.
//! 4. Derive the verdict from everything observed.
//!
//! To keep an analysis fast, requests that do not depend on each other are sent at the same time.

mod callers;
mod code;
mod error;
mod evm;
mod fee_fields;
mod legs;
mod market;
mod owner_calls;
mod pool_funding;
mod pool_seizure;
mod runner;
mod scenario;
mod simulator;
mod trace;
mod verdict;

use std::{collections::HashMap, sync::Arc};

use alloy::{
    primitives::{Address, B256, U256},
    rpc::types::BlockNumberOrTag,
};
use futures::future::join_all;
use tracing::debug;
use tycho_common::{
    models::{
        blockchain::BlockTag,
        token::{TokenAnalysis, TokenVerdict},
        Chain,
    },
    traits::{TokenAnalyzer, TokenOwnerFinding},
    Bytes,
};

use self::{
    callers::{CallerCandidates, Callers},
    code::TokenCode,
    error::AnalysisError,
    legs::{Route, V2Pair},
    market::{AnalysedBlock, Market, Participants},
    pool_funding::Liquidity,
    scenario::{BuySize, Outcome, Scenario},
    simulator::Simulator,
    trace::TracedLegs,
    verdict::Evidence,
};
use super::{common::zero_price_call, map_block_tag};
use crate::{rpc::EthereumRpcClient, BytesCodec};

/// Stored with each analysis, to tell which version of the rules produced it.
///
/// Raise the number when a change can give a token another result at the same block, for example a
/// new check, another threshold or a different simulated trade. Refactoring does not need it.
pub const ANALYZER_NAME: &str = "simulation/1";

/// `TokenAnalyzer` that simulates the legs a router relies on: the pool paying out a buy, the
/// output forwarded to another address, and a sell back to the pool in the next block.
///
/// Requires `eth_simulateV1` and `debug_traceCall` on the RPC.
pub struct SimulationDetector {
    rpc: EthereumRpcClient,
    finder: Arc<dyn TokenOwnerFinding>,
    /// The token real swaps are made against; `None` on chains without one.
    wrapped_native: Option<Address>,
    /// See `AnalysedBlock::seconds_per_block`.
    seconds_per_block: u64,
}

impl SimulationDetector {
    /// Real swaps are made against `chain`'s wrapped native token; on chains without one, every
    /// pool gets the direct legs. Each simulated block moves the time by `chain`'s block time.
    pub fn new(rpc: &EthereumRpcClient, finder: Arc<dyn TokenOwnerFinding>, chain: Chain) -> Self {
        let wrapped_native = chain
            .wrapped_native_token()
            .map(|token| Address::from_bytes(&token.address))
            .filter(|address| !address.is_zero());
        Self {
            rpc: rpc.clone(),
            finder,
            wrapped_native,
            seconds_per_block: chain.block_time_secs(),
        }
    }

    async fn analyze_at(
        &self,
        token: Address,
        block: BlockTag,
    ) -> Result<TokenAnalysis, AnalysisError> {
        let block_tag = map_block_tag(block);
        let any_balance = Bytes::from(vec![0u8]);
        let found = self
            .finder
            .find_owner(token.to_bytes(), any_balance)
            .await
            .map_err(AnalysisError::OwnerFinder)?;
        let Some((pool, balance)) = found.filter(|(pool, _)| pool.len() == Address::len_bytes())
        else {
            let reason = "no pool with an address holds the token".to_string();
            return Ok(TokenAnalysis::verdict_only(
                TokenVerdict::NoLiquidity,
                Some(reason),
                None,
                ANALYZER_NAME,
            ));
        };
        let pool = Address::from_bytes(&pool);
        let balance = U256::from_be_slice(balance.as_ref());

        let (block, pair) = tokio::join!(
            AnalysedBlock::fetch(&self.rpc, block_tag, self.seconds_per_block),
            self.detect_pair(pool, token, block_tag),
        );
        let market = Market {
            token,
            pool,
            pool_balance: balance,
            block: block?,
            participants: Participants::random(),
        };
        debug!(?token, participants = ?market.participants, "Acting as new addresses");
        let route = pair?.map_or(Route::Direct, Route::Swap);
        let Some(liquidity) = pool_funding::ensure_liquidity(&self.rpc, market, route).await?
        else {
            let reason = format!(
                "pool {pool:#x} holds only {balance} of the token, and the analysis could not \
                 give it a balance"
            );
            return Ok(TokenAnalysis::verdict_only(
                TokenVerdict::NoLiquidity,
                Some(reason),
                Some(market.block.number),
                ANALYZER_NAME,
            ));
        };
        let Liquidity { market, route, storage, funded, code: loaded_code } = liquidity;
        let simulator = Simulator::new(&self.rpc, market, route, storage);

        // Only the probes need the code, the owner and the callers; find them while the base
        // scenarios and traces run.
        let (privileges, observed) = tokio::join!(
            self.load_code_and_callers(&market, loaded_code),
            simulate_and_trace_base_legs(simulator),
        );
        let (code, owner, callers) = privileges?;
        let BaseLegs { simulator, scenarios, traces } = observed?;
        let base = scenarios
            .get("base")
            .ok_or(AnalysisError::MissingBaseScenario)?;

        let simulator = simulator.with_storage(token, callers.grants().clone());
        let (owner_calls, seizures, fee_starts, charged_fee_fields) = tokio::join!(
            owner_calls::outcomes_of_owner_calls(
                &simulator,
                &code.summary,
                &callers,
                &traces,
                base
            ),
            pool_seizure::find_seizures(&simulator, &code.summary, &callers),
            fee_fields::find_fee_starts(&simulator, &code.summary, &callers, &traces, base),
            fee_fields::find_charged_fee_fields(&simulator, &code.summary, &callers, &traces, base),
        );

        Ok(verdict::classify(&Evidence {
            block: market.block.number,
            pool,
            swapped: matches!(simulator.route(), Route::Swap(_)),
            funded,
            implementation: code.implementation,
            owner,
            code: &code.summary,
            traces: &traces,
            base,
            scenarios: &scenarios,
            probes: &owner_calls,
            seizures: &seizures?,
            fee_starts: &fee_starts?,
            charged_fee_fields: &charged_fee_fields,
        }))
    }

    async fn detect_pair(
        &self,
        pool: Address,
        token: Address,
        block: BlockNumberOrTag,
    ) -> Result<Option<V2Pair>, AnalysisError> {
        let Some(wrapped_native) = self.wrapped_native else { return Ok(None) };
        V2Pair::detect(&self.rpc, pool, token, wrapped_native, block).await
    }

    /// The token's code, its owner, and who may call its privileged functions. `code` is the
    /// token's code when it is loaded already.
    async fn load_code_and_callers(
        &self,
        market: &Market,
        code: Option<TokenCode>,
    ) -> Result<(TokenCode, Option<Address>, Callers), AnalysisError> {
        let Market { token, pool, participants, .. } = *market;
        let block = market.block.tag();
        let code = async {
            match code {
                Some(code) => Ok(code),
                None => TokenCode::load(&self.rpc, token, block).await,
            }
        };
        let (code, owner) = tokio::join!(code, callers::read_owner(&self.rpc, token, block));
        let (code, owner) = (code?, owner?);
        let callers = CallerCandidates::from_code(
            &code.summary,
            owner,
            &code.stored_addresses,
            &[token, pool],
            participants.role_holder,
        )
        .keep_first_passing_caller(&self.rpc, token, block, &code.summary)
        .await?;
        Ok((code, owner, callers))
    }
}

#[async_trait::async_trait]
impl TokenAnalyzer for SimulationDetector {
    type Error = String;

    async fn analyze(&self, token: Bytes, block: BlockTag) -> Result<TokenAnalysis, String> {
        let analysis = self
            .analyze_at(Address::from_bytes(&token), block)
            .await
            .map_err(|error| error.to_string())?;
        debug!(?token, verdict = ?analysis.verdict, reason = ?analysis.reason, "Analysed token");
        Ok(analysis)
    }
}

/// Fails unless `rpc` answers `eth_simulateV1` and `debug_traceCall`, both of which
/// `SimulationDetector` relies on.
pub async fn ensure_rpc_supports_simulation(rpc: &EthereumRpcClient) -> Result<(), String> {
    let probe = zero_price_call(Address::ZERO, Address::ZERO, Vec::new());
    let payload = alloy::rpc::types::simulate::SimulatePayload::default().extend(
        alloy::rpc::types::simulate::SimBlock {
            // The analysis overrides prevrandao, which some clients name differently.
            block_overrides: Some(alloy::rpc::types::BlockOverrides {
                random: Some(B256::ZERO),
                ..Default::default()
            }),
            state_overrides: None,
            calls: vec![probe.clone()],
        },
    );
    let latest = alloy::rpc::types::BlockNumberOrTag::Latest;
    rpc.eth_simulate_v1::<serde_json::Value>(&payload, latest)
        .await
        .map_err(|e| format!("eth_simulateV1: {e}"))?;
    let options = alloy::rpc::types::trace::geth::GethDebugTracingCallOptions::default();
    rpc.debug_trace_call(&probe, latest, &options)
        .await
        .map_err(|e| format!("debug_traceCall: {e}"))?;
    Ok(())
}

/// The base scenarios, the traces of their legs, and the simulator that ran them.
struct BaseLegs {
    simulator: Simulator,
    scenarios: HashMap<String, Outcome>,
    traces: TracedLegs,
}

/// Runs the base scenarios and traces their legs. When the pool rejects the swap buy, the buy's
/// trace tells why: a token refusing the payout keeps the swap legs and gives `base` its reason;
/// a pair refusing the trade itself, e.g. over a fee the swap does not expect, makes the
/// scenarios run again with the direct legs, which leave the pool's swap out.
async fn simulate_and_trace_base_legs(simulator: Simulator) -> Result<BaseLegs, AnalysisError> {
    let (scenarios, traces) =
        tokio::join!(run_base_scenarios(&simulator), trace::trace_legs(&simulator));
    let (mut scenarios, traces) = (scenarios?, traces?);
    let Some(base) = scenarios
        .get_mut("base")
        .filter(|base| base.pool_rejected_buy)
    else {
        return Ok(BaseLegs { simulator, scenarios, traces });
    };
    if let Some(reason) = &traces.refused_payout {
        base.buy_revert = Some(reason.clone());
        return Ok(BaseLegs { simulator, scenarios, traces });
    }
    let Market { token, pool, .. } = simulator.market();
    debug!(?token, ?pool, "Pair rejected the swap; using the direct legs");
    let simulator = simulator.with_direct_legs();
    let (scenarios, traces) =
        tokio::join!(run_base_scenarios(&simulator), trace::trace_legs(&simulator));
    let (scenarios, traces) = (scenarios?, traces?);
    Ok(BaseLegs { simulator, scenarios, traces })
}

/// The scenarios every token runs. Fails when any of them could not be simulated: a missing
/// `base_large` or `time+30d` would leave a size limit or a fee that changes with time
/// unchecked, and the token could pass as `Ok`.
///
/// They trade through the pool as real swaps from funded wallets when it is a Uniswap V2 style
/// pair against the wrapped native token. Other pools get the direct legs.
async fn run_base_scenarios(
    simulator: &Simulator,
) -> Result<HashMap<String, Outcome>, AnalysisError> {
    let scenarios = [
        Scenario::realistic("base"),
        Scenario::realistic("base_large").with_size(BuySize::Large),
        Scenario::realistic("time+30d").with_time_shift_days(30),
    ];
    let outcomes = join_all(
        scenarios
            .iter()
            .map(|scenario| simulator.outcome_of(scenario)),
    )
    .await;
    let mut base = HashMap::new();
    for (scenario, outcome) in scenarios.into_iter().zip(outcomes) {
        let outcome =
            outcome.map_err(|error| error.in_step(format!("scenario {}", scenario.name)))?;
        base.insert(scenario.name, outcome);
    }
    Ok(base)
}

#[cfg(test)]
mod tests {
    use alloy::primitives::address;
    use tycho_common::models::token::TokenOwnerStore;

    use super::*;

    fn detector(chain: Chain) -> SimulationDetector {
        let rpc = EthereumRpcClient::new("http://localhost:1").expect("client");
        let finder = Arc::new(TokenOwnerStore::new(HashMap::new()));
        SimulationDetector::new(&rpc, finder, chain)
    }

    #[test]
    fn swaps_against_the_chains_wrapped_native_token() {
        assert_eq!(
            detector(Chain::Ethereum).wrapped_native,
            Some(address!("c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"))
        );
        assert_eq!(
            detector(Chain::Base).wrapped_native,
            Some(address!("4200000000000000000000000000000000000006"))
        );
        assert_eq!(
            detector(Chain::Bsc).wrapped_native,
            Some(address!("bb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c"))
        );
        assert_eq!(detector(Chain::Starknet).wrapped_native, None);
    }

    #[tokio::test]
    async fn a_pool_id_that_is_not_an_address_gives_no_liquidity() {
        let token = Address::repeat_byte(7);
        let pool_id = Bytes::from([1u8; 32]);
        let owners = HashMap::from([(token.to_bytes(), (pool_id, Bytes::from(vec![1u8])))]);
        let rpc = EthereumRpcClient::new("http://localhost:1").expect("client");
        let finder = Arc::new(TokenOwnerStore::new(owners));
        let detector = SimulationDetector::new(&rpc, finder, Chain::Ethereum);

        let analysis = detector
            .analyze_at(token, BlockTag::Latest)
            .await
            .expect("analysis");

        assert_eq!(analysis.verdict, TokenVerdict::NoLiquidity);
    }
}
