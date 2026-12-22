//! One LiquidFi pair, priced by interpolating quotes the feed sampled from the entry.

use std::{any::Any, collections::HashMap};

use num_bigint::BigUint;
use num_traits::{CheckedSub, Zero};
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{Balances, GetAmountOutResult, ProtocolSim},
    },
    Bytes,
};

use crate::{
    book::{
        component::PairState,
        sim::{self, SwapDirection},
    },
    pamm::{ladder::Ladder, protocols::liquidfi::models::LiquidfiSupportedChain},
};

/// A value for each direction of a pair.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PerDirection<T> {
    /// Selling the base token, the pair's token0.
    pub(crate) base_to_quote: T,
    /// Selling the quote token.
    pub(crate) quote_to_base: T,
}

impl<T> PerDirection<T> {
    pub(crate) fn from_fn(mut value: impl FnMut(SwapDirection) -> T) -> Self {
        Self {
            base_to_quote: value(SwapDirection::BaseToQuote),
            quote_to_base: value(SwapDirection::QuoteToBase),
        }
    }

    pub(crate) fn get(&self, direction: SwapDirection) -> &T {
        match direction {
            SwapDirection::BaseToQuote => &self.base_to_quote,
            SwapDirection::QuoteToBase => &self.quote_to_base,
        }
    }

    pub(crate) fn get_mut(&mut self, direction: SwapDirection) -> &mut T {
        match direction {
            SwapDirection::BaseToQuote => &mut self.base_to_quote,
            SwapDirection::QuoteToBase => &mut self.quote_to_base,
        }
    }

    /// Both values, base to quote first.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        [&self.base_to_quote, &self.quote_to_base].into_iter()
    }

    /// `f` applied to each value, base to quote first.
    pub(crate) fn map<U>(self, mut f: impl FnMut(T) -> U) -> PerDirection<U> {
        let base_to_quote = f(self.base_to_quote);
        PerDirection { base_to_quote, quote_to_base: f(self.quote_to_base) }
    }
}

/// What a route has already taken from this state: the total input and output of the swaps it
/// merged on one direction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Fill {
    direction: SwapDirection,
    input: BigUint,
    output: BigUint,
}

/// One pair as the feed sampled it after one block.
///
/// Each direction is a cumulative ladder of the entry's own quotes for several inputs, read with
/// the block number set to the block after the read, as a swap landing next sees it. Between two
/// samples the output is interpolated linearly: the venue's price only worsens with size, so the
/// interpolation never pays more than the venue does. The last sample is the most the direction
/// takes; past it the entry reverts, for the pair's capacity under the current price push or the
/// vault's balance of the output token, or the feed did not sample.
///
/// A swap returns a state recording the route's fill, so the next swap on the same direction is
/// priced as its continuation (at zero gas: the caller merges swaps on one pair and direction into
/// one), and the opposite direction is refused: a fill moves it in ways the samples do not show.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiquidfiState {
    chain: LiquidfiSupportedChain,
    block_number: u64,
    block_timestamp: u64,
    base: Token,
    quote: Token,
    sell_base: Ladder,
    sell_quote: Ladder,
    /// Whether each direction was sampled with a discount voucher, which a swap then carries at a
    /// higher gas cost.
    vouchered: PerDirection<bool>,
    fill: Option<Fill>,
}

impl LiquidfiState {
    /// `sell_base` prices selling `base` for `quote`, `sell_quote` the other way round.
    pub(crate) fn new(
        chain: LiquidfiSupportedChain,
        (block_number, block_timestamp): (u64, u64),
        (base, quote): (Token, Token),
        (sell_base, sell_quote): (Ladder, Ladder),
    ) -> Self {
        LiquidfiState {
            chain,
            block_number,
            block_timestamp,
            base,
            quote,
            sell_base,
            sell_quote,
            vouchered: PerDirection::default(),
            fill: None,
        }
    }

    /// Marks the directions whose samples a discount voucher priced.
    pub(crate) fn with_vouchers(mut self, vouchered: PerDirection<bool>) -> Self {
        self.vouchered = vouchered;
        self
    }

    /// The block the feed read; the samples price a swap in the block after it.
    pub fn block_number(&self) -> u64 {
        self.block_number
    }

    pub fn block_timestamp(&self) -> u64 {
        self.block_timestamp
    }

    fn direction(
        &self,
        token_in: &Bytes,
        token_out: &Bytes,
    ) -> Result<SwapDirection, SimulationError> {
        SwapDirection::require(&self.base, &self.quote, token_in, token_out)
    }

    fn ladder(&self, direction: SwapDirection) -> &Ladder {
        match direction {
            SwapDirection::BaseToQuote => &self.sell_base,
            SwapDirection::QuoteToBase => &self.sell_quote,
        }
    }

    /// The input and output a route has already taken in `direction`; fails when it filled the
    /// opposite direction.
    fn filled(&self, direction: SwapDirection) -> Result<(BigUint, BigUint), SimulationError> {
        match &self.fill {
            None => Ok((BigUint::ZERO, BigUint::ZERO)),
            Some(fill) if fill.direction == direction => {
                Ok((fill.input.clone(), fill.output.clone()))
            }
            Some(_) => Err(SimulationError::RecoverableError(
                "This LiquidFi pair was already quoted in the opposite direction on this route; \
                 its prices that way after that fill are unknown"
                    .to_string(),
            )),
        }
    }

    /// The input and output the pair can still take in `direction` after the route's fill: the
    /// last sample, less the fill. Zero for both once either is used up.
    fn remaining(&self, direction: SwapDirection) -> Result<(BigUint, BigUint), SimulationError> {
        let (filled_in, filled_out) = self.filled(direction)?;
        let Some((max_in, max_out)) = self.ladder(direction).last_rung() else {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        };
        if *max_in <= filled_in || *max_out <= filled_out {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        Ok((max_in - filled_in, max_out - filled_out))
    }
}

impl PairState for LiquidfiState {
    fn base_token(&self) -> &Token {
        &self.base
    }

    fn quote_token(&self) -> &Token {
        &self.quote
    }

    fn directions(&self) -> Vec<(Bytes, Bytes)> {
        let tradable = |direction| match self.remaining(direction) {
            Ok((input, _)) => !input.is_zero(),
            Err(_) => false,
        };
        sim::directions(
            &self.base,
            &self.quote,
            tradable(SwapDirection::BaseToQuote),
            tradable(SwapDirection::QuoteToBase),
        )
    }
}

#[typetag::serde]
impl ProtocolSim for LiquidfiState {
    /// The sampled quotes are net of the venue's spread.
    fn fee(&self) -> f64 {
        0.0
    }

    /// The price of the next unit of `base` bought with `quote`, from the segment the route's
    /// fill has reached in that direction (the first one when it has none).
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        let direction = self.direction(&quote.address, &base.address)?;
        let (filled, _) = self.filled(direction)?;
        let no_liquidity = || {
            SimulationError::InvalidInput(
                format!(
                    "LiquidFi pair has no liquidity selling {} for {}",
                    quote.symbol, base.symbol
                ),
                None,
            )
        };
        if self.remaining(direction)?.0.is_zero() {
            return Err(no_liquidity());
        }
        let (span_in, span_out) = self
            .ladder(direction)
            .marginal_segment(&filled)
            .ok_or_else(no_liquidity)?;
        let (in_decimals, out_decimals) = direction.decimals(&self.base, &self.quote);
        Ok(sim::to_human(&span_in, in_decimals) / sim::to_human(&span_out, out_decimals))
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        sim::require_positive_amount(&amount_in)?;
        let direction = self.direction(&token_in.address, &token_out.address)?;
        let (remaining_in, _) = self.remaining(direction)?;
        if amount_in > remaining_in {
            return Err(SimulationError::InvalidInput(
                format!(
                    "LiquidFi pair cannot fill {amount_in} {}: it takes at most {remaining_in} more",
                    token_in.symbol,
                ),
                None,
            ));
        }
        let (filled_in, filled_out) = self.filled(direction)?;
        let total_in = &filled_in + &amount_in;
        let total_out = self
            .ladder(direction)
            .output_for(&total_in)
            .ok_or_else(|| {
                SimulationError::FatalError(format!(
                    "LiquidFi limit {total_in} lies past its own samples"
                ))
            })?;
        let amount = total_out
            .checked_sub(&filled_out)
            .ok_or_else(|| {
                SimulationError::FatalError(format!(
                    "LiquidFi fill of {filled_in} paying {filled_out} pays more than its samples \
                     do for {total_in} ({total_out})"
                ))
            })?;
        if amount.is_zero() {
            return Err(SimulationError::InvalidInput(
                format!("LiquidFi pair pays nothing for {amount_in} {}", token_in.symbol),
                None,
            ));
        }
        // A continuation costs no gas of its own when the caller merges it into the swap that
        // opened the fill, as the struct doc asks; the state cannot tell whether it does.
        let gas = match (self.fill.is_none(), *self.vouchered.get(direction)) {
            (false, _) => 0,
            (true, false) => self.chain.swap_gas(),
            (true, true) => self.chain.voucher_swap_gas(),
        };
        let mut new_state = self.clone();
        new_state.fill = Some(Fill { direction, input: total_in, output: total_out });
        Ok(GetAmountOutResult { amount, gas: BigUint::from(gas), new_state: Box::new(new_state) })
    }

    /// What the pair can still take in this direction after the route's fill. Conservative: the
    /// venue's own bound lies between the last sample and the next one the feed would take, which
    /// it can only find by quoting.
    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let direction = self.direction(&sell_token, &buy_token)?;
        self.remaining(direction)
    }

    fn delta_transition(
        &mut self,
        _delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        Err(TransitionError::DecodeError(
            "LiquidFi states are replaced by whole snapshots and take no deltas".into(),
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

    fn eq(&self, other: &dyn ProtocolSim) -> bool {
        other
            .as_any()
            .downcast_ref::<LiquidfiState>()
            .is_some_and(|other| self == other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pamm::protocols::liquidfi::test_support::{
        big, ladder, usdt, usdt_wbnb_state, wbnb, ONE,
    };

    const BSC_GAS: u64 = 187_000;

    fn sell_wbnb(
        state: &LiquidfiState,
        amount: u128,
    ) -> Result<GetAmountOutResult, SimulationError> {
        state.get_amount_out(big(amount), &wbnb(), &usdt())
    }

    fn filled(result: &GetAmountOutResult) -> &LiquidfiState {
        result
            .new_state
            .as_any()
            .downcast_ref::<LiquidfiState>()
            .unwrap()
    }

    /// Selling WBNB walks its samples: 1 WBNB for 600 USDT, 2 for 1,190.
    #[test]
    fn a_first_swap_pays_the_samples_and_the_chains_gas() {
        let result = sell_wbnb(&usdt_wbnb_state(), ONE).unwrap();

        assert_eq!(result.amount, big(600 * ONE));
        assert_eq!(result.gas, BigUint::from(BSC_GAS));
    }

    /// A direction sampled with a voucher charges the swap the voucher's check too.
    #[test]
    fn a_vouchered_direction_charges_the_vouchers_gas() {
        let state = usdt_wbnb_state()
            .with_vouchers(PerDirection { base_to_quote: false, quote_to_base: true });

        assert_eq!(sell_wbnb(&state, ONE).unwrap().gas, BigUint::from(210_000u32));
        let buy = state
            .get_amount_out(big(600 * ONE), &usdt(), &wbnb())
            .unwrap();
        assert_eq!(buy.gas, BigUint::from(BSC_GAS));
    }

    /// Between two samples the output is interpolated: 1.5 WBNB buys 600 + 297.5 USDT.
    #[test]
    fn a_swap_between_samples_is_interpolated() {
        let result = sell_wbnb(&usdt_wbnb_state(), 3 * ONE / 2).unwrap();

        assert_eq!(result.amount, big(8_975 * ONE / 10));
    }

    #[test]
    fn a_swap_past_the_last_sample_is_refused() {
        let error = sell_wbnb(&usdt_wbnb_state(), 3 * ONE + 1).unwrap_err();

        assert!(matches!(error, SimulationError::InvalidInput(_, None)), "{error}");
    }

    #[test]
    fn a_swap_of_nothing_is_refused() {
        let error = sell_wbnb(&usdt_wbnb_state(), 0).unwrap_err();

        assert!(matches!(error, SimulationError::InvalidInput(_, None)), "{error}");
    }

    /// Two swaps on one direction pay what the one swap of their sum pays, and the second, merged
    /// into the first by the caller, costs no gas.
    #[test]
    fn a_continued_swap_pays_the_rest_of_one_merged_swap() {
        let state = usdt_wbnb_state();
        let first = sell_wbnb(&state, ONE).unwrap();
        let second = sell_wbnb(filled(&first), ONE).unwrap();
        let merged = sell_wbnb(&state, 2 * ONE).unwrap();

        assert_eq!(&first.amount + &second.amount, merged.amount);
        assert_eq!(second.gas, BigUint::ZERO);
        assert_eq!(
            filled(&second)
                .get_limits(wbnb().address, usdt().address)
                .unwrap(),
            (big(ONE), big(595 * ONE))
        );
    }

    #[test]
    fn a_filled_pair_refuses_the_opposite_direction() {
        let result = sell_wbnb(&usdt_wbnb_state(), ONE).unwrap();
        let state = filled(&result);

        let quote = state.get_amount_out(big(ONE), &usdt(), &wbnb());
        let limits = state.get_limits(usdt().address, wbnb().address);
        let price = state.spot_price(&wbnb(), &usdt());

        for error in [quote.unwrap_err(), limits.unwrap_err(), price.unwrap_err()] {
            assert!(matches!(error, SimulationError::RecoverableError(_)), "{error}");
        }
        assert_eq!(state.directions(), vec![(wbnb().address, usdt().address)]);
    }

    /// A hand-edited state whose fill pays more than its samples do is refused, not underflowed.
    #[test]
    fn a_fill_paying_more_than_its_samples_is_refused() {
        let mut state = usdt_wbnb_state();
        state.fill = Some(Fill {
            direction: SwapDirection::QuoteToBase,
            input: big(1),
            output: big(1_000 * ONE),
        });

        let error = sell_wbnb(&state, ONE).unwrap_err();

        assert!(matches!(error, SimulationError::FatalError(_)), "{error}");
    }

    /// WBNB is the quote token (its address sorts after USDT's), so selling it is `QuoteToBase`;
    /// the first segment sells 1 WBNB for 600 USDT, the second 2 more for 1,190.
    #[test]
    fn a_fill_moves_the_spot_price_to_the_segment_it_reached() {
        let state = usdt_wbnb_state();
        let before = state
            .spot_price(&usdt(), &wbnb())
            .unwrap();

        let result = sell_wbnb(&state, ONE).unwrap();
        let after = filled(&result)
            .spot_price(&usdt(), &wbnb())
            .unwrap();

        assert!((before - 1.0 / 600.0).abs() < 1e-15, "{before}");
        assert!((after - 1.0 / 595.0).abs() < 1e-15, "{after}");
    }

    #[test]
    fn an_empty_direction_neither_trades_nor_prices() {
        let mut state = usdt_wbnb_state();
        state.sell_quote = Ladder::default();

        assert_eq!(state.directions(), vec![(usdt().address, wbnb().address)]);
        let error = state
            .spot_price(&usdt(), &wbnb())
            .unwrap_err();
        assert!(matches!(error, SimulationError::InvalidInput(..)), "{error}");
        assert!(sell_wbnb(&state, ONE).is_err());
        assert_eq!(
            state
                .get_limits(wbnb().address, usdt().address)
                .unwrap(),
            (BigUint::ZERO, BigUint::ZERO)
        );
    }

    #[test]
    fn a_fill_of_the_whole_direction_uses_it_up() {
        let result = sell_wbnb(&usdt_wbnb_state(), 3 * ONE).unwrap();
        let state = filled(&result);

        assert_eq!(
            state
                .get_limits(wbnb().address, usdt().address)
                .unwrap(),
            (BigUint::ZERO, BigUint::ZERO)
        );
        assert_eq!(state.directions(), Vec::<(Bytes, Bytes)>::new());
        let error = sell_wbnb(state, 1).unwrap_err();
        assert!(matches!(error, SimulationError::InvalidInput(_, None)), "{error}");
    }

    #[test]
    fn a_state_survives_serialization_with_its_fill() {
        let result = sell_wbnb(&usdt_wbnb_state(), ONE).unwrap();
        let state = filled(&result);

        let json = serde_json::to_string(state).unwrap();
        let restored: LiquidfiState = serde_json::from_str(&json).unwrap();

        assert_eq!(&restored, state);
        assert!(usdt_wbnb_state().fill.is_none());
    }

    #[test]
    fn deltas_are_refused() {
        let mut state = usdt_wbnb_state();

        let result = state.delta_transition(
            ProtocolStateDelta::default(),
            &HashMap::new(),
            &Balances::default(),
        );

        assert!(result.is_err());
    }

    /// A small xorshift, so the sweep below is the same on every run.
    struct Random(u64);

    impl Random {
        fn below(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % bound
        }
    }

    /// Over random samples, in both directions and before and after a fill, the limit is exactly
    /// the edge of what the state quotes: the limit itself quotes its own output, and one unit
    /// more is refused.
    #[test]
    fn limits_are_the_edge_of_the_quotes_on_random_samples() {
        let mut random = Random(0x0011_d0f1);
        for _ in 0..500 {
            let mut side = || {
                let mut levels = Vec::new();
                let (mut input, mut output) = (0u128, 0u128);
                for _ in 0..random.below(18) {
                    input += u128::from(random.below(1_000_000) + 1);
                    output += u128::from(random.below(1_000_000) + 1);
                    levels.push((input, output));
                }
                ladder(&levels)
            };
            let mut state = usdt_wbnb_state();
            state.sell_base = side();
            state.sell_quote = side();
            for (token_in, token_out) in [(wbnb(), usdt()), (usdt(), wbnb())] {
                assert_limit_is_the_edge(&state, &token_in, &token_out);
                let (max_in, _) = state
                    .get_limits(token_in.address.clone(), token_out.address.clone())
                    .unwrap();
                let part = big(u128::from(random.below(1_000_000))) % (&max_in + 1u8);
                if let Ok(result) = state.get_amount_out(part, &token_in, &token_out) {
                    assert_limit_is_the_edge(filled(&result), &token_in, &token_out);
                }
            }
        }
    }

    fn assert_limit_is_the_edge(state: &LiquidfiState, token_in: &Token, token_out: &Token) {
        let (max_in, max_out) = state
            .get_limits(token_in.address.clone(), token_out.address.clone())
            .unwrap();
        if max_in.is_zero() {
            assert!(max_out.is_zero());
            assert!(state
                .get_amount_out(big(1), token_in, token_out)
                .is_err());
            return;
        }
        let at_limit = state
            .get_amount_out(max_in.clone(), token_in, token_out)
            .unwrap();
        assert_eq!(at_limit.amount, max_out, "{state:?}");
        assert!(state
            .get_amount_out(max_in + 1u8, token_in, token_out)
            .is_err());
    }
}
