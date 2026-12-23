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

/// Returns `InvalidInput` for a zero amount: such a swap moves nothing, and some vaults revert on
/// it (stUSDS's `redeem` requires a non-zero amount of assets).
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
    /// Why the last read of the vault failed, if it did. Until a read succeeds, both limits are
    /// zero and swaps are refused; the spot price stays the last one read.
    read_error: Option<String>,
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
            read_error: None,
        }
    }

    /// Re-reads prices and limits from the vault in the shared database, at the execution
    /// timestamp. A failed read is recorded in `read_error` and logged.
    fn refresh(&mut self) {
        match self.read_vault() {
            Ok(read) => {
                trace!(pool = %self.pool_address, state = ?read, "Read ERC4626 vault");
                self.asset_price = read.asset_price;
                self.share_price = read.share_price;
                self.max_deposit = read.max_deposit;
                self.max_redeem = read.max_redeem;
                self.read_error = None;
            }
            Err(err) => {
                warn!(
                    pool = %self.pool_address,
                    timestamp = ?self.execution_timestamp,
                    %err,
                    "ERC4626 vault read failed; quoting no swaps until a read succeeds"
                );
                self.read_error = Some(err.to_string());
            }
        }
    }

    fn read_vault(&self) -> Result<ERC4626State, SimulationError> {
        let engine = create_engine(SHARED_TYCHO_DB.clone(), false)?;
        vm::decode_at(
            &self.pool_address,
            &self.asset_token,
            &self.share_token,
            &engine,
            self.execution_timestamp,
        )
    }

    fn direction(&self, sell: &Bytes, buy: &Bytes) -> Result<Direction, SimulationError> {
        if *sell == self.asset_token.address && *buy == self.share_token.address {
            return Ok(Direction::Deposit);
        }
        if *sell == self.share_token.address && *buy == self.asset_token.address {
            return Ok(Direction::Redeem);
        }
        Err(SimulationError::FatalError(format!("Invalid token pair: {sell}, {buy}")))
    }

    fn ensure_read(&self) -> Result<(), SimulationError> {
        match &self.read_error {
            None => Ok(()),
            Some(err) => Err(SimulationError::RecoverableError(format!(
                "ERC4626 vault {} could not be read at the execution block: {err}",
                self.pool_address
            ))),
        }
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
        let direction = self.direction(&token_in.address, &token_out.address)?;
        self.ensure_read()?;
        refuse_zero(amount_in)?;
        // A swap uses up its direction's limit; the opposite limit is left as read, since
        // whether a deposit frees redeemable funds (or a redeem frees deposit cap) is
        // vault-specific.
        let mut new_state = self.clone();
        let amount = match direction {
            Direction::Deposit => {
                new_state.max_deposit = self
                    .max_deposit
                    .checked_sub(amount_in)
                    .ok_or_else(|| {
                        SimulationError::RecoverableError(format!(
                            "deposit of {amount_in} exceeds the vault's maxDeposit {}",
                            self.max_deposit
                        ))
                    })?;
                amount_in * self.asset_price /
                    U256::from(10).pow(U256::from(self.asset_token.decimals))
            }
            Direction::Redeem => {
                new_state.max_redeem = self
                    .max_redeem
                    .checked_sub(amount_in)
                    .ok_or_else(|| {
                        SimulationError::RecoverableError(format!(
                            "redeem of {amount_in} shares exceeds the vault's maxRedeem {}",
                            self.max_redeem
                        ))
                    })?;
                amount_in * self.share_price /
                    U256::from(10).pow(U256::from(self.share_token.decimals))
            }
        };
        Ok(GetAmountOutResult {
            amount: u256_to_biguint(amount),
            gas: swap_gas(&self.pool_address, direction),
            new_state: Box::new(new_state),
        })
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let direction = self.direction(&sell_token, &buy_token)?;
        if self.read_error.is_some() {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        match direction {
            Direction::Redeem => {
                // asset_out_raw = shares_raw * share_price_raw / 10^share_decimals
                let share_scale = BigUint::from(10u32).pow(self.share_token.decimals);
                let buy_raw = (&u256_to_biguint(self.max_redeem) *
                    &u256_to_biguint(self.share_price)) /
                    &share_scale;
                Ok((u256_to_biguint(self.max_redeem), buy_raw))
            }
            Direction::Deposit => {
                // share_out_raw = asset_raw * asset_price_raw / 10^asset_decimals
                let asset_scale = BigUint::from(10u32).pow(self.asset_token.decimals);
                let buy_raw = (&u256_to_biguint(self.max_deposit) *
                    &u256_to_biguint(self.asset_price)) /
                    &asset_scale;
                Ok((u256_to_biguint(self.max_deposit), buy_raw))
            }
        }
    }

    fn delta_transition(
        &mut self,
        _delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        // A failed read is recorded on the state, as in `apply_block`, so a later read can
        // recover the vault.
        self.refresh();
        Ok(())
    }

    /// Re-reads the vault at the block a quote executes in. Rates such as sUSDS's `chi` and
    /// limits such as stUSDS's unused funds accrue per second, so values read at the vault's
    /// last storage change go stale on the blocks in between.
    ///
    /// When the read fails, both limits are zero and swaps are refused until a later read, in
    /// this method or in `delta_transition`, succeeds.
    fn apply_block(&mut self, block: &BlockContext) -> bool {
        let timestamp = Some(block.timestamp());
        if timestamp == self.execution_timestamp {
            return false;
        }
        self.execution_timestamp = timestamp;
        let before = self.clone();
        self.refresh();
        *self != before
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
        other
            .as_any()
            .downcast_ref::<ERC4626State>()
            .is_some_and(|other| self == other)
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

    use alloy::primitives::Bytes as AlloyBytes;
    use revm::{bytecode::Bytecode, state::AccountInfo};
    use rstest::rstest;
    use tycho_client::feed::BlockHeader;
    use tycho_common::models::Chain;

    use super::*;
    use crate::evm::engine_db::engine_db_interface::EngineDatabaseInterface;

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

    /// Asserts that `state` quotes nothing in either direction because its vault read failed.
    fn assert_unreadable(state: &ERC4626State) {
        for (sell, buy) in [(weth(), speth()), (speth(), weth())] {
            let limits = state
                .get_limits(sell.address.clone(), buy.address.clone())
                .expect("limits");
            assert_eq!(limits, (BigUint::ZERO, BigUint::ZERO));

            let result = state.get_amount_out(BigUint::from(1u8), &sell, &buy);
            let Err(SimulationError::RecoverableError(err)) = result else {
                panic!("an unreadable vault quoted a swap: {result:?}")
            };
            assert!(err.contains("could not be read at the execution block"), "{err}");
        }
    }

    /// Without the vault in the shared database the read fails, so the state quotes nothing
    /// until a later block reads it. Neither the same block again nor a later block that fails
    /// the same way changes what it quotes.
    #[test]
    fn test_apply_block_failed_read_refuses_swaps_once() {
        let mut state = state();

        assert!(state.apply_block(&BlockContext::new(2, 24)));
        assert!(!state.apply_block(&BlockContext::new(2, 24)));
        assert!(!state.apply_block(&BlockContext::new(3, 36)));

        assert_unreadable(&state);
    }

    /// `delta_transition` treats a failed read as `apply_block` does: the state stays in the
    /// stream, quoting nothing until a read succeeds.
    #[test]
    fn test_delta_transition_failed_read_refuses_swaps() {
        let mut state = state();

        state
            .delta_transition(Default::default(), &HashMap::new(), &Balances::default())
            .expect("a failed read is recorded, not returned");

        assert_unreadable(&state);
    }

    const TIMESTAMP_VAULT: &str = "0x00000000000000000000000000000000000a4626";

    /// Reverts when TIMESTAMP is 99; `balanceOf` reads the mapping at slot 2; every other call
    /// returns TIMESTAMP.
    const TIMESTAMP_VAULT_RUNTIME: &[u8] = &[
        0x42, 0x60, 0x63, 0x14, 0x60, 0x39, 0x57, // if TIMESTAMP == 99 goto 0x39
        0x60, 0x00, 0x35, 0x60, 0xe0, 0x1c, // selector
        0x63, 0x70, 0xa0, 0x82, 0x31, 0x14, 0x60, 0x1f, 0x57, // balanceOf -> 0x1f
        0x42, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xf3, // return TIMESTAMP
        0x5b, 0x60, 0x04, 0x35, 0x60, 0x00, 0x52, 0x60, 0x02, 0x60, 0x20, 0x52, 0x60, 0x40, 0x60,
        0x00, 0x20, 0x54, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xf3, // balanceOf
        0x5b, 0x60, 0x00, 0x60, 0x00, 0xfd, // 0x39: revert
    ];

    /// A state for a vault whose every price and limit is the block timestamp, loaded in the
    /// shared database at an indexed block with timestamp 7.
    fn timestamp_vault() -> ERC4626State {
        let bytecode = Bytecode::new_raw(AlloyBytes::from_static(TIMESTAMP_VAULT_RUNTIME));
        SHARED_TYCHO_DB
            .init_account(
                AlloyAddress::from_str(TIMESTAMP_VAULT).unwrap(),
                AccountInfo::new(U256::ZERO, 0, bytecode.hash_slow(), bytecode),
                None,
                true,
            )
            .unwrap();
        SHARED_TYCHO_DB
            .update(Vec::new(), Some(BlockHeader { number: 1, timestamp: 7, ..Default::default() }))
            .unwrap();
        let one = U256::from(1);
        state_of(&token(TIMESTAMP_VAULT, "vault")).with_quote(one, one, one, one)
    }

    impl ERC4626State {
        fn with_quote(
            mut self,
            asset_price: U256,
            share_price: U256,
            max_deposit: U256,
            max_redeem: U256,
        ) -> Self {
            self.asset_price = asset_price;
            self.share_price = share_price;
            self.max_deposit = max_deposit;
            self.max_redeem = max_redeem;
            self
        }

        fn quote(&self) -> [U256; 4] {
            [self.asset_price, self.share_price, self.max_deposit, self.max_redeem]
        }
    }

    fn read_at(timestamp: u64) -> [U256; 4] {
        [U256::from(timestamp); 4]
    }

    #[test]
    fn test_apply_block_reads_at_the_execution_timestamp() {
        let mut state = timestamp_vault();

        assert!(state.apply_block(&BlockContext::new(2, 24)));
        assert_eq!(state.quote(), read_at(24));
        assert!(state.apply_block(&BlockContext::new(3, 36)));
        assert_eq!(state.quote(), read_at(36));
    }

    #[test]
    fn test_apply_block_repeated_block_changes_nothing() {
        let mut state = timestamp_vault();

        assert!(state.apply_block(&BlockContext::new(2, 24)));
        assert!(!state.apply_block(&BlockContext::new(2, 24)));
        assert_eq!(state.quote(), read_at(24));
    }

    #[test]
    fn test_apply_block_recovers_after_failed_read() {
        let mut state = timestamp_vault();

        assert!(state.apply_block(&BlockContext::new(2, 24)));
        assert!(state.apply_block(&BlockContext::new(3, 99)));
        assert!(state.read_error.is_some());
        assert!(state.apply_block(&BlockContext::new(4, 111)));
        assert_eq!(state.read_error, None);
        assert_eq!(state.quote(), read_at(111));
    }

    #[test]
    fn test_delta_transition_reads_at_the_execution_timestamp() {
        let mut state = timestamp_vault();
        let delta = |state: &mut ERC4626State| {
            state
                .delta_transition(Default::default(), &HashMap::new(), &Balances::default())
                .unwrap()
        };

        delta(&mut state);
        assert_eq!(state.quote(), read_at(7), "before any apply_block: the indexed block");
        state.apply_block(&BlockContext::new(2, 24));
        delta(&mut state);
        assert_eq!(state.quote(), read_at(24));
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
