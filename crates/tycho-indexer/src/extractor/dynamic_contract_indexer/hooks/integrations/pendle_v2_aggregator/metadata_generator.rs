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

/// Verified, immutable Ethereum mainnet `PendleV2MultiAggregator` hook wrapping 7 Pendle V2 2027
/// PT/underlying markets (siUSD, sUSDfr, sUSDe, wstETH, strUSD, fxSAVE, stcUSD; 1 bp fee).
pub(super) const PENDLE_V2_AGGREGATOR_HOOK_A: &str = "0x0d4590842d8c0d59f6889d52d0914ae8127e2888";

/// Verified, immutable Ethereum mainnet `PendleV2MultiAggregator` hook wrapping 3 Pendle V2 2027
/// PT/underlying markets (USDe, sUSDD, apyUSD; 1 bp fee).
pub(super) const PENDLE_V2_AGGREGATOR_HOOK_B: &str = "0x9b034183e4b4aabcf6895df5f9af32d5cb1e2888";

pub(super) const PENDLE_V2_AGGREGATOR_HOOKS: &[&str] =
    &[PENDLE_V2_AGGREGATOR_HOOK_A, PENDLE_V2_AGGREGATOR_HOOK_B];

pub(super) const GENERATOR_NAME: &str = "pendle_v2_aggregator";

/// `bytes4(keccak256("pseudoTotalValueLocked(bytes32)"))`
const PSEUDO_TVL_SELECTOR: &str = "2d910fb4";

pub(super) struct PendleV2AggregatorMetadataGenerator {
    rpc_url: String,
}

impl PendleV2AggregatorMetadataGenerator {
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

impl MetadataRequestGenerator for PendleV2AggregatorMetadataGenerator {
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

pub(super) struct PendleV2AggregatorMetadataResponseParser;

impl MetadataResponseParser for PendleV2AggregatorMetadataResponseParser {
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
                "Limits metadata requests are not used by Pendle V2 aggregator hooks".to_string(),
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
        integrations::pendle_v2_aggregator::register_pendle_v2_aggregator_integrations,
    };

    const PT_SIUSD_7JAN2027: &str = "0x76543ac61ba84c6feeee76c6a918127bf0ca5fd1";
    const SIUSD: &str = "0xdbdc1ef57537e34680b898e1febd3d68c7389bcb";
    const SIUSD_POOL_ID: &str =
        "0x9136319e7a30dc2a01008c55862707fbc53d0b1b9b0ff9d4366c48a4da9a72c8";

    const WSTETH: &str = "0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0";
    const PT_STETH_30DEC2027: &str = "0xb253eff1104802b97ac7e3ac9fdd73aece295a2c";
    const WSTETH_POOL_ID: &str =
        "0xd24579077b7b36abb8c9062183fa7af6fa1242cae10c811647f2c418fdc98dec";

    const PT_USDE_30NOV2027: &str = "0x247934a535e4a37b95c13feb7efef778e39dc7e5";
    const USDE: &str = "0x4c9edd5852cd905f086c759e8383e09bff1e68b3";
    const USDE_POOL_ID: &str =
        "0x333138721e27dd31f923feb02923e893220d51ea5a00b4a5c1b108333f937571";

    const APYUSD: &str = "0x38eeb52f0771140d10c4e9a9a72349a329fe8a6a";
    const PT_APYUSD_11FEB2027: &str = "0x60b1e75ede859e496c281d308bc94b6965ac4847";
    const APYUSD_POOL_ID: &str =
        "0xf73d0714be2f4379413f30a6089f32364f6ebd961d1fbad3f65cedebd7a926a8";

    fn create_test_block() -> Block {
        Block::new(
            26_537_040,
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
    fn test_generate_requests_encodes_pseudo_tvl_call_for_all_hooks() {
        let generator =
            PendleV2AggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();

        let cases = [
            (PENDLE_V2_AGGREGATOR_HOOK_A, SIUSD_POOL_ID, vec![SIUSD, PT_SIUSD_7JAN2027]),
            (PENDLE_V2_AGGREGATOR_HOOK_A, WSTETH_POOL_ID, vec![PT_STETH_30DEC2027, WSTETH]),
            (PENDLE_V2_AGGREGATOR_HOOK_B, USDE_POOL_ID, vec![USDE, PT_USDE_30NOV2027]),
            (PENDLE_V2_AGGREGATOR_HOOK_B, APYUSD_POOL_ID, vec![PT_APYUSD_11FEB2027, APYUSD]),
        ];

        for (hook, pool_id, tokens) in cases {
            let component = create_component(hook, pool_id, tokens);
            let requests = generator
                .generate_requests(&component, &block)
                .expect("should generate balance request");

            assert_eq!(requests.len(), 1);
            let req = &requests[0];
            assert_eq!(req.get_generator_name(), GENERATOR_NAME);
            assert_eq!(req.component_id(), pool_id);
            assert_eq!(*req.request_type(), MetadataRequestType::ComponentBalance);

            let transport = req
                .transport()
                .as_any()
                .downcast_ref::<RpcTransport>()
                .expect("should be RpcTransport");

            assert_eq!(transport.method(), "eth_call");
            assert_eq!(transport.params()[0]["to"], json!(hook));
            assert_eq!(
                transport.params()[0]["data"],
                json!(format!("0x2d910fb4{}", pool_id.strip_prefix("0x").unwrap()))
            );
            assert_eq!(transport.params()[1], json!(format!("0x{:x}", block.number)));
        }
    }

    #[test]
    fn test_generate_requests_rejects_invalid_pool_id() {
        let generator =
            PendleV2AggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let component = create_component(
            PENDLE_V2_AGGREGATOR_HOOK_A,
            "0x1234",
            vec![PT_SIUSD_7JAN2027, SIUSD],
        );
        let block = create_test_block();

        let err = generator
            .generate_requests(&component, &block)
            .err()
            .expect("should fail on invalid PoolId");
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_generate_requests_rejects_missing_hooks_attribute() {
        let generator =
            PendleV2AggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let component = ProtocolComponent {
            id: SIUSD_POOL_ID.to_string(),
            protocol_system: "uniswap_v4_hooks".to_string(),
            protocol_type_name: "uniswap_v4_pool".to_string(),
            chain: Chain::Ethereum,
            tokens: vec![Bytes::from(PT_SIUSD_7JAN2027), Bytes::from(SIUSD)],
            ..Default::default()
        };
        let block = create_test_block();

        let err = generator
            .generate_requests(&component, &block)
            .err()
            .expect("should fail when hooks attribute is missing");
        assert!(matches!(err, MetadataError::MissingData(_, _)));
    }

    #[test]
    fn test_parse_balance_response_hook_a_siusd() {
        let generator =
            PendleV2AggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = PendleV2AggregatorMetadataResponseParser;
        // Pass tokens in reverse order to verify canonical currency0/currency1 sorting.
        let component = create_component(
            PENDLE_V2_AGGREGATOR_HOOK_A,
            SIUSD_POOL_ID,
            vec![SIUSD, PT_SIUSD_7JAN2027],
        );
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payload at block 26537040:
        // amount0 (PT-siUSD-7JAN2027) =  6_371_888_851_794_952_913_859_799 (0x5454cc96b917f30a6b4d7)
        // amount1 (siUSD)             = 11_401_676_548_233_036_773_623_169 (0x96e661fca2a987ab68581)
        let response = json!(
            "0x00000000000000000000000000000000000000000005454cc96b917f30a6b4d7\
               000000000000000000000000000000000000000000096e661fca2a987ab68581"
        );

        let parsed = parser
            .parse_response(&component, request, &response)
            .expect("should parse PT-siUSD/siUSD balances");

        match parsed {
            MetadataValue::Balances(balances) => {
                assert_eq!(balances.len(), 2);
                assert_eq!(
                    balances.get(&Bytes::from(PT_SIUSD_7JAN2027)),
                    Some(&Bytes::from(
                        "00000000000000000000000000000000000000000005454cc96b917f30a6b4d7"
                    ))
                );
                assert_eq!(
                    balances.get(&Bytes::from(SIUSD)),
                    Some(&Bytes::from(
                        "000000000000000000000000000000000000000000096e661fca2a987ab68581"
                    ))
                );
            }
            MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
        }
    }

    #[test]
    fn test_parse_balance_response_hook_a_wsteth() {
        let generator =
            PendleV2AggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = PendleV2AggregatorMetadataResponseParser;
        let component = create_component(
            PENDLE_V2_AGGREGATOR_HOOK_A,
            WSTETH_POOL_ID,
            vec![PT_STETH_30DEC2027, WSTETH],
        );
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payload at block 26537040:
        // amount0 (wstETH)             = 1_625_324_329_118_171_188_597 (0x581be7f9fee0accd75)
        // amount1 (PT-stETH-30DEC2027) =   129_019_527_377_374_011_069 (0x6fe8170933129debd)
        let response = json!(
            "0x0000000000000000000000000000000000000000000000581be7f9fee0accd75\
               000000000000000000000000000000000000000000000006fe8170933129debd"
        );

        let parsed = parser
            .parse_response(&component, request, &response)
            .expect("should parse wstETH/PT-stETH balances");

        match parsed {
            MetadataValue::Balances(balances) => {
                assert_eq!(balances.len(), 2);
                assert_eq!(
                    balances.get(&Bytes::from(WSTETH)),
                    Some(&Bytes::from(
                        "0000000000000000000000000000000000000000000000581be7f9fee0accd75"
                    ))
                );
                assert_eq!(
                    balances.get(&Bytes::from(PT_STETH_30DEC2027)),
                    Some(&Bytes::from(
                        "000000000000000000000000000000000000000000000006fe8170933129debd"
                    ))
                );
            }
            MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
        }
    }

    #[test]
    fn test_parse_balance_response_hook_b_usde() {
        let generator =
            PendleV2AggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = PendleV2AggregatorMetadataResponseParser;
        let component = create_component(
            PENDLE_V2_AGGREGATOR_HOOK_B,
            USDE_POOL_ID,
            vec![USDE, PT_USDE_30NOV2027],
        );
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payload at block 26537040:
        // amount0 (PT-USDe-30NOV2027) = 3_730_172_707_383_549_989_488 (0xca368b9a10359d9270)
        // amount1 (USDe)              = 7_269_615_926_853_069_461_896 (0x18a162ff1659f485988)
        let response = json!(
            "0x0000000000000000000000000000000000000000000000ca368b9a10359d9270\
               00000000000000000000000000000000000000000000018a162ff1659f485988"
        );

        let parsed = parser
            .parse_response(&component, request, &response)
            .expect("should parse PT-USDe/USDe balances");

        match parsed {
            MetadataValue::Balances(balances) => {
                assert_eq!(balances.len(), 2);
                assert_eq!(
                    balances.get(&Bytes::from(PT_USDE_30NOV2027)),
                    Some(&Bytes::from(
                        "0000000000000000000000000000000000000000000000ca368b9a10359d9270"
                    ))
                );
                assert_eq!(
                    balances.get(&Bytes::from(USDE)),
                    Some(&Bytes::from(
                        "00000000000000000000000000000000000000000000018a162ff1659f485988"
                    ))
                );
            }
            MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
        }
    }

    #[test]
    fn test_parse_balance_response_hook_b_apyusd() {
        let generator =
            PendleV2AggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = PendleV2AggregatorMetadataResponseParser;
        let component = create_component(
            PENDLE_V2_AGGREGATOR_HOOK_B,
            APYUSD_POOL_ID,
            vec![PT_APYUSD_11FEB2027, APYUSD],
        );
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payload at block 26537040:
        // amount0 (apyUSD)             =   850_716_660_944_358_398_654_528 (0xb425714e1ed9bd967840)
        // amount1 (PT-apyUSD-11FEB2027)= 1_637_892_721_055_690_625_352_801 (0x15ad657a28098648f8461)
        let response = json!(
            "0x00000000000000000000000000000000000000000000b425714e1ed9bd967840\
               000000000000000000000000000000000000000000015ad657a28098648f8461"
        );

        let parsed = parser
            .parse_response(&component, request, &response)
            .expect("should parse apyUSD/PT-apyUSD balances");

        match parsed {
            MetadataValue::Balances(balances) => {
                assert_eq!(balances.len(), 2);
                assert_eq!(
                    balances.get(&Bytes::from(APYUSD)),
                    Some(&Bytes::from(
                        "00000000000000000000000000000000000000000000b425714e1ed9bd967840"
                    ))
                );
                assert_eq!(
                    balances.get(&Bytes::from(PT_APYUSD_11FEB2027)),
                    Some(&Bytes::from(
                        "000000000000000000000000000000000000000000015ad657a28098648f8461"
                    ))
                );
            }
            MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
        }
    }

    #[test]
    fn test_parse_balance_response_rejects_short_payload() {
        let generator =
            PendleV2AggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = PendleV2AggregatorMetadataResponseParser;
        let component = create_component(
            PENDLE_V2_AGGREGATOR_HOOK_A,
            SIUSD_POOL_ID,
            vec![PT_SIUSD_7JAN2027, SIUSD],
        );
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
    fn test_register_pendle_v2_aggregator_integrations_routes_all_hooks_by_address() {
        let mut generator_registry = MetadataGeneratorRegistry::new();
        let mut parser_registry = MetadataResponseParserRegistry::new();
        let mut provider_registry = ProviderRegistry::new();

        register_pendle_v2_aggregator_integrations(
            &mut generator_registry,
            &mut parser_registry,
            &mut provider_registry,
            "http://localhost:8545",
        );

        let block = create_test_block();
        let cases = [
            (PENDLE_V2_AGGREGATOR_HOOK_A, SIUSD_POOL_ID, vec![PT_SIUSD_7JAN2027, SIUSD]),
            (PENDLE_V2_AGGREGATOR_HOOK_B, USDE_POOL_ID, vec![PT_USDE_30NOV2027, USDE]),
        ];

        for (hook, pool_id, tokens) in cases {
            let component = create_component(hook, pool_id, tokens);
            let generator = generator_registry
                .get_generator_for_component(&component)
                .expect("registry lookup should succeed")
                .expect("Pendle V2 aggregator hook should resolve to a registered generator");

            let requests = generator
                .generate_requests(&component, &block)
                .expect("registered generator should produce requests");
            assert_eq!(requests.len(), 1);
            assert!(parser_registry
                .get_parser(requests[0].get_generator_name())
                .is_some());
        }

        let unknown = create_component(
            "0x1111111111111111111111111111111111111111",
            SIUSD_POOL_ID,
            vec![PT_SIUSD_7JAN2027, SIUSD],
        );
        assert!(generator_registry
            .get_generator_for_component(&unknown)
            .expect("registry lookup should succeed")
            .is_none());
    }
}
