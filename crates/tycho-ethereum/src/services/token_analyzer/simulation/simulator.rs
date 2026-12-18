//! Sends the simulations and traces of one token to the node.

use alloy::{
    primitives::{Address, B256},
    rpc::types::{
        simulate::{SimBlock, SimulatePayload},
        state::StateOverride,
        trace::geth::{GethDebugTracingCallOptions, GethTrace},
        BlockOverrides, TransactionRequest,
    },
};
use serde::Deserialize;

use super::{
    error::AnalysisError,
    evm::{add_storage_overrides, SimCall, StorageByAddress},
    legs::{LegsRequest, Route},
    market::{Environment, Market},
    scenario::{Outcome, Scenario},
};
use crate::rpc::{errors::RPCError, EthereumRpcClient};

#[derive(Debug, Deserialize)]
struct SimBlockCalls {
    calls: Vec<SimCall>,
}

/// Simulates trades of one token at one block. It never changes: `with_storage` and
/// `with_direct_legs` give a changed copy.
#[derive(Clone)]
pub struct Simulator {
    rpc: EthereumRpcClient,
    market: Market,
    route: Route,
    /// Storage that every simulation and trace runs with, on top of the chain's state.
    storage: StorageByAddress,
}

impl Simulator {
    pub fn new(
        rpc: &EthereumRpcClient,
        market: Market,
        route: Route,
        storage: StorageByAddress,
    ) -> Self {
        Self { rpc: rpc.clone(), market, route, storage }
    }

    pub fn market(&self) -> &Market {
        &self.market
    }

    pub fn route(&self) -> &Route {
        &self.route
    }

    /// A copy that also runs with `slots` in the storage of `address`.
    pub fn with_storage(
        &self,
        address: Address,
        slots: impl IntoIterator<Item = (B256, B256)>,
    ) -> Self {
        let mut changed = self.clone();
        for (slot, value) in slots {
            changed
                .storage
                .entry(address)
                .or_default()
                .insert(slot, value);
        }
        changed
    }

    /// A copy that trades with the direct legs.
    pub fn with_direct_legs(&self) -> Self {
        Self { route: Route::Direct, ..self.clone() }
    }

    /// The storage every simulation runs with, as a state override.
    pub fn storage_overrides(&self) -> StateOverride {
        let mut state = StateOverride::default();
        add_storage_overrides(&mut state, &self.storage);
        state
    }

    /// The legs of `scenario`, and the state they run on: the accounts they need and the
    /// simulator's storage.
    pub fn legs_request(&self, scenario: &Scenario) -> (LegsRequest, StateOverride) {
        let legs = self
            .route
            .legs_request(&self.market, scenario.size, scenario.environment);
        let mut state = legs.accounts.clone();
        add_storage_overrides(&mut state, &self.storage);
        (legs, state)
    }

    /// Simulates the buy, transfer and sell of `scenario`; fails only when the simulation itself
    /// could not run.
    pub async fn outcome_of(&self, scenario: &Scenario) -> Result<Outcome, AnalysisError> {
        let (legs, state) = self.legs_request(scenario);
        let first_block = self
            .market
            .block
            .first_simulated_block(legs.environment, scenario.time_shift_days);
        // The sell runs one block after the buy, as for a holder selling later. A sell in the
        // buy's block would trip anti-sandwich rules that never touch a router's users, and would
        // miss tokens that refuse sells only from the next block on.
        let calls_per_block = vec![
            legs.calls
                .prefix_and_buy_block_calls(&scenario.prefix),
            legs.calls.sell_block_calls(),
        ];
        let results = self
            .simulate_calls(first_block, state, legs.environment, calls_per_block)
            .await?;
        let results = legs
            .calls
            .results_by_leg(scenario.prefix.len(), &results);
        Ok(self
            .route
            .outcome(&self.market, scenario.size, &results))
    }

    /// Runs the calls of `calls_per_block[0]` in `first_block` on top of `state`, those of
    /// `calls_per_block[1]` in the block after it, and so on. Returns the result of every call in
    /// order. Fails when the simulation could not run or returned a result count other than the
    /// number of calls.
    pub async fn simulate_calls(
        &self,
        first_block: BlockOverrides,
        state: StateOverride,
        environment: Environment,
        calls_per_block: Vec<Vec<TransactionRequest>>,
    ) -> Result<Vec<SimCall>, AnalysisError> {
        let validation = environment == Environment::Realistic;
        let mut payload = SimulatePayload { validation, ..Default::default() };
        let mut expected = 0;
        let mut block = first_block;
        let mut state = Some(state);
        for (index, calls) in calls_per_block.into_iter().enumerate() {
            if index > 0 {
                block = self.market.block.block_after(&block);
            }
            expected += calls.len();
            payload = payload.extend(SimBlock {
                block_overrides: Some(block.clone()),
                state_overrides: state.take(),
                calls,
            });
        }
        let blocks: Vec<SimBlockCalls> = self
            .rpc
            .eth_simulate_v1(&payload, self.market.block.tag())
            .await
            .map_err(AnalysisError::Simulation)?;
        let results: Vec<SimCall> = blocks
            .into_iter()
            .flat_map(|b| b.calls)
            .collect();
        if results.len() != expected {
            return Err(AnalysisError::UnexpectedResponse(format!(
                "eth_simulateV1 returned {} call results for {expected} calls",
                results.len()
            )));
        }
        Ok(results)
    }

    /// Traces `tx` at the analysed block. The simulator's storage is not added: `options` holds
    /// the whole state, because a trace runs on what the earlier legs left.
    pub async fn trace_call(
        &self,
        tx: &TransactionRequest,
        options: &GethDebugTracingCallOptions,
    ) -> Result<GethTrace, RPCError> {
        self.rpc
            .debug_trace_call(tx, self.market.block.tag(), options)
            .await
    }
}
