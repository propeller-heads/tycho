use std::collections::HashMap;

use alloy::primitives::{address, Address};
use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::utils::{bytes_to_address, convert_to_router_token},
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

// BSC deployment. The indexer represents native BNB with the zero address.
const CORE: Address = address!("00008a130e1a6b9195c17818cacf5d9990aa1b99");
const CASH: Address = address!("55d398326f99059ff775485246999027b3197955");

/// Packs the V2 lane ID (8 bytes), input and output tokens (20 bytes each).
/// The executor's core is immutable. A V1 pool address cannot identify a V2 lane.
#[derive(Clone)]
pub struct LunarBaseV2SwapEncoder {
    executor_address: Bytes,
}

impl SwapEncoder for LunarBaseV2SwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if chain != Chain::Bsc {
            return Err(EncodingError::FatalError(format!(
                "LunarBase V2 is not supported on {chain}"
            )));
        }
        Ok(Self { executor_address })
    }

    fn encode_swap(
        &self,
        swap: &Swap,
        _context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let component = swap.component();
        let invalid = |reason: &str| {
            EncodingError::InvalidInput(format!(
                "LunarBase V2 component {}: {reason}",
                component.id
            ))
        };
        if component.protocol_system != "lunarbase_v2" || component.chain != Chain::Bsc {
            return Err(invalid("wrong protocol or chain"));
        }
        let token_in = bytes_to_address(&swap.token_in().address)?;
        let token_out = bytes_to_address(&swap.token_out().address)?;
        let base = if token_in == CASH { token_out } else { token_in };
        if token_in == token_out ||
            base == convert_to_router_token(Address::ZERO) ||
            ![token_in, token_out].contains(&CASH) ||
            component.tokens.len() != 2 ||
            !component
                .tokens
                .contains(&swap.token_in().address) ||
            !component
                .tokens
                .contains(&swap.token_out().address)
        {
            return Err(invalid("wrong token pair"));
        }
        let id = component
            .id
            .strip_prefix("0x")
            .filter(|hex| hex.len() == 56)
            .ok_or_else(|| invalid("expected 0x and a 28-byte component ID"))?;
        let id = alloy::hex::decode_to_array::<_, 28>(id)
            .map_err(|err| invalid(&format!("invalid component ID: {err}")))?;
        let (core, lane) = id.split_at(20);
        if core != CORE.as_slice() {
            return Err(invalid("wrong core"));
        }
        // New lanes on this core need no encoder change. The executor checks
        // the lane against the core before the router approves any token.
        for (key, expected) in [
            ("core", CORE.as_slice()),
            ("cash", CASH.as_slice()),
            ("base", base.as_slice()),
            ("lane_id", lane),
        ] {
            if component
                .static_attributes
                .get(key)
                .map(Bytes::as_ref) !=
                Some(expected)
            {
                return Err(invalid(&format!("missing or inconsistent {key}")));
            }
        }

        let token_in = convert_to_router_token(token_in);
        let token_out = convert_to_router_token(token_out);
        Ok([lane, token_in.as_slice(), token_out.as_slice()].concat())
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
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{
        evm::{
            swap_encoder::swap_encoder_registry::SwapEncoderRegistry, utils::write_calldata_to_file,
        },
        models::default_token,
    };

    const BNB: &str = "0x0000000000000000000000000000000000000000";
    const USDT: &str = "0x55d398326f99059ff775485246999027b3197955";
    const BTCB: &str = "0x7130d2a12b9bcbfae4f2634d864a1ee1ce3ead9c";
    const NVDAB: &str = "0x02fca66c1d1afb4e2a7884261eb00f63598a7436";

    fn component(lane: u64, asset: &str) -> ProtocolComponent {
        let core = "0x00008a130e1a6b9195c17818cacf5d9990aa1b99";
        ProtocolComponent {
            id: format!("{core}{lane:016x}"),
            protocol_system: "lunarbase_v2".to_string(),
            chain: Chain::Bsc,
            tokens: vec![Bytes::from(asset), Bytes::from(USDT)],
            static_attributes: HashMap::from([
                ("base".to_string(), Bytes::from(asset)),
                ("cash".to_string(), Bytes::from(USDT)),
                ("core".to_string(), Bytes::from(core)),
                ("lane_id".to_string(), Bytes::from(lane.to_be_bytes().as_slice())),
            ]),
            ..Default::default()
        }
    }

    fn encode(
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
        let context = EncodingContext {
            router_address: None,
            group_token_in: Bytes::from(token_in),
            group_token_out: Bytes::from(token_out),
            origin: None,
        };
        let registry = SwapEncoderRegistry::new(Chain::Bsc).add_default_encoders(Some(
            include_str!("../../../../config/test_executor_addresses.json").to_string(),
        ))?;
        registry
            .get_encoder("lunarbase_v2")
            .unwrap()
            .encode_swap(&swap, &context)
    }

    #[test]
    fn test_encode_lunarbase_v2() {
        let sell = encode(component(0, BNB), BNB, USDT).unwrap();
        let buy = encode(component(0, BNB), USDT, BNB).unwrap();
        assert_eq!(
            hex::encode(&sell),
            concat!(
                "0000000000000000",
                "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                "55d398326f99059ff775485246999027b3197955",
            )
        );
        assert_eq!(
            hex::encode(buy),
            concat!(
                "0000000000000000",
                "55d398326f99059ff775485246999027b3197955",
                "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            )
        );
        write_calldata_to_file("test_encode_lunarbase_v2", &hex::encode(sell));
    }

    #[rstest]
    #[case(1, NVDAB)]
    #[case(2, BTCB)]
    #[case::new_lane(0x0102_0304_0506_0708, "0x1234567890123456789012345678901234567890")]
    fn encodes_erc20_in_both_directions(#[case] lane: u64, #[case] asset: &str) {
        let sell = encode(component(lane, asset), asset, USDT).unwrap();
        let buy = encode(component(lane, asset), USDT, asset).unwrap();
        let base = &asset[2..];
        let cash = &USDT[2..];
        assert_eq!(hex::encode(sell), format!("{lane:016x}{base}{cash}"));
        assert_eq!(hex::encode(buy), format!("{lane:016x}{cash}{base}"));
    }

    #[test]
    fn rejects_legacy_pool_wrong_core_or_mismatched_lane() {
        let valid = component(0, BNB);
        for id in [
            "0x00007904d186680c709519e71f4dc3e2df8f1b99",
            "0x00007904d186680c709519e71f4dc3e2df8f1b990000000000000000",
            "0x00008a130e1a6b9195c17818cacf5d9990aa1b990000000000000002",
        ] {
            let invalid = ProtocolComponent { id: id.to_string(), ..valid.clone() };
            assert!(encode(invalid, BNB, USDT).is_err());
        }
        for key in ["core", "cash", "base", "lane_id"] {
            let mut inconsistent = valid.clone();
            inconsistent
                .static_attributes
                .insert(key.into(), Bytes::from(BTCB));
            assert!(encode(inconsistent, BNB, USDT).is_err());
        }
    }

    #[test]
    fn rejects_wrong_chain_protocol_or_tokens() {
        assert!(LunarBaseV2SwapEncoder::new(Bytes::zero(20), Chain::Base, None).is_err());
        let valid = component(0, BNB);
        let sentinel = "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
        assert!(encode(component(0, sentinel), sentinel, USDT).is_err());
        assert!(encode(valid.clone(), USDT, USDT).is_err());
        assert!(encode(valid.clone(), BTCB, USDT).is_err());
        assert!(encode(valid.clone(), BNB, BTCB).is_err());
        let legacy = ProtocolComponent { protocol_system: "lunarbase".into(), ..valid.clone() };
        assert!(encode(legacy, BNB, USDT).is_err());
        let wrong_chain = ProtocolComponent { chain: Chain::Base, ..valid.clone() };
        assert!(encode(wrong_chain, BNB, USDT).is_err());
        let mut incomplete = valid;
        incomplete
            .static_attributes
            .remove("lane_id");
        assert!(encode(incomplete, BNB, USDT).is_err());
    }
}
