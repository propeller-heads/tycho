//! The swap data of the pAMM executors that take only a token pair: tokenIn then tokenOut.

use tycho_common::models::Chain;

use crate::encoding::{errors::EncodingError, evm::constants::ROUTER_ETH_ADDRESS, models::Swap};

/// The swap's tokenIn (20 bytes) and tokenOut (20). Refuses a swap the venue would revert, or one
/// priced on another venue: the component must belong to `protocol_system` on `chain` and trade
/// both tokens, which must be ERC20s. `venue` names the venue in the errors.
pub(super) fn encode_token_pair(
    swap: &Swap,
    chain: Chain,
    protocol_system: &str,
    venue: &str,
) -> Result<Vec<u8>, EncodingError> {
    let invalid = |reason: String| {
        EncodingError::InvalidInput(format!(
            "{venue} swap on component {} {reason}",
            swap.component().id
        ))
    };
    let component = swap.component();
    if component.protocol_system != protocol_system {
        return Err(invalid(format!(
            "belongs to {}, not {protocol_system}",
            component.protocol_system
        )));
    }
    if component.chain != chain {
        return Err(invalid(format!("is on {}, not {chain}", component.chain)));
    }
    let (token_in, token_out) = (&swap.token_in().address, &swap.token_out().address);
    if token_in == token_out {
        return Err(invalid(format!("swaps {token_in} for itself")));
    }
    for token in [token_in, token_out] {
        if token.len() != 20 {
            return Err(invalid(format!("trades {token}, which is not a 20-byte address")));
        }
        if token.iter().all(|byte| *byte == 0) || *token == *ROUTER_ETH_ADDRESS {
            return Err(invalid(format!("trades {token}, which is not an ERC20")));
        }
        if !component.tokens.contains(token) {
            return Err(invalid(format!("does not trade {token}")));
        }
    }
    let mut data = Vec::with_capacity(40);
    data.extend_from_slice(token_in);
    data.extend_from_slice(token_out);
    Ok(data)
}

#[cfg(test)]
mod tests {
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::{models::protocol::ProtocolComponent, Bytes};

    use super::*;
    use crate::encoding::models::default_token;

    const PROTOCOL_SYSTEM: &str = "pamm:test";
    const WETH: &str = "0x4200000000000000000000000000000000000006";
    const USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
    const OTHER: &str = "0x3333333333333333333333333333333333333333";

    fn component() -> ProtocolComponent {
        ProtocolComponent {
            id: "test-weth-usdc".to_string(),
            protocol_system: PROTOCOL_SYSTEM.to_string(),
            chain: Chain::Base,
            tokens: vec![Bytes::from(WETH), Bytes::from(USDC)],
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
        encode_token_pair(&swap, Chain::Base, PROTOCOL_SYSTEM, "Test")
    }

    /// tokenIn then tokenOut, in either direction of the pair.
    #[rstest]
    #[case::sell_weth(WETH, USDC)]
    #[case::buy_weth(USDC, WETH)]
    fn test_encode_token_pair(#[case] token_in: &str, #[case] token_out: &str) {
        let encoded = encode(component(), token_in, token_out).unwrap();

        assert_eq!(hex::encode(&encoded), format!("{}{}", &token_in[2..], &token_out[2..]));
    }

    #[rstest]
    #[case::other_protocol(ProtocolComponent { protocol_system: "baibai".into(), ..component() }, WETH, USDC, "belongs to baibai")]
    #[case::other_chain(ProtocolComponent { chain: Chain::Bsc, ..component() }, WETH, USDC, "is on bsc")]
    #[case::token_outside_the_pair(component(), WETH, OTHER, "does not trade")]
    #[case::same_token(component(), WETH, WETH, "for itself")]
    #[case::zero_address(
        component(),
        "0x0000000000000000000000000000000000000000",
        USDC,
        "not an ERC20"
    )]
    #[case::router_eth_marker(
        component(),
        "0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE",
        USDC,
        "not an ERC20"
    )]
    #[case::not_an_address(component(), "0x4200", USDC, "not a 20-byte address")]
    fn test_encode_token_pair_refuses_swap(
        #[case] component: ProtocolComponent,
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] expected: &str,
    ) {
        let error = encode(component, token_in, token_out).unwrap_err();

        assert!(matches!(error, EncodingError::InvalidInput(_)), "{error}");
        let reason = error.to_string();
        assert!(reason.contains("Test swap on component test-weth-usdc"), "{reason}");
        assert!(reason.contains(expected), "{reason}");
    }
}
