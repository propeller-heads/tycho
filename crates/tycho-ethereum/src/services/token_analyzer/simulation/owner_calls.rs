//! Owner calls that may open a blocked token, discovered from the bytecode.
//!
//! A candidate is a state-changing function taking no argument or one `bool`, `address` or
//! `uint`, that writes a storage field the transfer path reads. Each is called before the legs
//! run, by the caller `Callers` finds for it.

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256, U256};
use futures::stream::{self, StreamExt};
use tracing::warn;

use super::{
    callers::{Callers, PrivilegedCall, MAX_PRIVILEGED_CALLS, PRIVILEGED_CALL_CONCURRENCY},
    code::CodeSummary,
    error::AnalysisError,
    market::Market,
    scenario::{Outcome, Scenario},
    simulator::Simulator,
    trace::TracedLegs,
};

/// Smallest `uintN` that holds `large_number()`.
const LARGE_NUMBER_MIN_BITS: usize = 104;

/// The argument an owner call passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Argument {
    None,
    Bool(bool),
    Uint(U256),
    Address(Address),
}

impl Argument {
    /// Values tried for a function taking one argument of `abi_type`, most useful first.
    /// `None` when the type is not one a switch or setter takes, or too small for
    /// `large_number()`.
    fn candidates(abi_type: &str, pool: Address) -> Option<Vec<Argument>> {
        match abi_type {
            "" => Some(vec![Argument::None]),
            "bool" => Some(vec![Argument::Bool(true), Argument::Bool(false)]),
            "address" => Some(vec![Argument::Address(pool)]),
            _ => {
                let bits: usize = abi_type
                    .strip_prefix("uint")?
                    .parse()
                    .ok()?;
                // Lifts absolute limits above any supply.
                (bits >= LARGE_NUMBER_MIN_BITS).then(|| vec![Argument::Uint(large_number())])
            }
        }
    }

    /// Ordering for `MAX_PRIVILEGED_CALLS`: switches before setters.
    fn priority(self) -> u8 {
        match self {
            Argument::None | Argument::Bool(_) => 0,
            Argument::Address(_) => 1,
            Argument::Uint(_) => 2,
        }
    }

    fn label(self) -> String {
        match self {
            Argument::None => "()".to_string(),
            Argument::Bool(v) => format!("({v})"),
            Argument::Uint(v) if v == large_number() => "(1e30)".to_string(),
            Argument::Uint(v) => format!("({v})"),
            Argument::Address(_) => "(pool)".to_string(),
        }
    }

    fn encode(self) -> Option<[u8; 32]> {
        match self {
            Argument::None => None,
            Argument::Bool(v) => Some(U256::from(u8::from(v)).to_be_bytes()),
            Argument::Uint(v) => Some(v.to_be_bytes()),
            Argument::Address(a) => Some(a.into_word().0),
        }
    }
}

/// 10^30: above the raw supply of any token in practice, small enough that limit arithmetic
/// on it does not overflow.
pub fn large_number() -> U256 {
    U256::from(10u64).pow(U256::from(30))
}

/// One owner call to try.
pub type Unlock = PrivilegedCall<Argument>;

impl Unlock {
    #[cfg(test)]
    pub fn for_test(selector: alloy::primitives::Bytes, argument: Argument) -> Self {
        Self { selector, argument, tx: Default::default() }
    }

    pub fn name(&self) -> String {
        format!("{}{}", self.selector, self.argument.label())
    }
}

/// A scenario and the owner call it tries.
pub struct Probe {
    pub scenario: Scenario,
    pub unlock: Unlock,
}

/// Scenarios that may lift a gate: each candidate call alone.
fn unlock_probes(unlocks: &[Unlock]) -> Vec<Probe> {
    let mut probes = Vec::new();
    for unlock in unlocks {
        let name = format!("unlock:{}", unlock.name());
        let scenario = Scenario::new(&name, vec![unlock.tx.clone()]);
        probes.push(Probe { scenario, unlock: unlock.clone() });
    }
    probes
}

/// Calls to every state-changing function that takes at most one `bool`, `address` or
/// `uint` argument and writes a field the transfer path reads. Each is tried with every value
/// from `Argument::candidates`; switches come first when the list is cut to
/// `MAX_PRIVILEGED_CALLS`.
///
/// Functions writing the owner field are left out: making the pool the owner exempts it from
/// the token's checks, which unlocks nothing an owner would do.
fn candidate_unlocks(
    code: &CodeSummary,
    token: Address,
    pool: Address,
    callers: &Callers,
    traced_reads: &BTreeMap<B256, B256>,
) -> Vec<Unlock> {
    let transfer_path = code.transfer_path_slots(traced_reads);
    let owner_fields = code.owner_fields();
    let mut unlocks = callers.calls_to_each_function(code, token, |function| {
        let Some(values) = function
            .arguments
            .as_deref()
            .and_then(|args| Argument::candidates(args, pool))
        else {
            return Vec::new();
        };
        if !code.writes_slot(&function.selector, &transfer_path) ||
            code.writes_field(&function.selector, &owner_fields)
        {
            return Vec::new();
        }
        values
            .into_iter()
            .map(|argument| (argument, argument.encode().into_iter().collect()))
            .collect()
    });
    unlocks.sort_by_key(|u| u.argument.priority());
    unlocks.truncate(MAX_PRIVILEGED_CALLS);
    unlocks
}

/// Simulates what a privileged caller could do to open a token whose buy or transfer fails. Other
/// tokens get no calls.
///
/// 1. Find the candidate functions: they change state, take no argument or one `bool`, `address` or
///    `uint`, and write a storage slot the transfer path reads. Functions that write the owner are
///    left out.
/// 2. Pair each function with the values to try and with the caller that `callers` found for it. At
///    most `MAX_PRIVILEGED_CALLS` calls are kept, switches before setters.
/// 3. Simulate each call alone: the call, then the buy and the transfer in the same block, then the
///    sell in the next block. Each simulation starts from the same state, so calls do not add up.
///
/// Returns each call with the outcome of its legs, also when the call reverted or changed nothing;
/// the verdict decides what an outcome proves. A call whose simulation could not run is logged and
/// left out.
pub async fn outcomes_of_owner_calls(
    simulator: &Simulator,
    code: &CodeSummary,
    callers: &Callers,
    traces: &TracedLegs,
    base: &Outcome,
) -> Vec<(Probe, Outcome)> {
    let probes = select_owner_call_probes(simulator.market(), code, callers, traces, base);
    let runs: Vec<_> = probes
        .iter()
        .map(|probe| simulator.outcome_of(&probe.scenario))
        .collect();
    let outcomes: Vec<Result<Outcome, AnalysisError>> = stream::iter(runs)
        .buffered(PRIVILEGED_CALL_CONCURRENCY)
        .collect()
        .await;
    let mut completed = Vec::with_capacity(probes.len());
    for (probe, outcome) in probes.into_iter().zip(outcomes) {
        match outcome {
            Ok(outcome) => completed.push((probe, outcome)),
            Err(error) => {
                let token = simulator.market().token;
                warn!(?token, scenario = probe.scenario.name, %error, "Probe failed")
            }
        }
    }
    completed
}

/// The owner calls to try on a token that traded as `base`: none unless the buy or the transfer
/// failed. Only functions with a caller run.
fn select_owner_call_probes(
    market: &Market,
    code: &CodeSummary,
    callers: &Callers,
    traces: &TracedLegs,
    base: &Outcome,
) -> Vec<Probe> {
    if base.all_legs_ok() {
        return Vec::new();
    }
    // A token that only refuses sells is treated as a honeypot, whatever the owner can do: many
    // honeypots let the owner switch selling on, so a call that opens it would not show that the
    // token is safe. No call can change the verdict, so none runs.
    if base.only_sell_failed() {
        return Vec::new();
    }
    let unlocks =
        candidate_unlocks(code, market.token, market.pool, callers, &traces.read_only_slots);
    unlock_probes(&unlocks)
}

#[cfg(test)]
mod tests {
    use alloy::{
        primitives::{keccak256, Bytes},
        rpc::types::TransactionRequest,
    };

    use super::*;
    use crate::services::token_analyzer::simulation::{
        callers::tests::callers,
        code::{FunctionSummary, StorageField},
        market,
        scenario::tests::{legs, outcome},
    };

    const TOKEN: Address = Address::repeat_byte(7);
    const OWNER: Address = Address::repeat_byte(1);
    const POOL: Address = Address::repeat_byte(2);
    const GATE_SLOT: B256 = B256::repeat_byte(0x0a);
    const OTHER_SLOT: B256 = B256::repeat_byte(0x0b);
    const OWNER_SLOT: B256 = B256::repeat_byte(0x0c);

    fn selector(signature: &str) -> Bytes {
        Bytes::copy_from_slice(&keccak256(signature)[..4])
    }

    fn function(signature: &str, arguments: &str, mutability: &str) -> FunctionSummary {
        FunctionSummary {
            selector: selector(signature),
            arguments: Some(arguments.to_string()),
            state_mutability: Some(mutability.to_string()),
        }
    }

    fn storage(slot: B256, reads: &[&str], writes: &[&str]) -> StorageField {
        StorageField {
            slot,
            offset: 0,
            r#type: "bool".to_string(),
            reads: reads
                .iter()
                .map(|s| selector(s))
                .collect(),
            writes: writes
                .iter()
                .map(|s| selector(s))
                .collect(),
        }
    }

    fn owner_field(slot: B256, offset: u8, writes: &[&str]) -> StorageField {
        StorageField {
            offset,
            r#type: "address".to_string(),
            ..storage(slot, &["owner()"], writes)
        }
    }

    /// A token whose `transfer` reads a gate that `allowtrading()` and `setGate(bool)` write,
    /// plus distractors: a view function, `renounceOwnership()`, and a switch of an unrelated
    /// slot.
    fn gated_token() -> CodeSummary {
        CodeSummary {
            functions: vec![
                function("transfer(address,uint256)", "address,uint256", "nonpayable"),
                function("allowtrading()", "", "nonpayable"),
                function("setGate(bool)", "bool", "nonpayable"),
                function("gate()", "", "view"),
                function("renounceOwnership()", "", "nonpayable"),
                function("setUnrelated()", "", "nonpayable"),
            ],
            storage: vec![
                storage(
                    GATE_SLOT,
                    &["transfer(address,uint256)", "gate()"],
                    &["allowtrading()", "setGate(bool)", "renounceOwnership()"],
                ),
                storage(OTHER_SLOT, &[], &["setUnrelated()"]),
            ],
        }
    }

    /// `gated_token` plus setters of the gate slot: a pool setter, an absolute limit, a small
    /// percentage, and `transferOwnership`, which must never be called.
    fn token_with_setters() -> CodeSummary {
        let mut code = gated_token();
        for (signature, arguments) in [
            ("setPair(address)", "address"),
            ("setMaxTx(uint256)", "uint256"),
            ("setMaxTxPercent(uint8)", "uint8"),
            ("transferOwnership(address)", "address"),
        ] {
            code.functions
                .push(function(signature, arguments, "nonpayable"));
            code.storage[0]
                .writes
                .push(selector(signature));
        }
        code
    }

    /// Callers when evmole shows no access check: the owner for every function.
    fn owned(code: &CodeSummary) -> Callers {
        callers(code, Some(OWNER))
    }

    fn names(code: &CodeSummary, traced: &BTreeMap<B256, B256>) -> Vec<String> {
        candidate_unlocks(code, TOKEN, POOL, &owned(code), traced)
            .iter()
            .map(Unlock::name)
            .collect()
    }

    fn calldata(tx: &TransactionRequest) -> Bytes {
        tx.input
            .input()
            .expect("calldata set")
            .clone()
    }

    #[test]
    fn switches_of_transfer_path_state_become_candidates() {
        let (allow, gate) = (selector("allowtrading()"), selector("setGate(bool)"));
        assert_eq!(
            names(&gated_token(), &BTreeMap::new()),
            [format!("{allow}()"), format!("{gate}(true)"), format!("{gate}(false)")]
        );
    }

    #[test]
    fn traced_reads_extend_the_transfer_path() {
        let traced = BTreeMap::from([(OTHER_SLOT, B256::ZERO)]);
        let unrelated = format!("{}()", selector("setUnrelated()"));
        assert!(names(&gated_token(), &traced).contains(&unrelated));
    }

    #[test]
    fn setters_are_tried_with_the_pool_and_numbers_after_switches() {
        let (pair, max) = (selector("setPair(address)"), selector("setMaxTx(uint256)"));
        assert_eq!(
            names(&token_with_setters(), &BTreeMap::new())[3..],
            [format!("{pair}(pool)"), format!("{max}(1e30)"),]
        );
    }

    #[test]
    fn calls_writing_the_owner_field_are_never_tried() {
        let mut code = gated_token();
        let guardian = "setGuardian(address)";
        code.functions
            .push(function(guardian, "address", "nonpayable"));
        code.storage[0]
            .writes
            .push(selector(guardian));
        code.storage
            .push(owner_field(OWNER_SLOT, 0, &[guardian]));
        assert!(!names(&code, &BTreeMap::new())
            .iter()
            .any(|n| n.starts_with(&selector(guardian).to_string())));
    }

    #[test]
    fn a_switch_packed_next_to_the_owner_is_still_tried() {
        let mut code = gated_token();
        // The gate bool sits at offset 0 of the slot whose offset 1 holds the owner; evmole
        // attributes the `owner()` read to both fields.
        code.storage[0]
            .reads
            .push(selector("owner()"));
        code.storage
            .push(owner_field(GATE_SLOT, 1, &["transferOwnership(address)"]));
        assert!(
            names(&code, &BTreeMap::new()).contains(&format!("{}()", selector("allowtrading()")))
        );
    }

    #[test]
    fn unlock_probes_try_each_call_alone() {
        let unlocks = {
            let code = token_with_setters();
            candidate_unlocks(&code, TOKEN, POOL, &owned(&code), &BTreeMap::new())
        };
        let probes = unlock_probes(&unlocks);
        let calls: Vec<String> = probes
            .iter()
            .map(|p| p.scenario.name.clone())
            .collect();
        let (allow, gate, pair, max) = (
            selector("allowtrading()"),
            selector("setGate(bool)"),
            selector("setPair(address)"),
            selector("setMaxTx(uint256)"),
        );
        assert_eq!(
            calls,
            [
                format!("unlock:{allow}()"),
                format!("unlock:{gate}(true)"),
                format!("unlock:{gate}(false)"),
                format!("unlock:{pair}(pool)"),
                format!("unlock:{max}(1e30)"),
            ]
        );
        for probe in &probes {
            let [tx] = probe.scenario.prefix.as_slice() else { panic!("one call per probe") };
            assert_eq!(tx.from, Some(OWNER));
            assert_eq!(tx.to, Some(TOKEN.into()));
            assert_eq!(calldata(tx).slice(..4), probe.unlock.selector);
        }
        let large = &probes[4].scenario.prefix[0];
        assert_eq!(U256::from_be_slice(&calldata(large)[4..]), large_number());
    }

    #[test]
    fn only_a_token_whose_buy_or_transfer_fails_gets_calls() {
        let code = token_with_setters();
        let market = Market { token: TOKEN, pool: POOL, ..market::tests::market() };
        let calls = |base: &Outcome| {
            let traces = TracedLegs::default();
            select_owner_call_probes(&market, &code, &owned(&code), &traces, base).len()
        };
        assert_eq!(calls(&outcome(None)), 5);
        assert_eq!(calls(&outcome(Some(legs(false, false, 0)))), 5);
        assert_eq!(calls(&outcome(Some(legs(true, false, 0)))), 0);
        assert_eq!(calls(&outcome(Some(legs(true, true, 400)))), 0);
        assert_eq!(calls(&outcome(Some(legs(true, true, 500)))), 0);
    }

    #[test]
    fn small_uints_skip_the_large_value() {
        assert_eq!(Argument::candidates("uint8", POOL), None);
        assert_eq!(
            Argument::candidates("uint256", POOL),
            Some(vec![Argument::Uint(large_number())])
        );
        assert_eq!(Argument::candidates("address,uint256", POOL), None);
        assert_eq!(Argument::candidates("uintx", POOL), None);
    }
}
