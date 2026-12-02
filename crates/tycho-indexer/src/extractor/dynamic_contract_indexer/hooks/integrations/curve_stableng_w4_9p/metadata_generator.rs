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

/// Verified Ethereum mainnet `CurveStableNGAggregator` hook wrapping 9 Uniswap v4 pools across
/// 9 Curve StableNG pools (1 bp fee):
/// - USDx/USDT (`0xe521ba88837b2726e5343cca91ada6f19f356c45`)
/// - frxUSD/USDT (`0xd6937ea8d33b0c21348f36f7895fde3054ba4927`)
/// - sUSDS/frxUSD (`0x81a2612f6dea269a6dd1f6deab45c5424ee2c4b7`)
/// - DOLA/sUSDe (`0x744793b5110f6ca9cc7cdfe1ce16677c3eb192ef`)
/// - frxUSD/crvUSD (`0x13e12bb0e6a2f1a3d6901a59a9d585e89a6243e1`)
/// - sUSDe/frxUSD (`0x47ab5f9d8c9c7d002a92320f23a696d348c56a7f`)
/// - USD3/frxUSD (`0x7ba89bc658c07569cfa6d7947adaa80181a24568`)
/// - apyUSD/apxUSD (`0xe41be7b340f7c2eda4da1e99b42ee1b228b526b7`)
/// - USDat/USDC (`0xf4d0cf32908b2c7f1021339c43df0f77f06896d7`)
pub(super) const CURVE_STABLENG_W4_9P_HOOK: &str = "0x98b31797411517927a20cb970f3ee7aad7f32888";

pub(super) const GENERATOR_NAME: &str = "curve_stableng_w4_9p";

/// `bytes4(keccak256("pseudoTotalValueLocked(bytes32)"))`
const PSEUDO_TVL_SELECTOR: &str = "2d910fb4";

pub(super) struct CurveStableNGW49pMetadataGenerator {
    rpc_url: String,
}

impl CurveStableNGW49pMetadataGenerator {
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

impl MetadataRequestGenerator for CurveStableNGW49pMetadataGenerator {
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

pub(super) struct CurveStableNGW49pMetadataResponseParser;

impl MetadataResponseParser for CurveStableNGW49pMetadataResponseParser {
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
                if component.tokens.len() > 2 {
                    return Err(MetadataError::GenerationFailed(format!(
                        "Expected 2 tokens for Uniswap V4 component {}, got {}",
                        component.id,
                        component.tokens.len()
                    )));
                }

                let mut sorted_tokens = component.tokens.clone();
                sorted_tokens.sort_unstable();
                let currency_0 = &sorted_tokens[0];
                let currency_1 = &sorted_tokens[1];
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

                // Validate ASCII hex on raw bytes BEFORE any &str byte-index slicing so
                // multi-byte UTF-8 payloads can never panic on non-char boundaries.
                if res_bytes.len() < 128
                    || !res_bytes[..128]
                        .iter()
                        .all(u8::is_ascii_hexdigit)
                {
                    return Err(MetadataError::GenerationFailed(format!(
                        "Balance response invalid or too short: expected at least 128 ASCII hex chars, got {} bytes",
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
                "Limits metadata requests are not used by Curve StableNG W4 9p hook".to_string(),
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
        integrations::curve_stableng_w4_9p::register_curve_stableng_w4_9p_integrations,
    };

    const USD3: &str = "0x056b269eb1f75477a8666ae8c7fe01b64dd55ecc";
    const USDAT: &str = "0x23238f20b894f29041f48d88ee91131c395aaa71";
    const APYUSD: &str = "0x38eeb52f0771140d10c4e9a9a72349a329fe8a6a";
    const DOLA: &str = "0x865377367054516e17014ccded1e7d814edc9ce4";
    const APXUSD: &str = "0x98a878b1cd98131b271883b390f68d2c90674665";
    const SUSDE: &str = "0x9d39a5de30e57443bff2a8307a4256c8797a3497";
    const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
    const USDX: &str = "0xa1fa7777974312f7d801a8880714a218f76233f8";
    const SUSDS: &str = "0xa3931d71877c0e7a3148cb7eb4463524fec27fbd";
    const FRXUSD: &str = "0xcacd6fd266af91b8aed52accc382b4e165586e29";
    const USDT: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";
    const CRVUSD: &str = "0xf939e0a03fb07f59a73314e73794be0e57ac1b4e";

    const USDX_USDT_POOL_ID: &str =
        "0xd6b3df98fc704789af70622b886424a229f9f118657e2885a8d307fbf3712f87";
    const FRXUSD_USDT_POOL_ID: &str =
        "0x5cceed1fcc6920e426c79d54c5f6c6f607eb400628cfd7eacf5187d08657429b";
    const SUSDS_FRXUSD_POOL_ID: &str =
        "0x7337d2987bc6d9b68d56a2e60875daa5c4f17bc67f8ad728acc277b990bb9183";
    const DOLA_SUSDE_POOL_ID: &str =
        "0xb85d980c3f9e61e8ac28580eb0c500194a764acccedc90c62fef1a39d5acdbf9";
    const FRXUSD_CRVUSD_POOL_ID: &str =
        "0x4fd48fe8bbda31fbd81c991949a291ab57281b0571fb94ae0b8b8cb8d895f944";
    const SUSDE_FRXUSD_POOL_ID: &str =
        "0xfc2828814b0c6aa209d79a13dfeb48660fc880fdd323c50476433e664d5fac96";
    const USD3_FRXUSD_POOL_ID: &str =
        "0x1a574d5cec9c1a042c6416fc38c0e2c2a1bbe40b65e98a0666b4130a65d8c163";
    const APYUSD_APXUSD_POOL_ID: &str =
        "0x710f7991c242d2c9b47f233ae1ff566c50b3372b7b09c55d333c4477d1c41ae2";
    const USDAT_USDC_POOL_ID: &str =
        "0xb8c78d92fc445ea59c319e45da37810a1801953d36dac24d44565ee869aa60a4";

    fn create_test_block() -> Block {
        Block::new(
            26_544_133,
            Chain::Ethereum,
            Bytes::from("0x1234"),
            Bytes::from("0x5678"),
            NaiveDateTime::default(),
        )
    }

    fn create_component(hook: &str, pool_id: &str, assets: Vec<&str>) -> ProtocolComponent {
        let mut static_attributes = HashMap::new();
        static_attributes.insert("hooks".to_string(), Bytes::from(hook));

        ProtocolComponent {
            id: pool_id.to_string(),
            protocol_system: "uniswap_v4_hooks".to_string(),
            protocol_type_name: "uniswap_v4_pool".to_string(),
            chain: Chain::Ethereum,
            tokens: assets
                .into_iter()
                .map(Bytes::from)
                .collect(),
            static_attributes,
            ..Default::default()
        }
    }

    #[test]
    fn test_all_nine_pool_ids_are_unique() {
        let pool_ids = [
            USDX_USDT_POOL_ID,
            FRXUSD_USDT_POOL_ID,
            SUSDS_FRXUSD_POOL_ID,
            DOLA_SUSDE_POOL_ID,
            FRXUSD_CRVUSD_POOL_ID,
            SUSDE_FRXUSD_POOL_ID,
            USD3_FRXUSD_POOL_ID,
            APYUSD_APXUSD_POOL_ID,
            USDAT_USDC_POOL_ID,
        ];
        let unique: HashSet<&str> = pool_ids.into_iter().collect();
        assert_eq!(unique.len(), 9);
    }

    #[test]
    fn test_generate_requests_encodes_pseudo_tvl_call() {
        let generator =
            CurveStableNGW49pMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();
        let component =
            create_component(CURVE_STABLENG_W4_9P_HOOK, USDX_USDT_POOL_ID, vec![USDT, USDX]);

        let requests = generator
            .generate_requests(&component, &block)
            .expect("should generate balance request");

        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(req.get_generator_name(), GENERATOR_NAME);
        assert_eq!(req.component_id(), USDX_USDT_POOL_ID);
        assert_eq!(*req.request_type(), MetadataRequestType::ComponentBalance);

        let transport = req
            .transport()
            .as_any()
            .downcast_ref::<RpcTransport>()
            .expect("should be RpcTransport");

        assert_eq!(transport.method(), "eth_call");
        assert_eq!(transport.params()[0]["to"], json!(CURVE_STABLENG_W4_9P_HOOK));
        assert_eq!(
            transport.params()[0]["data"],
            json!(format!(
                "0x2d910fb4{}",
                USDX_USDT_POOL_ID
                    .strip_prefix("0x")
                    .unwrap()
            ))
        );
        assert_eq!(transport.params()[1], json!(format!("0x{:x}", block.number)));
    }

    #[test]
    fn test_generate_requests_accepts_uppercase_0x_pool_id() {
        let generator =
            CurveStableNGW49pMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();
        let upper_pool_id = format!(
            "0X{}",
            USDX_USDT_POOL_ID
                .strip_prefix("0x")
                .unwrap()
                .to_ascii_uppercase()
        );
        let component =
            create_component(CURVE_STABLENG_W4_9P_HOOK, &upper_pool_id, vec![USDX, USDT]);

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
                USDX_USDT_POOL_ID
                    .strip_prefix("0x")
                    .unwrap()
            ))
        );
    }

    #[test]
    fn test_generate_requests_rejects_missing_hooks_attribute() {
        let generator =
            CurveStableNGW49pMetadataGenerator::new("http://localhost:8545".to_string());
        let mut component =
            create_component(CURVE_STABLENG_W4_9P_HOOK, USDX_USDT_POOL_ID, vec![USDX, USDT]);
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
            CurveStableNGW49pMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();

        for bad_id in ["0x1234", "0x€€€€", "not_a_pool_id"] {
            let component = create_component(CURVE_STABLENG_W4_9P_HOOK, bad_id, vec![USDX, USDT]);
            let err = generator
                .generate_requests(&component, &block)
                .err()
                .expect("should fail on invalid PoolId");
            assert!(matches!(err, MetadataError::GenerationFailed(_)));
        }
    }

    #[test]
    fn test_parse_balance_response_all_nine_pools_mainnet_parity() {
        let generator =
            CurveStableNGW49pMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveStableNGW49pMetadataResponseParser;
        let block = create_test_block();

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payloads at block 26544133,
        // verified 0-wei identical to the 9 underlying Curve StableNG pools.
        let fixtures = [
            (
                USDX_USDT_POOL_ID,
                USDX,
                USDT,
                "000000000000000000000000000000000000000000015942c6cd32f8ec81de66",
                "000000000000000000000000000000000000000000000000000000ce1bd0140d",
            ),
            (
                FRXUSD_USDT_POOL_ID,
                FRXUSD,
                USDT,
                "0000000000000000000000000000000000000000000019f37736e988a22042ef",
                "000000000000000000000000000000000000000000000000000000cda2b6a18e",
            ),
            (
                SUSDS_FRXUSD_POOL_ID,
                SUSDS,
                FRXUSD,
                "00000000000000000000000000000000000000000000529e1c552d5d9e1faff1",
                "000000000000000000000000000000000000000000006af9c3de553f5d8e8d3f",
            ),
            (
                DOLA_SUSDE_POOL_ID,
                DOLA,
                SUSDE,
                "0000000000000000000000000000000000000000001720db290da0f1f9b0c672",
                "00000000000000000000000000000000000000000004a91ce30bc708e197250f",
            ),
            (
                FRXUSD_CRVUSD_POOL_ID,
                FRXUSD,
                CRVUSD,
                "00000000000000000000000000000000000000000001418c36786fe596b6b674",
                "00000000000000000000000000000000000000000005ad7994ddefcee4b960b5",
            ),
            (
                SUSDE_FRXUSD_POOL_ID,
                SUSDE,
                FRXUSD,
                "0000000000000000000000000000000000000000000046e8543477a14ab2f703",
                "000000000000000000000000000000000000000000003f12e433e4426b7abbae",
            ),
            (
                USD3_FRXUSD_POOL_ID,
                USD3,
                FRXUSD,
                "000000000000000000000000000000000000000000000000000000d07711e2f0",
                "0000000000000000000000000000000000000000000072be0ae73146b73a2f6b",
            ),
            (
                APYUSD_APXUSD_POOL_ID,
                APYUSD,
                APXUSD,
                "00000000000000000000000000000000000000000004995ee19c635c4dd4349d",
                "00000000000000000000000000000000000000000006332c78c3bbfcaffc3c7c",
            ),
            (
                USDAT_USDC_POOL_ID,
                USDAT,
                USDC,
                "00000000000000000000000000000000000000000000000000000077c559c665",
                "0000000000000000000000000000000000000000000000000000004ec6ac419b",
            ),
        ];

        for (pool_id, currency_0, currency_1, expected_0, expected_1) in fixtures {
            let lower_response = json!(format!("0x{expected_0}{expected_1}"));
            let upper_response = json!(format!(
                "0X{}{}",
                expected_0.to_ascii_uppercase(),
                expected_1.to_ascii_uppercase()
            ));

            for (assets, response) in [
                (vec![currency_1, currency_0], &lower_response),
                (vec![currency_0, currency_1], &upper_response),
            ] {
                let component = create_component(CURVE_STABLENG_W4_9P_HOOK, pool_id, assets);
                let request = &generator
                    .generate_balance_only_requests(&component, &block)
                    .unwrap()[0];

                let parsed = parser
                    .parse_response(&component, request, response)
                    .expect("should parse Curve StableNG W4 9p balances");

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
        let generator =
            CurveStableNGW49pMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveStableNGW49pMetadataResponseParser;
        let component =
            create_component(CURVE_STABLENG_W4_9P_HOOK, USDX_USDT_POOL_ID, vec![USDX, USDT]);
        let block = create_test_block();

        let request = &generator
            .generate_balance_only_requests(&component, &block)
            .unwrap()[0];

        // Multi-byte UTF-8 string whose byte length >= 128 and where byte 128 is NOT a char
        // boundary ("€" is 3 bytes; 50 * 3 = 150 bytes, 128 % 3 == 2).
        let multibyte_utf8 = format!("0x{}", "€".repeat(50));
        let bad_hex = format!("0x{}", "z".repeat(128));

        for bad_payload in [json!("0x1234"), json!(bad_hex), json!(multibyte_utf8), json!(12345)] {
            let err = parser
                .parse_response(&component, request, &bad_payload)
                .unwrap_err();
            assert!(matches!(err, MetadataError::GenerationFailed(_)));
        }
    }

    #[test]
    fn test_parse_balance_response_rejects_invalid_currency_counts_or_duplicates() {
        let generator =
            CurveStableNGW49pMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveStableNGW49pMetadataResponseParser;
        let block = create_test_block();
        let response = json!(
            "0x000000000000000000000000000000000000000000015942c6cd32f8ec81de66\
               000000000000000000000000000000000000000000000000000000ce1bd0140d"
        );

        let single_asset =
            create_component(CURVE_STABLENG_W4_9P_HOOK, USDX_USDT_POOL_ID, vec![USDX]);
        let req_single = &generator
            .generate_balance_only_requests(&single_asset, &block)
            .unwrap()[0];
        let err = parser
            .parse_response(&single_asset, req_single, &response)
            .unwrap_err();
        assert!(matches!(err, MetadataError::MissingData(_, _)));

        let three_assets =
            create_component(CURVE_STABLENG_W4_9P_HOOK, USDX_USDT_POOL_ID, vec![USDX, USDT, USDC]);
        let req_three = &generator
            .generate_balance_only_requests(&three_assets, &block)
            .unwrap()[0];
        let err = parser
            .parse_response(&three_assets, req_three, &response)
            .unwrap_err();
        assert!(matches!(err, MetadataError::GenerationFailed(_)));

        let dup_assets =
            create_component(CURVE_STABLENG_W4_9P_HOOK, USDX_USDT_POOL_ID, vec![USDX, USDX]);
        let req_dup = &generator
            .generate_balance_only_requests(&dup_assets, &block)
            .unwrap()[0];
        let err = parser
            .parse_response(&dup_assets, req_dup, &response)
            .unwrap_err();
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_parse_response_rejects_limits_request_type() {
        let parser = CurveStableNGW49pMetadataResponseParser;
        let component =
            create_component(CURVE_STABLENG_W4_9P_HOOK, USDX_USDT_POOL_ID, vec![USDX, USDT]);
        let limits_request = MetadataRequest::new(
            GENERATOR_NAME.to_string(),
            "limits_req".to_string(),
            component.id.clone(),
            MetadataRequestType::Limits {
                token_pair: vec![(Bytes::from(USDX), Bytes::from(USDT))],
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
    fn test_register_curve_stableng_w4_9p_integrations_routes_case_insensitively() {
        let mut generator_registry = MetadataGeneratorRegistry::new();
        let mut parser_registry = MetadataResponseParserRegistry::new();
        let mut provider_registry = ProviderRegistry::new();

        register_curve_stableng_w4_9p_integrations(
            &mut generator_registry,
            &mut parser_registry,
            &mut provider_registry,
            "http://localhost:8545",
        );

        let block = create_test_block();
        let upper_hook = format!(
            "0x{}",
            CURVE_STABLENG_W4_9P_HOOK
                .strip_prefix("0x")
                .unwrap()
                .to_ascii_uppercase()
        );

        for hook_addr in [CURVE_STABLENG_W4_9P_HOOK, upper_hook.as_str()] {
            let component = create_component(hook_addr, USDX_USDT_POOL_ID, vec![USDX, USDT]);
            let generator = generator_registry
                .get_generator_for_component(&component)
                .expect("registry lookup should succeed")
                .expect("Curve StableNG W4 9p hook should resolve to a registered generator");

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
            USDX_USDT_POOL_ID,
            vec![USDX, USDT],
        );
        assert!(generator_registry
            .get_generator_for_component(&unknown)
            .expect("registry lookup should succeed")
            .is_none());
    }
}
