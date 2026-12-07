// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairSwap.swapWithHint`, the pair's exact-in swap as the executor calls it.
//!
//! What changes no number is left out: the recipient check, the events (not their reads that can
//! revert), the reentrancy guard, and the hint and the output floor, which the quote asks none of.
//! The tokens move exactly the amounts the pair transfers.

use super::{
    call::word,
    fixedpoint::{self as fp, evm, PIPS},
    Call, Result, Revert, Side, State, U256,
};

/// `UniPoolPairConstants.PAUSE_SWAP` (UniPoolPairConstants.sol:74).
const PAUSE_SWAP: u64 = 1;

/// What an accepted swap returns.
#[derive(Clone, Debug)]
pub(in crate::evm::protocol::unipool_v3) struct SwapResult {
    pub(in crate::evm::protocol::unipool_v3) amount_out: U256,
    /// The state after the swap, for the next one of the same transaction.
    pub(in crate::evm::protocol::unipool_v3) post: State,
}

impl State {
    /// The pair's swap of `amount_in` (a `uint128`) at `now`, which is never before the pair's last
    /// write. Any hint gives the same result.
    ///
    /// port of UniPoolPairSwap.swapWithHint (UniPoolPairSwap.sol:84).
    ///
    /// # Errors
    ///
    /// The pair's revert, or [`Revert::OutputNotHeld`].
    pub(in crate::evm::protocol::unipool_v3) fn swap_exact_in(
        &self,
        is_token0_out: bool,
        amount_in: u128,
        now: u64,
    ) -> Result<SwapResult> {
        let (amount_out, post) = self.call(now, |x| {
            x.require_not_paused()?;
            x.swap(is_token0_out, U256::from(amount_in))
        })?;
        Ok(SwapResult { amount_out, post })
    }
}

impl Call<'_> {
    /// port of UniPoolPairUtils._requireNotPaused (UniPoolPairUtils.sol:73), for the swap's flag.
    pub(in crate::evm::protocol::unipool_v3) fn require_not_paused(&self) -> Result<()> {
        if self.s.pair.paused_mask & PAUSE_SWAP != 0 {
            return Err(Revert::UniPoolPairPaused(PAUSE_SWAP));
        }
        Ok(())
    }

    /// port of UniPoolPairSwap._swap (UniPoolPairSwap.sol:102).
    fn swap(&mut self, is_token0_out: bool, amount_in: U256) -> Result<U256> {
        if amount_in.is_zero() {
            return Err(Revert::UniPoolPairInvalidAmount);
        }
        // settle the liquidation backlog first; parked fence on the OUT side only
        self.stabilize_entry_fenced_out(is_token0_out)?;

        let total_swap_fee_pips = word(self.swap_fee_pips(is_token0_out, amount_in)?);
        // uint256 net = uint256(params.amountIn) * (PIPS - totalSwapFeePips) / PIPS
        let net = fp::div(fp::mul(amount_in, fp::sub(PIPS, total_swap_fee_pips)?)?, PIPS)?;
        let sw = self.sweep(is_token0_out, net)?;

        let amount_out = fp::to_uint128(sw.taker_out)?;
        if amount_out.is_zero() {
            return Err(Revert::UniPoolPairInsufficientOutput);
        }
        self.apply_fees_and_residual(is_token0_out, amount_in, total_swap_fee_pips, &sw)?;

        let (token_out, token_in) = self
            .s
            .tokens_mut(Side::of(is_token0_out));
        // the output leaves the pair, whose balance can be under its own ledger
        if token_out.balance_of < amount_out {
            return Err(Revert::OutputNotHeld);
        }
        token_out.balance_of = evm::sub(token_out.balance_of, amount_out);
        // _emitSwap's two reads that can revert, after the transfers (the input's credit below
        // cannot fail): d.makerFee = sw.makerFeeReserved.toUint128(); d.wallOut = sw.takerOut -
        // sw.residualOut
        fp::to_uint128(sw.maker_fee_reserved)?;
        fp::sub(sw.taker_out, sw.residual_out)?;
        token_in.balance_of = evm::add(token_in.balance_of, amount_in);
        Ok(amount_out)
    }
}
