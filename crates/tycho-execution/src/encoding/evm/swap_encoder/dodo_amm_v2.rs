use std::{collections::HashMap, str::FromStr};

use alloy::{primitives::Address, sol_types::SolValue};
use num_bigint::BigInt;
use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::utils::{bytes_to_address, get_static_attribute},
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// The largest fee a DODO AMM V2 pair accepts, in basis points: the factory's `createPair`
/// reverts `FEE_RATE_OVERFLOW` above it (DODOEX/Uniswap-v2-core@54887d9f,
/// UniswapV2Factory.sol:26).
const MAX_FEE_BPS: u16 = 10_000;

/// Encodes a swap on a DODO AMM V2 pair, a Uniswap V2 pair whose fee is set per pair at creation.
///
/// The swap data is the pool, the two tokens and the fee, packed in the layout
/// `DodoAmmV2Executor._decodeData` reads. The fee is the component's static `fee` attribute, in
/// basis points; `DodoAmmV2Executor` checks that the pool is the factory's CREATE2 pair for the
/// two tokens and that fee.
///
/// # Fields
/// * `executor_address` - The address of the executor contract that will perform the swap.
#[derive(Clone)]
pub struct DodoAmmV2SwapEncoder {
    executor_address: Bytes,
}

impl SwapEncoder for DodoAmmV2SwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if chain != Chain::Base {
            return Err(EncodingError::FatalError(format!(
                "DODO AMM V2 swaps are only supported on Base, not {chain}"
            )));
        }
        Ok(Self { executor_address })
    }

    fn encode_swap(
        &self,
        swap: &Swap,
        _encoding_context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let token_in_address = bytes_to_address(&swap.token_in().address)?;
        let token_out_address = bytes_to_address(&swap.token_out().address)?;
        let component_id = Address::from_str(&swap.component().id).map_err(|e| {
            EncodingError::FatalError(format!(
                "Invalid DODO AMM V2 component id {}: {e}",
                swap.component().id
            ))
        })?;
        let fee_bps = fee_bps(swap)?;

        Ok((component_id, token_in_address, token_out_address, fee_bps).abi_encode_packed())
    }

    fn executor_address(&self) -> &Bytes {
        &self.executor_address
    }

    fn clone_box(&self) -> Box<dyn SwapEncoder> {
        Box::new(self.clone())
    }
}

/// The pair's fee in basis points, from the component's static `fee` attribute (a signed
/// big-endian integer, as the indexer writes it, never empty). Missing, empty, negative or above
/// the factory's bound is an `InvalidInput`.
fn fee_bps(swap: &Swap) -> Result<u16, EncodingError> {
    let id = &swap.component().id;
    let raw = get_static_attribute(swap, "fee")
        .map_err(|e| EncodingError::InvalidInput(format!("DODO AMM V2 component {id}: {e}")))?;
    if raw.is_empty() {
        return Err(EncodingError::InvalidInput(format!(
            "DODO AMM V2 component {id} has an empty fee attribute"
        )));
    }
    let fee = BigInt::from_signed_bytes_be(&raw);
    u16::try_from(&fee)
        .ok()
        .filter(|fee| *fee <= MAX_FEE_BPS)
        .ok_or_else(|| {
            EncodingError::InvalidInput(format!(
                "DODO AMM V2 component {id} has fee {fee}, outside 0..={MAX_FEE_BPS} bps"
            ))
        })
}

#[cfg(test)]
mod tests {
    use alloy::hex::encode;
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{
        evm::utils::write_calldata_to_file,
        models::{default_token, Swap},
    };

    const ZBTC: &str = "0xa4ec5895bdcd4b48a86839aaf0a263125eab997d";
    const POLYMARKET: &str = "0xc8c247c166a25972ec0f6f8c1ea04a2141073b07";
    /// The ZBTC/Polymarket pair at fee 5.
    const FEE_5_PAIR: &str = "0x4c02826fB6b8c385074cA959eEA42BebEE322231";

    fn swap_with_fee(fee: Option<Bytes>, token_in: &str, token_out: &str) -> Swap {
        swap_on(FEE_5_PAIR, fee, token_in, token_out)
    }

    fn swap_on(component_id: &str, fee: Option<Bytes>, token_in: &str, token_out: &str) -> Swap {
        let mut static_attributes = HashMap::new();
        if let Some(fee) = fee {
            static_attributes.insert("fee".to_string(), fee);
        }
        Swap::new(
            ProtocolComponent {
                id: component_id.to_string(),
                protocol_system: "dodo_amm_v2".to_string(),
                static_attributes,
                ..Default::default()
            },
            default_token(Bytes::from(token_in)),
            default_token(Bytes::from(token_out)),
            BigUint::ZERO,
        )
    }

    fn fee_attribute(fee: i64) -> Bytes {
        Bytes::from(BigInt::from(fee).to_signed_bytes_be())
    }

    fn encode_swap(swap: &Swap) -> Result<Vec<u8>, EncodingError> {
        let context = EncodingContext {
            router_address: Some(Bytes::zero(20)),
            group_token_in: swap.token_in().address.clone(),
            group_token_out: swap.token_out().address.clone(),
            origin: None,
        };
        DodoAmmV2SwapEncoder::new(Bytes::zero(20), Chain::Base, None)?.encode_swap(swap, &context)
    }

    #[test]
    fn test_encode_dodo_amm_v2_zero_for_one() {
        let swap = swap_with_fee(Some(fee_attribute(5)), ZBTC, POLYMARKET);

        let hex_swap = encode(encode_swap(&swap).unwrap());

        assert_eq!(
            hex_swap,
            String::from(concat!(
                // component id (pool address)
                "4c02826fb6b8c385074ca959eea42bebee322231",
                // tokenIn
                "a4ec5895bdcd4b48a86839aaf0a263125eab997d",
                // tokenOut
                "c8c247c166a25972ec0f6f8c1ea04a2141073b07",
                // feeBps
                "0005",
            ))
        );
        write_calldata_to_file("test_encode_dodo_amm_v2_zero_for_one", hex_swap.as_str());
    }

    #[test]
    fn test_encode_dodo_amm_v2_one_for_zero() {
        let swap = swap_with_fee(Some(fee_attribute(5)), POLYMARKET, ZBTC);

        let hex_swap = encode(encode_swap(&swap).unwrap());

        assert_eq!(
            hex_swap,
            String::from(concat!(
                // component id (pool address)
                "4c02826fb6b8c385074ca959eea42bebee322231",
                // tokenIn
                "c8c247c166a25972ec0f6f8c1ea04a2141073b07",
                // tokenOut
                "a4ec5895bdcd4b48a86839aaf0a263125eab997d",
                // feeBps
                "0005",
            ))
        );
        write_calldata_to_file("test_encode_dodo_amm_v2_one_for_zero", hex_swap.as_str());
    }

    /// The fee travels as a big-endian uint16, including the factory's bound.
    #[rstest]
    #[case::zero(0, "0000")]
    #[case::thirty(30, "001e")]
    #[case::thousand(1000, "03e8")]
    #[case::bound(10_000, "2710")]
    fn test_encode_dodo_amm_v2_fee_bytes(#[case] fee: i64, #[case] expected: &str) {
        let swap = swap_with_fee(Some(fee_attribute(fee)), ZBTC, POLYMARKET);

        let encoded = encode_swap(&swap).unwrap();

        assert_eq!(encoded.len(), 62);
        assert_eq!(encode(&encoded[60..]), expected);
    }

    #[rstest]
    #[case::negative(Some(fee_attribute(-1)))]
    #[case::above_bound(Some(fee_attribute(10_001)))]
    #[case::above_uint16(Some(fee_attribute(70_000)))]
    #[case::empty(Some(Bytes::new()))]
    #[case::missing(None)]
    fn test_encode_dodo_amm_v2_rejects_fee(#[case] fee: Option<Bytes>) {
        let swap = swap_with_fee(fee, ZBTC, POLYMARKET);

        let result = encode_swap(&swap);

        assert!(matches!(result, Err(EncodingError::InvalidInput(_))), "{result:?}");
    }

    #[test]
    fn test_encode_dodo_amm_v2_rejects_invalid_component_id() {
        let swap = swap_on("not-a-pair", Some(fee_attribute(5)), ZBTC, POLYMARKET);

        let result = encode_swap(&swap);

        assert!(
            matches!(&result, Err(EncodingError::FatalError(msg)) if msg.contains("not-a-pair")),
            "{result:?}"
        );
    }

    #[test]
    fn test_dodo_amm_v2_encoder_rejects_other_chains() {
        let result = DodoAmmV2SwapEncoder::new(Bytes::zero(20), Chain::Ethereum, None);

        assert!(matches!(result, Err(EncodingError::FatalError(_))));
    }
}
