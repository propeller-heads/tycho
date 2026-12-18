// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairState`'s reserve outflow and fee pot, and `UniPoolPairUtils`' domain bound.

use super::{
    call::word,
    curve::MAX_D,
    fixedpoint::{self as fp, MAX_UINT128, MAX_UINT160, WAD},
    liquidate::{low128, low96},
    supplyindex, Call, Result, Side, U256,
};

impl Call<'_> {
    /// Folds a pricing-reserve outflow out of the side's reserve shares, total supply shares and
    /// banked dust, the reserve's remnant carried as dust when the debit burns every reserve share.
    /// Every check runs before the writes.
    ///
    /// port of UniPoolPairState._debitReserveOutflow (UniPoolPairState.sol:75).
    pub(super) fn debit_reserve_outflow(&mut self, side: Side, amount: U256) -> Result<()> {
        let t = self.token(side);
        let reserve_shares = t.reserve_shares;
        let (shares, mut new_dust, new_fraction) = supplyindex::fold_reserve_outflow(
            amount,
            reserve_shares,
            t.reserve_dust,
            t.reserve_dust_fraction,
            t.supply_index,
        )?;
        let reserve_shares_after = fp::sub(reserve_shares, shares)?;
        let total_supply_shares_after = fp::sub(t.total_supply_shares, shares)?;
        // depletion re-bank: every share burned, the pricing reserve's remnant (the caller debited
        // it) is dust
        if reserve_shares_after.is_zero() {
            new_dust = fp::max(new_dust, t.pricing_reserve);
        }
        let reserve_dust_after = fp::to_uint128(new_dust)?;
        let t = self.s.token_mut(side);
        // token.reserveShares = uint128(reserveSharesAfter); token.totalSupplyShares =
        // uint160(totalSupplySharesAfter); token.reserveDustFraction = uint96(newFraction)
        t.reserve_shares = low128(reserve_shares_after);
        t.reserve_dust = reserve_dust_after;
        t.total_supply_shares = total_supply_shares_after & MAX_UINT160;
        t.reserve_dust_fraction = low96(new_fraction);
        Ok(())
    }

    /// Raises the side's realized protocol fee pot by `fee` (a `uint128`); a pot past `uint128` is
    /// held at the cap and the excess taken off the uncashed interest cut.
    ///
    /// port of UniPoolPairState._creditProtocolFee (UniPoolPairState.sol:115).
    pub(super) fn credit_protocol_fee(&mut self, side: Side, fee: U256) -> Result<()> {
        let t = self.s.token_mut(side);
        // uint256 pot = uint256(token.protocolFeesAccumulated) + fee
        let mut pot = fp::add(t.protocol_fees_accumulated, fee)?;
        if pot > MAX_UINT128 {
            // token.unrealizedInterestCut -= uint128(pot - type(uint128).max): a checked uint128
            // subtraction
            t.unrealized_interest_cut =
                fp::sub(t.unrealized_interest_cut, low128(fp::sub(pot, MAX_UINT128)?))?;
            pot = MAX_UINT128;
        }
        // token.protocolFeesAccumulated = uint128(pot)
        t.protocol_fees_accumulated = low128(pot);
        Ok(())
    }

    /// Whether both sides' committed pricing reserves plus escrowed collateral stay within the
    /// curve's scale bound, at `price_scale`.
    ///
    /// port of UniPoolPairUtils._collateralFoldWithinDomain (UniPoolPairUtils.sol:225).
    pub(super) fn collateral_fold_within_domain(&self, price_scale: U256) -> Result<bool> {
        let [t0, t1] = &self.s.token;
        self.collateral_fold_within_domain_at(price_scale, t0.pricing_reserve, t1.pricing_reserve)
    }

    /// [`Call::collateral_fold_within_domain`] on the given pricing reserves.
    ///
    /// port of UniPoolPairUtils._collateralFoldWithinDomainAt (UniPoolPairUtils.sol:240).
    pub(super) fn collateral_fold_within_domain_at(
        &self,
        price_scale: U256,
        reserve0: U256,
        reserve1: U256,
    ) -> Result<bool> {
        let p = &self.s.pair;
        let [t0, t1] = &self.s.token;
        let fold0 = fp::mul(fp::add(reserve0, t0.collateral_balance)?, word(p.precision0))?;
        if fold0 > MAX_D {
            return Ok(false);
        }
        let fold1 = fp::add(reserve1, t1.collateral_balance)?;
        if fold1 > MAX_UINT128 {
            return Ok(false);
        }
        // ok_ = fold1 * s.precision1 <= (MAX_D - fold0) * WAD / priceScale
        let value1 = fp::mul(fold1, word(p.precision1))?;
        let room = fp::div(fp::mul(fp::sub(MAX_D, fold0)?, WAD)?, price_scale)?;
        Ok(value1 <= room)
    }
}
