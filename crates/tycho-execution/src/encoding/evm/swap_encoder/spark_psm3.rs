use std::collections::HashMap;

use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::utils::get_token_position,
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// Encodes a swap through a Spark PSM3 for `SparkPsm3Executor`, whose doc gives the swap data's
/// layout: the position of the token in and of the token out among the component's tokens.
///
/// Each chain's executor is deployed with that chain's one PSM, which the swap data does not
/// name: the encoder relies on the per-chain executor config pointing `spark_psm3` at it, and
/// checks neither the component id nor the chain. Which chains are supported is decided by which
/// chains have a `spark_psm3` executor.
#[derive(Clone)]
pub struct SparkPsm3SwapEncoder {
    executor_address: Bytes,
}

impl SwapEncoder for SparkPsm3SwapEncoder {
    fn new(
        executor_address: Bytes,
        _chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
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
        let tokens = component.tokens.iter().collect();
        let asset_in = get_token_position(&tokens, &swap.token_in().address)?;
        let asset_out = get_token_position(&tokens, &swap.token_out().address)?;
        if asset_in == asset_out {
            return Err(EncodingError::InvalidInput(format!(
                "spark_psm3 swap on {} has the same token in and out",
                component.id
            )));
        }
        Ok(vec![asset_in.to::<u8>(), asset_out.to::<u8>()])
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
    const WETH: &str = "0x4200000000000000000000000000000000000006";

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
    #[case::token_outside_the_component(&[BASE_USDC, BASE_USDS, BASE_SUSDS], BASE_USDC, WETH)]
    #[case::same_token_in_and_out(&[BASE_USDC, BASE_USDS, BASE_SUSDS], BASE_USDC, BASE_USDC)]
    #[case::component_without_three_tokens(&[BASE_USDC, BASE_USDS], BASE_USDC, BASE_USDS)]
    fn test_invalid_swap_is_rejected(
        #[case] tokens: &[&str],
        #[case] token_in: &str,
        #[case] token_out: &str,
    ) {
        assert!(matches!(
            encode_swap(component(tokens), token_in, token_out),
            Err(EncodingError::InvalidInput(_))
        ));
    }
}
