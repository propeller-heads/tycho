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

/// Verified Ethereum mainnet `TitanPropAMMAggregator` hook wrapping 4 Uniswap v4 pools backed by
/// Kipseli PropAMM (`0x71e790dd841c8A9061487cb3E78C288E75cE0B3d`, 0.5 bp fee):
/// - USDC/USDT (`0x864e0e74d3f19fd2ea80753654746cf8e23a109a78e69d4f3ce0807a86850290`)
/// - USDC/WETH (`0x19981c36931f7801f33399bf481522341f47c1728fee6e481a8d9c973f4af92c`)
/// - WBTC/USDC (`0x0bb211daf847e58efd31a7e614994862898b91d458ef7d90e34321460401d09f`)
/// - USDC/cbBTC (`0x6608986926066731a71b2eb99a5135dfc9561a5773b3a525b4db083bce7cf34a`)
pub(super) const KIPSELI_PROPAMM_HOOK: &str = "0x4655c6df5ecfdbdff5903dd2e392b5e2a0622888";

pub(super) const GENERATOR_NAME: &str = "kipseli_propamm";

/// `bytes4(keccak256("pseudoTotalValueLocked(bytes32)"))`
const PSEUDO_TVL_SELECTOR: &str = "2d910fb4";

pub(super) struct KipseliMetadataGenerator {
    rpc_url: String,
}

impl KipseliMetadataGenerator {
    pub(super) fn new(rpc_url: String) -> Self {
        Self { rpc_url }
    }
}

fn strip_hex_prefix(value: &str) -> &str {
    value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value)
}

fn encode_pseudo_tvl_calldata(component_id: &str) -> Result<String, MetadataError> {
    let raw = strip_hex_prefix(component_id);
    let raw_bytes = raw.as_bytes();

    if raw_bytes.len() != 64
        || !raw_bytes
            .iter()
            .all(u8::is_ascii_hexdigit)
    {
        return Err(MetadataError::GenerationFailed(format!(
            "Invalid Uniswap V4 PoolId for component {component_id}: expected 32-byte hex string"
        )));
    }

    Ok(format!("0x{PSEUDO_TVL_SELECTOR}{}", raw.to_ascii_lowercase()))
}

impl MetadataRequestGenerator for KipseliMetadataGenerator {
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

pub(super) struct KipseliMetadataResponseParser;

impl MetadataResponseParser for KipseliMetadataResponseParser {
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
                        "component must have at least 2 currencies".to_string(),
                        component.id.clone(),
                    ));
                }
                if component.tokens.len() > 2 {
                    return Err(MetadataError::GenerationFailed(format!(
                        "Expected 2 currencies for Uniswap V4 component {}, got {}",
                        component.id,
                        component.tokens.len()
                    )));
                }

                let mut sorted_currencies = component.tokens.clone();
                sorted_currencies.sort_unstable();
                let currency_0 = &sorted_currencies[0];
                let currency_1 = &sorted_currencies[1];
                if currency_0 == currency_1 {
                    return Err(MetadataError::GenerationFailed(format!(
                        "Duplicate currency address in component {}",
                        component.id
                    )));
                }

                let res_string =
                    serde_json::from_value::<String>(response.clone()).map_err(|e| {
                        MetadataError::GenerationFailed(format!(
                            "Balance response is not a string: {e}"
                        ))
                    })?;
                let res_str = strip_hex_prefix(&res_string);
                let res_bytes = res_str.as_bytes();

                // Validate exact 64-byte (128 ASCII hex chars) ABI encoding of (uint256, uint256)
                // on raw bytes BEFORE any &str byte-index slicing so multi-byte UTF-8 payloads
                // can never panic on non-char boundaries and trailing garbage is rejected.
                if res_bytes.len() != 128
                    || !res_bytes
                        .iter()
                        .all(u8::is_ascii_hexdigit)
                {
                    return Err(MetadataError::GenerationFailed(format!(
                        "Balance response invalid: expected exactly 128 ASCII hex chars, got {} bytes",
                        res_bytes.len()
                    )));
                }

                let balance_0 = Bytes::from(&res_str[0..64]);
                let balance_1 = Bytes::from(&res_str[64..128]);

                let mut balances = HashMap::new();
                balances.insert(currency_0.clone(), balance_0);
                balances.insert(currency_1.clone(), balance_1);

                Ok(MetadataValue::Balances(balances))
            }
            MetadataRequestType::Limits { .. } => Err(MetadataError::GenerationFailed(
                "Limits metadata requests are not used by Kipseli PropAMM hook".to_string(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use chrono::NaiveDateTime;
    use serde_json::json;
    use tycho_common::models::{blockchain::Block, protocol::ProtocolComponent, Chain};

    use super::*;
    use crate::extractor::dynamic_contract_indexer::hooks::{
        component_metadata::{
            MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
        },
        integrations::kipseli::register_kipseli_integrations,
    };

    const WBTC: &str = "0x2260fac5e5542a773aa44fbcfedf7c193bc2c599";
    const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
    const WETH: &str = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
    const CBBTC: &str = "0xcbb7c0000ab88b473b1f5afd9ef808440eed33bf";
    const USDT: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";

    const USDC_USDT_POOL_ID: &str =
        "0x864e0e74d3f19fd2ea80753654746cf8e23a109a78e69d4f3ce0807a86850290";
    const USDC_WETH_POOL_ID: &str =
        "0x19981c36931f7801f33399bf481522341f47c1728fee6e481a8d9c973f4af92c";
    const WBTC_USDC_POOL_ID: &str =
        "0x0bb211daf847e58efd31a7e614994862898b91d458ef7d90e34321460401d09f";
    const USDC_CBBTC_POOL_ID: &str =
        "0x6608986926066731a71b2eb99a5135dfc9561a5773b3a525b4db083bce7cf34a";

    fn create_test_block() -> Block {
        Block::new(
            26_533_497,
            Chain::Ethereum,
            Bytes::from("0x1234"),
            Bytes::from("0x5678"),
            NaiveDateTime::default(),
        )
    }

    fn create_component(hook: &str, pool_id: &str, currencies: Vec<&str>) -> ProtocolComponent {
        let mut static_attributes = HashMap::new();
        static_attributes.insert("hooks".to_string(), Bytes::from(hook));

        ProtocolComponent {
            id: pool_id.to_string(),
            protocol_system: "uniswap_v4_hooks".to_string(),
            protocol_type_name: "uniswap_v4_pool".to_string(),
            chain: Chain::Ethereum,
            tokens: currencies
                .into_iter()
                .map(Bytes::from)
                .collect(),
            static_attributes,
            ..Default::default()
        }
    }

    #[test]
    fn test_all_four_pool_ids_are_unique() {
        let pool_ids =
            [USDC_USDT_POOL_ID, USDC_WETH_POOL_ID, WBTC_USDC_POOL_ID, USDC_CBBTC_POOL_ID];
        let unique: HashSet<&str> = pool_ids.into_iter().collect();
        assert_eq!(unique.len(), 4);
    }

    #[test]
    fn test_generate_requests_encodes_pseudo_tvl_call() {
        let generator = KipseliMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();
        let component = create_component(KIPSELI_PROPAMM_HOOK, USDC_WETH_POOL_ID, vec![WETH, USDC]);

        let requests = generator
            .generate_requests(&component, &block)
            .expect("should generate balance request");

        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(req.get_generator_name(), GENERATOR_NAME);
        assert_eq!(req.component_id(), USDC_WETH_POOL_ID);
        assert_eq!(*req.request_type(), MetadataRequestType::ComponentBalance);

        let transport = req
            .transport()
            .as_any()
            .downcast_ref::<RpcTransport>()
            .expect("should be RpcTransport");

        assert_eq!(transport.method(), "eth_call");
        assert_eq!(transport.params()[0]["to"], json!(KIPSELI_PROPAMM_HOOK));
        assert_eq!(
            transport.params()[0]["data"],
            json!(format!(
                "0x2d910fb4{}",
                USDC_WETH_POOL_ID
                    .strip_prefix("0x")
                    .unwrap()
            ))
        );
        assert_eq!(transport.params()[1], json!(format!("0x{:x}", block.number)));
    }

    #[test]
    fn test_generate_requests_accepts_uppercase_0x_pool_id() {
        let generator = KipseliMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();
        let upper_pool_id = format!(
            "0X{}",
            USDC_WETH_POOL_ID
                .strip_prefix("0x")
                .unwrap()
                .to_ascii_uppercase()
        );
        let component = create_component(KIPSELI_PROPAMM_HOOK, &upper_pool_id, vec![USDC, WETH]);

        let requests = generator
            .generate_requests(&component, &block)
            .expect("should accept 0X uppercase PoolId");
        let transport = requests[0]
            .transport()
            .as_any()
            .downcast_ref::<RpcTransport>()
            .expect("should be RpcTransport");

        assert_eq!(
            transport.params()[0]["data"],
            json!(format!(
                "0x2d910fb4{}",
                USDC_WETH_POOL_ID
                    .strip_prefix("0x")
                    .unwrap()
            ))
        );
    }

    #[test]
    fn test_generate_requests_rejects_missing_hooks_attribute() {
        let generator = KipseliMetadataGenerator::new("http://localhost:8545".to_string());
        let mut component =
            create_component(KIPSELI_PROPAMM_HOOK, USDC_WETH_POOL_ID, vec![USDC, WETH]);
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
        let generator = KipseliMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();

        // Includes multi-byte UTF-8 payloads (including one with byte length 64: 21 * 3 + 1 = 64).
        let multibyte_64 = format!("0x{}a", "€".repeat(21));
        for bad_id in ["0x1234", "0x€€€€", multibyte_64.as_str(), "not_a_pool_id"] {
            let component = create_component(KIPSELI_PROPAMM_HOOK, bad_id, vec![USDC, WETH]);
            let err = generator
                .generate_requests(&component, &block)
                .err()
                .expect("should fail on invalid PoolId");
            assert!(matches!(err, MetadataError::GenerationFailed(_)));
        }
    }

    #[test]
    fn test_parse_balance_response_all_four_pools_mainnet_parity() {
        let generator = KipseliMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = KipseliMetadataResponseParser;
        let block = create_test_block();

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payloads at block 26533497,
        // verified 0-wei identical to the underlying Kipseli PropAMM venue ERC-20 balances.
        let fixtures = [
            (
                USDC_USDT_POOL_ID,
                USDC,
                USDT,
                "0000000000000000000000000000000000000000000000000000000000000a32",
                "0000000000000000000000000000000000000000000000000000000000000000",
            ),
            (
                USDC_WETH_POOL_ID,
                USDC,
                WETH,
                "0000000000000000000000000000000000000000000000000000000000000a32",
                "0000000000000000000000000000000000000000000000000000000000000000",
            ),
            (
                WBTC_USDC_POOL_ID,
                WBTC,
                USDC,
                "0000000000000000000000000000000000000000000000000000000000000001",
                "0000000000000000000000000000000000000000000000000000000000000a32",
            ),
            (
                USDC_CBBTC_POOL_ID,
                USDC,
                CBBTC,
                "0000000000000000000000000000000000000000000000000000000000000a32",
                "0000000000000000000000000000000000000000000000000000000000000008",
            ),
        ];

        for (pool_id, currency_0, currency_1, expected_0, expected_1) in fixtures {
            let lower_response = json!(format!("0x{expected_0}{expected_1}"));
            let upper_response = json!(format!(
                "0X{}{}",
                expected_0.to_ascii_uppercase(),
                expected_1.to_ascii_uppercase()
            ));

            for (currencies, response) in [
                (vec![currency_1, currency_0], &lower_response),
                (vec![currency_0, currency_1], &upper_response),
            ] {
                let component = create_component(KIPSELI_PROPAMM_HOOK, pool_id, currencies);
                let request = &generator
                    .generate_balance_only_requests(&component, &block)
                    .unwrap()[0];

                let parsed = parser
                    .parse_response(&component, request, response)
                    .expect("should parse Kipseli PropAMM balances");

                match parsed {
                    MetadataValue::Balances(balances) => {
                        assert_eq!(balances.len(), 2);
                        assert_eq!(
                            balances.get(&Bytes::from(currency_0)),
                            Some(&Bytes::from(expected_0))
                        );
                        assert_eq!(
                            balances.get(&Bytes::from(currency_1)),
                            Some(&Bytes::from(expected_1))
                        );
                    }
                    MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
                }
            }
        }
    }

    #[test]
    fn test_parse_balance_response_rejects_short_non_hex_and_multibyte_utf8_payloads() {
        let generator = KipseliMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = KipseliMetadataResponseParser;
        let component = create_component(KIPSELI_PROPAMM_HOOK, USDC_WETH_POOL_ID, vec![USDC, WETH]);
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Multi-byte UTF-8 string whose byte length >= 128 and where byte 64 and 128 are NOT
        // char boundaries ("€" is 3 bytes; 50 * 3 = 150 bytes, 64 % 3 == 1, 128 % 3 == 2).
        let multibyte_utf8 = format!("0x{}", "€".repeat(50));
        let bad_hex = format!("0x{}", "z".repeat(128));
        let overlong_hex = format!("0x{}", "0".repeat(130));

        for bad_payload in [
            json!("0x1234"),
            json!(bad_hex),
            json!(overlong_hex),
            json!(multibyte_utf8),
            json!(12345),
        ] {
            let err = parser
                .parse_response(&component, request, &bad_payload)
                .unwrap_err();
            assert!(matches!(err, MetadataError::GenerationFailed(_)));
        }
    }

    #[test]
    fn test_parse_balance_response_rejects_invalid_currency_counts_or_duplicates() {
        let generator = KipseliMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = KipseliMetadataResponseParser;
        let block = create_test_block();
        let response = json!(
            "0x0000000000000000000000000000000000000000000000000000000000000a32\
               0000000000000000000000000000000000000000000000000000000000000000"
        );

        let single_currency = create_component(KIPSELI_PROPAMM_HOOK, USDC_WETH_POOL_ID, vec![USDC]);
        let req_single = &generator
            .generate_balance_only_requests(&single_currency, &block)
            .unwrap()[0];
        let err = parser
            .parse_response(&single_currency, req_single, &response)
            .unwrap_err();
        assert!(matches!(err, MetadataError::MissingData(_, _)));

        let three_currencies =
            create_component(KIPSELI_PROPAMM_HOOK, USDC_WETH_POOL_ID, vec![USDC, WETH, USDT]);
        let req_three = &generator
            .generate_balance_only_requests(&three_currencies, &block)
            .unwrap()[0];
        let err = parser
            .parse_response(&three_currencies, req_three, &response)
            .unwrap_err();
        assert!(matches!(err, MetadataError::GenerationFailed(_)));

        let dup_currencies =
            create_component(KIPSELI_PROPAMM_HOOK, USDC_WETH_POOL_ID, vec![USDC, USDC]);
        let req_dup = &generator
            .generate_balance_only_requests(&dup_currencies, &block)
            .unwrap()[0];
        let err = parser
            .parse_response(&dup_currencies, req_dup, &response)
            .unwrap_err();
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_parse_response_rejects_limits_request_type() {
        let parser = KipseliMetadataResponseParser;
        let component = create_component(KIPSELI_PROPAMM_HOOK, USDC_WETH_POOL_ID, vec![USDC, WETH]);
        let limits_request = MetadataRequest::new(
            GENERATOR_NAME.to_string(),
            "limits_req".to_string(),
            component.id.clone(),
            MetadataRequestType::Limits {
                token_pair: vec![(Bytes::from(USDC), Bytes::from(WETH))],
            },
            Box::new(RpcTransport::new(
                "http://localhost:8545".to_string(),
                "eth_call".to_string(),
                vec![],
            )),
        );

        let err = parser
            .parse_response(&component, &limits_request, &json!("0x"))
            .unwrap_err();
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_register_kipseli_integrations_routes_case_insensitively() {
        let mut generator_registry = MetadataGeneratorRegistry::new();
        let mut parser_registry = MetadataResponseParserRegistry::new();
        let mut provider_registry = ProviderRegistry::new();

        register_kipseli_integrations(
            &mut generator_registry,
            &mut parser_registry,
            &mut provider_registry,
            "http://localhost:8545",
        );

        let block = create_test_block();
        let upper_hook = format!(
            "0x{}",
            KIPSELI_PROPAMM_HOOK
                .strip_prefix("0x")
                .unwrap()
                .to_ascii_uppercase()
        );

        for hook_addr in [KIPSELI_PROPAMM_HOOK, upper_hook.as_str()] {
            let component = create_component(hook_addr, USDC_WETH_POOL_ID, vec![USDC, WETH]);
            let generator = generator_registry
                .get_generator_for_component(&component)
                .expect("registry lookup should succeed")
                .expect("Kipseli PropAMM hook should resolve to a registered generator");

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
            USDC_WETH_POOL_ID,
            vec![USDC, WETH],
        );
        assert!(generator_registry
            .get_generator_for_component(&unknown)
            .expect("registry lookup should succeed")
            .is_none());
    }
}
