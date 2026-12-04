use std::collections::HashMap;

use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::swap_encoder::{fallback::FallbackSwap, hanji::orderbook_of_market},
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// Encodes a Hanji swap for `HanjiFallbackRouter` as
/// `[tokenIn: 20][tokenOut: 20][orderbook: 20][fallback]`.
///
/// The router trades ERC20s only and wraps a market's native ETH itself, so the component names
/// the wrapped native token where the market trades native ETH, and the swap may not name native
/// ETH. The router checks the pair against the orderbook's config.
#[derive(Clone)]
pub struct HanjiFallbackSwapEncoder {
    executor_address: Bytes,
    chain: Chain,
}

impl SwapEncoder for HanjiFallbackSwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if chain != Chain::Base {
            return Err(EncodingError::FatalError(
                "Hanji swaps are only supported on Base".to_string(),
            ));
        }
        Ok(Self { executor_address, chain })
    }

    fn encode_swap(
        &self,
        swap: &Swap,
        _context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let orderbook = orderbook_of_market(swap)?;
        let native = self.chain.native_token().address;
        if swap.token_in().address == native || swap.token_out().address == native {
            return Err(EncodingError::InvalidInput(format!(
                "Hanji component {} names native ETH: HanjiFallbackRouter trades the wrapped \
                 native token in its place",
                swap.component().id
            )));
        }
        let fallback = FallbackSwap::from_user_data(swap.user_data().as_ref())?;
        if !fallback
            .protocol
            .supported_on(self.chain)
        {
            return Err(EncodingError::InvalidInput(format!(
                "Fallback protocol {} is not supported on {}: the chain's HanjiFallbackRouter \
                 would revert the swap",
                fallback.protocol.user_data_name(),
                self.chain
            )));
        }

        let mut data = swap.token_in().address.to_vec();
        data.extend_from_slice(&swap.token_out().address);
        data.extend_from_slice(orderbook.as_slice());
        data.extend(fallback.encode()?);
        Ok(data)
    }

    fn executor_address(&self) -> &Bytes {
        &self.executor_address
    }

    fn clone_box(&self) -> Box<dyn SwapEncoder> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use alloy::hex::encode;
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{
        evm::{
            constants::{HANJI_FALLBACK_PROTOCOL_SYSTEM, HANJI_ORDERBOOK_ATTRIBUTE},
            utils::write_calldata_to_file,
        },
        models::default_token,
    };

    const WETH: &str = "4200000000000000000000000000000000000006";
    const USDC: &str = "833589fcd6edb6e08f4c7c32d4f71b54bda02913";
    const OTHER: &str = "3333333333333333333333333333333333333333";
    const ETH_USDC_ORDERBOOK: &str = "6a6951db3bb99f76a8ccb9f8a8399b613666298b";
    const USDC_WETH_USV3: &str = "d0b53d9277642d899df5c87a3966a349a798f224";

    fn address(hex: &str) -> Bytes {
        Bytes::from(format!("0x{hex}").as_str())
    }

    /// Encodes a swap on the ETH/USDC orderbook's component, which lists `tokens`. A feed built
    /// for the fallback router lists WETH, then USDC.
    fn encode_swap(
        chain: Chain,
        tokens: [&str; 2],
        token_in: &str,
        token_out: &str,
        user_data: Option<&str>,
    ) -> Result<String, EncodingError> {
        let component = ProtocolComponent {
            id: "hanji-eth-usdc".to_string(),
            protocol_system: HANJI_FALLBACK_PROTOCOL_SYSTEM.to_string(),
            tokens: tokens
                .iter()
                .map(|token| address(token))
                .collect(),
            static_attributes: HashMap::from([(
                HANJI_ORDERBOOK_ATTRIBUTE.to_string(),
                address(ETH_USDC_ORDERBOOK),
            )]),
            ..Default::default()
        };
        let mut swap = Swap::new(
            component,
            default_token(address(token_in)),
            default_token(address(token_out)),
            BigUint::ZERO,
        );
        if let Some(data) = user_data {
            swap = swap.with_user_data(Bytes::from(data.as_bytes()));
        }
        let encoding_context = EncodingContext {
            router_address: Some(Bytes::zero(20)),
            group_token_in: address(token_in),
            group_token_out: address(token_out),
            origin: None,
        };

        HanjiFallbackSwapEncoder::new(Bytes::default(), chain, None)?
            .encode_swap(&swap, &encoding_context)
            .map(|encoded| encode(&encoded))
    }

    fn uniswap_v3_fallback() -> String {
        format!(r#"{{"fallback_protocol":"uniswap_v3","pool":"0x{USDC_WETH_USV3}"}}"#)
    }

    #[rstest]
    #[case::sell_base(WETH, USDC, "test_encode_hanji_fallback_sell_base_for_solidity")]
    #[case::buy_base(USDC, WETH, "test_encode_hanji_fallback_buy_base_for_solidity")]
    fn test_encode_hanji_with_uniswap_v3_fallback(
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] calldata_name: &str,
    ) {
        let hex_swap = encode_swap(
            Chain::Base,
            [WETH, USDC],
            token_in,
            token_out,
            Some(&uniswap_v3_fallback()),
        )
        .unwrap();

        // The tokens, the orderbook, then protocol byte 01 followed by the Uniswap V3 pool.
        assert_eq!(
            hex_swap,
            format!("{token_in}{token_out}{ETH_USDC_ORDERBOOK}01{USDC_WETH_USV3}")
        );
        // `HanjiFallbackRouterTest` runs this swap data against Hanji on a Base fork.
        write_calldata_to_file(calldata_name, &hex_swap);
    }

    #[test]
    fn test_rejects_token_outside_the_market() {
        let err = encode_swap(Chain::Base, [WETH, USDC], OTHER, USDC, Some(&uniswap_v3_fallback()))
            .unwrap_err();

        assert!(matches!(err, EncodingError::InvalidInput(message) if message.contains("trades")));
    }

    /// A component that names native ETH comes from a feed built for Tycho's router, not for the
    /// fallback router, whose swap tokens are ERC20s: it trades WETH and unwraps and wraps around
    /// the fill. Native ETH is refused on either side.
    #[test]
    fn test_rejects_native_eth() {
        let eth = "0000000000000000000000000000000000000000";

        for (token_in, token_out) in [(eth, USDC), (USDC, eth)] {
            let err = encode_swap(
                Chain::Base,
                [eth, USDC],
                token_in,
                token_out,
                Some(&uniswap_v3_fallback()),
            )
            .unwrap_err();

            assert!(
                matches!(err, EncodingError::InvalidInput(message) if message.contains("native ETH"))
            );
        }
    }

    #[test]
    fn test_rejects_missing_fallback() {
        let err = encode_swap(Chain::Base, [WETH, USDC], WETH, USDC, None).unwrap_err();

        assert!(
            matches!(err, EncodingError::InvalidInput(message) if message.contains("user_data"))
        );
    }

    #[test]
    fn test_rejects_fallback_the_chain_does_not_run() {
        let err = encode_swap(
            Chain::Base,
            [WETH, USDC],
            WETH,
            USDC,
            Some(&format!(
                r#"{{"fallback_protocol":"fluid_v1","dex":"0x{USDC_WETH_USV3}","zero2one":true}}"#
            )),
        )
        .unwrap_err();

        assert!(matches!(err, EncodingError::InvalidInput(message) if message.contains("base")));
    }

    #[test]
    fn test_refuses_other_chains() {
        let err = HanjiFallbackSwapEncoder::new(Bytes::zero(20), Chain::Ethereum, None)
            .err()
            .unwrap();

        assert!(matches!(err, EncodingError::FatalError(message) if message.contains("Base")));
    }
}
