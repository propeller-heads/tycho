use std::{any::Any, collections::HashMap, fmt, sync::Arc};

use num_bigint::BigUint;
use serde::{Deserialize, Serialize};

use crate::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        indicatively_priced::IndicativelyPriced,
        swap::{
            self, LimitsParams, MarginalPriceParams, QuoteParams, SwapQuoter, TransitionParams,
        },
    },
    Bytes,
};

/// The block a quote is expected to execute in.
///
/// This is **not** the block a state was decoded from: a quote produced against block `N` is
/// normally submitted for block `N + 1`, and a quote produced against a still-open (partial)
/// view of block `N` is submitted for block `N` itself. Protocols whose pricing
/// depends on the execution block — Aerodrome Slipstream's initial-vs-dynamic fee branch, for
/// instance — resolve it from this type rather than from the block they last observed.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BlockContext {
    number: u64,
    timestamp: u64,
}

impl BlockContext {
    pub fn new(number: u64, timestamp: u64) -> Self {
        Self { number, timestamp }
    }

    /// Height of the block the quote is expected to execute in.
    pub fn number(&self) -> u64 {
        self.number
    }

    /// Unix timestamp of the block the quote is expected to execute in.
    ///
    /// All partial blocks of one block share this value, matching `block.timestamp` on chain.
    pub fn timestamp(&self) -> u64 {
        self.timestamp
    }
}

#[derive(Default, Debug, Clone)]
pub struct Balances {
    pub component_balances: HashMap<String, HashMap<Bytes, Bytes>>,
    pub account_balances: HashMap<Bytes, HashMap<Bytes, Bytes>>,
}

/// Represents the result of getting the amount out of a trading pair.
#[derive(Debug, Clone)]
pub struct GetAmountOutResult {
    /// The output amount
    pub amount: BigUint,
    /// The gas cost
    pub gas: BigUint,
    /// The new state after the swap
    pub new_state: Box<dyn ProtocolSim>,
}

impl GetAmountOutResult {
    /// Constructs a new GetAmountOutResult struct with the given amount and gas
    pub fn new(amount: BigUint, gas: BigUint, new_state: Box<dyn ProtocolSim>) -> Self {
        GetAmountOutResult { amount, gas, new_state }
    }

    /// Aggregates the given GetAmountOutResult struct to the current one.
    /// It updates the amount with the other's amount and adds the other's gas to the current one's
    /// gas.
    pub fn aggregate(&mut self, other: &Self) {
        self.amount = other.amount.clone();
        self.gas += &other.gas;
    }
}

impl fmt::Display for GetAmountOutResult {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "amount = {}, gas = {}", self.amount, self.gas)
    }
}

/// Represents a price as a fraction in the token_in -> token_out direction with units
/// `[token_out/token_in]`.
///
/// A fraction struct is used for price to have flexibility in precision independent of the
/// decimal precisions of the numerator and denominator tokens. This allows for:
/// - Exact price representation without floating-point errors
/// - Handling tokens with different decimal places without loss of precision
///
/// # Example
/// If we want to represent that token A is worth 2.5 units of token B:
///
/// ```
/// use num_bigint::BigUint;
/// use tycho_common::simulation::protocol_sim::Price;
///
/// let numerator = BigUint::from(25u32); // Represents 25 units of token B
/// let denominator = BigUint::from(10u32); // Represents 10 units of token A
/// let price = Price::new(numerator, denominator);
/// ```
///
/// If you want to define a limit price for a trade, where you expect to get at least 120 T1 for
/// 50 T2:
/// ```
/// use num_bigint::BigUint;
/// use tycho_common::simulation::protocol_sim::Price;
///
/// let min_amount_out = BigUint::from(120u32); // The minimum amount of T1 you expect
/// let amount_in = BigUint::from(50u32); // The amount of T2 you are selling
/// let limit_price = Price::new(min_amount_out, amount_in);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    /// The amount of token_out (what you receive), including token decimals
    pub numerator: BigUint,
    /// The amount of token_in (what you pay), including token decimals
    pub denominator: BigUint,
}

impl Price {
    pub fn new(numerator: BigUint, denominator: BigUint) -> Self {
        if denominator == BigUint::ZERO {
            // Division by zero is not possible
            panic!("Price denominator cannot be zero");
        } else if numerator == BigUint::ZERO {
            // Zero pool price is not valid in our context
            panic!("Price numerator cannot be zero");
        }
        Self { numerator, denominator }
    }
}

/// A point on the AMM price curve.
///
/// Collected during iterative numerical search algorithms.
/// These points can be reused as bounds for subsequent searches, improving convergence speed.
#[derive(Debug, Clone)]
pub struct PricePoint {
    /// The amount of token_in in atomic units (wei).
    pub amount_in: BigUint,
    /// The amount of token_out in atomic units (wei).
    pub amount_out: BigUint,
    /// The price in units of `[token_out/token_in]` scaled by decimals.
    ///
    /// Computed as `(amount_out / 10^token_out_decimals) / (amount_in / 10^token_in_decimals)`.
    pub price: f64,
}

impl PricePoint {
    pub fn new(amount_in: BigUint, amount_out: BigUint, price: f64) -> Self {
        Self { amount_in, amount_out, price }
    }
}

/// Represents a pool swap between two tokens at a given price on a pool.
#[derive(Debug, Clone)]
pub struct PoolSwap {
    /// The amount of token_in sold to the pool
    amount_in: BigUint,
    /// The amount of token_out bought from the pool
    amount_out: BigUint,
    /// The new state of the pool after the swap
    new_state: Box<dyn ProtocolSim>,
    /// Optional price points that the pool was transitioned through while computing this swap.
    /// Useful for providing good bounds for repeated calls.
    price_points: Option<Vec<PricePoint>>,
}

impl PoolSwap {
    pub fn new(
        amount_in: BigUint,
        amount_out: BigUint,
        new_state: Box<dyn ProtocolSim>,
        price_points: Option<Vec<PricePoint>>,
    ) -> Self {
        Self { amount_in, amount_out, new_state, price_points }
    }

    pub fn amount_in(&self) -> &BigUint {
        &self.amount_in
    }

    pub fn amount_out(&self) -> &BigUint {
        &self.amount_out
    }

    pub fn new_state(&self) -> &dyn ProtocolSim {
        self.new_state.as_ref()
    }

    #[expect(
        clippy::ref_option,
        reason = "public API; changing the signature is a breaking change"
    )]
    pub fn price_points(&self) -> &Option<Vec<PricePoint>> {
        &self.price_points
    }
}

/// Options on how to constrain the pool swap query.
///
/// All prices use units `[token_out/token_in]` with amounts in atomic units (wei). When selling
/// token_in into a pool, prices decrease due to slippage.
#[derive(Debug, Clone, PartialEq)]
pub enum SwapConstraint {
    /// Calculates the maximum trade while respecting a minimum trade price.
    TradeLimitPrice {
        /// The minimum acceptable trade price. The resulting `amount_out / amount_in >= limit`.
        limit: Price,
        /// Fraction to raise the acceptance threshold above `limit`. Loosens the search criteria
        /// but will never allow violating the trade limit price itself.
        tolerance: f64,
        /// The minimum amount of token_in that must be used for this trade.
        min_amount_in: Option<BigUint>,
        /// The maximum amount of token_in that can be used for this trade.
        max_amount_in: Option<BigUint>,
    },

    /// Calculates the swap required to move the pool's marginal price down to a target.
    ///
    /// # Edge Cases and Limitations
    ///
    /// Computing the exact amount to move a pool's marginal price to a target has several
    /// challenges:
    /// - The definition of marginal price varies between protocols. It is usually not an attribute
    ///   of the pool but a consequence of its liquidity distribution and current state.
    /// - For protocols with concentrated liquidity, the marginal price is discrete, meaning we
    ///   can't always find an exact trade amount to reach the target price.
    /// - Not all protocols support analytical solutions for this problem, requiring numerical
    ///   methods.
    PoolTargetPrice {
        /// The target marginal price for the pool after the trade. The pool's price decreases
        /// toward this target as token_in is sold into it.
        target: Price,
        /// Fraction above `target` considered acceptable. After trading, the pool's marginal
        /// price will be in `[target, target * (1 + tolerance)]`.
        tolerance: f64,
        /// The lower bound for searching algorithms.
        min_amount_in: Option<BigUint>,
        /// The upper bound for searching algorithms.
        max_amount_in: Option<BigUint>,
    },
}

/// Represents the parameters for [ProtocolSim::query_pool_swap].
#[derive(Debug, Clone, PartialEq)]
pub struct QueryPoolSwapParams {
    /// The token being sold (swapped into the pool)
    token_in: Token,
    /// The token being bought (swapped out of the pool)
    token_out: Token,
    /// Type of price constraint to be applied. See [SwapConstraint].
    swap_constraint: SwapConstraint,
}

impl QueryPoolSwapParams {
    pub fn new(token_in: Token, token_out: Token, swap_constraint: SwapConstraint) -> Self {
        Self { token_in, token_out, swap_constraint }
    }

    /// Returns a reference to the input token (token being sold into the pool)
    pub fn token_in(&self) -> &Token {
        &self.token_in
    }

    /// Returns a reference to the output token (token being bought out of the pool)
    pub fn token_out(&self) -> &Token {
        &self.token_out
    }

    /// Returns a reference to the price constraint
    pub fn swap_constraint(&self) -> &SwapConstraint {
        &self.swap_constraint
    }
}

/// A `U256` as its four 64-bit limbs, least significant first.
///
/// [`ProtocolSim::query_supply_to_price`] takes and returns raw limbs so callers can pass
/// prices and amounts without converting through `BigUint`.
pub type U256Limbs = [u64; 4];

/// ProtocolSim trait
/// This trait defines the methods that a protocol state must implement in order to be used
/// in the trade simulation.
#[typetag::serde(tag = "protocol", content = "state")]
pub trait ProtocolSim: fmt::Debug + Send + Sync + 'static {
    /// Returns the fee of the protocol as ratio
    ///
    /// E.g. if the fee is 1%, the value returned would be 0.01.
    ///
    /// # Panics
    ///
    /// Currently panic for protocols with asymmetric fees (e.g. Rocketpool, Uniswap V4),
    /// where a single fee value cannot represent the protocol's fee structure.
    fn fee(&self) -> f64;

    /// Returns the protocol's current spot buy price for `base` in units of `quote`.
    ///
    /// The returned price is the amount of `quote` required to buy exactly 1 unit of `base`,
    /// accounting for the protocol fee (i.e. `price = pre_fee_price / (1.0 - fee)`)
    /// and assuming zero slippage (i.e., a negligibly small trade size).
    ///
    /// # Arguments
    /// * `base` - the token being priced (what you buy). For BTC/USDT, BTC is the base token.
    /// * `quote` - the token used to price (pay) for `base`. For BTC/USDT, USDT is the quote token.
    ///
    /// # Examples
    /// If the BTC/USDT is trading at 1000 with a 20% fee, this returns `1000 / (1.0 - 0.20) = 1250`
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError>;

    /// Returns the amount out given an amount in and input/output tokens.
    ///
    /// # Arguments
    ///
    /// * `amount_in` - The amount in of the input token.
    /// * `token_in` - The input token ERC20 token.
    /// * `token_out` - The output token ERC20 token.
    ///
    /// # Returns
    ///
    /// A `Result` containing a `GetAmountOutResult` struct on success or a
    ///  `SimulationError` on failure.
    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError>;

    /// Computes the maximum amount that can be traded between two tokens.
    ///
    /// This function calculates the maximum possible trade amount between two tokens,
    /// taking into account the protocol's specific constraints and mechanics.
    /// The implementation details vary by protocol - for example:
    /// - For constant product AMMs (like Uniswap V2), this is based on available reserves
    /// - For concentrated liquidity AMMs (like Uniswap V3), this considers liquidity across tick
    ///   ranges
    ///
    /// Note: if there are no limits, the returned amount will be a "soft" limit,
    ///       meaning that the actual amount traded could be higher but it's advised to not
    ///       exceed it.
    ///
    /// # Arguments
    /// * `sell_token` - The address of the token being sold
    /// * `buy_token` - The address of the token being bought
    ///
    /// # Returns
    /// * `Ok((BigUint, BigUint))` - A tuple containing:
    ///   - First element: The maximum input amount (sell_token)
    ///   - Second element: The maximum output amount (buy_token)
    ///
    /// For `let res = get_limits(...)`, the valid input domain for `get_amount_out` is `[0,
    /// res.0]`.
    ///
    /// * `Err(SimulationError)` - If any unexpected error occurs
    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError>;

    /// Decodes and applies a protocol state delta to the state
    ///
    /// Will error if the provided delta is missing any required attributes or if any of the
    /// attribute values cannot be decoded.
    ///
    /// # Arguments
    ///
    /// * `delta` - A `ProtocolStateDelta` from the tycho indexer
    ///
    /// # Returns
    ///
    /// * `Result<(), TransitionError<String>>` - A `Result` containing `()` on success or a
    ///   `TransitionError` on failure.
    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        tokens: &HashMap<Bytes, Token>,
        balances: &Balances,
    ) -> Result<(), TransitionError>;

    /// Calculates the swap volume required to achieve the provided goal when trading against this
    /// pool.
    ///
    /// This method will branch towards different behaviors based on [SwapConstraint] enum. Please
    /// refer to its documentation for further details on each behavior.
    ///
    /// In short, the current two options are:
    /// - Maximize your trade while respecting a trade limit price:
    ///   [SwapConstraint::TradeLimitPrice]
    /// - Move the pool price to a target price: [SwapConstraint::PoolTargetPrice]
    ///
    /// # Arguments
    ///
    /// * `params` - A [QueryPoolSwapParams] struct containing the inputs for this method.
    ///
    /// # Returns
    ///
    /// * `Ok(PoolSwap)` - A `PoolSwap` struct containing the amounts to be traded and the state of
    ///   the pool after trading.
    /// * `Err(SimulationError)` - If:
    ///   - The calculation encounters numerical issues
    ///   - The method is not implemented for this protocol
    fn query_pool_swap(&self, _params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        Err(SimulationError::FatalError("query_pool_swap not implemented".into()))
    }

    /// Computes `(amount_in, amount_out)` required to move the pool's marginal price to
    /// `target_num / target_den` (`token_out / token_in` in raw atomic units), without cloning
    /// tokens or allocating a post-swap `Box<dyn ProtocolSim>`.
    ///
    /// Returns `Ok(None)` when the target price is unreachable or yields zero output.
    fn query_supply_to_price(
        &self,
        token_in: &Token,
        token_out: &Token,
        target_num: U256Limbs,
        target_den: U256Limbs,
    ) -> Result<Option<(U256Limbs, U256Limbs)>, SimulationError> {
        let mut num_bytes = [0u8; 32];
        let mut den_bytes = [0u8; 32];
        for i in 0..4 {
            num_bytes[i * 8..(i + 1) * 8].copy_from_slice(&target_num[i].to_le_bytes());
            den_bytes[i * 8..(i + 1) * 8].copy_from_slice(&target_den[i].to_le_bytes());
        }
        let price =
            Price::new(BigUint::from_bytes_le(&num_bytes), BigUint::from_bytes_le(&den_bytes));
        let params = QueryPoolSwapParams::new(
            token_in.clone(),
            token_out.clone(),
            SwapConstraint::PoolTargetPrice {
                target: price,
                tolerance: 0.0,
                min_amount_in: None,
                max_amount_in: None,
            },
        );
        match self.query_pool_swap(&params) {
            Ok(swap) if *swap.amount_out() == BigUint::ZERO => Ok(None),
            Ok(swap) => {
                let to_limbs = |v: &BigUint| -> [u64; 4] {
                    let bytes = v.to_bytes_le();
                    if bytes.len() > 32 {
                        return [u64::MAX; 4];
                    }
                    let mut buf = [0u8; 32];
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    [
                        u64::from_le_bytes(buf[0..8].try_into().unwrap()),
                        u64::from_le_bytes(buf[8..16].try_into().unwrap()),
                        u64::from_le_bytes(buf[16..24].try_into().unwrap()),
                        u64::from_le_bytes(buf[24..32].try_into().unwrap()),
                    ]
                };
                Ok(Some((to_limbs(swap.amount_in()), to_limbs(swap.amount_out()))))
            }
            Err(SimulationError::InvalidInput(_, _)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Clones the protocol state as a trait object.
    /// This allows the state to be cloned when it is being used as a `Box<dyn ProtocolSim>`.
    fn clone_box(&self) -> Box<dyn ProtocolSim>;

    /// Allows downcasting of the trait object to its underlying type.
    fn as_any(&self) -> &dyn Any;

    /// Allows downcasting of the trait object to its mutable underlying type.
    fn as_any_mut(&mut self) -> &mut dyn Any;

    /// Compares two protocol states for equality.
    /// This method must be implemented to define how two protocol states are considered equal
    /// (used for tests).
    fn eq(&self, other: &dyn ProtocolSim) -> bool;

    /// Cast as IndicativelyPriced. This is necessary for RFQ protocols
    fn as_indicatively_priced(&self) -> Result<&dyn IndicativelyPriced, SimulationError> {
        Err(SimulationError::FatalError("Pool State does not implement IndicativelyPriced".into()))
    }

    /// Advances the state to the block a quote is expected to execute in.
    ///
    /// Returns `true` when quoting behavior changed and the state must be re-emitted to
    /// consumers. The stream decoder calls this on every message — including messages in which
    /// the pool itself did not change, since without that a state's notion of the execution
    /// block would freeze at the pool's last update. Implementations must be idempotent for a
    /// repeated block and must not use the value as a substitute for the block they were decoded
    /// from: it describes the future, not the observed past.
    fn apply_block(&mut self, _block: &BlockContext) -> bool {
        false
    }

    /// Runs every later quote from this state under a pending block's state, held in
    /// `overrides`.
    ///
    /// The payload type belongs to the simulation crate that builds it. The default ignores it,
    /// for protocols that do not simulate pending state.
    ///
    /// # Errors
    /// Returns an error when the protocol simulates pending state but `overrides` is not the
    /// type it expects.
    fn set_pending_overrides(
        &mut self,
        _overrides: Arc<dyn Any + Send + Sync>,
    ) -> Result<(), SimulationError> {
        Ok(())
    }
}

impl Clone for Box<dyn ProtocolSim> {
    fn clone(&self) -> Box<dyn ProtocolSim> {
        self.clone_box()
    }
}

impl<T> ProtocolSim for T
where
    T: SwapQuoter + Clone + Send + Sync + Eq + 'static,
{
    fn fee(&self) -> f64 {
        self.quotable_pairs()
            .iter()
            .map(|(t0, t1)| {
                let amount = BigUint::from(10u32).pow(t0.decimals);
                if let Ok(params) = QuoteParams::fixed_in(&t0.address, &t1.address, amount) {
                    self.fee(params)
                        .map(|f| f.fee())
                        .unwrap_or(f64::MAX)
                } else {
                    f64::MAX
                }
            })
            .reduce(f64::min)
            .unwrap_or(f64::MAX)
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        self.marginal_price(MarginalPriceParams::new(&base.address, &quote.address))
            .map(|r| r.price())
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        #[expect(deprecated, reason = "implements the deprecated get_amount_out on top of quote")]
        self.quote(
            QuoteParams::fixed_in(&token_in.address, &token_out.address, amount_in)?
                .with_new_state(),
        )
        .map(|r| {
            GetAmountOutResult::new(
                r.amount_out().clone(),
                r.gas().clone(),
                r.new_state()
                    .expect("quote includes new state")
                    .to_protocol_sim(),
            )
        })
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        self.swap_limits(LimitsParams::new(&sell_token, &buy_token))
            .map(|r| (r.range_in().upper().clone(), r.range_out().upper().clone()))
    }

    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        tokens: &HashMap<Bytes, Token>,
        balances: &Balances,
    ) -> Result<(), TransitionError> {
        self.delta_transition(TransitionParams::new(delta, tokens, balances))
            .map(|_| ())
    }

    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        let constraint = match params.swap_constraint.clone() {
            SwapConstraint::TradeLimitPrice { limit, tolerance, min_amount_in, max_amount_in } => {
                swap::SwapConstraint::TradeLimitPrice {
                    limit,
                    tolerance,
                    min_amount_in,
                    max_amount_in,
                }
            }
            SwapConstraint::PoolTargetPrice { target, tolerance, min_amount_in, max_amount_in } => {
                swap::SwapConstraint::PoolTargetPrice {
                    target,
                    tolerance,
                    min_amount_in,
                    max_amount_in,
                }
            }
        };
        #[expect(
            deprecated,
            reason = "implements the deprecated query_pool_swap on top of query_swap"
        )]
        self.query_swap(swap::QuerySwapParams::new(
            &params.token_in.address,
            &params.token_out.address,
            constraint,
        ))
        .map(|r| {
            PoolSwap::new(
                r.amount_in().clone(),
                r.amount_out().clone(),
                r.new_state().unwrap().to_protocol_sim(),
                r.price_points().as_ref().map(|points| {
                    points
                        .iter()
                        .map(|p| {
                            PricePoint::new(
                                p.amount_in().clone(),
                                p.amount_out().clone(),
                                p.price(),
                            )
                        })
                        .collect()
                }),
            )
        })
    }

    fn clone_box(&self) -> Box<dyn ProtocolSim> {
        #[expect(
            deprecated,
            reason = "to_protocol_sim is deprecated for consumers but is the clone implementation here"
        )]
        self.to_protocol_sim()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn eq(&self, other: &dyn ProtocolSim) -> bool {
        if let Some(other) = other.as_any().downcast_ref::<T>() {
            self == other
        } else {
            false
        }
    }

    fn typetag_name(&self) -> &'static str {
        self.typetag_name()
    }

    fn typetag_deserialize(&self) {
        self.typetag_deserialize()
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn serde() {
        use serde::{Deserialize, Serialize};

        #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
        struct DummyProtocol {
            reserve_0: u64,
            reserve_1: u64,
        }

        #[typetag::serde]
        #[expect(clippy::todo, reason = "test double: the test only serializes it")]
        impl ProtocolSim for DummyProtocol {
            fn clone_box(&self) -> Box<dyn ProtocolSim> {
                todo!()
            }

            fn as_any(&self) -> &dyn Any {
                self
            }

            fn as_any_mut(&mut self) -> &mut dyn Any {
                todo!()
            }

            fn eq(&self, other: &dyn ProtocolSim) -> bool {
                if let Some(other) = other.as_any().downcast_ref::<Self>() {
                    self.reserve_0 == other.reserve_0 && self.reserve_1 == other.reserve_1
                } else {
                    false
                }
            }

            fn fee(&self) -> f64 {
                todo!()
            }
            fn spot_price(&self, _base: &Token, _quote: &Token) -> Result<f64, SimulationError> {
                todo!()
            }
            fn get_amount_out(
                &self,
                _amount_in: BigUint,
                _token_in: &Token,
                _token_out: &Token,
            ) -> Result<GetAmountOutResult, SimulationError> {
                todo!()
            }
            fn get_limits(
                &self,
                _sell_token: Bytes,
                _buy_token: Bytes,
            ) -> Result<(BigUint, BigUint), SimulationError> {
                todo!()
            }
            fn delta_transition(
                &mut self,
                _delta: ProtocolStateDelta,
                _tokens: &HashMap<Bytes, Token>,
                _balances: &Balances,
            ) -> Result<(), TransitionError> {
                todo!()
            }
        }

        let state = DummyProtocol { reserve_0: 1, reserve_1: 2 };

        assert_eq!(serde_json::to_string(&state).unwrap(), r#"{"reserve_0":1,"reserve_1":2}"#);
        assert_eq!(
            serde_json::to_string(&state as &dyn ProtocolSim).unwrap(),
            r#"{"protocol":"DummyProtocol","state":{"reserve_0":1,"reserve_1":2}}"#
        );

        let deserialized: Box<dyn ProtocolSim> = serde_json::from_str(
            r#"{"protocol":"DummyProtocol","state":{"reserve_0":1,"reserve_1":2}}"#,
        )
        .unwrap();

        assert!(deserialized.eq(&state));
    }

    /// A pool whose `query_pool_swap` always returns the same amounts.
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    struct FixedSwapPool {
        amount_in: u64,
        amount_out: u64,
    }

    #[typetag::serde]
    #[expect(clippy::todo, reason = "test double: the tests only query a swap to a price")]
    impl ProtocolSim for FixedSwapPool {
        fn query_pool_swap(
            &self,
            _params: &QueryPoolSwapParams,
        ) -> Result<PoolSwap, SimulationError> {
            Ok(PoolSwap::new(
                BigUint::from(self.amount_in),
                BigUint::from(self.amount_out),
                Box::new(self.clone()),
                None,
            ))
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

        fn eq(&self, _other: &dyn ProtocolSim) -> bool {
            todo!()
        }

        fn fee(&self) -> f64 {
            todo!()
        }

        fn spot_price(&self, _base: &Token, _quote: &Token) -> Result<f64, SimulationError> {
            todo!()
        }

        fn get_amount_out(
            &self,
            _amount_in: BigUint,
            _token_in: &Token,
            _token_out: &Token,
        ) -> Result<GetAmountOutResult, SimulationError> {
            todo!()
        }

        fn get_limits(
            &self,
            _sell_token: Bytes,
            _buy_token: Bytes,
        ) -> Result<(BigUint, BigUint), SimulationError> {
            todo!()
        }

        fn delta_transition(
            &mut self,
            _delta: ProtocolStateDelta,
            _tokens: &HashMap<Bytes, Token>,
            _balances: &Balances,
        ) -> Result<(), TransitionError> {
            todo!()
        }
    }

    #[rstest::rstest]
    #[case::pays_output(5, 3, Some(([5, 0, 0, 0], [3, 0, 0, 0])))]
    #[case::pays_nothing(5, 0, None)]
    #[case::no_swap(0, 0, None)]
    fn test_query_supply_to_price_default(
        #[case] amount_in: u64,
        #[case] amount_out: u64,
        #[case] expected: Option<(U256Limbs, U256Limbs)>,
    ) {
        let pool = FixedSwapPool { amount_in, amount_out };
        let token =
            Token::new(&Bytes::from(vec![1u8; 20]), "T", 18, 0, &[], Default::default(), 100);

        let supply = pool
            .query_supply_to_price(&token, &token, [1, 0, 0, 0], [2, 0, 0, 0])
            .unwrap();

        assert_eq!(supply, expected);
    }
}
