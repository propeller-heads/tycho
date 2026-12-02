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

/// Verified Ethereum mainnet `CurveLegacyAggregator` hook wrapping Curve StableSwap legacy pools
/// (pilot: Curve 3pool USDC/USDT, 0.1 bp author fee).
pub(super) const CURVE_LEGACY_AGGREGATOR_HOOK: &str = "0x651e29606fa573c44858f7a9dd1227de90ac2888";

/// `bytes4(keccak256("pseudoTotalValueLocked(bytes32)"))`
const PSEUDO_TVL_SELECTOR: &str = "2d910fb4";

pub(super) struct CurveLegacyMetadataGenerator {
    rpc_url: String,
}

impl CurveLegacyMetadataGenerator {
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

impl MetadataRequestGenerator for CurveLegacyMetadataGenerator {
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
            "curve_legacy".to_string(),
            format!("curve_legacy_balance_{target}_{}", component.id),
            component.id.clone(),
            MetadataRequestType::ComponentBalance,
            Box::new(balance_transport),
        )])
    }
}

pub(super) struct CurveLegacyMetadataResponseParser;

impl MetadataResponseParser for CurveLegacyMetadataResponseParser {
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
                "Limits metadata requests are not used by CurveLegacyAggregator".to_string(),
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
        integrations::curve_legacy::register_curve_legacy_integrations,
    };

    const PILOT_POOL_ID: &str =
        "0x92df714655dff6c088ec8fc61c02f57f204cd44394ac5d0dc359298816785cda";
    const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
    const USDT: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";

    fn create_test_block() -> Block {
        Block::new(
            26_501_000,
            Chain::Ethereum,
            Bytes::from("0x1234"),
            Bytes::from("0x5678"),
            NaiveDateTime::default(),
        )
    }

    fn create_pilot_component() -> ProtocolComponent {
        let mut static_attributes = HashMap::new();
        static_attributes.insert("hooks".to_string(), Bytes::from(CURVE_LEGACY_AGGREGATOR_HOOK));

        ProtocolComponent {
            id: PILOT_POOL_ID.to_string(),
            protocol_system: "uniswap_v4_hooks".to_string(),
            protocol_type_name: "uniswap_v4_pool".to_string(),
            chain: Chain::Ethereum,
            tokens: vec![Bytes::from(USDT), Bytes::from(USDC)],
            static_attributes,
            ..Default::default()
        }
    }

    #[test]
    fn test_generate_requests_encodes_pseudo_tvl_call() {
        let generator = CurveLegacyMetadataGenerator::new("http://localhost:8545".to_string());
        let component = create_pilot_component();
        let block = create_test_block();

        let requests = generator
            .generate_requests(&component, &block)
            .expect("should generate balance request");

        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(req.get_generator_name(), "curve_legacy");
        assert_eq!(req.component_id(), PILOT_POOL_ID);
        assert_eq!(*req.request_type(), MetadataRequestType::ComponentBalance);

        let transport = req
            .transport()
            .as_any()
            .downcast_ref::<RpcTransport>()
            .expect("should be RpcTransport");

        assert_eq!(transport.method(), "eth_call");
        assert_eq!(transport.params()[0]["to"], json!(CURVE_LEGACY_AGGREGATOR_HOOK));
        assert_eq!(
            transport.params()[0]["data"],
            json!(format!(
                "0x2d910fb4{}",
                PILOT_POOL_ID
                    .strip_prefix("0x")
                    .unwrap()
            ))
        );
        assert_eq!(transport.params()[1], json!(format!("0x{:x}", block.number)));
    }

    #[test]
    fn test_generate_requests_rejects_invalid_pool_id() {
        let generator = CurveLegacyMetadataGenerator::new("http://localhost:8545".to_string());
        let mut component = create_pilot_component();
        component.id = "0x1234".to_string();
        let block = create_test_block();

        let err = generator
            .generate_requests(&component, &block)
            .err()
            .expect("should fail on invalid PoolId");
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_parse_balance_response_orders_tokens_and_decodes_amounts() {
        let generator = CurveLegacyMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveLegacyMetadataResponseParser;
        let component = create_pilot_component();
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payload:
        // amount0 (USDC) = 22_613_092_913_115 (0x14910fb437db)
        // amount1 (USDT) = 112_812_279_260_538 (0x669a3f84957a)
        let response = json!(
            "0x000000000000000000000000000000000000000000000000000014910fb437db\
               0000000000000000000000000000000000000000000000000000669a3f84957a"
        );

        let parsed = parser
            .parse_response(&component, request, &response)
            .expect("should parse balances");

        match parsed {
            MetadataValue::Balances(balances) => {
                assert_eq!(balances.len(), 2);
                assert_eq!(
                    balances.get(&Bytes::from(USDC)),
                    Some(&Bytes::from(
                        "000000000000000000000000000000000000000000000000000014910fb437db"
                    ))
                );
                assert_eq!(
                    balances.get(&Bytes::from(USDT)),
                    Some(&Bytes::from(
                        "0000000000000000000000000000000000000000000000000000669a3f84957a"
                    ))
                );
            }
            MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
        }
    }

    #[test]
    fn test_parse_balance_response_rejects_short_payload() {
        let generator = CurveLegacyMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveLegacyMetadataResponseParser;
        let component = create_pilot_component();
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
    fn test_register_curve_legacy_integrations_routes_by_hook_address() {
        let mut generator_registry = MetadataGeneratorRegistry::new();
        let mut parser_registry = MetadataResponseParserRegistry::new();
        let mut provider_registry = ProviderRegistry::new();

        register_curve_legacy_integrations(
            &mut generator_registry,
            &mut parser_registry,
            &mut provider_registry,
            "http://localhost:8545".to_string(),
        );

        let component = create_pilot_component();
        let generator = generator_registry
            .get_generator_for_component(&component)
            .expect("registry lookup should succeed")
            .expect("CurveLegacyAggregator hook should resolve to a registered generator");

        let block = create_test_block();
        let requests = generator
            .generate_requests(&component, &block)
            .expect("registered generator should produce requests");
        assert_eq!(requests.len(), 1);
        assert!(parser_registry
            .get_parser(requests[0].get_generator_name())
            .is_some());
    }
}
