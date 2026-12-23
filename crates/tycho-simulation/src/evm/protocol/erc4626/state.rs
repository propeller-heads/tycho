use std::{any::Any, collections::HashMap, fmt::Debug};

use alloy::primitives::{address, Address as AlloyAddress, U256};
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tracing::{trace, warn};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{Balances, BlockContext, GetAmountOutResult, ProtocolSim},
    },
    Bytes,
};

use crate::evm::{
    engine_db::{create_engine, SHARED_TYCHO_DB},
    protocol::{
        erc4626::vm,
        u256_num::{biguint_to_uint, u256_to_biguint, u256_to_f64},
    },
};

/// Gas of one vault's swap, excluding what the router's estimate adds around it (the approval, the
/// transfer of the input in and of the output out).
struct SwapGas {
    vault: AlloyAddress,
    deposit: u64,
    redeem: u64,
}

/// Median gas measured on Ethereum at blocks 26,505,000–26,510,500 by replaying swaps through
/// the deployed TychoRouter with cold storage (40 blocks per vault and direction, spread under
/// 0.3%), minus the router estimate's other terms. stUSDS is the exception, see its entry.
const SWAP_GAS: [SwapGas; 5] = [
    // spETH: Spark vault over WETH.
    SwapGas {
        vault: address!("0xfe6eb3b609a7c8352a241f7f3a21cea4e9209b8f"),
        deposit: 85_000,
        redeem: 70_000,
    },
    // sUSDS
    SwapGas {
        vault: address!("0xa3931d71877c0e7a3148cb7eb4463524fec27fbd"),
        deposit: 138_000,
        redeem: 147_000,
    },
    // sUSDC: converts USDC through the PSM into sUSDS.
    SwapGas {
        vault: address!("0xbc65ad17c5c0a2a4d159fa5a503f4992c7b545fe"),
        deposit: 300_000,
        redeem: 275_000,
    },
    // sDAI
    SwapGas {
        vault: address!("0x83f20f44975d03b1b09e64809b757c47f942beea"),
        deposit: 172_000,
        redeem: 170_000,
    },
    // stUSDS: sUSDS's figures plus the median difference between direct calls to the two vaults
    // at the same blocks (`eth_estimateGas` of `deposit(1000e18, caller)` and
    // `redeem(1000e18, caller, caller)`, with the caller's USDS balance, USDS allowance and share
    // balance set by state override): +23k deposit over 67 blocks (40 in 26,505,000–26,510,500,
    // 27 in 26,600,000–26,690,000), +75k redeem over 61 blocks (40 in 26,540,000–26,560,000, 21
    // in 26,600,000–26,690,000), for `_drip`, `jug.drip`, `clip.Due()` and `vat.file`. Blocks
    // where stUSDS reverts are left out: it sits at its supply cap (deposits revert) or fully
    // lent (redeems revert) for whole ranges, which is also why it is not replayed like the
    // others.
    SwapGas {
        vault: address!("0x99cd4ec3f88a45940936f469e4bb72a2a701eeb9"),
        deposit: 161_000,
        redeem: 222_000,
    },
];

/// Gas of a vault without a measurement: about the median of `SWAP_GAS`.
const DEFAULT_SWAP_GAS: u64 = 160_000;

#[derive(Clone, Copy)]
enum Direction {
    Deposit,
    Redeem,
}

fn swap_gas(vault: &Bytes, direction: Direction) -> BigUint {
    let measured = SWAP_GAS
        .iter()
        .find(|gas| gas.vault.as_slice() == vault.as_ref());
    let gas = match (measured, direction) {
        (Some(gas), Direction::Deposit) => gas.deposit,
        (Some(gas), Direction::Redeem) => gas.redeem,
        (None, Direction::Deposit | Direction::Redeem) => DEFAULT_SWAP_GAS,
    };
    BigUint::from(gas)
}

/// A zero deposit or redeem is never worth routing, and vaults such as stUSDS revert on one.
fn refuse_zero(amount_in: U256) -> Result<(), SimulationError> {
    if amount_in.is_zero() {
        return Err(SimulationError::InvalidInput(
            "a vault swap needs a non-zero amount".into(),
            None,
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ERC4626State {
    pool_address: Bytes,
    asset_token: Token,
    share_token: Token,
    asset_price: U256,
    share_price: U256,
    max_deposit: U256,
    max_redeem: U256,
    /// Timestamp of the block a quote executes in, set by `apply_block`. The vault is read at
    /// it; `None` reads it at the indexed block.
    execution_timestamp: Option<u64>,
}

impl ERC4626State {
    pub fn new(
        pool_address: &Bytes,
        asset_token: &Token,
        share_token: &Token,
        asset_price: U256,
        share_price: U256,
        max_deposit: U256,
        max_redeem: U256,
    ) -> Self {
        Self {
            pool_address: pool_address.clone(),
            asset_token: asset_token.clone(),
            share_token: share_token.clone(),
            asset_price,
            share_price,
            max_deposit,
            max_redeem,
            execution_timestamp: None,
        }
    }

    /// Re-reads prices and limits from the vault in the shared database, at the execution
    /// timestamp.
    fn read_vault(&mut self) -> Result<(), SimulationError> {
        let engine = create_engine(SHARED_TYCHO_DB.clone(), false)?;
        let state = vm::decode_at(
            &self.pool_address,
            &self.asset_token,
            &self.share_token,
            &engine,
            self.execution_timestamp,
        )?;
        trace!(?state, "Read vault {}", &self.pool_address);

        self.asset_price = state.asset_price;
        self.share_price = state.share_price;
        self.max_deposit = state.max_deposit;
        self.max_redeem = state.max_redeem;
        Ok(())
    }

    fn quote_inputs(&self) -> [U256; 4] {
        [self.asset_price, self.share_price, self.max_deposit, self.max_redeem]
    }
}

#[typetag::serde]
impl ProtocolSim for ERC4626State {
    fn fee(&self) -> f64 {
        0f64
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        let share_unit = U256::from(10).pow(U256::from(self.share_token.decimals));
        let asset_unit = U256::from(10).pow(U256::from(self.asset_token.decimals));

        let one_share_in_asset = u256_to_f64(self.share_price)? / u256_to_f64(asset_unit)?;
        let one_asset_in_share = u256_to_f64(self.asset_price)? / u256_to_f64(share_unit)?;

        if base.address == self.share_token.address && quote.address == self.asset_token.address {
            return Ok(one_share_in_asset); // 1 share → asset
        }

        if base.address == self.asset_token.address && quote.address == self.share_token.address {
            return Ok(one_asset_in_share); // 1 asset → share
        }

        Err(SimulationError::FatalError("invalid pair".into()))
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let amount_in = biguint_to_uint(&amount_in)?;
        // A swap uses up its direction's limit; the opposite limit is left as decoded, since
        // whether a deposit frees redeemable funds (or a redeem frees deposit cap) is
        // vault-specific.
        let mut new_state = self.clone();
        if token_in.address == self.asset_token.address &&
            token_out.address == self.share_token.address
        {
            // asset → share: this corresponds to an ERC4626.deposit operation.
            // The user deposits underlying assets and receives vault shares.
            refuse_zero(amount_in)?;
            new_state.max_deposit = self
                .max_deposit
                .checked_sub(amount_in)
                .ok_or_else(|| {
                    SimulationError::RecoverableError(format!(
                        "deposit of {amount_in} exceeds the vault's maxDeposit {}",
                        self.max_deposit
                    ))
                })?;
            Ok(GetAmountOutResult {
                amount: u256_to_biguint(
                    amount_in * self.asset_price /
                        U256::from(10).pow(U256::from(self.asset_token.decimals)),
                ),
                gas: swap_gas(&self.pool_address, Direction::Deposit),
                new_state: Box::new(new_state),
            })
        } else if token_in.address == self.share_token.address &&
            token_out.address == self.asset_token.address
        {
            // share → asset: this corresponds to an ERC4626.redeem operation.
            // The user burns vault shares and receives underlying assets.
            refuse_zero(amount_in)?;
            new_state.max_redeem = self
                .max_redeem
                .checked_sub(amount_in)
                .ok_or_else(|| {
                    SimulationError::RecoverableError(format!(
                        "redeem of {amount_in} shares exceeds the vault's maxRedeem {}",
                        self.max_redeem
                    ))
                })?;
            Ok(GetAmountOutResult {
                amount: u256_to_biguint(
                    amount_in * self.share_price /
                        U256::from(10).pow(U256::from(self.share_token.decimals)),
                ),
                gas: swap_gas(&self.pool_address, Direction::Redeem),
                new_state: Box::new(new_state),
            })
        } else {
            Err(SimulationError::FatalError(format!(
                "Invalid token pair: {}, {}",
                token_in.address, token_out.address
            )))
        }
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let share_scale = BigUint::from(10u32).pow(self.share_token.decimals);
        let asset_scale = BigUint::from(10u32).pow(self.asset_token.decimals);

        if sell_token == self.share_token.address && buy_token == self.asset_token.address {
            // asset_out_raw = shares_raw * share_price_raw / 10^share_decimals
            let buy_raw = (&u256_to_biguint(self.max_redeem) * &u256_to_biguint(self.share_price)) /
                &share_scale;
            return Ok((u256_to_biguint(self.max_redeem), buy_raw));
        }

        if sell_token == self.asset_token.address && buy_token == self.share_token.address {
            // share_out_raw = asset_raw * asset_price_raw / 10^asset_decimals
            let buy_raw = (&u256_to_biguint(self.max_deposit) * &u256_to_biguint(self.asset_price)) /
                &asset_scale;

            return Ok((u256_to_biguint(self.max_deposit), buy_raw));
        }

        Err(SimulationError::FatalError(format!(
            "Invalid token pair: {}, {}",
            sell_token, buy_token
        )))
    }

    fn delta_transition(
        &mut self,
        _delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        self.read_vault()?;
        Ok(())
    }

    /// Re-reads the vault at the block a quote executes in. Rates such as sUSDS's `chi` and
    /// limits such as stUSDS's unused funds accrue per second, so values read at the vault's
    /// last storage change go stale on the blocks in between.
    ///
    /// When the read fails, both limits drop to zero until a later block reads the vault again.
    fn apply_block(&mut self, block: &BlockContext) -> bool {
        let timestamp = Some(block.timestamp());
        if timestamp == self.execution_timestamp {
            return false;
        }
        self.execution_timestamp = timestamp;
        let before = self.quote_inputs();
        if let Err(err) = self.read_vault() {
            warn!(
                pool = %self.pool_address,
                block = block.number(),
                %err,
                "ERC4626 vault read failed; quoting no swaps until it succeeds"
            );
            self.max_deposit = U256::ZERO;
            self.max_redeem = U256::ZERO;
        }
        before != self.quote_inputs()
    }

    fn clone_box(&self) -> Box<dyn ProtocolSim> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn eq(&self, other: &dyn ProtocolSim) -> bool {
        if let Some(other_state) = other
            .as_any()
            .downcast_ref::<ERC4626State>()
        {
            self.pool_address == other_state.pool_address &&
                self.asset_token == other_state.asset_token &&
                self.share_token == other_state.share_token &&
                self.asset_price == other_state.asset_price &&
                self.share_price == other_state.share_price &&
                self.max_deposit == other_state.max_deposit &&
                self.max_redeem == other_state.max_redeem &&
                self.execution_timestamp == other_state.execution_timestamp
        } else {
            false
        }
    }

    fn query_pool_swap(
        &self,
        params: &tycho_common::simulation::protocol_sim::QueryPoolSwapParams,
    ) -> Result<tycho_common::simulation::protocol_sim::PoolSwap, SimulationError> {
        crate::evm::query_pool_swap::query_pool_swap(self, params)
    }
}

#[cfg(test)]
mod test {
    use std::str::FromStr;

    use rstest::rstest;
    use tycho_common::models::Chain;

    use super::*;

    const MAX_DEPOSIT: u64 = 1_000;
    const MAX_REDEEM: u64 = 500;

    fn token(address: &str, symbol: &str) -> Token {
        Token::new(&Bytes::from_str(address).unwrap(), symbol, 18, 0, &[], Chain::Ethereum, 100)
    }

    fn weth() -> Token {
        token("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2", "WETH")
    }

    fn speth() -> Token {
        token("0xfe6eb3b609a7c8352a241f7f3a21cea4e9209b8f", "spETH")
    }

    /// A vault at one asset per share with limits well below its supply, as for spETH.
    fn state() -> ERC4626State {
        state_of(&speth())
    }

    fn state_of(vault: &Token) -> ERC4626State {
        let one = U256::from(10).pow(U256::from(18));
        ERC4626State::new(
            &vault.address,
            &weth(),
            vault,
            one,
            one,
            U256::from(MAX_DEPOSIT),
            U256::from(MAX_REDEEM),
        )
    }

    fn limit(state: &ERC4626State, sell: &Token, buy: &Token) -> BigUint {
        state
            .get_limits(sell.address.clone(), buy.address.clone())
            .expect("limits")
            .0
    }

    #[rstest]
    #[case::deposit(weth(), speth(), MAX_DEPOSIT)]
    #[case::redeem(speth(), weth(), MAX_REDEEM)]
    fn test_swap_at_limit_uses_up_its_direction(
        #[case] sell: Token,
        #[case] buy: Token,
        #[case] max_in: u64,
    ) {
        let state = state();

        let result = state
            .get_amount_out(BigUint::from(max_in), &sell, &buy)
            .expect("a swap at the limit");

        assert_eq!(result.amount, BigUint::from(max_in));
        let new_state = result
            .new_state
            .as_any()
            .downcast_ref::<ERC4626State>()
            .unwrap();
        assert_eq!(limit(new_state, &sell, &buy), BigUint::ZERO);
        assert_eq!(limit(new_state, &buy, &sell), limit(&state, &buy, &sell));
    }

    #[rstest]
    #[case::deposit(weth(), speth(), MAX_DEPOSIT, "exceeds the vault's maxDeposit 1000")]
    #[case::redeem(speth(), weth(), MAX_REDEEM, "exceeds the vault's maxRedeem 500")]
    fn test_swap_above_limit_is_refused(
        #[case] sell: Token,
        #[case] buy: Token,
        #[case] max_in: u64,
        #[case] message: &str,
    ) {
        let result = state().get_amount_out(BigUint::from(max_in + 1), &sell, &buy);

        let Err(SimulationError::RecoverableError(err)) = result else {
            panic!("a swap above the limit was quoted: {result:?}")
        };
        assert!(err.contains(message), "{err}");
    }

    #[rstest]
    #[case::deposit(weth(), speth())]
    #[case::redeem(speth(), weth())]
    fn test_zero_amount_is_refused(#[case] sell: Token, #[case] buy: Token) {
        let result = state().get_amount_out(BigUint::ZERO, &sell, &buy);

        assert!(matches!(result, Err(SimulationError::InvalidInput(..))), "{result:?}");
    }

    /// Without the vault in the shared database the read fails, so the state quotes nothing
    /// until a later block reads it; the same block again changes nothing.
    #[test]
    fn test_apply_block_failed_read_zeroes_limits_once_per_block() {
        let mut state = state();

        assert!(state.apply_block(&BlockContext::new(2, 24)));
        assert!(!state.apply_block(&BlockContext::new(2, 24)));

        for (sell, buy) in [(weth(), speth()), (speth(), weth())] {
            let (max_in, max_out) = state
                .get_limits(sell.address, buy.address)
                .expect("limits");
            assert_eq!((max_in, max_out), (BigUint::ZERO, BigUint::ZERO));
        }
    }

    fn stusds() -> Token {
        token("0x99cd4ec3f88a45940936f469e4bb72a2a701eeb9", "stUSDS")
    }

    fn unmeasured_vault() -> Token {
        token("0x0000000000000000000000000000000000004626", "vault")
    }

    #[rstest]
    #[case::deposit(speth(), weth(), speth(), 85_000)]
    #[case::redeem(speth(), speth(), weth(), 70_000)]
    #[case::stusds_deposit(stusds(), weth(), stusds(), 161_000)]
    #[case::stusds_redeem(stusds(), stusds(), weth(), 222_000)]
    #[case::unmeasured_deposit(unmeasured_vault(), weth(), unmeasured_vault(), 160_000)]
    #[case::unmeasured_redeem(unmeasured_vault(), unmeasured_vault(), weth(), 160_000)]
    fn test_swap_gas_is_the_vaults_measurement(
        #[case] vault: Token,
        #[case] sell: Token,
        #[case] buy: Token,
        #[case] gas: u64,
    ) {
        let result = state_of(&vault)
            .get_amount_out(BigUint::from(1u8), &sell, &buy)
            .expect("a swap within the limits");

        assert_eq!(result.gas, BigUint::from(gas));
    }
}
