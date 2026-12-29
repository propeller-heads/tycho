//! Calls that take the token out of the pool without the pool's consent: forced transfers and
//! burns by a privileged caller. They leave the pool's reserves above its balance, which breaks
//! quotes until someone syncs the pool.

use std::collections::BTreeSet;

use alloy::{
    primitives::{Address, Bytes, U256},
    rpc::types::TransactionRequest,
    sol_types::SolCall,
};
use futures::stream::{self, StreamExt, TryStreamExt};

use super::{
    callers::{Callers, PrivilegedCall, MAX_PRIVILEGED_CALLS, PRIVILEGED_CALL_CONCURRENCY},
    code::{CodeSummary, HOLDER_FUNCTIONS, TRANSFER_SELECTORS},
    error::AnalysisError,
    evm::first_word,
    market::{Environment, Market},
    simulator::Simulator,
};
use crate::{erc20::balanceOfCall, services::token_analyzer::common::zero_price_call};

/// A balance drop of at most `1 / ROUNDING_DIVISOR` of the pool's balance is rounding, as in
/// reflection tokens moving an address between reward modes.
const ROUNDING_DIVISOR: u64 = 1000;
/// The argument of a `(uint256)` function that takes a share of the pool in basis points:
/// 1000 is the 10% cap of `manualBurnLiquidityPairTokens(percent)`.
const MAX_POOL_SHARE_ARGUMENT: U256 = U256::from_limbs([1000, 0, 0, 0]);

/// One call that may take tokens out of the pool.
type SeizureCall = PrivilegedCall<()>;

/// Calls to every function that may change state and takes the pool as its first argument:
/// `f(pool)`, `f(pool, balance)` and `f(pool, wallet, balance)`, each from the caller `callers`
/// finds for it. A function that takes only an amount is called as `f(MAX_POOL_SHARE_ARGUMENT)`:
/// such functions read the pool from storage. Functions that write
/// the balances come first when the list is cut to `MAX_PRIVILEGED_CALLS`; evmole misses writes,
/// so the others are tried as well.
fn candidate_seizures(code: &CodeSummary, market: &Market, callers: &Callers) -> Vec<SeizureCall> {
    let balance_writers = balance_writers(code);
    let pool = market.pool.into_word().0;
    let balance = market.pool_balance.to_be_bytes::<32>();
    let mut calls = callers.calls_to_each_function(code, market.token, |function| {
        let selector = function.selector.as_ref();
        let holder_function = HOLDER_FUNCTIONS
            .iter()
            .any(|h| selector == h);
        if holder_function {
            return Vec::new();
        }
        let argument_sets = match function.arguments.as_deref() {
            Some("address") => vec![vec![pool]],
            Some("address,uint256") => vec![vec![pool, balance]],
            Some("address,address,uint256") => {
                vec![vec![pool, market.participants.wallet.into_word().0, balance]]
            }
            Some("uint256") => vec![vec![MAX_POOL_SHARE_ARGUMENT.to_be_bytes::<32>()]],
            Some(_) | None => Vec::new(),
        };
        argument_sets
            .into_iter()
            .map(|words| ((), words))
            .collect()
    });
    calls.sort_by_key(|c| !balance_writers.contains(&c.selector));
    calls.truncate(MAX_PRIVILEGED_CALLS);
    calls
}

/// Finds the functions a privileged caller can use to take the token out of the pool.
///
/// 1. Build one call for each function that may change state and takes `(pool)`, `(pool, amount)`,
///    `(pool, receiver, amount)` or only an amount, from the caller that `callers` found for it.
///    The amount is the pool's whole balance, or `MAX_POOL_SHARE_ARGUMENT` for a function that
///    takes only an amount. `transfer`, `approve` and the other functions every holder may call are
///    left out. At most `MAX_PRIVILEGED_CALLS` calls are kept, those that write balances first.
/// 2. Simulate each call alone, between two reads of the pool's `balanceOf`. No trade runs.
/// 3. Keep the call when it succeeds and the second balance is lower by more than rounding explains
///    (see `ROUNDING_DIVISOR`).
///
/// Returns the selectors of those functions. Fails when a simulation could not run: a missed
/// seizure would let the token be quoted.
pub async fn find_seizures(
    simulator: &Simulator,
    code: &CodeSummary,
    callers: &Callers,
) -> Result<Vec<Bytes>, AnalysisError> {
    let calls = candidate_seizures(code, simulator.market(), callers);
    let runs: Vec<_> = calls
        .iter()
        .map(|seizure| selector_if_lowered(simulator, seizure))
        .collect();
    let lowered: Vec<Option<Bytes>> = stream::iter(runs)
        .buffered(PRIVILEGED_CALL_CONCURRENCY)
        .try_collect()
        .await?;
    Ok(lowered.into_iter().flatten().collect())
}

async fn selector_if_lowered(
    simulator: &Simulator,
    seizure: &SeizureCall,
) -> Result<Option<Bytes>, AnalysisError> {
    let lowered = lowers_pool_balance(simulator, &seizure.tx)
        .await
        .map_err(|e| e.in_step(format!("seizure call {}", seizure.selector)))?;
    Ok(lowered.then(|| seizure.selector.clone()))
}

/// Whether `tx` succeeds and leaves the pool with less of the token than before, beyond
/// rounding.
async fn lowers_pool_balance(
    simulator: &Simulator,
    tx: &TransactionRequest,
) -> Result<bool, AnalysisError> {
    let market = simulator.market();
    let read = zero_price_call(
        Address::ZERO,
        market.token,
        balanceOfCall { _owner: market.pool }.abi_encode(),
    );
    let first_block = market
        .block
        .first_simulated_block(Environment::Bare, 0);
    let calls_per_block = vec![vec![read.clone(), tx.clone(), read]];
    let results = simulator
        .simulate_calls(
            first_block,
            simulator.storage_overrides(),
            Environment::Bare,
            calls_per_block,
        )
        .await?;
    let [before, seizure, after] = results.as_slice() else {
        return Err(AnalysisError::UnexpectedResponse(format!(
            "eth_simulateV1 returned {} call results for 3 calls",
            results.len()
        )));
    };
    if !seizure.succeeded() || !before.succeeded() || !after.succeeded() {
        return Ok(false);
    }
    Ok(lowered_beyond_rounding(
        first_word(before.return_data.as_ref()),
        first_word(after.return_data.as_ref()),
    ))
}

fn lowered_beyond_rounding(before: U256, after: U256) -> bool {
    after < before && before - after > before / U256::from(ROUNDING_DIVISOR)
}

/// Functions that write the `address => uint256` mapping `transfer` writes: the balances.
fn balance_writers(code: &CodeSummary) -> BTreeSet<Bytes> {
    let mut writers = BTreeSet::new();
    for record in &code.storage {
        let is_balances = record.r#type.replace(' ', "") == "mapping(address=>uint256)";
        let written_by_transfer = record.writes.iter().any(|w| {
            TRANSFER_SELECTORS
                .iter()
                .any(|t| w.as_ref() == t)
        });
        if is_balances && written_by_transfer {
            writers.extend(record.writes.iter().cloned());
        }
    }
    writers
}

#[cfg(test)]
mod tests {
    use alloy::primitives::{keccak256, B256};

    use super::*;
    use crate::services::token_analyzer::simulation::{
        callers::tests::callers,
        code::{FunctionSummary, StorageField},
        market::tests::market,
    };

    const OWNER: Address = Address::repeat_byte(1);

    fn selector(signature: &str) -> Bytes {
        Bytes::copy_from_slice(&keccak256(signature)[..4])
    }

    fn function(
        signature: &str,
        arguments: Option<&str>,
        mutability: Option<&str>,
    ) -> FunctionSummary {
        FunctionSummary {
            selector: selector(signature),
            arguments: arguments.map(str::to_string),
            state_mutability: mutability.map(str::to_string),
        }
    }

    /// A token whose balances `transfer` and `forceBurn(address,uint256)` write, with other
    /// functions taking an address.
    fn code() -> CodeSummary {
        CodeSummary {
            functions: vec![
                function("transfer(address,uint256)", Some("address,uint256"), Some("nonpayable")),
                function("approve(address,uint256)", Some("address,uint256"), Some("nonpayable")),
                function("transferOwnership(address)", Some("address"), Some("nonpayable")),
                function("balanceOf(address)", Some("address"), Some("view")),
                function("setBot(address)", Some("address"), Some("nonpayable")),
                function("forceBurn(address,uint256)", Some("address,uint256"), Some("nonpayable")),
                function("sweep(address,address,uint256)", Some("address,address,uint256"), None),
                function("setFee(uint256)", Some("uint256"), Some("nonpayable")),
                function("mystery()", None, Some("nonpayable")),
            ],
            storage: vec![StorageField {
                slot: B256::ZERO,
                offset: 0,
                r#type: "mapping(address => uint256)".to_string(),
                reads: vec![selector("balanceOf(address)")],
                writes: vec![
                    selector("transfer(address,uint256)"),
                    selector("forceBurn(address,uint256)"),
                ],
            }],
        }
    }

    #[test]
    fn functions_taking_the_pool_or_an_amount_are_tried_balance_writers_first() {
        let code = code();
        let market = market();
        let callers = callers(&code, Some(OWNER));
        let calls = candidate_seizures(&code, &market, &callers);
        let selectors: Vec<Bytes> = calls
            .iter()
            .map(|c| c.selector.clone())
            .collect();
        assert_eq!(
            selectors,
            [
                selector("forceBurn(address,uint256)"),
                selector("setBot(address)"),
                selector("sweep(address,address,uint256)"),
                selector("setFee(uint256)"),
            ]
        );
        let amount = U256::from_be_slice(
            &calls[3]
                .tx
                .input
                .input()
                .expect("calldata")[4..36],
        );
        assert_eq!(amount, MAX_POOL_SHARE_ARGUMENT);
        let burn = calls[0]
            .tx
            .input
            .input()
            .expect("calldata");
        assert_eq!(&burn[4..36], market.pool.into_word().as_slice());
        assert_eq!(U256::from_be_slice(&burn[36..68]), market.pool_balance);
        assert_eq!(calls[0].tx.from, Some(OWNER));
    }

    #[test]
    fn functions_without_a_caller_are_not_tried() {
        let code = code();
        let callers = callers(&code, None);
        assert!(candidate_seizures(&code, &market(), &callers).is_empty());
    }

    #[test]
    fn only_a_drop_beyond_rounding_is_a_seizure() {
        let before = U256::from(1_000_000);
        assert!(lowered_beyond_rounding(before, U256::ZERO));
        assert!(lowered_beyond_rounding(before, U256::from(998_999)));
        assert!(!lowered_beyond_rounding(before, U256::from(999_000)));
        assert!(!lowered_beyond_rounding(before, U256::from(2_000_000)));
    }
}
