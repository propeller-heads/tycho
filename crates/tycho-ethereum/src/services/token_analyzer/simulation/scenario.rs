//! A variation of the trade an analysis simulates, and what one simulated trade measured.

use alloy::{
    primitives::U256,
    rpc::types::{Log, TransactionRequest},
};

use super::{evm::revert_reason, market::Environment, runner::LegResult};

/// Size of the buy, relative to the pool's balance of the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuySize {
    /// 0.5% of the pool's balance: below typical max-transaction limits.
    Small,
    /// 2% of the pool's balance: large enough to hit max-transaction and max-wallet limits.
    Large,
}

/// What to change before running the legs.
#[derive(Debug, Clone)]
pub struct Scenario {
    pub name: String,
    /// Calls executed before the legs, e.g. an owner calling `enableTrading()`.
    pub prefix: Vec<TransactionRequest>,
    pub size: BuySize,
    pub time_shift_days: u64,
    pub environment: Environment,
}

impl Scenario {
    /// A scenario in the `Bare` environment, which accepts senders that have code: for owner
    /// calls in `prefix`.
    pub fn new(name: &str, prefix: Vec<TransactionRequest>) -> Self {
        Self {
            name: name.to_string(),
            prefix,
            size: BuySize::Small,
            time_shift_days: 0,
            environment: Environment::Bare,
        }
    }

    /// A scenario without a prefix in the `Realistic` environment.
    pub fn realistic(name: &str) -> Self {
        Self { environment: Environment::Realistic, ..Self::new(name, vec![]) }
    }

    pub fn with_size(self, size: BuySize) -> Self {
        Self { size, ..self }
    }

    pub fn with_time_shift_days(self, time_shift_days: u64) -> Self {
        Self { time_shift_days, ..self }
    }
}

/// The result of one scenario.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// Whether each prefix call succeeded.
    pub prefix_ok: Vec<bool>,
    pub sent: U256,
    /// `None` when the buy succeeded, else the reason it reverted.
    pub buy_revert: Option<String>,
    /// The measured legs; `None` when the buy reverted or `legs` itself reverted.
    pub legs: Option<LegResult>,
    /// What the sell delivered to the pool: the smaller of the pool's balance change and the
    /// `Transfer` events from the seller to the pool. A token selling its own fees through the
    /// pool during the sell raises the first; a token emitting events without moving balances
    /// raises the second. Only the balance change when the seller logged no `Transfer`.
    pub sell_arrived: U256,
    /// The pool's `swap` reverted on the buy. The token may have refused the payout, or the pool
    /// may have refused the trade itself, so this says nothing about the token on its own.
    pub pool_rejected_buy: bool,
    /// Logs emitted during the transfer and sell.
    pub leg_logs: Vec<Log>,
}

impl Outcome {
    /// Every leg succeeded and the sell delivered tokens to the pool.
    pub fn all_legs_ok(&self) -> bool {
        self.legs.as_ref().is_some_and(|l| {
            !l.bought.is_zero() && l.transferOk && l.sellOk && !self.sell_arrived.is_zero()
        })
    }

    /// The buy and the transfer worked, but the sell failed or delivered nothing to the pool.
    pub fn only_sell_failed(&self) -> bool {
        self.legs.as_ref().is_some_and(|l| {
            !l.bought.is_zero() && l.transferOk && (!l.sellOk || self.sell_arrived.is_zero())
        })
    }

    /// Every leg delivered exactly the amount sent: no fee, no rebasing, not even a rounding
    /// loss too small to show in basis points.
    pub fn delivered_exact_amounts(&self) -> bool {
        self.legs.as_ref().is_some_and(|l| {
            l.bought == self.sent &&
                l.transferReceived == l.transferSent &&
                self.sell_arrived == l.sellSent
        })
    }

    /// At least one owner call went through and every leg succeeded after it.
    pub fn unlocked(&self) -> bool {
        self.prefix_ok.iter().any(|ok| *ok) && self.all_legs_ok()
    }

    pub fn fees(&self) -> tycho_common::models::token::LegFees {
        let Some(legs) = &self.legs else { return Default::default() };
        let mut fees = tycho_common::models::token::LegFees {
            buy: tax_bps(self.sent, legs.bought),
            ..Default::default()
        };
        if legs.transferOk {
            fees.transfer = tax_bps(legs.transferSent, legs.transferReceived);
        }
        if legs.sellOk {
            fees.sell = tax_bps(legs.sellSent, self.sell_arrived);
        }
        fees
    }

    /// Average gas of the wallet transfer and the sell, when both ran.
    pub fn transfer_gas(&self) -> Option<u64> {
        let legs = self.legs.as_ref()?;
        let total = legs
            .transferGas
            .checked_add(legs.sellGas)?;
        u64::try_from(total / U256::from(2)).ok()
    }

    /// Why the legs did not all succeed; `None` when they did.
    pub fn failure_reason(&self) -> Option<String> {
        if let Some(reason) = &self.buy_revert {
            return Some(format!("buy reverted: {reason}"));
        }
        let Some(legs) = &self.legs else {
            return Some("leg measurement reverted".to_string());
        };
        if legs.bought.is_zero() {
            return Some("buy delivered no tokens".to_string());
        }
        if !legs.transferOk {
            return Some(format!(
                "transfer reverted: {}",
                revert_reason(&legs.transferRevert, None)
            ));
        }
        if !legs.sellOk {
            return Some(format!("sell reverted: {}", revert_reason(&legs.sellRevert, None)));
        }
        if self.sell_arrived.is_zero() {
            return Some("sell succeeded but delivered nothing to the pool".to_string());
        }
        None
    }
}

/// Share of `expected` that did not arrive, in basis points; negative if more arrived.
/// `None` when nothing was expected.
pub fn tax_bps(expected: U256, actual: U256) -> Option<i64> {
    if expected.is_zero() {
        return None;
    }
    let scale = U256::from(10_000);
    let (diff, sign) =
        if actual <= expected { (expected - actual, 1) } else { (actual - expected, -1) };
    let bps = diff.saturating_mul(scale) / expected;
    Some(sign * i64::try_from(bps).unwrap_or(i64::MAX))
}

#[cfg(test)]
pub mod tests {
    use alloy::{
        primitives::Bytes,
        sol_types::{Revert, SolError},
    };

    use super::*;

    /// Legs where the transfer keeps 1% and the sell keeps `500 - arrived` of 500 sent.
    pub fn legs(transfer_ok: bool, sell_ok: bool, arrived: u64) -> LegResult {
        LegResult {
            bought: U256::from(1000),
            transferOk: transfer_ok,
            transferSent: U256::from(500),
            transferReceived: U256::from(if transfer_ok { 495 } else { 0 }),
            transferGas: U256::from(40_000),
            sellOk: sell_ok,
            sellSent: U256::from(500),
            sellArrived: U256::from(arrived),
            sellGas: U256::from(60_000),
            transferRevert: Bytes::new(),
            sellRevert: Revert { reason: "no sells".to_string() }
                .abi_encode()
                .into(),
        }
    }

    pub fn outcome(legs: Option<LegResult>) -> Outcome {
        Outcome {
            prefix_ok: vec![],
            sent: U256::from(1010),
            buy_revert: None,
            sell_arrived: legs
                .as_ref()
                .map(|l| l.sellArrived)
                .unwrap_or_default(),
            pool_rejected_buy: false,
            legs,
            leg_logs: vec![],
        }
    }

    #[test]
    fn tax_bps_measures_shortfall_and_surplus() {
        assert_eq!(tax_bps(U256::from(1000), U256::from(970)), Some(300));
        assert_eq!(tax_bps(U256::from(1000), U256::from(1010)), Some(-100));
        assert_eq!(tax_bps(U256::from(1000), U256::ZERO), Some(10_000));
        assert_eq!(tax_bps(U256::ZERO, U256::from(5)), None);
    }

    #[test]
    fn a_sell_that_delivers_nothing_is_a_sell_failure() {
        let ok = outcome(Some(legs(true, true, 490)));
        assert!(ok.all_legs_ok());
        assert!(!ok.only_sell_failed());
        assert_eq!(ok.failure_reason(), None);

        let phantom = outcome(Some(legs(true, true, 0)));
        assert!(!phantom.all_legs_ok());
        assert!(phantom.only_sell_failed());

        let reverted = outcome(Some(legs(true, false, 0)));
        assert!(reverted.only_sell_failed());
        assert_eq!(reverted.failure_reason().as_deref(), Some("sell reverted: no sells"));
    }

    #[test]
    fn a_failed_transfer_is_not_a_sell_only_failure() {
        let blocked = outcome(Some(legs(false, false, 0)));
        assert!(!blocked.only_sell_failed());
        assert!(!blocked.all_legs_ok());
    }

    #[test]
    fn fees_cover_each_leg_that_ran() {
        let fees = outcome(Some(legs(true, true, 490))).fees();
        assert_eq!(fees.buy, Some(99));
        assert_eq!(fees.transfer, Some(100));
        assert_eq!(fees.sell, Some(200));
        let sell_reverted = outcome(Some(legs(true, false, 0))).fees();
        assert_eq!(sell_reverted.sell, None);
        assert_eq!(outcome(None).fees(), Default::default());
    }

    #[test]
    fn unlocked_needs_an_owner_call_that_went_through() {
        let mut opened = outcome(Some(legs(true, true, 490)));
        opened.prefix_ok = vec![false, true];
        assert!(opened.unlocked());
        opened.prefix_ok = vec![false];
        assert!(!opened.unlocked());
    }
}
