use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

use alloy::{
    primitives::{Address, U256},
    sol_types::SolValue,
};
use tracing::{debug, warn};
use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::constants::{
        LIQUIDFI_PROTOCOL_SYSTEM, LIQUIDFI_VOUCHER_ATTRIBUTE_PREFIX, ROUTER_ETH_ADDRESS,
    },
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

alloy::sol! {
    /// A LiquidFi discount voucher, the first half of its `pricingData`.
    struct DiscountVoucher {
        address caller;
        address origin;
        address fromToken;
        address toToken;
        uint256 discountMillibps;
        uint256 nonce;
        uint256 deadline;
    }
}

/// The seconds a voucher must have left for a swap to carry it: the transaction has to land
/// before the deadline for the discount to apply. Half the margin the feed keeps before it stops
/// quoting with a voucher (30 s), so a route priced from a fresh snapshot still carries one.
const VOUCHER_MIN_REMAINING_SECS: u64 = 15;

/// The chains LiquidFi's entry is deployed on, at one address.
const LIQUIDFI_CHAINS: [Chain; 2] = [Chain::Base, Chain::Bsc];

/// Encodes a LiquidFi swap as tokenIn (20 bytes) and tokenOut (20), followed by a discount
/// voucher's `pricingData` when the component carries a usable one for the swap's direction,
/// matching `LiquidfiExecutor`, which forwards those bytes as the entry's `data`.
///
/// The feed puts a voucher in the component's static attributes (under
/// [`LIQUIDFI_VOUCHER_ATTRIBUTE_PREFIX`] and the sold token) when its quotes for that direction
/// include the discount. The encoder sends it only when the venue would accept it from this
/// router: reusable (no origin, nonce zero), issued to the router that calls the entry, for this
/// direction, and with at least [`VOUCHER_MIN_REMAINING_SECS`] left. Otherwise the swap goes
/// without one, at the standard price, at most the discount below the quote; a voucher that does
/// not fit this router or the feed's checks is logged as a warning, since every such swap then
/// fills short of its quote. `LiquidfiExecutor` also falls back to the standard price when the
/// venue refuses a voucher it was sent.
///
/// The swap carries no minimum of its own: the venue reverts a swap past its capacity rather than
/// filling part of it, and the route's `min_amount_out` is the price check.
#[derive(Clone)]
pub struct LiquidfiSwapEncoder {
    executor_address: Bytes,
    chain: Chain,
}

impl SwapEncoder for LiquidfiSwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if !LIQUIDFI_CHAINS.contains(&chain) {
            return Err(EncodingError::FatalError(format!(
                "LiquidFi swaps are not supported on {chain}"
            )));
        }
        Ok(Self { executor_address, chain })
    }

    /// Refuses a swap the venue would revert, or one priced on another venue: the component must
    /// belong to LiquidFi on this encoder's chain and trade both tokens, which must be ERC20s.
    fn encode_swap(
        &self,
        swap: &Swap,
        encoding_context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let component = swap.component();
        if component.protocol_system != LIQUIDFI_PROTOCOL_SYSTEM {
            return Err(invalid(
                swap,
                format!("belongs to {}, not {LIQUIDFI_PROTOCOL_SYSTEM}", component.protocol_system),
            ));
        }
        if component.chain != self.chain {
            return Err(invalid(swap, format!("is on {}, not {}", component.chain, self.chain)));
        }
        let (token_in, token_out) = (&swap.token_in().address, &swap.token_out().address);
        if token_in == token_out {
            return Err(invalid(swap, format!("swaps {token_in} for itself")));
        }
        for token in [token_in, token_out] {
            if token.len() != 20 {
                return Err(invalid(
                    swap,
                    format!("trades {token}, which is not a 20-byte address"),
                ));
            }
            if token.iter().all(|byte| *byte == 0) || *token == *ROUTER_ETH_ADDRESS {
                return Err(invalid(swap, format!("trades {token}, which is not an ERC20")));
            }
            if !component.tokens.contains(token) {
                return Err(invalid(swap, format!("does not trade {token}")));
            }
        }
        let mut data = Vec::with_capacity(40);
        data.extend_from_slice(token_in);
        data.extend_from_slice(token_out);
        let key = format!("{LIQUIDFI_VOUCHER_ATTRIBUTE_PREFIX}{token_in}");
        if let Some(voucher) = component.static_attributes.get(&key) {
            match voucher_deadline(voucher, swap, encoding_context) {
                Err(reason) => warn!(
                    component = %component.id,
                    reason,
                    "LiquidFi voucher does not fit this swap; it fills without the discount its quote included"
                ),
                Ok(deadline) => match unix_now() {
                    Some(now) if deadline >= U256::from(now + VOUCHER_MIN_REMAINING_SECS) => {
                        data.extend_from_slice(voucher);
                    }
                    Some(_) => debug!(
                        component = %component.id,
                        %deadline,
                        "LiquidFi voucher expires too soon; sending the swap without it"
                    ),
                    None => warn!(
                        component = %component.id,
                        "the system clock reads before 1970; sending the LiquidFi swap without its voucher"
                    ),
                },
            }
        }
        Ok(data)
    }

    fn executor_address(&self) -> &Bytes {
        &self.executor_address
    }

    fn clone_box(&self) -> Box<dyn SwapEncoder> {
        Box::new(self.clone())
    }
}

/// Seconds since the epoch; `None` when the clock reads earlier.
fn unix_now() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs())
}

/// The deadline of `pricing_data` when the venue accepts it for `swap` through the router of
/// `context`, or why it does not. The feed publishes only vouchers that pass these checks, so a
/// failure means the feed and this encoder disagree (another router, a format change).
fn voucher_deadline(
    pricing_data: &Bytes,
    swap: &Swap,
    context: &EncodingContext,
) -> Result<U256, String> {
    let (voucher, _signature) =
        <(DiscountVoucher, alloy::primitives::Bytes)>::abi_decode_params(pricing_data)
            .map_err(|e| format!("the voucher does not decode: {e}"))?;
    if !voucher.nonce.is_zero() {
        return Err("the voucher is single-use".to_string());
    }
    if voucher.origin != Address::ZERO {
        return Err(format!("the voucher is bound to the transaction sender {}", voucher.origin));
    }
    let caller = context
        .router_address
        .as_ref()
        .ok_or("the router address is not known")?;
    if voucher.caller.as_slice() != caller.as_ref() {
        return Err(format!("the voucher is for caller {}, not {caller}", voucher.caller));
    }
    let matches = |bound: Address, token: &Bytes| {
        bound == Address::ZERO || bound.as_slice() == token.as_ref()
    };
    if !matches(voucher.fromToken, &swap.token_in().address) ||
        !matches(voucher.toToken, &swap.token_out().address)
    {
        return Err("the voucher is for another direction".to_string());
    }
    Ok(voucher.deadline)
}

fn invalid(swap: &Swap, reason: impl std::fmt::Display) -> EncodingError {
    EncodingError::InvalidInput(format!(
        "LiquidFi swap on component {} {reason}",
        swap.component().id
    ))
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{evm::utils::write_calldata_to_file, models::default_token};

    const USDT: &str = "0x55d398326f99059ff775485246999027b3197955";
    const WBNB: &str = "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c";
    const OTHER: &str = "0x3333333333333333333333333333333333333333";

    fn component() -> ProtocolComponent {
        ProtocolComponent {
            id: "liquidfi-usdt-wbnb".to_string(),
            protocol_system: LIQUIDFI_PROTOCOL_SYSTEM.to_string(),
            chain: Chain::Bsc,
            tokens: vec![Bytes::from(USDT), Bytes::from(WBNB)],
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
    }

    fn encode(swap: &Swap) -> Result<Vec<u8>, EncodingError> {
        let context = EncodingContext {
            router_address: None,
            group_token_in: swap.token_in().address.clone(),
            group_token_out: swap.token_out().address.clone(),
            origin: None,
        };
        LiquidfiSwapEncoder::new(Bytes::zero(20), Chain::Bsc, None)?.encode_swap(swap, &context)
    }

    fn reason(result: Result<Vec<u8>, EncodingError>) -> String {
        let error = result.unwrap_err();
        assert!(matches!(error, EncodingError::InvalidInput(_)), "{error}");
        error.to_string()
    }

    /// tokenIn then tokenOut, in either direction of the pair, with no voucher after them.
    #[rstest]
    #[case::sell_wbnb(
        WBNB,
        USDT,
        "bb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c55d398326f99059ff775485246999027b3197955",
        Some("test_encode_liquidfi")
    )]
    #[case::buy_wbnb(
        USDT,
        WBNB,
        "55d398326f99059ff775485246999027b3197955bb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c",
        None
    )]
    fn test_encode_liquidfi(
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] expected: &str,
        #[case] calldata_name: Option<&str>,
    ) {
        let encoded = encode(&swap(component(), token_in, token_out)).unwrap();

        assert_eq!(hex::encode(&encoded), expected);
        if let Some(name) = calldata_name {
            // `LiquidfiExecutorTest` decodes this swap data.
            write_calldata_to_file(name, &hex::encode(&encoded));
        }
    }

    /// The swap's estimate and `user_data` do not change the swap data.
    #[test]
    fn test_encode_liquidfi_ignores_estimate_and_user_data() {
        let plain = encode(&swap(component(), WBNB, USDT)).unwrap();
        let annotated = swap(component(), WBNB, USDT)
            .with_estimated_amount_in(BigUint::from(5u8))
            .with_user_data(Bytes::from(br#"{"min_amount_out":"1"}"#.to_vec()));

        assert_eq!(encode(&annotated).unwrap(), plain);
    }

    #[rstest]
    #[case::other_protocol(ProtocolComponent { protocol_system: "pamm:elfomofi".into(), ..component() }, WBNB, USDT, "belongs to pamm:elfomofi")]
    #[case::other_chain(ProtocolComponent { chain: Chain::Base, ..component() }, WBNB, USDT, "is on base")]
    #[case::token_outside_the_pair(component(), WBNB, OTHER, "does not trade")]
    #[case::same_token(component(), WBNB, WBNB, "for itself")]
    #[case::zero_address(
        component(),
        "0x0000000000000000000000000000000000000000",
        USDT,
        "not an ERC20"
    )]
    #[case::router_eth_marker(
        component(),
        "0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE",
        USDT,
        "not an ERC20"
    )]
    #[case::not_an_address(component(), "0x4200", USDT, "not a 20-byte address")]
    fn test_encode_liquidfi_refuses_swap(
        #[case] component: ProtocolComponent,
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] expected: &str,
    ) {
        let reason = reason(encode(&swap(component, token_in, token_out)));

        assert!(reason.contains(expected), "{reason}");
    }

    const ROUTER: &str = "0xee7ece626064bda1c6afdb8a281afe44eabd3242";

    /// A reusable voucher's `pricingData` for `caller` selling WBNB for USDT, with a dummy
    /// signature: the encoder checks the voucher's terms, the venue its signature.
    fn voucher(caller: &str, nonce: u64, deadline: u64) -> Bytes {
        voucher_from(caller, Address::ZERO, nonce, deadline)
    }

    fn voucher_from(caller: &str, origin: Address, nonce: u64, deadline: u64) -> Bytes {
        let voucher = DiscountVoucher {
            caller: Address::from_str(caller).unwrap(),
            origin,
            fromToken: Address::from_str(WBNB).unwrap(),
            toToken: Address::from_str(USDT).unwrap(),
            discountMillibps: U256::from(2_000u16),
            nonce: U256::from(nonce),
            deadline: U256::from(deadline),
        };
        let signature = alloy::primitives::Bytes::from(vec![7u8; 65]);
        Bytes::from((voucher, signature).abi_encode_params())
    }

    fn with_voucher(token_in: &str, pricing_data: Bytes) -> ProtocolComponent {
        let mut component = component();
        component.static_attributes.insert(
            format!("{LIQUIDFI_VOUCHER_ATTRIBUTE_PREFIX}{}", Bytes::from(token_in)),
            pricing_data,
        );
        component
    }

    fn encode_through(swap: &Swap, router: Option<&str>) -> Vec<u8> {
        let context = EncodingContext {
            router_address: router.map(Bytes::from),
            group_token_in: swap.token_in().address.clone(),
            group_token_out: swap.token_out().address.clone(),
            origin: None,
        };
        LiquidfiSwapEncoder::new(Bytes::zero(20), Chain::Bsc, None)
            .unwrap()
            .encode_swap(swap, &context)
            .unwrap()
    }

    fn later() -> u64 {
        unix_now().unwrap() + 100
    }

    /// A usable voucher for the swap's direction follows the tokens unchanged: WBNB, USDT, then
    /// the voucher (for the router, selling WBNB for USDT, 2000, nonce 0, deadline 4,000,000,000)
    /// and its signature.
    #[test]
    fn test_encode_liquidfi_appends_a_usable_voucher() {
        let selling_wbnb = swap(with_voucher(WBNB, voucher(ROUTER, 0, 4_000_000_000)), WBNB, USDT);

        let encoded = encode_through(&selling_wbnb, Some(ROUTER));

        assert_eq!(
            hex::encode(encoded),
            concat!(
                "bb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c",
                "55d398326f99059ff775485246999027b3197955",
                "000000000000000000000000ee7ece626064bda1c6afdb8a281afe44eabd32420000000000000000000000000000000000000000000000000000000000000000000000000000000000000000bb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c00000000000000000000000055d398326f99059ff775485246999027b319795500000000000000000000000000000000000000000000000000000000000007d0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ee6b280000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000000041070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070700000000000000000000000000000000000000000000000000000000000000"
            )
        );
    }

    /// A voucher the venue would refuse from this router is left out, and the swap trades at the
    /// standard price.
    #[rstest]
    #[case::another_caller(voucher(OTHER, 0, later()), Some(ROUTER))]
    #[case::single_use(voucher(ROUTER, 1, later()), Some(ROUTER))]
    #[case::bound_to_a_sender(
        voucher_from(ROUTER, Address::repeat_byte(9), 0, later()),
        Some(ROUTER)
    )]
    #[case::expiring(voucher(ROUTER, 0, unix_now().unwrap() + VOUCHER_MIN_REMAINING_SECS - 1), Some(ROUTER))]
    #[case::unknown_router(voucher(ROUTER, 0, later()), None)]
    #[case::not_a_voucher(Bytes::from(vec![1u8; 31]), Some(ROUTER))]
    fn test_encode_liquidfi_leaves_out_an_unusable_voucher(
        #[case] pricing_data: Bytes,
        #[case] router: Option<&str>,
    ) {
        let swap = swap(with_voucher(WBNB, pricing_data), WBNB, USDT);

        assert_eq!(hex::encode(encode_through(&swap, router)).len(), 80);
    }

    /// The voucher sells WBNB; a swap buying WBNB looks up its own direction and finds none, and
    /// the WBNB voucher stored under USDT would not match it either.
    #[test]
    fn test_encode_liquidfi_uses_only_its_directions_voucher() {
        let buying = swap(with_voucher(WBNB, voucher(ROUTER, 0, later())), USDT, WBNB);
        let misfiled = swap(with_voucher(USDT, voucher(ROUTER, 0, later())), USDT, WBNB);

        assert_eq!(encode_through(&buying, Some(ROUTER)).len(), 40);
        assert_eq!(encode_through(&misfiled, Some(ROUTER)).len(), 40);
    }

    #[test]
    fn test_liquidfi_encoder_refuses_other_chains() {
        assert!(LiquidfiSwapEncoder::new(Bytes::zero(20), Chain::Ethereum, None).is_err());
    }

    /// The encoder serves exactly the chains `executor_deployments.json` deploys
    /// `LiquidfiExecutor` on.
    #[test]
    fn test_liquidfi_chains_match_executor_deployments() {
        let deployments: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/executor_deployments.json"))
                .unwrap();
        let mut deployed = Vec::new();
        for (chain, executors) in deployments.as_object().unwrap() {
            if executors
                .get(LIQUIDFI_PROTOCOL_SYSTEM)
                .is_some()
            {
                deployed.push(Chain::from_str(chain).unwrap());
            }
        }
        deployed.sort_by_key(|chain| chain.to_string());
        let mut chains = LIQUIDFI_CHAINS.to_vec();
        chains.sort_by_key(|chain| chain.to_string());

        assert_eq!(deployed, chains);
    }
}
