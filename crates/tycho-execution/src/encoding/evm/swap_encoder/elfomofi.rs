use std::{collections::HashMap, str::FromStr};

use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{models::Chain, simulation::errors::SimulationError, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::{
        constants::{ELFOMOFI_PROTOCOL_SYSTEM, ROUTER_ETH_ADDRESS},
        utils::biguint_to_u256,
    },
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// The chains ElFomoFi's router is deployed on, all at one address.
pub(super) const ELFOMOFI_CHAINS: [Chain; 3] = [Chain::Base, Chain::Bsc, Chain::Robinhood];

/// Slippage applied to the re-quoted output when the swap names no floor rule.
const DEFAULT_SLIPPAGE_BPS: u32 = 50;

const BPS_DENOMINATOR: u32 = 10_000;

/// An ElFomoFi swap's `user_data`, as JSON with amounts as decimal strings, e.g.
/// `{"min_amount_out":"1250000000","max_amount_in":"1100000000000000000"}`. Missing or empty
/// `user_data` is a `slippage_bps` of 50 with no `max_amount_in`.
///
/// The venue fills an input past its book at the book's last output and keeps the whole input.
/// So every swap carries a floor, priced for `estimated_amount_in`, and an input limit, above
/// which the executor reverts.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "UserDataJson", into = "UserDataJson")]
pub struct ElfomofiUserData {
    /// How the minimum output is set.
    pub floor: ElfomofiFloor,
    /// The most input the swap may receive. The encoder writes, in order of precedence:
    /// - this value, which must be at least `estimated_amount_in` and, when the swap carries its
    ///   `protocol_state`, at most the input limit that state's `get_limits` reports;
    /// - otherwise that input limit;
    /// - otherwise, for a swap without a state, `estimated_amount_in`.
    ///
    /// Set it on a swap that may receive more than its estimate, as a later hop of a route or a
    /// split's remainder leg does whenever an earlier hop pays more than estimated. Input above
    /// the estimate is held only to the floor priced for the estimate, so set it near the input
    /// you expect rather than at the book's limit.
    pub max_amount_in: Option<BigUint>,
}

/// How the minimum output of an ElFomoFi swap is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElfomofiFloor {
    /// Re-quote `estimated_amount_in` on the swap's `protocol_state` and allow this many basis
    /// points below it. Below 10,000. Needs the state, which a serialized swap does not carry.
    SlippageBps(u32),
    /// This output. Must be positive and, when the swap carries its `protocol_state`, no more than
    /// the state quotes.
    MinAmountOut(BigUint),
}

impl Default for ElfomofiFloor {
    fn default() -> Self {
        Self::SlippageBps(DEFAULT_SLIPPAGE_BPS)
    }
}

/// The JSON form of [`ElfomofiUserData`].
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDataJson {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slippage_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min_amount_out: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_amount_in: Option<String>,
}

impl TryFrom<UserDataJson> for ElfomofiUserData {
    type Error = String;

    fn try_from(json: UserDataJson) -> Result<Self, Self::Error> {
        let floor = match (json.slippage_bps, json.min_amount_out) {
            (Some(_), Some(_)) => {
                return Err("names both slippage_bps and min_amount_out".to_string())
            }
            (Some(bps), None) if bps >= BPS_DENOMINATOR => {
                return Err(format!("slippage_bps {bps} must be below {BPS_DENOMINATOR}"))
            }
            (Some(bps), None) => ElfomofiFloor::SlippageBps(bps),
            (None, Some(amount)) => {
                let amount = decimal("min_amount_out", &amount)?;
                if amount == BigUint::ZERO {
                    return Err("min_amount_out must be positive".to_string());
                }
                ElfomofiFloor::MinAmountOut(amount)
            }
            (None, None) => ElfomofiFloor::default(),
        };
        let max_amount_in = json
            .max_amount_in
            .map(|amount| decimal("max_amount_in", &amount))
            .transpose()?;
        Ok(Self { floor, max_amount_in })
    }
}

impl From<ElfomofiUserData> for UserDataJson {
    fn from(user_data: ElfomofiUserData) -> Self {
        let (slippage_bps, min_amount_out) = match user_data.floor {
            ElfomofiFloor::SlippageBps(bps) => (Some(bps), None),
            ElfomofiFloor::MinAmountOut(amount) => (None, Some(amount.to_string())),
        };
        Self {
            slippage_bps,
            min_amount_out,
            max_amount_in: user_data
                .max_amount_in
                .map(|amount| amount.to_string()),
        }
    }
}

/// `value` read as a decimal amount named `name`.
fn decimal(name: &str, value: &str) -> Result<BigUint, String> {
    BigUint::from_str(value).map_err(|e| format!("{name} {value:?} is not a decimal amount: {e}"))
}

/// Encodes an ElFomoFi swap as tokenIn (20 bytes), tokenOut (20), the reference input (32), the
/// minimum output for it (32) and the input limit (32), matching `ElfomofiExecutor`. The input
/// limit is chosen as [`ElfomofiUserData::max_amount_in`] describes.
#[derive(Clone)]
pub struct ElfomofiSwapEncoder {
    executor_address: Bytes,
    chain: Chain,
}

impl SwapEncoder for ElfomofiSwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if !ELFOMOFI_CHAINS.contains(&chain) {
            return Err(EncodingError::FatalError(format!(
                "ElFomoFi swaps are not supported on {chain}"
            )));
        }
        Ok(Self { executor_address, chain })
    }

    fn encode_swap(
        &self,
        swap: &Swap,
        _context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        encode_book_swap(swap, self.chain, ELFOMOFI_PROTOCOL_SYSTEM, user_data(swap)?)
    }

    fn executor_address(&self) -> &Bytes {
        &self.executor_address
    }

    fn clone_box(&self) -> Box<dyn SwapEncoder> {
        Box::new(self.clone())
    }
}

/// tokenIn (20) + tokenOut (20) + referenceIn (32) + referenceMinOut (32) + maxAmountIn (32).
const BOOK_SWAP_LEN: usize = 136;

/// The swap's tokens, the reference input, the minimum output for it and the input limit:
/// `ElfomofiExecutor`'s data, and the start of `ElfomofiFallbackExecutor`'s. The swap's component
/// must belong to `protocol_system` on `chain`.
pub(super) fn encode_book_swap(
    swap: &Swap,
    chain: Chain,
    protocol_system: &str,
    user_data: ElfomofiUserData,
) -> Result<Vec<u8>, EncodingError> {
    check_swap(swap, chain, protocol_system)?;
    let reference_in = swap
        .estimated_amount_in()
        .clone()
        .filter(|amount| *amount > BigUint::ZERO)
        .ok_or_else(|| invalid(swap, "needs a positive estimated_amount_in to price its floor"))?;
    // The limit first: the state refuses to quote an input past its book, and the limit check
    // says so by name.
    let max_amount_in = max_amount_in(swap, user_data.max_amount_in, &reference_in)?;
    let floor = floor(swap, user_data.floor, &reference_in)?;

    let mut data = Vec::with_capacity(BOOK_SWAP_LEN);
    data.extend_from_slice(&swap.token_in().address);
    data.extend_from_slice(&swap.token_out().address);
    data.extend_from_slice(&word(swap, "estimated_amount_in", &reference_in)?);
    data.extend_from_slice(&word(swap, "min_amount_out", &floor)?);
    data.extend_from_slice(&word(swap, "max_amount_in", &max_amount_in)?);
    Ok(data)
}

/// Refuses a swap the executor or the venue would revert, or one priced on another venue.
fn check_swap(swap: &Swap, chain: Chain, protocol_system: &str) -> Result<(), EncodingError> {
    let component = swap.component();
    if component.protocol_system != protocol_system {
        return Err(invalid(
            swap,
            format!("belongs to {}, not {protocol_system}", component.protocol_system),
        ));
    }
    if component.chain != chain {
        return Err(invalid(swap, format!("is on {}, not {chain}", component.chain)));
    }
    let (token_in, token_out) = (&swap.token_in().address, &swap.token_out().address);
    if token_in == token_out {
        return Err(invalid(swap, format!("swaps {token_in} for itself")));
    }
    for token in [token_in, token_out] {
        if token.len() != 20 || token.iter().all(|byte| *byte == 0) || *token == *ROUTER_ETH_ADDRESS
        {
            return Err(invalid(swap, format!("trades {token}, which is not an ERC20")));
        }
        if !component.tokens.contains(token) {
            return Err(invalid(swap, format!("does not trade {token}")));
        }
    }
    Ok(())
}

/// The swap's `user_data`; the default for missing or empty `user_data`.
fn user_data(swap: &Swap) -> Result<ElfomofiUserData, EncodingError> {
    let Some(bytes) = swap
        .user_data()
        .as_ref()
        .filter(|bytes| !bytes.is_empty())
    else {
        return Ok(ElfomofiUserData::default());
    };
    serde_json::from_slice(bytes)
        .map_err(|e| invalid(swap, format!("user_data is not valid ElFomoFi user_data: {e}")))
}

/// The minimum output for `reference_in`, by the swap's floor rule.
fn floor(
    swap: &Swap,
    floor_rule: ElfomofiFloor,
    reference_in: &BigUint,
) -> Result<BigUint, EncodingError> {
    match floor_rule {
        ElfomofiFloor::SlippageBps(bps) => {
            let quote = quote(swap, reference_in)?.ok_or_else(|| {
                invalid(
                    swap,
                    "carries no protocol_state to re-quote for slippage_bps; pass \
                     {\"min_amount_out\":\"…\"} in user_data instead",
                )
            })?;
            let kept = BigUint::from(BPS_DENOMINATOR - bps);
            let denominator = BigUint::from(BPS_DENOMINATOR);
            Ok((quote * kept + &denominator - 1u8) / denominator)
        }
        ElfomofiFloor::MinAmountOut(floor) => {
            if let Some(quote) = quote(swap, reference_in)? {
                if floor > quote {
                    return Err(invalid(
                        swap,
                        format!("min_amount_out {floor} is above the book's quote {quote}"),
                    ));
                }
            }
            Ok(floor)
        }
    }
}

/// The input limit, chosen as [`ElfomofiUserData::max_amount_in`] describes from `requested`.
/// Fails when `reference_in` or `requested` is past the state's limit, or `requested` is below
/// `reference_in`.
fn max_amount_in(
    swap: &Swap,
    requested: Option<BigUint>,
    reference_in: &BigUint,
) -> Result<BigUint, EncodingError> {
    let book_limit = match swap.protocol_state() {
        Some(state) => {
            let (book_limit, _) = state
                .get_limits(swap.token_in().address.clone(), swap.token_out().address.clone())
                .map_err(|e| state_error(swap, "cannot read the book's limits", e))?;
            if *reference_in > book_limit {
                return Err(invalid(
                    swap,
                    format!(
                        "estimated_amount_in {reference_in} is past the book's limit {book_limit}"
                    ),
                ));
            }
            Some(book_limit)
        }
        None => None,
    };
    let Some(requested) = requested else {
        return Ok(book_limit.unwrap_or_else(|| reference_in.clone()));
    };
    if requested < *reference_in {
        return Err(invalid(
            swap,
            format!("max_amount_in {requested} is below estimated_amount_in {reference_in}"),
        ));
    }
    if let Some(book_limit) = book_limit {
        if requested > book_limit {
            return Err(invalid(
                swap,
                format!("max_amount_in {requested} is past the book's limit {book_limit}"),
            ));
        }
    }
    Ok(requested)
}

/// `value` as a 32-byte big-endian word; fails when it does not fit in 256 bits.
fn word(swap: &Swap, name: &str, value: &BigUint) -> Result<[u8; 32], EncodingError> {
    if value.bits() > 256 {
        return Err(invalid(swap, format!("{name} {value} does not fit in 256 bits")));
    }
    Ok(biguint_to_u256(value).to_be_bytes::<32>())
}

/// What the swap's `protocol_state` pays for `amount_in`; `None` without a state.
fn quote(swap: &Swap, amount_in: &BigUint) -> Result<Option<BigUint>, EncodingError> {
    let Some(state) = swap.protocol_state() else {
        return Ok(None);
    };
    let result = state
        .get_amount_out(amount_in.clone(), swap.token_in(), swap.token_out())
        .map_err(|e| state_error(swap, format!("cannot quote {amount_in}"), e))?;
    Ok(Some(result.amount))
}

fn component_prefix(swap: &Swap) -> String {
    format!("ElFomoFi swap on component {}", swap.component().id)
}

fn invalid(swap: &Swap, reason: impl std::fmt::Display) -> EncodingError {
    EncodingError::InvalidInput(format!("{} {reason}", component_prefix(swap)))
}

/// `error` from the swap's state, with what the encoder was doing, keeping its variant: a
/// recoverable state error (a book refusing the other direction after a fill) stays recoverable.
fn state_error(
    swap: &Swap,
    doing: impl std::fmt::Display,
    error: SimulationError,
) -> EncodingError {
    let context = |message: String| format!("{} {doing}: {message}", component_prefix(swap));
    match EncodingError::from(error) {
        EncodingError::InvalidInput(message) => EncodingError::InvalidInput(context(message)),
        EncodingError::FatalError(message) => EncodingError::FatalError(context(message)),
        EncodingError::RecoverableError(message) => {
            EncodingError::RecoverableError(context(message))
        }
        EncodingError::NotImplementedError(message) => {
            EncodingError::NotImplementedError(context(message))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rstest::rstest;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{
        evm::{testing_utils::MockRFQState, utils::write_calldata_to_file},
        models::default_token,
    };

    const WETH: &str = "0x4200000000000000000000000000000000000006";
    const USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
    const OTHER: &str = "0x3333333333333333333333333333333333333333";
    const ONE_WETH: u64 = 1_000_000_000_000_000_000;
    /// What the mock book pays for one WETH: 3,000 USDC.
    const QUOTE: u64 = 3_000_000_000;
    /// The most WETH the mock book takes.
    const BOOK_LIMIT: u64 = 2 * ONE_WETH;

    fn component() -> ProtocolComponent {
        ProtocolComponent {
            id: "elfomofi-weth-usdc".to_string(),
            protocol_system: ELFOMOFI_PROTOCOL_SYSTEM.to_string(),
            chain: Chain::Base,
            tokens: vec![Bytes::from(WETH), Bytes::from(USDC)],
            ..Default::default()
        }
    }

    fn swap(component: ProtocolComponent, token_in: &str, token_out: &str) -> Swap {
        Swap::new(
            component,
            default_token(Bytes::from(token_in)),
            default_token(Bytes::from(token_out)),
            BigUint::ZERO,
        )
        .with_estimated_amount_in(BigUint::from(ONE_WETH))
        .with_protocol_state(Arc::new(book(Some(BigUint::from(QUOTE)))))
    }

    fn book(level_amount_out: Option<BigUint>) -> MockRFQState {
        MockRFQState {
            level_amount_out,
            limits: Some((BigUint::from(BOOK_LIMIT), BigUint::from(2 * QUOTE))),
            ..Default::default()
        }
    }

    fn stateless_swap(estimated_amount_in: BigUint) -> Swap {
        Swap::new(
            component(),
            default_token(Bytes::from(WETH)),
            default_token(Bytes::from(USDC)),
            BigUint::ZERO,
        )
        .with_estimated_amount_in(estimated_amount_in)
    }

    fn floor_only(floor: ElfomofiFloor) -> ElfomofiUserData {
        ElfomofiUserData { floor, max_amount_in: None }
    }

    fn min_amount_out(amount: u64) -> ElfomofiUserData {
        floor_only(ElfomofiFloor::MinAmountOut(BigUint::from(amount)))
    }

    fn slippage(bps: u32) -> ElfomofiUserData {
        floor_only(ElfomofiFloor::SlippageBps(bps))
    }

    fn capped(user_data: ElfomofiUserData, max_amount_in: u64) -> ElfomofiUserData {
        ElfomofiUserData { max_amount_in: Some(BigUint::from(max_amount_in)), ..user_data }
    }

    fn weth_for_usdc() -> Swap {
        swap(component(), WETH, USDC)
    }

    fn with_user_data(swap: Swap, user_data: &ElfomofiUserData) -> Swap {
        swap.with_user_data(Bytes::from(serde_json::to_vec(user_data).unwrap()))
    }

    fn encode(swap: &Swap) -> Result<Vec<u8>, EncodingError> {
        let context = EncodingContext {
            router_address: None,
            group_token_in: swap.token_in().address.clone(),
            group_token_out: swap.token_out().address.clone(),
            origin: None,
        };
        ElfomofiSwapEncoder::new(Bytes::zero(20), Chain::Base, None)?.encode_swap(swap, &context)
    }

    fn reason(result: Result<Vec<u8>, EncodingError>) -> String {
        let error = result.unwrap_err();
        assert!(matches!(error, EncodingError::InvalidInput(_)), "{error}");
        error.to_string()
    }

    /// The default floor is the quote less 50 bps, rounded up: 3,000 USDC less 15 is 2,985
    /// (0xb1eb7c40). One WETH is 0x0de0b6b3a7640000, and the book's limit of two WETH
    /// 0x1bc16d674ec80000.
    #[test]
    fn test_encode_elfomofi_default_slippage() {
        let encoded = encode(&weth_for_usdc()).unwrap();
        write_calldata_to_file("test_encode_elfomofi", &hex::encode(&encoded));

        assert_eq!(
            hex::encode(&encoded),
            String::from("4200000000000000000000000000000000000006") +
                "833589fcd6edb6e08f4c7c32d4f71b54bda02913" +
                "0000000000000000000000000000000000000000000000000de0b6b3a7640000" +
                "00000000000000000000000000000000000000000000000000000000b1eb7c40" +
                "0000000000000000000000000000000000000000000000001bc16d674ec80000"
        );
    }

    /// Empty `user_data` is no rule, as missing `user_data` is.
    #[test]
    fn test_encode_elfomofi_empty_user_data_takes_the_default() {
        let swap = weth_for_usdc().with_user_data(Bytes::new());

        assert_eq!(encode(&swap).unwrap(), encode(&weth_for_usdc()).unwrap());
    }

    /// 100 bps off 3,000 USDC is 2,970 (0xb1069a80).
    #[test]
    fn test_encode_elfomofi_slippage_from_user_data() {
        let swap = with_user_data(weth_for_usdc(), &slippage(100));

        let encoded = encode(&swap).unwrap();

        assert_eq!(hex::encode(&encoded[72..104]), format!("{:064x}", 2_970_000_000u64));
    }

    /// A quote of 1 wei less 1 bp rounds up to 1, never to a floor of 0.
    #[test]
    fn test_encode_elfomofi_slippage_rounds_up() {
        let swap = with_user_data(weth_for_usdc(), &slippage(1))
            .with_protocol_state(Arc::new(book(Some(BigUint::from(1u8)))));

        let encoded = encode(&swap).unwrap();

        assert_eq!(hex::encode(&encoded[72..104]), format!("{:064x}", 1));
    }

    #[test]
    fn test_encode_elfomofi_min_amount_out() {
        let swap = with_user_data(weth_for_usdc(), &min_amount_out(2_900_000_000));

        let encoded = encode(&swap).unwrap();

        assert_eq!(hex::encode(&encoded[72..104]), format!("{:064x}", 2_900_000_000u64));
    }

    /// A serialized swap loses its state, so `min_amount_out` is its only rule, and without
    /// `max_amount_in` nothing says the book takes more than `estimated_amount_in`, which becomes
    /// the limit.
    #[test]
    fn test_encode_elfomofi_min_amount_out_without_state() {
        let swap = stateless_swap(BigUint::from(ONE_WETH));
        let ruled = with_user_data(swap.clone(), &min_amount_out(2_900_000_000));

        let encoded = encode(&ruled).unwrap();

        assert_eq!(hex::encode(&encoded[104..]), format!("{ONE_WETH:064x}"));
        assert!(reason(encode(&swap)).contains("min_amount_out"));
    }

    /// A swap without a state takes the `max_amount_in` it names, so it fills an input above its
    /// estimate.
    #[test]
    fn test_encode_elfomofi_max_amount_in_without_state() {
        let swap = with_user_data(
            stateless_swap(BigUint::from(ONE_WETH)),
            &capped(min_amount_out(2_900_000_000), 3 * ONE_WETH),
        );

        let encoded = encode(&swap).unwrap();

        assert_eq!(hex::encode(&encoded[40..72]), format!("{ONE_WETH:064x}"));
        assert_eq!(hex::encode(&encoded[104..]), format!("{:064x}", 3 * ONE_WETH));
    }

    /// With a state, `max_amount_in` may lower the book's limit, down to the estimate.
    #[rstest]
    #[case::below_the_book(ONE_WETH + 1)]
    #[case::at_the_estimate(ONE_WETH)]
    #[case::at_the_book(BOOK_LIMIT)]
    fn test_encode_elfomofi_max_amount_in_with_state(#[case] max_amount_in: u64) {
        let swap = with_user_data(weth_for_usdc(), &capped(slippage(50), max_amount_in));

        let encoded = encode(&swap).unwrap();

        assert_eq!(hex::encode(&encoded[104..]), format!("{max_amount_in:064x}"));
    }

    #[rstest]
    #[case::below_the_estimate(
        stateless_swap(BigUint::from(ONE_WETH)),
        capped(min_amount_out(2_900_000_000), ONE_WETH - 1),
        "max_amount_in 999999999999999999 is below estimated_amount_in 1000000000000000000"
    )]
    #[case::past_the_book(
        weth_for_usdc(),
        capped(slippage(50), BOOK_LIMIT + 1),
        "max_amount_in 2000000000000000001 is past the book's limit 2000000000000000000"
    )]
    fn test_encode_elfomofi_refuses_max_amount_in(
        #[case] swap: Swap,
        #[case] user_data: ElfomofiUserData,
        #[case] expected: &str,
    ) {
        let reason = reason(encode(&with_user_data(swap, &user_data)));

        assert!(reason.contains(expected), "{reason}");
    }

    /// The limit is checked before the floor is quoted: a real book refuses to quote an input past
    /// its end, which the mock without a level stands in for, and the error names the limit.
    #[rstest]
    #[case::quotable(Some(BigUint::from(QUOTE)))]
    #[case::refuses_to_quote(None)]
    fn test_encode_elfomofi_refuses_estimate_past_the_book(#[case] level: Option<BigUint>) {
        let swap = weth_for_usdc()
            .with_protocol_state(Arc::new(book(level)))
            .with_estimated_amount_in(BigUint::from(BOOK_LIMIT + 1));

        assert!(reason(encode(&swap)).contains("past the book's limit 2000000000000000000"));
    }

    #[test]
    fn test_encode_elfomofi_refuses_unreadable_limits() {
        let swap = weth_for_usdc().with_protocol_state(Arc::new(MockRFQState {
            level_amount_out: Some(BigUint::from(QUOTE)),
            ..Default::default()
        }));

        // The mock fails with a fatal error, and the encoder keeps its variant.
        let error = encode(&swap).unwrap_err();
        assert!(matches!(&error, EncodingError::FatalError(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("cannot read the book's limits"),
            "{error}"
        );
    }

    #[test]
    fn test_encode_elfomofi_refuses_unquotable_swap() {
        let swap = weth_for_usdc().with_protocol_state(Arc::new(book(None)));

        let error = encode(&swap).unwrap_err();
        assert!(matches!(&error, EncodingError::FatalError(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("cannot quote 1000000000000000000"),
            "{error}"
        );
    }

    #[test]
    fn test_encode_elfomofi_refuses_an_estimate_past_256_bits() {
        let swap = with_user_data(
            stateless_swap(BigUint::from(1u8) << 256u32),
            &min_amount_out(2_900_000_000),
        );

        assert!(reason(encode(&swap)).contains("estimated_amount_in"));
        assert!(reason(encode(&swap)).contains("does not fit in 256 bits"));
    }

    #[rstest]
    #[test]
    fn test_encode_elfomofi_refuses_floor_above_the_quote() {
        let swap = with_user_data(weth_for_usdc(), &min_amount_out(QUOTE + 1));

        let reason = reason(encode(&swap));

        assert!(reason.contains("above the book's quote"), "{reason}");
        assert!(reason.contains("elfomofi-weth-usdc"), "{reason}");
    }

    #[rstest]
    #[case::unknown_field(br#"{"floor":1}"#, "unknown field `floor`")]
    #[case::not_a_number(
        br#"{"min_amount_out":"lots"}"#,
        "min_amount_out \"lots\" is not a decimal"
    )]
    #[case::not_a_string(br#"{"min_amount_out":5}"#, "invalid type")]
    #[case::max_not_a_number(
        br#"{"max_amount_in":"1e18"}"#,
        "max_amount_in \"1e18\" is not a decimal"
    )]
    #[case::two_floors(
        br#"{"slippage_bps":30,"min_amount_out":"5"}"#,
        "names both slippage_bps and min_amount_out"
    )]
    #[case::zero_floor(br#"{"min_amount_out":"0"}"#, "min_amount_out must be positive")]
    #[case::whole_slippage(br#"{"slippage_bps":10000}"#, "slippage_bps 10000 must be below 10000")]
    fn test_encode_elfomofi_refuses_invalid_user_data(
        #[case] user_data: &[u8],
        #[case] expected: &str,
    ) {
        let swap = weth_for_usdc().with_user_data(Bytes::from(user_data.to_vec()));

        let reason = reason(encode(&swap));

        assert!(reason.contains("not valid ElFomoFi user_data"), "{reason}");
        assert!(reason.contains(expected), "{reason}");
        assert_eq!(reason.matches("ElFomoFi").count(), 2, "{reason}");
    }

    #[test]
    fn test_encode_elfomofi_needs_estimated_amount_in() {
        let swap = Swap::new(
            component(),
            default_token(Bytes::from(WETH)),
            default_token(Bytes::from(USDC)),
            BigUint::ZERO,
        );

        assert!(reason(encode(&swap)).contains("estimated_amount_in"));
    }

    #[rstest]
    #[case::other_protocol(ProtocolComponent { protocol_system: "baibai".into(), ..component() }, WETH, USDC, "belongs to baibai")]
    #[case::other_chain(ProtocolComponent { chain: Chain::Bsc, ..component() }, WETH, USDC, "is on bsc")]
    #[case::token_outside_the_pair(component(), WETH, OTHER, "does not trade")]
    #[case::same_token(component(), WETH, WETH, "for itself")]
    #[case::zero_address(
        component(),
        "0x0000000000000000000000000000000000000000",
        USDC,
        "not an ERC20"
    )]
    #[case::router_eth_marker(
        component(),
        "0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE",
        USDC,
        "not an ERC20"
    )]
    #[case::not_an_address(component(), "0x4200", USDC, "not an ERC20")]
    fn test_encode_elfomofi_refuses_swap(
        #[case] component: ProtocolComponent,
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] expected: &str,
    ) {
        let reason = reason(encode(&swap(component, token_in, token_out)));

        assert!(reason.contains(expected), "{reason}");
    }

    #[test]
    fn test_elfomofi_encoder_refuses_other_chains() {
        assert!(ElfomofiSwapEncoder::new(Bytes::zero(20), Chain::Ethereum, None).is_err());
    }

    #[rstest]
    #[case::slippage(slippage(30), r#"{"slippage_bps":30}"#)]
    #[case::min_amount_out(min_amount_out(5), r#"{"min_amount_out":"5"}"#)]
    #[case::capped(capped(min_amount_out(5), 7), r#"{"min_amount_out":"5","max_amount_in":"7"}"#)]
    fn test_elfomofi_user_data_json_shape(#[case] user_data: ElfomofiUserData, #[case] json: &str) {
        assert_eq!(serde_json::to_string(&user_data).unwrap(), json);
        assert_eq!(serde_json::from_str::<ElfomofiUserData>(json).unwrap(), user_data);
    }

    /// A JSON object without a floor rule takes the default one.
    #[rstest]
    #[case::empty("{}", ElfomofiUserData::default())]
    #[case::cap_only(r#"{"max_amount_in":"7"}"#, capped(slippage(DEFAULT_SLIPPAGE_BPS), 7))]
    fn test_elfomofi_user_data_default_floor(
        #[case] json: &str,
        #[case] expected: ElfomofiUserData,
    ) {
        assert_eq!(serde_json::from_str::<ElfomofiUserData>(json).unwrap(), expected);
    }

    /// The encoder serves exactly the chains `executor_deployments.json` deploys
    /// `ElfomofiExecutor` on.
    #[test]
    fn test_elfomofi_chains_match_executor_deployments() {
        let deployments: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/executor_deployments.json"))
                .unwrap();
        let mut deployed = Vec::new();
        for (chain, executors) in deployments.as_object().unwrap() {
            if executors
                .get(ELFOMOFI_PROTOCOL_SYSTEM)
                .is_some()
            {
                deployed.push(Chain::from_str(chain).unwrap());
            }
        }
        deployed.sort_by_key(|chain| chain.to_string());
        let mut chains = ELFOMOFI_CHAINS.to_vec();
        chains.sort_by_key(|chain| chain.to_string());

        assert_eq!(deployed, chains);
    }
}
