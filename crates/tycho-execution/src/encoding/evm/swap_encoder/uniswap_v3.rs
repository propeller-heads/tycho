use std::{collections::HashMap, str::FromStr};

use alloy::{primitives::Address, sol_types::SolValue};
use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::utils::{bytes_to_address, get_static_attribute, pad_or_truncate_to_size},
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};
/// Encodes a swap on a Uniswap V3 pool through the given executor address.
///
/// # Fields
/// * `executor_address` - The address of the executor contract that will perform the swap.
#[derive(Clone)]
pub struct UniswapV3SwapEncoder {
    executor_address: Bytes,
}

impl UniswapV3SwapEncoder {
    fn get_zero_to_one(sell_token_address: Address, buy_token_address: Address) -> bool {
        sell_token_address < buy_token_address
    }
}

impl SwapEncoder for UniswapV3SwapEncoder {
    fn new(
        executor_address: Bytes,
        _chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        Ok(Self { executor_address })
    }

    fn encode_swap(
        &self,
        swap: &Swap,
        _encoding_context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let token_in_address = bytes_to_address(&swap.token_in().address)?;
        let token_out_address = bytes_to_address(&swap.token_out().address)?;

        let zero_to_one = Self::get_zero_to_one(token_in_address, token_out_address);
        let component_id = Address::from_str(&swap.component().id)
            .map_err(|e| EncodingError::FatalError(format!("Invalid USV3 component id: {e}")))?;
        let pool_fee_bytes = get_static_attribute(swap, "fee")?;

        let pool_fee_u24 = pad_or_truncate_to_size::<3>(&pool_fee_bytes);

        let args = (token_in_address, token_out_address, pool_fee_u24, component_id, zero_to_one);

        Ok(args.abi_encode_packed())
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
    use num_bigint::{BigInt, BigUint};
    use rstest::rstest;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{
        evm::swap_encoder::uniswap_v3::UniswapV3SwapEncoder,
        models::{default_token, Swap},
    };

    /// The encoder left-pads the `fee` static attribute, which the Substreams packages emit with
    /// `BigInt::to_signed_bytes_be`, to the 3-byte fee field. Forks such as Lista V3 enable fees
    /// below every Uniswap V3 `FeeAmount` (fee 2 is the single byte `02`); the executor never
    /// reads the fee, so they encode like any other.
    #[rstest]
    #[case::uniswap_v3_fee_500(
        500,
        "0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640",
        "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        "0x6b175474e89094c44da98b954eedeac495271d0f",
        concat!(
            "c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2", // in token
            "6b175474e89094c44da98b954eedeac495271d0f", // out token
            "0001f4",                                   // fee
            "88e6a0c2ddd26feeb64f039a2c41296fcb3f5640", // pool id
            "00",                                       // zero for one
        )
    )]
    // Lista V3 USDT/USDC fee 2 pool on BSC; USDC -> USDT is one for zero.
    #[case::lista_v3_fee_2_below_fee_amount(
        2,
        "0x46eE2C5F2b9De7C6e08Ffe3Bde8Dd88A46D6f568",
        "0x8ac76a51cc950d9822d68b83fe1ad97b32cd580d",
        "0x55d398326f99059ff775485246999027b3197955",
        concat!(
            "8ac76a51cc950d9822d68b83fe1ad97b32cd580d", // in token
            "55d398326f99059ff775485246999027b3197955", // out token
            "000002",                                   // fee
            "46ee2c5f2b9de7c6e08ffe3bde8dd88a46d6f568", // pool id
            "00",                                       // zero for one
        )
    )]
    fn test_encode_uniswap_v3(
        #[case] fee: u32,
        #[case] pool_id: &str,
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] expected: &str,
    ) {
        let mut static_attributes: HashMap<String, Bytes> = HashMap::new();
        static_attributes.insert("fee".into(), Bytes::from(BigInt::from(fee).to_signed_bytes_be()));
        let pool = ProtocolComponent {
            id: String::from(pool_id),
            static_attributes,
            ..Default::default()
        };
        let token_in = Bytes::from(token_in);
        let token_out = Bytes::from(token_out);
        let swap = Swap::new(
            pool,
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
        let encoder = UniswapV3SwapEncoder::new(
            Bytes::from("0x543778987b293C7E8Cf0722BB2e935ba6f4068D4"),
            Chain::Ethereum,
            None,
        )
        .unwrap();

        let encoded_swap = encoder
            .encode_swap(&swap, &encoding_context)
            .unwrap();

        assert_eq!(encode(&encoded_swap), expected);
    }
}
