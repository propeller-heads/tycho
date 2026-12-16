//! The buy, the transfer and the sell of one simulated trade: the calls that make them, the
//! accounts those calls need, and what their results mean.
//!
//! There are two routes. On the swap route the legs are real swaps against a Uniswap V2 style
//! pair, sent by wallets through `Runner`. The buyer wallet calls `Runner.buy` with the native
//! token: it wraps it, swaps it for the token and forwards the output to the receiver wallet in
//! the same transaction, as a router forwarding pool output does. In the next block the receiver
//! approves `Runner` and sells its whole balance. Every sender is a funded wallet without code,
//! so in the `Realistic` environment the node enforces the base fee and the gas price paid.
//!
//! On the direct route the buy is the pool calling `token.transfer(trader, amount)`, as a pool
//! does when it pays out a swap. In the next block the trader, running `Runner` code, forwards
//! half to a wallet and sells the rest by transferring it to the pool, measuring what arrived. No
//! router is involved, so the same legs work for any pool that holds the token, and the pool's own
//! code stays intact for tokens that swap their fees through it.

use alloy::{
    primitives::{Address, Bytes, U256},
    rpc::types::{
        state::StateOverride, BlockNumberOrTag, Log, TransactionInput, TransactionRequest,
    },
    sol_types::SolCall,
};

use super::{
    error::AnalysisError,
    evm::{revert_reason, sum_of_transfers, swap_topics, SimCall},
    market::{Environment, Market, Participants},
    runner::{
        buyCall, getReservesCall, legsCall, recordCall, sellCall, token0Call, token1Call,
        LegResult, SellResult, RUNNER_BYTECODE,
    },
    scenario::{BuySize, Outcome},
};
use crate::{
    erc20::{approveCall, transferCall},
    rpc::{errors::RPCError, EthereumRpcClient},
    services::token_analyzer::common::zero_price_call,
};

const SWAP_GAS: u64 = 1_500_000;
/// Cap of the small buy, so that it stays below typical max-transaction limits.
const MAX_SMALL_BUY_WEI: u64 = 50_000_000_000_000_000;
const PRIORITY_FEE_WEI: u128 = 1_000_000_000;
/// Gas price for blocks before London, which have no base fee.
const LEGACY_GAS_PRICE_WEI: u128 = 30_000_000_000;

/// How the legs reach the token.
#[derive(Debug, Clone, Copy)]
pub enum Route {
    /// The pool pays the trader, which runs `Runner`. Works for any pool.
    Direct,
    /// Wallets swap through the pair, with `Runner` as the router.
    Swap(V2Pair),
}

/// A Uniswap V2 style pair between the token and the chain's wrapped native token.
#[derive(Debug, Clone, Copy)]
pub struct V2Pair {
    pub wrapped_native: Address,
    /// The pair's reserve of the wrapped native token.
    pub reserve: U256,
}

/// The calls of one buy, transfer and sell.
#[derive(Debug, Clone)]
pub struct LegCalls {
    /// Sent before `buy` in the same block. Direct legs: `Runner.record`.
    pub before_buy: Option<TransactionRequest>,
    /// Direct: the pool's `transfer` to the trader. Swap: `Runner.buy`, which also forwards.
    pub buy: TransactionRequest,
    /// Sent before `sell` in the next block, and independent of `buy`. Swap legs: the receiver's
    /// approval of the router.
    pub before_sell: Option<TransactionRequest>,
    /// Direct: `Runner.legs`, the transfer and the sell. Swap: `Runner.sell`.
    pub sell: TransactionRequest,
}

/// Everything about the legs that depends on the route.
#[derive(Debug, Clone)]
pub struct LegsRequest {
    pub calls: LegCalls,
    /// `Runner`'s code at the address that runs it, and the balances the senders spend.
    pub accounts: StateOverride,
    /// `Bare` for direct legs whatever the scenario asks: the pool sends them and has code.
    pub environment: Environment,
}

/// The results of the calls that `Route::outcome` reads.
pub struct LegResults<'a> {
    pub prefix: &'a [SimCall],
    pub buy: &'a SimCall,
    pub sell: &'a SimCall,
}

impl Route {
    pub fn legs_request(
        &self,
        market: &Market,
        size: BuySize,
        environment: Environment,
    ) -> LegsRequest {
        match self {
            Route::Direct => direct_legs_request(market, size),
            Route::Swap(pair) => swap_legs_request(market, pair, size, environment),
        }
    }

    /// What the results of the calls from `legs_request`, with a buy of `size`, measured.
    pub fn outcome(&self, market: &Market, size: BuySize, results: &LegResults) -> Outcome {
        match self {
            Route::Direct => direct_outcome(market, size, results),
            Route::Swap(_) => swap_outcome(market, results),
        }
    }
}

impl V2Pair {
    /// `pool` as a pair of `token` against the chain's wrapped native token, when it is a Uniswap
    /// V2 style pair, possibly without reserves; `None` when it is not. Fails when the node could
    /// not answer, so that a transient error does not pass for a pool that is not a pair.
    pub async fn detect(
        rpc: &EthereumRpcClient,
        pool: Address,
        token: Address,
        wrapped_native: Address,
        block: BlockNumberOrTag,
    ) -> Result<Option<Self>, AnalysisError> {
        let read = |calldata: Vec<u8>| {
            let rpc = rpc.clone();
            async move {
                rpc.eth_call(zero_price_call(Address::ZERO, pool, calldata), block)
                    .await
            }
        };
        let (token0, token1, reserves) = tokio::join!(
            read(token0Call {}.abi_encode()),
            read(token1Call {}.abi_encode()),
            read(getReservesCall {}.abi_encode()),
        );
        let (Some(token0), Some(token1), Some(reserves)) = (
            RPCError::none_if_execution_failed(token0)
                .map_err(|e| AnalysisError::rpc(format!("token0() of {pool:#x}"), e))?,
            RPCError::none_if_execution_failed(token1)
                .map_err(|e| AnalysisError::rpc(format!("token1() of {pool:#x}"), e))?,
            RPCError::none_if_execution_failed(reserves)
                .map_err(|e| AnalysisError::rpc(format!("getReserves() of {pool:#x}"), e))?,
        ) else {
            return Ok(None);
        };
        let (Ok(token0), Ok(token1), Ok(reserves)) = (
            token0Call::abi_decode_returns(token0.as_ref()),
            token1Call::abi_decode_returns(token1.as_ref()),
            getReservesCall::abi_decode_returns(reserves.as_ref()),
        ) else {
            return Ok(None);
        };
        let reserve = if token0 == token && token1 == wrapped_native {
            U256::from(reserves.reserve1)
        } else if token0 == wrapped_native && token1 == token {
            U256::from(reserves.reserve0)
        } else {
            return Ok(None);
        };
        Ok(Some(Self { wrapped_native, reserve }))
    }

    /// Wrapped native token spent on the buy. The large buy takes 2% of the pair's token reserve,
    /// as the direct legs do: with `Runner`'s 5% fee, `x / (reserve + x) * 0.95 = 1 / 50` gives
    /// `x = reserve * 1000 / (49 * 950)`.
    fn native_spent_on_buy(&self, size: BuySize) -> U256 {
        match size {
            BuySize::Small => (self.reserve / U256::from(200)).min(U256::from(MAX_SMALL_BUY_WEI)),
            BuySize::Large => self.reserve * U256::from(1000) / U256::from(49 * 950),
        }
    }
}

impl LegCalls {
    /// The calls of the first simulated block.
    pub fn prefix_and_buy_block_calls(
        &self,
        prefix: &[TransactionRequest],
    ) -> Vec<TransactionRequest> {
        let mut calls = prefix.to_vec();
        calls.extend(self.before_buy.clone());
        calls.push(self.buy.clone());
        calls
    }

    /// The calls of the second simulated block.
    pub fn sell_block_calls(&self) -> Vec<TransactionRequest> {
        let mut calls: Vec<_> = self
            .before_sell
            .clone()
            .into_iter()
            .collect();
        calls.push(self.sell.clone());
        calls
    }

    /// Picks the legs from `results`, which holds one result for each call of both blocks, with
    /// `prefix_len` prefix calls.
    pub fn results_by_leg<'a>(&self, prefix_len: usize, results: &'a [SimCall]) -> LegResults<'a> {
        let buy = prefix_len + usize::from(self.before_buy.is_some());
        let sell = buy + 1 + usize::from(self.before_sell.is_some());
        LegResults { prefix: &results[..prefix_len], buy: &results[buy], sell: &results[sell] }
    }
}

fn direct_legs_request(market: &Market, size: BuySize) -> LegsRequest {
    let Market { token, pool, pool_balance, participants, .. } = *market;
    let Participants { trader, wallet, .. } = participants;
    let amount = direct_buy_amount(pool_balance, size);
    // The buy, the forward and the sell all originate from the pool's address. A router buys
    // and forwards in one transaction, so tokens limiting transfers per `tx.origin` and block
    // see one origin; separate origins would hide that limit.
    let calls = LegCalls {
        before_buy: Some(zero_price_call(pool, trader, recordCall { token }.abi_encode())),
        buy: zero_price_call(
            pool,
            token,
            transferCall { _to: trader, _value: amount }.abi_encode(),
        ),
        before_sell: None,
        sell: zero_price_call(pool, trader, legsCall { token, pool, wallet }.abi_encode()),
    };
    let mut accounts = StateOverride::default();
    install_runner_at(&mut accounts, trader);
    LegsRequest { calls, accounts, environment: Environment::Bare }
}

fn direct_buy_amount(pool_balance: U256, size: BuySize) -> U256 {
    match size {
        BuySize::Small => pool_balance / U256::from(200),
        BuySize::Large => pool_balance / U256::from(50),
    }
}

fn direct_outcome(market: &Market, size: BuySize, results: &LegResults) -> Outcome {
    let LegResults { prefix, buy, sell } = results;
    let legs = sell
        .succeeded()
        .then(|| legsCall::abi_decode_returns(&sell.return_data).ok())
        .flatten();
    let logged =
        sum_of_transfers(market.token, market.participants.trader, market.pool, &sell.logs);
    let sell_arrived = legs
        .as_ref()
        .map(|l| logged.map_or(l.sellArrived, |logged| l.sellArrived.min(logged)))
        .unwrap_or_default();
    Outcome {
        prefix_ok: prefix
            .iter()
            .map(SimCall::succeeded)
            .collect(),
        sent: direct_buy_amount(market.pool_balance, size),
        buy_revert: (!buy.succeeded()).then(|| buy.revert_reason()),
        legs: buy
            .succeeded()
            .then_some(legs)
            .flatten(),
        sell_arrived,
        pool_rejected_buy: false,
        leg_logs: sell.logs.clone(),
    }
}

fn swap_legs_request(
    market: &Market,
    pair: &V2Pair,
    size: BuySize,
    environment: Environment,
) -> LegsRequest {
    let Market { token, pool, block, participants, .. } = *market;
    let Participants { buyer, wallet, router, .. } = participants;
    let from_wallet =
        |from, to, data| wallet_transaction(block.base_fee, environment, from, to, data);
    let buy = buyCall { token, pair: pool, weth: pair.wrapped_native, receiver: wallet };
    let approve = approveCall { _spender: router, _value: U256::MAX };
    let calls = LegCalls {
        before_buy: None,
        buy: from_wallet(buyer, router, buy.abi_encode()).value(pair.native_spent_on_buy(size)),
        before_sell: Some(from_wallet(wallet, token, approve.abi_encode())),
        sell: from_wallet(wallet, router, sellCall { token, pair: pool }.abi_encode()),
    };
    let mut accounts = StateOverride::default();
    install_runner_at(&mut accounts, router);
    give_each_sender_its_maximum_spend(&mut accounts, &calls);
    LegsRequest { calls, accounts, environment }
}

/// A transaction from a wallet paying what the chain asks in `Realistic`, nothing in `Bare`.
fn wallet_transaction(
    base_fee: Option<u64>,
    environment: Environment,
    from: Address,
    to: Address,
    data: Vec<u8>,
) -> TransactionRequest {
    let tx = TransactionRequest::default()
        .from(from)
        .to(to)
        .input(TransactionInput::new(Bytes::from(data)))
        .gas_limit(SWAP_GAS);
    match (environment, base_fee) {
        (Environment::Realistic, Some(base_fee)) => tx
            .max_fee_per_gas(u128::from(base_fee) * 2 + PRIORITY_FEE_WEI)
            .max_priority_fee_per_gas(PRIORITY_FEE_WEI),
        (Environment::Realistic, None) => tx.gas_price(LEGACY_GAS_PRICE_WEI),
        (Environment::Bare, _) => tx.gas_price(0),
    }
}

fn install_runner_at(accounts: &mut StateOverride, address: Address) {
    accounts
        .entry(address)
        .or_default()
        .code = Some(Bytes::from_static(RUNNER_BYTECODE));
}

/// Gives each sender of `calls` what its transactions can spend: the value sent plus the gas
/// limit at the highest price offered. That is what a validating node asks a wallet to hold, and
/// no more, so the balance does not look unusual.
fn give_each_sender_its_maximum_spend(accounts: &mut StateOverride, calls: &LegCalls) {
    let LegCalls { before_buy, buy, before_sell, sell } = calls;
    for tx in before_buy
        .iter()
        .chain([buy])
        .chain(before_sell)
        .chain([sell])
    {
        let Some(sender) = tx.from else { continue };
        let price = tx
            .max_fee_per_gas
            .or(tx.gas_price)
            .unwrap_or_default();
        let gas = U256::from(tx.gas.unwrap_or_default()) * U256::from(price);
        let cost = gas + tx.value.unwrap_or_default();
        let account = accounts.entry(sender).or_default();
        account.balance = Some(account.balance.unwrap_or_default() + cost);
    }
}

fn swap_outcome(market: &Market, results: &LegResults) -> Outcome {
    // A failed approval shows as a failed `transferFrom` in the sell.
    let LegResults { prefix, buy, sell } = results;
    let mut outcome = Outcome {
        prefix_ok: prefix
            .iter()
            .map(SimCall::succeeded)
            .collect(),
        sent: U256::ZERO,
        buy_revert: None,
        legs: None,
        sell_arrived: U256::ZERO,
        pool_rejected_buy: false,
        leg_logs: Vec::new(),
    };
    if !buy.succeeded() {
        outcome.buy_revert = Some(buy.revert_reason());
        return outcome;
    }
    let Ok(bought) = buyCall::abi_decode_returns(&buy.return_data) else {
        outcome.buy_revert = Some("undecodable buy result".to_string());
        return outcome;
    };
    outcome.sent = bought.expected;
    if !bought.swapOk {
        outcome.buy_revert = Some(revert_reason(&bought.swapRevert, None));
        outcome.pool_rejected_buy = true;
        return outcome;
    }
    let sold =
        if sell.succeeded() { sellCall::abi_decode_returns(&sell.return_data).ok() } else { None };
    let sold = sold.unwrap_or_else(|| SellResult {
        transferOk: false,
        sent: U256::ZERO,
        arrived: U256::ZERO,
        swapOk: false,
        gas: U256::ZERO,
        transferRevert: sell
            .error
            .as_ref()
            .and_then(|e| e.data.clone())
            .unwrap_or_else(|| sell.return_data.clone()),
        swapRevert: Bytes::new(),
    });
    let logged =
        sum_of_transfers(market.token, market.participants.wallet, market.pool, &sell.logs);
    outcome.sell_arrived = logged.map_or(sold.arrived, |logged| sold.arrived.min(logged));
    outcome.leg_logs = buy
        .logs
        .iter()
        .chain(&sell.logs)
        .filter(|log| !is_own_swap(log, market))
        .cloned()
        .collect();
    outcome.legs = Some(LegResult {
        bought: bought.bought,
        transferOk: bought.forwardOk,
        transferSent: bought.forwardSent,
        transferReceived: bought.forwardReceived,
        transferGas: bought.forwardGas,
        sellOk: sold.transferOk && sold.swapOk,
        sellSent: sold.sent,
        sellArrived: sold.arrived,
        sellGas: sold.gas,
        transferRevert: bought.forwardRevert,
        sellRevert: if sold.transferOk { sold.swapRevert } else { sold.transferRevert },
    });
    outcome
}

/// A `Swap` event of our own buy or sell, as opposed to one the token triggered.
fn is_own_swap(log: &Log, market: &Market) -> bool {
    let topics = log.topics();
    topics.len() == 3 &&
        swap_topics().contains(&topics[0]) &&
        [market.participants.router, market.participants.wallet]
            .contains(&Address::from_word(topics[2]))
}
