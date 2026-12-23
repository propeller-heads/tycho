use std::collections::HashMap;

use alloy::sol_types::SolValue;
use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::{constants::PAMM_ADDRESS_ATTRIBUTE, utils::bytes_to_address},
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// Encodes a swap on any pAMM implementing the standard `IPropAMM` interface pushed by Titan,
/// whether its components come from the price level stream, are indexed natively (`biconomy`) or
/// come from a book feed (`pamm:efficient_prop`, one listing door per component).
///
/// A single generic executor serves all such venues, so the pAMM address travels in the swap data
/// (packed `pamm ++ token_in ++ token_out`), taken from the component's `pamm_address` static
/// attribute, which every pAMM component carries.
#[derive(Clone)]
pub struct PropAMMSwapEncoder {
    executor_address: Bytes,
}

impl PropAMMSwapEncoder {
    fn pamm_address(swap: &Swap) -> Result<Bytes, EncodingError> {
        let component = swap.component();
        component
            .static_attributes
            .get(PAMM_ADDRESS_ATTRIBUTE)
            .cloned()
            .ok_or_else(|| {
                EncodingError::FatalError(format!(
                    "pAMM component {} is missing the {PAMM_ADDRESS_ATTRIBUTE} static \
                     attribute",
                    component.id
                ))
            })
    }
}

impl SwapEncoder for PropAMMSwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if !matches!(
            chain,
            Chain::Ethereum | Chain::Base | Chain::Bsc | Chain::Arbitrum | Chain::Robinhood
        ) {
            return Err(EncodingError::FatalError(format!(
                "pAMM swaps are not supported on {chain}"
            )));
        }

        Ok(Self { executor_address })
    }

    fn encode_swap(
        &self,
        swap: &Swap,
        _encoding_context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let pamm = bytes_to_address(&Self::pamm_address(swap)?)?;
        let token_in = bytes_to_address(&swap.token_in().address)?;
        let token_out = bytes_to_address(&swap.token_out().address)?;

        let args = (pamm, token_in, token_out);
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
    use std::str::FromStr;

    use alloy::{hex::encode, primitives::keccak256};
    use num_bigint::BigUint;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{
        evm::{
            constants::EFFICIENT_PROP_PROTOCOL_SYSTEM,
            swap_encoder::swap_encoder_registry::SwapEncoderRegistry,
            utils::write_calldata_to_file,
        },
        models::default_token,
    };

    // Must match what the Solidity integration test decodes the generated calldata against
    // (`contracts/test/protocols/PropAMM.t.sol`: `MOCK_PAMM`, `WETH_ADDR`, `USDC_ADDR`).
    const PAMM: &str = "1111111111111111111111111111111111111111";
    const WETH: &str = "c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
    const USDC: &str = "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";

    fn weth_usdc_component() -> ProtocolComponent {
        ProtocolComponent {
            // The id the price level stream produces: pamm ++ token0 ++ token1.
            id: format!("0x{PAMM}{WETH}{USDC}"),
            protocol_system: String::from("pricelevelstream:kipseli"),
            static_attributes: HashMap::from([(
                PAMM_ADDRESS_ATTRIBUTE.to_string(),
                Bytes::from(format!("0x{PAMM}").as_str()),
            )]),
            ..Default::default()
        }
    }

    fn encoder() -> PropAMMSwapEncoder {
        PropAMMSwapEncoder::new(Bytes::default(), Chain::Ethereum, None).unwrap()
    }

    fn encode_weth_usdc(component: ProtocolComponent) -> String {
        let token_in = Bytes::from(format!("0x{WETH}").as_str());
        let token_out = Bytes::from(format!("0x{USDC}").as_str());
        let swap = Swap::new(
            component,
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

        let encoded_swap = encoder()
            .encode_swap(&swap, &encoding_context)
            .unwrap();
        encode(&encoded_swap)
    }

    #[test]
    fn test_encode_propamm_weth_usdc() {
        let hex_swap = encode_weth_usdc(weth_usdc_component());

        assert_eq!(hex_swap, format!("{PAMM}{WETH}{USDC}"));
        write_calldata_to_file("test_encode_propamm_weth_usdc", hex_swap.as_str());
    }

    /// A listing door on Base, encoded through the encoder a Base registry resolves for
    /// `pamm:efficient_prop` from `test_executor_addresses.json` (Base's production
    /// `executor_addresses.json` lists `0xF30f4c985fCA63913f421F78058031FA6514eF7f`).
    /// `contracts/test/protocols/EfficientProp.t.sol` fills `EFFICIENT_PROP_DOOR` with these
    /// calldata through Base's `PropAMMExecutor`, both directions.
    #[test]
    fn test_encode_efficient_prop_listing_door_on_base() {
        // No door is pinned: the encoding names a placeholder, which the fork test that reads
        // these calldata replaces with the door it is given.
        let door = encode(&keccak256("efficient-prop-door")[12..]);
        const TEST_EXECUTOR: &str = "41c4c22b718af74c42aebd9eae99929f5f322039";
        const BASE_WETH: &str = "4200000000000000000000000000000000000006";
        const BASE_USDC: &str = "833589fcd6edb6e08f4c7c32d4f71b54bda02913";
        let registry = SwapEncoderRegistry::new(Chain::Base)
            .add_default_encoders(Some(
                std::fs::read_to_string("config/test_executor_addresses.json").unwrap(),
            ))
            .unwrap();
        let encoder = registry
            .get_encoder(EFFICIENT_PROP_PROTOCOL_SYSTEM)
            .unwrap();
        assert_eq!(encoder.executor_address(), &Bytes::from(format!("0x{TEST_EXECUTOR}").as_str()));

        for (token_in, token_out, identifier) in [
            (BASE_WETH, BASE_USDC, "test_encode_efficient_prop_weth_usdc"),
            (BASE_USDC, BASE_WETH, "test_encode_efficient_prop_usdc_weth"),
        ] {
            let component = ProtocolComponent {
                id: format!("0x{door}"),
                protocol_system: EFFICIENT_PROP_PROTOCOL_SYSTEM.to_string(),
                static_attributes: HashMap::from([(
                    PAMM_ADDRESS_ATTRIBUTE.to_string(),
                    Bytes::from(format!("0x{door}").as_str()),
                )]),
                ..Default::default()
            };
            let token_in = Bytes::from(format!("0x{token_in}").as_str());
            let token_out = Bytes::from(format!("0x{token_out}").as_str());
            let swap = Swap::new(
                component,
                default_token(token_in.clone()),
                default_token(token_out.clone()),
                BigUint::ZERO,
            );
            let encoding_context = EncodingContext {
                router_address: Some(Bytes::zero(20)),
                group_token_in: token_in.clone(),
                group_token_out: token_out.clone(),
                origin: None,
            };

            let hex_swap = encode(
                encoder
                    .encode_swap(&swap, &encoding_context)
                    .unwrap(),
            );

            assert_eq!(hex_swap, format!("{door}{}{}", encode(&token_in), encode(&token_out)));
            write_calldata_to_file(identifier, hex_swap.as_str());
        }
    }

    #[test]
    fn test_rejects_component_without_pamm_address() {
        let mut component = weth_usdc_component();
        component.static_attributes.clear();
        let swap = Swap::new(
            component,
            default_token(Bytes::from(format!("0x{WETH}").as_str())),
            default_token(Bytes::from(format!("0x{USDC}").as_str())),
            BigUint::ZERO,
        );
        let encoding_context = EncodingContext {
            router_address: Some(Bytes::zero(20)),
            group_token_in: Bytes::from(format!("0x{WETH}").as_str()),
            group_token_out: Bytes::from(format!("0x{USDC}").as_str()),
            origin: None,
        };

        let result = encoder().encode_swap(&swap, &encoding_context);
        assert!(result.is_err());
    }

    /// The encoder serves exactly the chains `executor_deployments.json` deploys a
    /// `PropAMMExecutor` on, whichever protocol system names it.
    #[test]
    fn test_propamm_chains_match_executor_deployments() {
        let deployments: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/executor_deployments.json"))
                .unwrap();

        for (name, executors) in deployments.as_object().unwrap() {
            let chain = Chain::from_str(name).unwrap();
            let deployed = executors
                .as_object()
                .unwrap()
                .values()
                .any(|executor| executor["contract"] == "PropAMMExecutor");
            assert_eq!(
                PropAMMSwapEncoder::new(Bytes::zero(20), chain, None).is_ok(),
                deployed,
                "{chain}"
            );
        }
    }

    #[test]
    fn test_encoder_rejects_unsupported_chain() {
        let error = PropAMMSwapEncoder::new(Bytes::zero(20), Chain::Polygon, None)
            .err()
            .unwrap();
        assert_eq!(
            error,
            EncodingError::FatalError("pAMM swaps are not supported on polygon".into())
        );
    }
}
