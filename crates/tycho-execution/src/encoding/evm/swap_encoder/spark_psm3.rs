use std::collections::HashMap;

use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// The chains with a Spark PSM3 that `SparkPsm3Executor` is configured for.
const SPARK_PSM3_CHAINS: &[Chain] = &[Chain::Base, Chain::Arbitrum];

/// Encodes a swap through a Spark PSM3 for the SparkPsm3Executor.
///
/// The executor holds the chain's PSM and its three tokens as immutables, so the swap data is two
/// bytes: the index of the token in and of the token out among the component's tokens. The
/// `spark_psm3` indexing package lists them as `[USDC, USDS, sUSDS]`, the order of the executor's
/// `Asset` enum.
#[derive(Clone)]
pub struct SparkPsm3SwapEncoder {
    executor_address: Bytes,
}

impl SwapEncoder for SparkPsm3SwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if !SPARK_PSM3_CHAINS.contains(&chain) {
            return Err(EncodingError::FatalError(format!(
                "Spark PSM3 swaps are not supported on {chain}"
            )));
        }
        Ok(Self { executor_address })
    }

    /// # Errors
    /// `InvalidInput` when the component does not list exactly three tokens, when the token in or
    /// out is not one of them, or when they are the same token.
    fn encode_swap(
        &self,
        swap: &Swap,
        _encoding_context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let component = swap.component();
        if component.tokens.len() != 3 {
            return Err(EncodingError::InvalidInput(format!(
                "spark_psm3 component {} has {} tokens, not [USDC, USDS, sUSDS]",
                component.id,
                component.tokens.len()
            )));
        }
        let index = |token: &Bytes| -> Result<u8, EncodingError> {
            (0u8..)
                .zip(&component.tokens)
                .find(|(_, listed)| *listed == token)
                .map(|(position, _)| position)
                .ok_or_else(|| {
                    EncodingError::InvalidInput(format!(
                        "token {token} is not traded by spark_psm3 component {}",
                        component.id
                    ))
                })
        };
        let asset_in = index(&swap.token_in().address)?;
        let asset_out = index(&swap.token_out().address)?;
        if asset_in == asset_out {
            return Err(EncodingError::InvalidInput(format!(
                "spark_psm3 swap on {} has the same token in and out",
                component.id
            )));
        }
        Ok(vec![asset_in, asset_out])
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
    use crate::encoding::{evm::utils::write_calldata_to_file, models::default_token};

    const BASE_PSM: &str = "0x1601843c5e9bc251a3272907010afa41fa18347e";
    const BASE_USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
    const BASE_USDS: &str = "0x820c137fa70c8691f0e44dc420a5e53c168921dc";
    const BASE_SUSDS: &str = "0x5875eee11cf8398102fdad704c9e96607675467a";

    fn component(tokens: &[&str]) -> ProtocolComponent {
        ProtocolComponent {
            id: BASE_PSM.to_string(),
            protocol_system: "spark_psm3".to_string(),
            tokens: tokens
                .iter()
                .map(|token| Bytes::from(*token))
                .collect(),
            ..Default::default()
        }
    }

    fn encode_swap(
        component: ProtocolComponent,
        token_in: &str,
        token_out: &str,
    ) -> Result<Vec<u8>, EncodingError> {
        let swap = Swap::new(
            component,
            default_token(Bytes::from(token_in)),
            default_token(Bytes::from(token_out)),
            BigUint::ZERO,
        );
        let encoding_context = EncodingContext {
            router_address: Some(Bytes::zero(20)),
            group_token_in: Bytes::from(token_in),
            group_token_out: Bytes::from(token_out),
            origin: None,
        };
        SparkPsm3SwapEncoder::new(Bytes::zero(20), Chain::Base, None)?
            .encode_swap(&swap, &encoding_context)
    }

    #[rstest]
    #[case::usdc_to_usds(BASE_USDC, BASE_USDS, "0001", "spark_psm3_usdc_to_usds")]
    #[case::usdc_to_susds(BASE_USDC, BASE_SUSDS, "0002", "spark_psm3_usdc_to_susds")]
    #[case::usds_to_usdc(BASE_USDS, BASE_USDC, "0100", "spark_psm3_usds_to_usdc")]
    #[case::usds_to_susds(BASE_USDS, BASE_SUSDS, "0102", "spark_psm3_usds_to_susds")]
    #[case::susds_to_usdc(BASE_SUSDS, BASE_USDC, "0200", "spark_psm3_susds_to_usdc")]
    #[case::susds_to_usds(BASE_SUSDS, BASE_USDS, "0201", "spark_psm3_susds_to_usds")]
    fn test_encode_spark_psm3_swap(
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] expected: &str,
        #[case] test_name: &str,
    ) {
        let encoded =
            encode_swap(component(&[BASE_USDC, BASE_USDS, BASE_SUSDS]), token_in, token_out)
                .unwrap();
        assert_eq!(encode(&encoded), expected);
        write_calldata_to_file(test_name, encode(&encoded).as_str());
    }

    #[rstest]
    #[case::ethereum(Chain::Ethereum)]
    #[case::unichain(Chain::Unichain)]
    fn test_unsupported_chain_is_rejected(#[case] chain: Chain) {
        assert!(matches!(
            SparkPsm3SwapEncoder::new(Bytes::zero(20), chain, None),
            Err(EncodingError::FatalError(_))
        ));
    }

    #[rstest]
    #[case::base(Chain::Base)]
    #[case::arbitrum(Chain::Arbitrum)]
    fn test_supported_chain_builds(#[case] chain: Chain) {
        assert!(SparkPsm3SwapEncoder::new(Bytes::zero(20), chain, None).is_ok());
    }

    #[test]
    fn test_token_outside_the_component_is_rejected() {
        let weth = "0x4200000000000000000000000000000000000006";
        let result = encode_swap(component(&[BASE_USDC, BASE_USDS, BASE_SUSDS]), BASE_USDC, weth);
        assert!(matches!(result, Err(EncodingError::InvalidInput(_))));
    }

    #[test]
    fn test_same_token_in_and_out_is_rejected() {
        let result =
            encode_swap(component(&[BASE_USDC, BASE_USDS, BASE_SUSDS]), BASE_USDC, BASE_USDC);
        assert!(matches!(result, Err(EncodingError::InvalidInput(_))));
    }

    #[test]
    fn test_component_without_three_tokens_is_rejected() {
        let result = encode_swap(component(&[BASE_USDC, BASE_USDS]), BASE_USDC, BASE_USDS);
        assert!(matches!(result, Err(EncodingError::InvalidInput(_))));
    }
}
