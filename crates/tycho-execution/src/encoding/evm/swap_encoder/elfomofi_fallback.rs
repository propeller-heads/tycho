use std::collections::HashMap;

use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::{
        constants::ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM,
        swap_encoder::{
            elfomofi::ELFOMOFI_CHAINS, fallback::FallbackSwap, token_pair::encode_token_pair,
        },
    },
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// Encodes an ElFomoFi swap for `ElfomofiFallbackRouter` as `[tokenIn: 20][tokenOut: 20]
/// [fallback]`. `user_data` names the fallback pool, e.g.
/// `{"fallback_protocol":"uniswap_v3","pool":"0x…"}`.
///
/// The router quotes ElFomoFi and the fallback on chain for the input that arrives and runs the
/// one that pays more, so the swap carries nothing about ElFomoFi's book.
#[derive(Clone)]
pub struct ElfomofiFallbackSwapEncoder {
    executor_address: Bytes,
    chain: Chain,
}

impl SwapEncoder for ElfomofiFallbackSwapEncoder {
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
        let fallback = FallbackSwap::from_user_data(swap.user_data().as_ref())?;
        if !fallback
            .protocol
            .supported_on(self.chain)
        {
            return Err(EncodingError::InvalidInput(format!(
                "Fallback protocol {} is not supported on {}: the chain's ElfomofiFallbackRouter \
                 would revert the swap",
                fallback.protocol.user_data_name(),
                self.chain
            )));
        }
        let mut data =
            encode_token_pair(swap, self.chain, ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM, "ElFomoFi")?;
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
        evm::{constants::ELFOMOFI_PROTOCOL_SYSTEM, utils::write_calldata_to_file},
        models::default_token,
    };

    const WETH: &str = "4200000000000000000000000000000000000006";
    const USDC: &str = "833589fcd6edb6e08f4c7c32d4f71b54bda02913";
    const USDC_WETH_USV3: &str = "d0b53d9277642d899df5c87a3966a349a798f224";

    fn address(hex: &str) -> Bytes {
        Bytes::from(format!("0x{hex}").as_str())
    }

    fn swap(
        protocol_system: &str,
        token_in: &str,
        token_out: &str,
        user_data: Option<&str>,
    ) -> Swap {
        let component = ProtocolComponent {
            id: "elfomofi-weth-usdc".to_string(),
            protocol_system: protocol_system.to_string(),
            chain: Chain::Base,
            tokens: vec![address(WETH), address(USDC)],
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
        swap
    }

    fn encode_on(chain: Chain, swap: &Swap) -> Result<String, EncodingError> {
        let context = EncodingContext {
            router_address: Some(Bytes::zero(20)),
            group_token_in: swap.token_in().address.clone(),
            group_token_out: swap.token_out().address.clone(),
            origin: None,
        };
        ElfomofiFallbackSwapEncoder::new(Bytes::zero(20), chain, None)?
            .encode_swap(swap, &context)
            .map(|encoded| encode(&encoded))
    }

    fn uniswap_v3_fallback() -> String {
        format!(r#"{{"fallback_protocol":"uniswap_v3","pool":"0x{USDC_WETH_USV3}"}}"#)
    }

    fn reason(result: Result<String, EncodingError>) -> String {
        let error = result.unwrap_err();
        assert!(matches!(error, EncodingError::InvalidInput(_)), "{error}");
        error.to_string()
    }

    /// The tokens, then protocol byte 01 and the Uniswap V3 pool.
    #[rstest]
    #[case::sell_weth(WETH, USDC, "test_encode_elfomofi_fallback_sell_weth")]
    #[case::buy_weth(USDC, WETH, "test_encode_elfomofi_fallback_buy_weth")]
    fn test_encode_elfomofi_with_uniswap_v3_fallback(
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] calldata_name: &str,
    ) {
        let hex_swap = encode_on(
            Chain::Base,
            &swap(
                ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM,
                token_in,
                token_out,
                Some(&uniswap_v3_fallback()),
            ),
        )
        .unwrap();

        assert_eq!(hex_swap, format!("{token_in}{token_out}01{USDC_WETH_USV3}"));
        // `ElfomofiFallbackRouterTest` runs this swap data against ElFomoFi on a Base fork.
        write_calldata_to_file(calldata_name, &hex_swap);
    }

    #[rstest]
    #[case::no_user_data(None, "fallback_protocol")]
    #[case::no_fallback(
        Some(r#"{"pool":"0xd0b53d9277642d899df5c87a3966a349a798f224"}"#),
        "fallback_protocol"
    )]
    #[case::fluid_on_base(
        Some(r#"{"fallback_protocol":"fluid_v1","dex":"0xd0b53d9277642d899df5c87a3966a349a798f224","zero2one":true}"#),
        "base"
    )]
    fn test_rejects_user_data(#[case] user_data: Option<&str>, #[case] expected: &str) {
        let message = reason(encode_on(
            Chain::Base,
            &swap(ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM, WETH, USDC, user_data),
        ));

        assert!(message.contains(expected), "{message}");
    }

    /// A component the feed built for Tycho's router selects `ElfomofiSwapEncoder`, not this one.
    #[test]
    fn test_rejects_component_of_the_plain_venue() {
        let swap = swap(ELFOMOFI_PROTOCOL_SYSTEM, WETH, USDC, Some(&uniswap_v3_fallback()));

        assert!(reason(encode_on(Chain::Base, &swap)).contains("belongs to pamm:elfomofi"));
    }

    #[test]
    fn test_refuses_other_chains() {
        assert!(ElfomofiFallbackSwapEncoder::new(Bytes::zero(20), Chain::Ethereum, None).is_err());
        for chain in ELFOMOFI_CHAINS {
            assert!(ElfomofiFallbackSwapEncoder::new(Bytes::zero(20), chain, None).is_ok());
        }
    }
}
