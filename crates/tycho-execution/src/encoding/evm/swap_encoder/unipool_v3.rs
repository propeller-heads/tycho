use std::{collections::HashMap, str::FromStr};

use alloy::{primitives::Address, sol_types::SolValue};
use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// Encodes a swap through a UniPool V3 pair for `UniPoolV3Executor`:
/// `[pair: 20][isToken0Out: 1][kStar: 2]`.
///
/// The direction comes from the component's token order, which is the pair's own
/// (`getTokens()`, the creator's order, not sorted by address). `kStar`, the pair's hint, is 0
/// (the pair searches) when the swap has no `user_data`, and the big-endian `uint16` of its
/// `user_data` when that holds exactly two bytes; `user_data` of any other length, empty
/// included, is refused with [`EncodingError::InvalidInput`]. The hint changes the gas, not the
/// output.
#[derive(Clone)]
pub struct UniPoolV3SwapEncoder {
    executor_address: Bytes,
}

impl SwapEncoder for UniPoolV3SwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if !matches!(chain, Chain::Ethereum | Chain::Arbitrum) {
            return Err(EncodingError::FatalError(
                "UniPool V3 swaps are only supported on Ethereum and Arbitrum".to_string(),
            ));
        }
        Ok(Self { executor_address })
    }

    fn encode_swap(
        &self,
        swap: &Swap,
        _encoding_context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let component = swap.component();
        let pair = Address::from_str(&component.id).map_err(|e| {
            EncodingError::FatalError(format!("Invalid UniPool V3 component id: {e}"))
        })?;
        let [token0, token1] = component.tokens.as_slice() else {
            return Err(EncodingError::FatalError(format!(
                "UniPool V3 pair {} has {} tokens, expected 2",
                component.id,
                component.tokens.len()
            )));
        };
        let (token_in, token_out) = (&swap.token_in().address, &swap.token_out().address);
        let is_token0_out = if token_in == token1 && token_out == token0 {
            true
        } else if token_in == token0 && token_out == token1 {
            false
        } else {
            return Err(EncodingError::InvalidInput(format!(
                "UniPool V3 pair {} trades {token0} and {token1}, not {token_in} for {token_out}",
                component.id
            )));
        };
        let k_star = match swap.user_data() {
            None => 0u16,
            Some(data) => {
                let hint: [u8; 2] = data
                    .as_ref()
                    .try_into()
                    .map_err(|_not_two_bytes| {
                        EncodingError::InvalidInput(format!(
                            "UniPool V3 user_data is the uint16 hint kStar, 2 bytes, got {}",
                            data.len()
                        ))
                    })?;
                u16::from_be_bytes(hint)
            }
        };
        Ok((pair, is_token0_out, k_star).abi_encode_packed())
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
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{evm::utils::write_calldata_to_file, models::default_token};

    const PAIR: &str = "0x61e35fabdd47d136d8684aa7886c435979c5a5f9";
    const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
    const USDT: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";

    fn swap(token_in: &str, token_out: &str) -> Swap {
        let component = ProtocolComponent {
            id: PAIR.to_owned(),
            protocol_system: "unipool_v3".to_owned(),
            tokens: vec![Bytes::from(USDC), Bytes::from(USDT)],
            ..Default::default()
        };
        Swap::new(
            component,
            default_token(Bytes::from(token_in)),
            default_token(Bytes::from(token_out)),
            BigUint::ZERO,
        )
    }

    fn encode_swap(swap: &Swap) -> Result<Vec<u8>, EncodingError> {
        let context = EncodingContext {
            router_address: Some(Bytes::zero(20)),
            group_token_in: swap.token_in().address.clone(),
            group_token_out: swap.token_out().address.clone(),
            origin: None,
        };
        UniPoolV3SwapEncoder::new(Bytes::zero(20), Chain::Ethereum, None)?
            .encode_swap(swap, &context)
    }

    /// `UniPoolV3.t.sol` decodes the bytes written here with the executor.
    #[test]
    fn test_unipool_v3_encodes_token0_out_without_hint() {
        let hex_swap = encode(encode_swap(&swap(USDT, USDC)).unwrap());
        assert_eq!(hex_swap, concat!("61e35fabdd47d136d8684aa7886c435979c5a5f9", "01", "0000"));
        write_calldata_to_file("test_encode_unipool_v3_token0_out", &hex_swap);
    }

    /// `UniPoolV3.t.sol` decodes the bytes written here with the executor.
    #[test]
    fn test_unipool_v3_encodes_token1_out_with_hint() {
        let swap = swap(USDC, USDT).with_user_data(Bytes::from(vec![0x01, 0x03]));
        let hex_swap = encode(encode_swap(&swap).unwrap());
        assert_eq!(hex_swap, concat!("61e35fabdd47d136d8684aa7886c435979c5a5f9", "00", "0103"));
        write_calldata_to_file("test_encode_unipool_v3_token1_out_with_hint", &hex_swap);
    }

    #[test]
    fn test_unipool_v3_refuses_a_token_the_pair_does_not_trade() {
        let weth = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
        assert!(matches!(encode_swap(&swap(USDC, weth)), Err(EncodingError::InvalidInput(_))));
    }

    #[test]
    fn test_unipool_v3_encoder_refuses_other_chains() {
        for chain in [Chain::Ethereum, Chain::Arbitrum] {
            assert!(UniPoolV3SwapEncoder::new(Bytes::zero(20), chain, None).is_ok(), "{chain}");
        }
        for chain in [Chain::Base, Chain::Bsc, Chain::Unichain, Chain::Polygon, Chain::Elysium] {
            assert!(
                matches!(
                    UniPoolV3SwapEncoder::new(Bytes::zero(20), chain, None),
                    Err(EncodingError::FatalError(_))
                ),
                "{chain}"
            );
        }
    }

    #[test]
    fn test_unipool_v3_refuses_a_hint_that_is_not_two_bytes() {
        for data in [vec![], vec![0x03], vec![0x00, 0x00, 0x03]] {
            let len = data.len();
            let swap = swap(USDC, USDT).with_user_data(Bytes::from(data));
            assert!(
                matches!(encode_swap(&swap), Err(EncodingError::InvalidInput(_))),
                "user_data of {len} bytes"
            );
        }
    }
}
