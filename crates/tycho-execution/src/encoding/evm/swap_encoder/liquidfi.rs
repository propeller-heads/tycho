use std::collections::HashMap;

use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::constants::{LIQUIDFI_PROTOCOL_SYSTEM, ROUTER_ETH_ADDRESS},
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// The chains LiquidFi's entry is deployed on, at one address.
pub(super) const LIQUIDFI_CHAINS: [Chain; 2] = [Chain::Base, Chain::Bsc];

/// Encodes a LiquidFi swap as tokenIn (20 bytes) and tokenOut (20), matching `LiquidfiExecutor`.
///
/// The executor forwards any bytes after the tokens as the entry's discount voucher; this encoder
/// sends none, so every swap trades at the venue's standard price. The swap carries no minimum of
/// its own: the venue reverts a swap past its capacity rather than filling part of it, and the
/// route's `min_amount_out` is the price check.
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
        _context: &EncodingContext,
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
            if token.len() != 20 ||
                token.iter().all(|byte| *byte == 0) ||
                *token == *ROUTER_ETH_ADDRESS
            {
                return Err(invalid(swap, format!("trades {token}, which is not an ERC20")));
            }
            if !component.tokens.contains(token) {
                return Err(invalid(swap, format!("does not trade {token}")));
            }
        }
        let mut data = Vec::with_capacity(40);
        data.extend_from_slice(token_in);
        data.extend_from_slice(token_out);
        Ok(data)
    }

    fn executor_address(&self) -> &Bytes {
        &self.executor_address
    }

    fn clone_box(&self) -> Box<dyn SwapEncoder> {
        Box::new(self.clone())
    }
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
    #[case::not_an_address(component(), "0x4200", USDT, "not an ERC20")]
    fn test_encode_liquidfi_refuses_swap(
        #[case] component: ProtocolComponent,
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] expected: &str,
    ) {
        let reason = reason(encode(&swap(component, token_in, token_out)));

        assert!(reason.contains(expected), "{reason}");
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
