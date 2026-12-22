use std::collections::HashMap;

use alloy::{primitives::Address, sol_types::SolValue as _};
use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::utils::{bytes_to_address, convert_to_router_token, get_static_attribute},
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// The chains `EkuboV3LimitOrdersExecutor` is configured for.
pub(super) const EKUBO_V3_LIMIT_ORDERS_CHAINS: [Chain; 1] = [Chain::Ethereum];

/// The lowest and highest level of a book: the contract reverts a take that names a level
/// outside them.
const MIN_LEVEL: i32 = -887228;
const MAX_LEVEL: i32 = 887228;

/// Encodes a take from one band of an Ekubo V3 limit order book as tokenIn (20 bytes), tokenOut
/// (20), startLevel (int24) and limitLevel (int24), matching `EkuboV3LimitOrdersExecutor`.
///
/// A band is the 256 levels of one word of the book's bitmaps, `min_level` to `max_level` in the
/// component's static attributes. A take walks them from the best price: buying token0 takes the
/// asks from the lowest level up, buying token1 takes the bids from the highest level down. The
/// executor holds the book's address, and has the book consume the whole input, so the route's
/// `min_amount_out` is the price check.
#[derive(Clone)]
pub struct EkuboV3LimitOrdersSwapEncoder {
    executor_address: Bytes,
    limit_orders: Address,
}

impl SwapEncoder for EkuboV3LimitOrdersSwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if !EKUBO_V3_LIMIT_ORDERS_CHAINS.contains(&chain) {
            return Err(EncodingError::FatalError(format!(
                "Ekubo V3 limit order swaps are not supported on {chain}"
            )));
        }
        let limit_orders = config
            .as_ref()
            .and_then(|config| config.get("limit_orders"))
            .ok_or_else(|| {
                EncodingError::FatalError("Missing Ekubo LimitOrders address".to_string())
            })?
            .parse::<Address>()
            .map_err(|error| {
                EncodingError::FatalError(format!("Invalid Ekubo LimitOrders address: {error}"))
            })?;
        Ok(Self { executor_address, limit_orders })
    }

    fn encode_swap(
        &self,
        swap: &Swap,
        _encoding_context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let min_level = level_attribute(swap, "min_level")?;
        let max_level = level_attribute(swap, "max_level")?;
        // The executor's LimitOrders target is immutable and absent from the swap data.
        if get_static_attribute(swap, "limit_orders")? != self.limit_orders.as_slice() {
            return Err(EncodingError::InvalidInput(format!(
                "the band does not belong to the executor's LimitOrders contract {}",
                self.limit_orders
            )));
        }
        if min_level < MIN_LEVEL || max_level > MAX_LEVEL || min_level > max_level {
            return Err(EncodingError::InvalidInput(format!(
                "the levels {min_level} to {max_level} are not a window within {MIN_LEVEL} to \
                 {MAX_LEVEL}"
            )));
        }

        // The book offsets signed levels by 2^23, a multiple of the 256 levels in a word.
        if min_level >> 8 != max_level >> 8 {
            return Err(EncodingError::InvalidInput(format!(
                "levels {min_level} to {max_level} span more than one bitmap word"
            )));
        }

        // The component names the native token as the zero address, which sorts first as it
        // does in the book.
        let token_in = bytes_to_address(&swap.token_in().address)?;
        let token_out = bytes_to_address(&swap.token_out().address)?;
        let router_tokens = (convert_to_router_token(token_in), convert_to_router_token(token_out));
        if router_tokens.0 == router_tokens.1 {
            return Err(EncodingError::InvalidInput(format!(
                "a limit order band needs distinct tokens, got {token_in} and {token_out}"
            )));
        }
        // The taker pays token1 for the asks and token0 for the bids.
        let (start_level, limit_level) =
            if token_in > token_out { (min_level, max_level) } else { (max_level, min_level) };

        let mut encoded = router_tokens.abi_encode_packed();
        // Both levels are within the contract's range, so the low three bytes of each are its
        // int24.
        encoded.extend_from_slice(&start_level.to_be_bytes()[1..]);
        encoded.extend_from_slice(&limit_level.to_be_bytes()[1..]);
        Ok(encoded)
    }

    fn executor_address(&self) -> &Bytes {
        &self.executor_address
    }

    fn clone_box(&self) -> Box<dyn SwapEncoder> {
        Box::new(self.clone())
    }
}

/// A level the component carries as a static attribute, a big-endian `int32`.
fn level_attribute(swap: &Swap, name: &str) -> Result<i32, EncodingError> {
    <[u8; 4]>::try_from(get_static_attribute(swap, name)?)
        .map(i32::from_be_bytes)
        .map_err(|value| {
            EncodingError::FatalError(format!(
                "{name} should be an int32, got {} bytes",
                value.len()
            ))
        })
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use alloy::hex::encode;
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{evm::utils::write_calldata_to_file, models::default_token};

    const PROTOCOL_SYSTEM: &str = "ekubo_v3_limit_orders";
    const LIMIT_ORDERS: &str = "0x4595274Bb18Aaa81FEFCF9e4dbCB018dd0D4b05A";
    const ETH: &str = "0x0000000000000000000000000000000000000000";
    const USDC: &str = "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48";
    const WBTC: &str = "0x2260FAC5E5542a773Aa44fBCfeDf7C193bc2C599";

    /// The band of the ETH/USDC book that holds the first Ethereum order: bitmap word 31969,
    /// levels -204544 (`0xfce100`) to -204289 (`0xfce1ff`).
    fn eth_usdc_band(min_level: &[u8], max_level: &[u8]) -> ProtocolComponent {
        ProtocolComponent {
            id: String::from("0xa66163bb054a0387d267bc86cce7e6f6c8f44157f4cc4438bc90cf669df5aa17"),
            protocol_system: String::from(PROTOCOL_SYSTEM),
            static_attributes: HashMap::from([
                ("limit_orders".to_string(), Bytes::from(LIMIT_ORDERS)),
                ("min_level".to_string(), Bytes::from(min_level.to_vec())),
                ("max_level".to_string(), Bytes::from(max_level.to_vec())),
            ]),
            ..Default::default()
        }
    }

    fn encode_take(
        component: ProtocolComponent,
        token_in: &str,
        token_out: &str,
    ) -> Result<String, EncodingError> {
        let token_in = Bytes::from(token_in);
        let token_out = Bytes::from(token_out);
        let swap = Swap::new(
            component,
            default_token(token_in.clone()),
            default_token(token_out.clone()),
            BigUint::ZERO,
        );
        let encoding_context = EncodingContext {
            router_address: Some(Bytes::zero(20)),
            group_token_in: token_in,
            group_token_out: token_out,
            origin: None,
        };
        let config = HashMap::from([("limit_orders".to_string(), LIMIT_ORDERS.to_string())]);
        EkuboV3LimitOrdersSwapEncoder::new(Bytes::zero(20), Chain::Ethereum, Some(config))?
            .encode_swap(&swap, &encoding_context)
            .map(encode)
    }

    fn mainnet_band() -> ProtocolComponent {
        eth_usdc_band(&(-204544i32).to_be_bytes(), &(-204289i32).to_be_bytes())
    }

    /// Buying ETH, token0, takes the asks from the band's lowest level to its highest. The
    /// native token is the router's `0xEeee…` marker.
    #[test]
    fn test_encode_take_of_the_asks() {
        let hex_swap = encode_take(mainnet_band(), USDC, ETH).unwrap();
        assert_eq!(
            hex_swap,
            String::from(concat!(
                // token in
                "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
                // token out
                "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                // start level
                "fce100",
                // limit level
                "fce1ff",
            ))
        );
        write_calldata_to_file("test_encode_ekubo_v3_limit_orders_take_asks", hex_swap.as_str());
    }

    /// Buying USDC, token1, takes the bids from the band's highest level to its lowest.
    #[test]
    fn test_encode_take_of_the_bids() {
        let hex_swap = encode_take(mainnet_band(), ETH, USDC).unwrap();
        assert_eq!(
            hex_swap,
            String::from(concat!(
                // token in
                "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                // token out
                "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
                // start level
                "fce1ff",
                // limit level
                "fce100",
            ))
        );
        write_calldata_to_file("test_encode_ekubo_v3_limit_orders_take_bids", hex_swap.as_str());
    }

    /// A band of positive levels between two ERC20s, at the top of the contract's range: word
    /// 36233 holds levels 887040 (`0x0d8900`) to 887228 (`0x0d89bc`).
    #[test]
    fn test_encode_take_between_erc20s_at_the_highest_levels() {
        let band = eth_usdc_band(&887040i32.to_be_bytes(), &887228i32.to_be_bytes());
        // WBTC sorts below USDC, so it is token0.
        assert_eq!(
            encode_take(band.clone(), USDC, WBTC).unwrap(),
            String::from(concat!(
                "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
                "2260fac5e5542a773aa44fbcfedf7c193bc2c599",
                "0d8900",
                "0d89bc",
            ))
        );
        assert_eq!(
            encode_take(band, WBTC, USDC).unwrap(),
            String::from(concat!(
                "2260fac5e5542a773aa44fbcfedf7c193bc2c599",
                "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
                "0d89bc",
                "0d8900",
            ))
        );
    }

    #[rstest]
    #[case::adjacent_words(-1, 0)]
    #[case::two_words(-204544, -204288)]
    fn test_encoder_rejects_multiple_bitmap_words(#[case] min: i32, #[case] max: i32) {
        let band = eth_usdc_band(&min.to_be_bytes(), &max.to_be_bytes());
        let result = encode_take(band, USDC, ETH);
        assert!(
            matches!(&result, Err(EncodingError::InvalidInput(message)) if message.contains("more than one bitmap word")),
            "{result:?}"
        );
    }

    #[test]
    fn test_encoder_rejects_identical_tokens() {
        let band = eth_usdc_band(&(-204544_i32).to_be_bytes(), &(-204289_i32).to_be_bytes());
        let result = encode_take(band, USDC, USDC);
        assert!(
            matches!(&result, Err(EncodingError::InvalidInput(message)) if message.contains("distinct tokens")),
            "{result:?}"
        );
    }

    #[rstest]
    #[case::below_the_contract_range(-887229, -887041)]
    #[case::above_the_contract_range(887040, 887229)]
    #[case::reversed(-204289, -204544)]
    fn test_encoder_rejects_a_window_the_book_reverts_on(
        #[case] min_level: i32,
        #[case] max_level: i32,
    ) {
        let band = eth_usdc_band(&min_level.to_be_bytes(), &max_level.to_be_bytes());
        let result = encode_take(band, USDC, ETH);
        let expected = format!(
            "the levels {min_level} to {max_level} are not a window within -887228 to 887228"
        );
        assert!(
            matches!(&result, Err(EncodingError::InvalidInput(message)) if *message == expected),
            "{result:?}"
        );
    }

    #[rstest]
    #[case::no_levels(ProtocolComponent::default(), "Attribute min_level not found")]
    #[case::no_max_level(
        ProtocolComponent {
            static_attributes: HashMap::from([(
                "min_level".to_string(),
                Bytes::from((-204544i32).to_be_bytes().to_vec()),
            )]),
            ..Default::default()
        },
        "Attribute max_level not found"
    )]
    #[case::short_level(
        eth_usdc_band(&[0xfc, 0xe1, 0x00], &(-204289i32).to_be_bytes()),
        "min_level should be an int32, got 3 bytes"
    )]
    fn test_encoder_rejects_a_component_without_its_levels(
        #[case] component: ProtocolComponent,
        #[case] expected: &str,
    ) {
        let result = encode_take(component, USDC, ETH);
        assert!(
            matches!(&result, Err(EncodingError::FatalError(message)) if message == expected),
            "{result:?}"
        );
    }

    #[test]
    fn test_encoder_rejects_another_deployment() {
        let mut band = mainnet_band();
        band.static_attributes
            .insert("limit_orders".to_string(), Bytes::from(WBTC));
        assert!(matches!(encode_take(band, USDC, ETH), Err(EncodingError::InvalidInput(_))));
    }

    #[test]
    fn test_encoder_requires_the_book_address() {
        let mut band = mainnet_band();
        band.static_attributes
            .remove("limit_orders");
        assert!(matches!(encode_take(band, USDC, ETH), Err(EncodingError::FatalError(_))));
    }

    #[rstest]
    #[case::missing(None)]
    #[case::malformed(Some(HashMap::from([("limit_orders".to_string(), "0x1234".to_string())])))]
    fn test_encoder_refuses_invalid_config(#[case] config: Option<HashMap<String, String>>) {
        let result = EkuboV3LimitOrdersSwapEncoder::new(Bytes::zero(20), Chain::Ethereum, config);
        assert!(matches!(result, Err(EncodingError::FatalError(_))));
    }

    #[test]
    fn test_encoder_refuses_other_chains() {
        let result = EkuboV3LimitOrdersSwapEncoder::new(Bytes::zero(20), Chain::Base, None);
        assert!(matches!(
            result,
            Err(EncodingError::FatalError(message))
                if message == "Ekubo V3 limit order swaps are not supported on base"
        ));
    }

    /// The encoder serves exactly the chains `executor_deployments.json` deploys
    /// `EkuboV3LimitOrdersExecutor` on.
    #[test]
    fn test_chains_match_executor_deployments() {
        let deployments: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/executor_deployments.json"))
                .unwrap();
        let config: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../config/protocol_specific_addresses.json"
        ))
        .unwrap();
        let mut deployed = Vec::new();
        for (chain, executors) in deployments.as_object().unwrap() {
            if let Some(executor) = executors.get(PROTOCOL_SYSTEM) {
                assert_eq!(config[chain][PROTOCOL_SYSTEM]["limit_orders"], executor["args"][0]);
                deployed.push(Chain::from_str(chain).unwrap());
            }
        }

        assert_eq!(deployed, EKUBO_V3_LIMIT_ORDERS_CHAINS.to_vec());
    }
}
