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

/// Verified Ethereum mainnet `CurveNativeEthAggregator` hook wrapping Curve ETH/stETH (0.1 bp fee).
pub(super) const CURVE_NATIVE_ETH_STETH_HOOK: &str = "0x751264c9dde4f10a4f9037c5e8f8a57d5bfc2888";

/// Verified Ethereum mainnet `CurveStableNGAggregator` hook wrapping Curve StableNG pools
/// (RLUSD/USDC, reUSD/sUSDe, GHO/fxUSD, 1 bp fee).
pub(super) const CURVE_STABLENG_W102_HOOK: &str = "0xe0b98696454411dae5851c30a48e5b1e3ae12888";

/// Verified Ethereum mainnet `CurveStableNGAggregator` hook wrapping Curve StableNG pools
/// (USDC/USDG, USDe/FRAX, USDC/trUSD, 0.5 bp fee).
pub(super) const CURVE_STABLENG_W109_HOOK: &str = "0x3cc423ae856be8eaef9472508d7b9ff00ab02888";

pub(super) const CURVE_AGGREGATOR_HOOKS: &[&str] =
    &[CURVE_NATIVE_ETH_STETH_HOOK, CURVE_STABLENG_W102_HOOK, CURVE_STABLENG_W109_HOOK];

pub(super) const GENERATOR_NAME: &str = "curve_aggregators";

/// `bytes4(keccak256("pseudoTotalValueLocked(bytes32)"))`
const PSEUDO_TVL_SELECTOR: &str = "2d910fb4";

pub(super) struct CurveAggregatorMetadataGenerator {
    rpc_url: String,
}

impl CurveAggregatorMetadataGenerator {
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

impl MetadataRequestGenerator for CurveAggregatorMetadataGenerator {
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

pub(super) struct CurveAggregatorMetadataResponseParser;

impl MetadataResponseParser for CurveAggregatorMetadataResponseParser {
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
                "Limits metadata requests are not used by Curve aggregator hooks".to_string(),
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
        integrations::curve_aggregators::register_curve_aggregator_integrations,
    };

    const NATIVE_ETH: &str = "0x0000000000000000000000000000000000000000";
    const STETH: &str = "0xae7ab96520de3a18e5e111b5eaab095312d7fe84";
    const STETH_POOL_ID: &str =
        "0x61fe5cf7b2a4f8f68965b20c259f248caef6c97b78bc62ffcd47e9c06321b8bb";

    const RLUSD: &str = "0x8292bb45bf1ee4d140127049757c2e0ff06317ed";
    const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
    const W102_RLUSD_USDC_POOL_ID: &str =
        "0xff2d1e34cdcbaf0e1975222dbb406a222414a7ca67a138835ea24adbfcfae031";

    const USDG: &str = "0xe343167631d89b6ffc58b88d6b7fb0228795491d";
    const W109_USDC_USDG_POOL_ID: &str =
        "0x81c7eeaa90dc4554960d5a2ff195a39050399ac8b507224604ccb7777d2ed5aa";

    fn create_test_block() -> Block {
        Block::new(
            26_532_086,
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
        let generator = CurveAggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();

        let cases = [
            (CURVE_NATIVE_ETH_STETH_HOOK, STETH_POOL_ID, vec![STETH, NATIVE_ETH]),
            (CURVE_STABLENG_W102_HOOK, W102_RLUSD_USDC_POOL_ID, vec![USDC, RLUSD]),
            (CURVE_STABLENG_W109_HOOK, W109_USDC_USDG_POOL_ID, vec![USDG, USDC]),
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
        let generator = CurveAggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let component =
            create_component(CURVE_NATIVE_ETH_STETH_HOOK, "0x1234", vec![NATIVE_ETH, STETH]);
        let block = create_test_block();

        let err = generator
            .generate_requests(&component, &block)
            .err()
            .expect("should fail on invalid PoolId");
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_parse_balance_response_native_eth_steth() {
        let generator = CurveAggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveAggregatorMetadataResponseParser;
        // Pass tokens in reverse order to verify canonical currency0/currency1 sorting.
        let component =
            create_component(CURVE_NATIVE_ETH_STETH_HOOK, STETH_POOL_ID, vec![STETH, NATIVE_ETH]);
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payload at block 26532086:
        // amount0 (ETH)   = 15_663_099_448_764_592_840_637 (0x351192ba9fe6e445fbd)
        // amount1 (stETH) = 21_711_995_961_946_518_812_642 (0x49902790c4e39eb77e2)
        let response = json!(
            "0x000000000000000000000000000000000000000000000351192ba9fe6e445fbd\
               00000000000000000000000000000000000000000000049902790c4e39eb77e2"
        );

        let parsed = parser
            .parse_response(&component, request, &response)
            .expect("should parse ETH/stETH balances");

        match parsed {
            MetadataValue::Balances(balances) => {
                assert_eq!(balances.len(), 2);
                assert_eq!(
                    balances.get(&Bytes::from(NATIVE_ETH)),
                    Some(&Bytes::from(
                        "000000000000000000000000000000000000000000000351192ba9fe6e445fbd"
                    ))
                );
                assert_eq!(
                    balances.get(&Bytes::from(STETH)),
                    Some(&Bytes::from(
                        "00000000000000000000000000000000000000000000049902790c4e39eb77e2"
                    ))
                );
            }
            MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
        }
    }

    #[test]
    fn test_parse_balance_response_stableng_w102_rlusd_usdc() {
        let generator = CurveAggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveAggregatorMetadataResponseParser;
        let component =
            create_component(CURVE_STABLENG_W102_HOOK, W102_RLUSD_USDC_POOL_ID, vec![USDC, RLUSD]);
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payload at block 26532086:
        // amount0 (RLUSD) = 19_176_892_979_866_861_595_039_529 (0xfdcdd7396775f55fc9729)
        // amount1 (USDC)  = 21_239_410_611_665 (0x13512f8655d1)
        let response = json!(
            "0x0000000000000000000000000000000000000000000fdcdd7396775f55fc9729\
               000000000000000000000000000000000000000000000000000013512f8655d1"
        );

        let parsed = parser
            .parse_response(&component, request, &response)
            .expect("should parse RLUSD/USDC balances");

        match parsed {
            MetadataValue::Balances(balances) => {
                assert_eq!(balances.len(), 2);
                assert_eq!(
                    balances.get(&Bytes::from(RLUSD)),
                    Some(&Bytes::from(
                        "0000000000000000000000000000000000000000000fdcdd7396775f55fc9729"
                    ))
                );
                assert_eq!(
                    balances.get(&Bytes::from(USDC)),
                    Some(&Bytes::from(
                        "000000000000000000000000000000000000000000000000000013512f8655d1"
                    ))
                );
            }
            MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
        }
    }

    #[test]
    fn test_parse_balance_response_stableng_w109_usdc_usdg() {
        let generator = CurveAggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveAggregatorMetadataResponseParser;
        let component =
            create_component(CURVE_STABLENG_W109_HOOK, W109_USDC_USDG_POOL_ID, vec![USDG, USDC]);
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payload at block 26532086:
        // amount0 (USDC) = 13_298_246_694_033 (0xc183d453491)
        // amount1 (USDG) =  6_749_203_526_409 (0x6236be0f309)
        let response = json!(
            "0x00000000000000000000000000000000000000000000000000000c183d453491\
               000000000000000000000000000000000000000000000000000006236be0f309"
        );

        let parsed = parser
            .parse_response(&component, request, &response)
            .expect("should parse USDC/USDG balances");

        match parsed {
            MetadataValue::Balances(balances) => {
                assert_eq!(balances.len(), 2);
                assert_eq!(
                    balances.get(&Bytes::from(USDC)),
                    Some(&Bytes::from(
                        "00000000000000000000000000000000000000000000000000000c183d453491"
                    ))
                );
                assert_eq!(
                    balances.get(&Bytes::from(USDG)),
                    Some(&Bytes::from(
                        "000000000000000000000000000000000000000000000000000006236be0f309"
                    ))
                );
            }
            MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
        }
    }

    #[test]
    fn test_parse_balance_response_rejects_short_payload() {
        let generator = CurveAggregatorMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveAggregatorMetadataResponseParser;
        let component =
            create_component(CURVE_STABLENG_W102_HOOK, W102_RLUSD_USDC_POOL_ID, vec![RLUSD, USDC]);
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
    fn test_register_curve_aggregator_integrations_routes_all_hooks_by_address() {
        let mut generator_registry = MetadataGeneratorRegistry::new();
        let mut parser_registry = MetadataResponseParserRegistry::new();
        let mut provider_registry = ProviderRegistry::new();

        register_curve_aggregator_integrations(
            &mut generator_registry,
            &mut parser_registry,
            &mut provider_registry,
            "http://localhost:8545",
        );

        let block = create_test_block();
        let cases = [
            (CURVE_NATIVE_ETH_STETH_HOOK, STETH_POOL_ID, vec![NATIVE_ETH, STETH]),
            (CURVE_STABLENG_W102_HOOK, W102_RLUSD_USDC_POOL_ID, vec![RLUSD, USDC]),
            (CURVE_STABLENG_W109_HOOK, W109_USDC_USDG_POOL_ID, vec![USDC, USDG]),
        ];

        for (hook, pool_id, tokens) in cases {
            let component = create_component(hook, pool_id, tokens);
            let generator = generator_registry
                .get_generator_for_component(&component)
                .expect("registry lookup should succeed")
                .expect("Curve aggregator hook should resolve to a registered generator");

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
            STETH_POOL_ID,
            vec![NATIVE_ETH, STETH],
        );
        assert!(generator_registry
            .get_generator_for_component(&unknown)
            .expect("registry lookup should succeed")
            .is_none());
    }
}
