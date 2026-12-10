use std::collections::HashMap;

use serde_json::{json, Value};
use tycho_common::{
    models::{blockchain::Block, protocol::ProtocolComponent},
    Bytes,
};

use crate::extractor::dynamic_contract_indexer::hooks::component_metadata::{
    MetadataError, MetadataRequest, MetadataRequestGenerator, MetadataRequestType,
    MetadataResponseParser, MetadataValue, RpcTransport,
};

/// Verified Ethereum mainnet `CurveStableNGAggregator` hook wrapping the Curve StableNG
/// osETH/rETH pool (`0xe080027bd47353b5d1639772b4a75e9ed3658a0d`, 1 bp fee).
pub(super) const CURVE_STABLENG_OSETH_RETH_HOOK: &str =
    "0x347152e0c1914d166c8ea2ed745e5dc9e36c2888";

pub(super) const GENERATOR_NAME: &str = "curve_stableng_oseth_reth";

/// `bytes4(keccak256("pseudoTotalValueLocked(bytes32)"))`
const PSEUDO_TVL_SELECTOR: &str = "2d910fb4";

pub(super) struct CurveStableNGOsEthREthMetadataGenerator {
    rpc_url: String,
}

impl CurveStableNGOsEthREthMetadataGenerator {
    pub(super) fn new(rpc_url: String) -> Self {
        Self { rpc_url }
    }
}

fn encode_pseudo_tvl_calldata(component_id: &str) -> Result<String, MetadataError> {
    let raw = component_id
        .strip_prefix("0x")
        .or_else(|| component_id.strip_prefix("0X"))
        .unwrap_or(component_id);

    if raw.len() != 64
        || !raw
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return Err(MetadataError::GenerationFailed(format!(
            "Invalid Uniswap V4 PoolId for component {component_id}: expected 32-byte hex string"
        )));
    }

    Ok(format!("0x{PSEUDO_TVL_SELECTOR}{}", raw.to_ascii_lowercase()))
}

impl MetadataRequestGenerator for CurveStableNGOsEthREthMetadataGenerator {
    fn generate_requests(
        &self,
        component: &ProtocolComponent,
        block: &Block,
    ) -> Result<Vec<MetadataRequest>, MetadataError> {
        self.generate_balance_only_requests(component, block)
    }

    fn generate_balance_only_requests(
        &self,
        component: &ProtocolComponent,
        block: &Block,
    ) -> Result<Vec<MetadataRequest>, MetadataError> {
        let target = component
            .static_attributes
            .get("hooks")
            .ok_or_else(|| MetadataError::MissingData("hooks".to_string(), component.id.clone()))?;

        let calldata = encode_pseudo_tvl_calldata(&component.id)?;

        let balance_transport = RpcTransport::new(
            self.rpc_url.clone(),
            "eth_call".to_string(),
            vec![
                json!({
                    "data": calldata,
                    "to": target
                }),
                json!(format!("0x{:x}", block.number)),
            ],
        );

        Ok(vec![MetadataRequest::new(
            GENERATOR_NAME.to_string(),
            format!("{GENERATOR_NAME}_balance_{target}_{}", component.id),
            component.id.clone(),
            MetadataRequestType::ComponentBalance,
            Box::new(balance_transport),
        )])
    }
}

pub(super) struct CurveStableNGOsEthREthMetadataResponseParser;

impl MetadataResponseParser for CurveStableNGOsEthREthMetadataResponseParser {
    fn parse_response(
        &self,
        component: &ProtocolComponent,
        request: &MetadataRequest,
        response: &Value,
    ) -> Result<MetadataValue, MetadataError> {
        match request.request_type() {
            MetadataRequestType::ComponentBalance => {
                if component.tokens.len() < 2 {
                    return Err(MetadataError::MissingData(
                        "component must have at least 2 tokens".to_string(),
                        component.id.clone(),
                    ));
                }

                let mut sorted_tokens = component.tokens.clone();
                sorted_tokens.sort_unstable();
                let token_0 = &sorted_tokens[0];
                let token_1 = &sorted_tokens[1];

                let res_string =
                    serde_json::from_value::<String>(response.clone()).map_err(|e| {
                        MetadataError::GenerationFailed(format!(
                            "Balance response is not a string: {e}"
                        ))
                    })?;
                let res_str = res_string
                    .strip_prefix("0x")
                    .or_else(|| res_string.strip_prefix("0X"))
                    .unwrap_or(&res_string);

                if res_str.len() < 128
                    || !res_str[0..128]
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit())
                {
                    return Err(MetadataError::GenerationFailed(format!(
                        "Balance response invalid or too short: expected 128 hex chars, got {}",
                        res_str.len()
                    )));
                }

                let balance_0 = Bytes::from(&res_str[0..64]);
                let balance_1 = Bytes::from(&res_str[64..128]);

                let mut balances = HashMap::new();
                balances.insert(token_0.clone(), balance_0);
                balances.insert(token_1.clone(), balance_1);

                Ok(MetadataValue::Balances(balances))
            }
            MetadataRequestType::Limits { .. } => Err(MetadataError::GenerationFailed(
                "Limits metadata requests are not used by Curve StableNG osETH/rETH hook"
                    .to_string(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDateTime;
    use serde_json::json;
    use tycho_common::models::{blockchain::Block, protocol::ProtocolComponent, Chain};

    use super::*;
    use crate::extractor::dynamic_contract_indexer::hooks::{
        component_metadata::{
            MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
        },
        integrations::curve_stableng_oseth_reth::register_curve_stableng_oseth_reth_integrations,
    };

    const RETH: &str = "0xae78736cd615f374d3085123a210448e74fc6393";
    const OSETH: &str = "0xf1c9acdc66974dfb6decb12aa385b9cd01190e38";
    const OSETH_RETH_POOL_ID: &str =
        "0x091c2e1daf8403a1cf288aac0f037f0c291bd3d487ce971958682a4dd2d0b1c6";

    fn create_test_block() -> Block {
        Block::new(
            26_537_614,
            Chain::Ethereum,
            Bytes::from("0x1234"),
            Bytes::from("0x5678"),
            NaiveDateTime::default(),
        )
    }

    fn create_component(hook: &str, pool_id: &str, tokens: Vec<&str>) -> ProtocolComponent {
        let mut static_attributes = HashMap::new();
        static_attributes.insert("hooks".to_string(), Bytes::from(hook));

        ProtocolComponent {
            id: pool_id.to_string(),
            protocol_system: "uniswap_v4_hooks".to_string(),
            protocol_type_name: "uniswap_v4_pool".to_string(),
            chain: Chain::Ethereum,
            tokens: tokens
                .into_iter()
                .map(Bytes::from)
                .collect(),
            static_attributes,
            ..Default::default()
        }
    }

    #[test]
    fn test_generate_requests_encodes_pseudo_tvl_call() {
        let generator =
            CurveStableNGOsEthREthMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();
        let component =
            create_component(CURVE_STABLENG_OSETH_RETH_HOOK, OSETH_RETH_POOL_ID, vec![OSETH, RETH]);

        let requests = generator
            .generate_requests(&component, &block)
            .expect("should generate balance request");

        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(req.get_generator_name(), GENERATOR_NAME);
        assert_eq!(req.component_id(), OSETH_RETH_POOL_ID);
        assert_eq!(*req.request_type(), MetadataRequestType::ComponentBalance);

        let transport = req
            .transport()
            .as_any()
            .downcast_ref::<RpcTransport>()
            .expect("should be RpcTransport");

        assert_eq!(transport.method(), "eth_call");
        assert_eq!(transport.params()[0]["to"], json!(CURVE_STABLENG_OSETH_RETH_HOOK));
        assert_eq!(
            transport.params()[0]["data"],
            json!(format!(
                "0x2d910fb4{}",
                OSETH_RETH_POOL_ID
                    .strip_prefix("0x")
                    .unwrap()
            ))
        );
        assert_eq!(transport.params()[1], json!(format!("0x{:x}", block.number)));
    }

    #[test]
    fn test_generate_requests_rejects_missing_hooks_attribute() {
        let generator =
            CurveStableNGOsEthREthMetadataGenerator::new("http://localhost:8545".to_string());
        let mut component =
            create_component(CURVE_STABLENG_OSETH_RETH_HOOK, OSETH_RETH_POOL_ID, vec![RETH, OSETH]);
        component
            .static_attributes
            .remove("hooks");
        let block = create_test_block();

        let err = generator
            .generate_requests(&component, &block)
            .err()
            .expect("should fail when hooks attribute is missing");
        assert!(matches!(err, MetadataError::MissingData(_, _)));
    }

    #[test]
    fn test_generate_requests_rejects_invalid_pool_id() {
        let generator =
            CurveStableNGOsEthREthMetadataGenerator::new("http://localhost:8545".to_string());
        let component =
            create_component(CURVE_STABLENG_OSETH_RETH_HOOK, "0x1234", vec![RETH, OSETH]);
        let block = create_test_block();

        let err = generator
            .generate_requests(&component, &block)
            .err()
            .expect("should fail on invalid PoolId");
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_parse_balance_response_oseth_reth_mainnet_parity() {
        let generator =
            CurveStableNGOsEthREthMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveStableNGOsEthREthMetadataResponseParser;
        let block = create_test_block();

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payload at block 26537614,
        // verified 0-wei identical to Curve StableNG pool 0xe080027bd47353b5d1639772b4a75e9ed3658a0d:
        // amount0 (rETH,  token0) = 2_901_683_957_265_452_733_059 (0x9d4cf4495a390f9283)
        // amount1 (osETH, token1) = 2_059_424_261_881_717_663_059 (0x6fa440bee250d12553)
        let response = json!(
            "0x00000000000000000000000000000000000000000000009d4cf4495a390f9283\
               00000000000000000000000000000000000000000000006fa440bee250d12553"
        );

        // Verify both unsorted [osETH, rETH] and sorted [rETH, osETH] token inputs map cleanly.
        for tokens in [vec![OSETH, RETH], vec![RETH, OSETH]] {
            let component =
                create_component(CURVE_STABLENG_OSETH_RETH_HOOK, OSETH_RETH_POOL_ID, tokens);
            let request = &generator
                .generate_balance_only_requests(&component, &block)
                .unwrap()[0];

            let parsed = parser
                .parse_response(&component, request, &response)
                .expect("should parse rETH/osETH balances");

            match parsed {
                MetadataValue::Balances(balances) => {
                    assert_eq!(balances.len(), 2);
                    assert_eq!(
                        balances.get(&Bytes::from(RETH)),
                        Some(&Bytes::from(
                            "00000000000000000000000000000000000000000000009d4cf4495a390f9283"
                        ))
                    );
                    assert_eq!(
                        balances.get(&Bytes::from(OSETH)),
                        Some(&Bytes::from(
                            "00000000000000000000000000000000000000000000006fa440bee250d12553"
                        ))
                    );
                }
                MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
            }
        }
    }

    #[test]
    fn test_parse_balance_response_rejects_short_payload() {
        let generator =
            CurveStableNGOsEthREthMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveStableNGOsEthREthMetadataResponseParser;
        let component =
            create_component(CURVE_STABLENG_OSETH_RETH_HOOK, OSETH_RETH_POOL_ID, vec![RETH, OSETH]);
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        let err = parser
            .parse_response(&component, request, &json!("0x1234"))
            .unwrap_err();
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_parse_balance_response_rejects_non_hex_payload() {
        let generator =
            CurveStableNGOsEthREthMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveStableNGOsEthREthMetadataResponseParser;
        let component =
            create_component(CURVE_STABLENG_OSETH_RETH_HOOK, OSETH_RETH_POOL_ID, vec![RETH, OSETH]);
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        let bad_payload = format!("0x{}", "z".repeat(128));
        let err = parser
            .parse_response(&component, request, &json!(bad_payload))
            .unwrap_err();
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_parse_balance_response_rejects_too_few_tokens() {
        let generator =
            CurveStableNGOsEthREthMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveStableNGOsEthREthMetadataResponseParser;
        let component =
            create_component(CURVE_STABLENG_OSETH_RETH_HOOK, OSETH_RETH_POOL_ID, vec![RETH]);
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        let response = json!(
            "0x00000000000000000000000000000000000000000000009d4cf4495a390f9283\
               00000000000000000000000000000000000000000000006fa440bee250d12553"
        );
        let err = parser
            .parse_response(&component, request, &response)
            .unwrap_err();
        assert!(matches!(err, MetadataError::MissingData(_, _)));
    }

    #[test]
    fn test_register_curve_stableng_oseth_reth_integrations_routes_by_address() {
        let mut generator_registry = MetadataGeneratorRegistry::new();
        let mut parser_registry = MetadataResponseParserRegistry::new();
        let mut provider_registry = ProviderRegistry::new();

        register_curve_stableng_oseth_reth_integrations(
            &mut generator_registry,
            &mut parser_registry,
            &mut provider_registry,
            "http://localhost:8545",
        );

        let block = create_test_block();
        let component =
            create_component(CURVE_STABLENG_OSETH_RETH_HOOK, OSETH_RETH_POOL_ID, vec![RETH, OSETH]);
        let generator = generator_registry
            .get_generator_for_component(&component)
            .expect("registry lookup should succeed")
            .expect("Curve StableNG osETH/rETH hook should resolve to a registered generator");

        let requests = generator
            .generate_requests(&component, &block)
            .expect("registered generator should produce requests");
        assert_eq!(requests.len(), 1);
        assert!(parser_registry
            .get_parser(requests[0].get_generator_name())
            .is_some());

        let unknown = create_component(
            "0x1111111111111111111111111111111111111111",
            OSETH_RETH_POOL_ID,
            vec![RETH, OSETH],
        );
        assert!(generator_registry
            .get_generator_for_component(&unknown)
            .expect("registry lookup should succeed")
            .is_none());
    }
}
