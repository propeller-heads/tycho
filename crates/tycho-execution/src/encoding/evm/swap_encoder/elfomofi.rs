use std::collections::HashMap;

use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::{constants::ELFOMOFI_PROTOCOL_SYSTEM, swap_encoder::token_pair::encode_token_pair},
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// The chains ElFomoFi's router is deployed on, all at one address.
pub(super) const ELFOMOFI_CHAINS: [Chain; 3] = [Chain::Base, Chain::Bsc, Chain::Robinhood];

/// Encodes an ElFomoFi swap as tokenIn (20 bytes) and tokenOut (20), matching `ElfomofiExecutor`.
///
/// The swap carries no minimum of its own: as for the other pAMMs, the route's `min_amount_out`
/// is the price check. ElFomoFi pays at most the output at the end of its book and keeps the
/// whole input, so the solver sizes each swap within the book's `get_limits`.
#[derive(Clone)]
pub struct ElfomofiSwapEncoder {
    executor_address: Bytes,
    chain: Chain,
}

impl SwapEncoder for ElfomofiSwapEncoder {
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
        encode_token_pair(swap, self.chain, ELFOMOFI_PROTOCOL_SYSTEM, "ElFomoFi")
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
    use std::str::FromStr;

    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{evm::utils::write_calldata_to_file, models::default_token};

    const WETH: &str = "0x4200000000000000000000000000000000000006";
    const USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";

    fn component() -> ProtocolComponent {
        ProtocolComponent {
            id: "elfomofi-weth-usdc".to_string(),
            protocol_system: ELFOMOFI_PROTOCOL_SYSTEM.to_string(),
            chain: Chain::Base,
            tokens: vec![Bytes::from(WETH), Bytes::from(USDC)],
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
        ElfomofiSwapEncoder::new(Bytes::zero(20), Chain::Base, None)?.encode_swap(swap, &context)
    }

    fn reason(result: Result<Vec<u8>, EncodingError>) -> String {
        let error = result.unwrap_err();
        assert!(matches!(error, EncodingError::InvalidInput(_)), "{error}");
        error.to_string()
    }

    /// tokenIn then tokenOut, in either direction of the pair.
    #[rstest]
    #[case::sell_weth(WETH, USDC, Some("test_encode_elfomofi"))]
    #[case::buy_weth(USDC, WETH, None)]
    fn test_encode_elfomofi(
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] calldata_name: Option<&str>,
    ) {
        let encoded = encode(&swap(component(), token_in, token_out)).unwrap();

        assert_eq!(hex::encode(&encoded), format!("{}{}", &token_in[2..], &token_out[2..]));
        if let Some(name) = calldata_name {
            // `ElfomofiExecutorTest` decodes this swap data.
            write_calldata_to_file(name, &hex::encode(&encoded));
        }
    }

    /// The swap's estimate and `user_data` do not change the swap data: the route's
    /// `min_amount_out` is the price check.
    #[test]
    fn test_encode_elfomofi_ignores_estimate_and_user_data() {
        let plain = encode(&swap(component(), WETH, USDC)).unwrap();
        let annotated = swap(component(), WETH, USDC)
            .with_estimated_amount_in(BigUint::from(5u8))
            .with_user_data(Bytes::from(br#"{"min_amount_out":"1"}"#.to_vec()));

        assert_eq!(encode(&annotated).unwrap(), plain);
    }

    /// The pair checks of [`encode_token_pair`] apply: a component of another venue is refused.
    #[test]
    fn test_encode_elfomofi_refuses_another_venues_component() {
        let component = ProtocolComponent { protocol_system: "baibai".into(), ..component() };

        let reason = reason(encode(&swap(component, WETH, USDC)));

        assert!(reason.contains("ElFomoFi swap on component"), "{reason}");
        assert!(reason.contains("belongs to baibai"), "{reason}");
    }

    #[test]
    fn test_elfomofi_encoder_refuses_other_chains() {
        assert!(ElfomofiSwapEncoder::new(Bytes::zero(20), Chain::Ethereum, None).is_err());
    }

    /// The encoder serves exactly the chains `executor_deployments.json` deploys
    /// `ElfomofiExecutor` on.
    #[test]
    fn test_elfomofi_chains_match_executor_deployments() {
        let deployments: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/executor_deployments.json"))
                .unwrap();
        let mut deployed = Vec::new();
        for (chain, executors) in deployments.as_object().unwrap() {
            if executors
                .get(ELFOMOFI_PROTOCOL_SYSTEM)
                .is_some()
            {
                deployed.push(Chain::from_str(chain).unwrap());
            }
        }
        deployed.sort_by_key(|chain| chain.to_string());
        let mut chains = ELFOMOFI_CHAINS.to_vec();
        chains.sort_by_key(|chain| chain.to_string());

        assert_eq!(deployed, chains);
    }
}
