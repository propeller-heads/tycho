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

/// Verified Ethereum mainnet `CurveCryptoNGAggregator` hook wrapping 6 Uniswap v4 pools across
/// Curve TricryptoUSDT (`0xf5f5B97624542D72A9E06f04804Bf81baA15e2B4`),
/// Curve TricryptoUSDC (`0x7F86Bf177Dd4F3494b841a37e810A34dD56c829B`),
/// and Curve cbBTC/crvUSD (`0x83f24023d15d835a213df24fd309c47dAb5BEb32`) (1 bp fee).
pub(super) const CURVE_CRYPTONG_6P_HOOK: &str = "0x7492a459bbefc5f65be3510d55ac7d3701602888";

pub(super) const GENERATOR_NAME: &str = "curve_cryptong_6p";

/// `bytes4(keccak256("pseudoTotalValueLocked(bytes32)"))`
const PSEUDO_TVL_SELECTOR: &str = "2d910fb4";

pub(super) struct CurveCryptoNG6pMetadataGenerator {
    rpc_url: String,
}

impl CurveCryptoNG6pMetadataGenerator {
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

    if raw_bytes.len() != 64 || !raw_bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err(MetadataError::GenerationFailed(format!(
            "Invalid Uniswap V4 PoolId for component {component_id}: expected 32-byte hex string"
        )));
    }

    Ok(format!("0x{PSEUDO_TVL_SELECTOR}{}", raw.to_ascii_lowercase()))
}

impl MetadataRequestGenerator for CurveCryptoNG6pMetadataGenerator {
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

pub(super) struct CurveCryptoNG6pMetadataResponseParser;

impl MetadataResponseParser for CurveCryptoNG6pMetadataResponseParser {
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
                if token_0 == token_1 {
                    return Err(MetadataError::GenerationFailed(format!(
                        "Duplicate token address in component {}",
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
                balances.insert(token_0.clone(), balance_0);
                balances.insert(token_1.clone(), balance_1);

                Ok(MetadataValue::Balances(balances))
            }
            MetadataRequestType::Limits { .. } => Err(MetadataError::GenerationFailed(
                "Limits metadata requests are not used by Curve CryptoNG 6p hook".to_string(),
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
        integrations::curve_cryptong_6p::register_curve_cryptong_6p_integrations,
    };

    const WBTC: &str = "0x2260fac5e5542a773aa44fbcfedf7c193bc2c599";
    const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
    const WETH: &str = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
    const CBBTC: &str = "0xcbb7c0000ab88b473b1f5afd9ef808440eed33bf";
    const USDT: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";
    const CRVUSD: &str = "0xf939e0a03fb07f59a73314e73794be0e57ac1b4e";

    const WBTC_USDT_POOL_ID: &str =
        "0xcad529cbd4c514f22f6ddc6cd96d510269d92c8dc379fa2471ccc494cdbb0258";
    const WETH_USDT_POOL_ID: &str =
        "0xb0ea940d34e007e2b05b5f9e5229396dd3f19730c2c40aa0e3a91f7aa24cf9aa";
    const WBTC_WETH_POOL_ID: &str =
        "0xe32a0780df2081bca27e7a7bfd09cfc71b51fe5571fe3c1c3d87f86d0b84ec3d";
    const WBTC_USDC_POOL_ID: &str =
        "0xc01e292c1187fa1ffbca31c7452d251b3761f186c72ad01229dceb34bd9aa6fe";
    const USDC_WETH_POOL_ID: &str =
        "0x19b8a91792b7c79edf927fe8dbc60b1196d16e32d303d26faddc70a81c4800b2";
    const CBBTC_CRVUSD_POOL_ID: &str =
        "0x13e3cc7b923ae589bd40d1874d740a8c188446f9f66710eb147ef23e90a75de7";

    fn create_test_block() -> Block {
        Block::new(
            26_537_880,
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
    fn test_all_six_pool_ids_are_unique() {
        let pool_ids = [
            WBTC_USDT_POOL_ID,
            WETH_USDT_POOL_ID,
            WBTC_WETH_POOL_ID,
            WBTC_USDC_POOL_ID,
            USDC_WETH_POOL_ID,
            CBBTC_CRVUSD_POOL_ID,
        ];
        let unique: HashSet<&str> = pool_ids.into_iter().collect();
        assert_eq!(unique.len(), 6);
    }

    #[test]
    fn test_generate_requests_encodes_pseudo_tvl_call() {
        let generator = CurveCryptoNG6pMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();
        let component =
            create_component(CURVE_CRYPTONG_6P_HOOK, WBTC_USDT_POOL_ID, vec![USDT, WBTC]);

        let requests = generator
            .generate_requests(&component, &block)
            .expect("should generate balance request");

        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(req.get_generator_name(), GENERATOR_NAME);
        assert_eq!(req.component_id(), WBTC_USDT_POOL_ID);
        assert_eq!(*req.request_type(), MetadataRequestType::ComponentBalance);

        let transport = req
            .transport()
            .as_any()
            .downcast_ref::<RpcTransport>()
            .expect("should be RpcTransport");

        assert_eq!(transport.method(), "eth_call");
        assert_eq!(transport.params()[0]["to"], json!(CURVE_CRYPTONG_6P_HOOK));
        assert_eq!(
            transport.params()[0]["data"],
            json!(format!(
                "0x2d910fb4{}",
                WBTC_USDT_POOL_ID
                    .strip_prefix("0x")
                    .unwrap()
            ))
        );
        assert_eq!(transport.params()[1], json!(format!("0x{:x}", block.number)));
    }

    #[test]
    fn test_generate_requests_accepts_uppercase_0x_pool_id() {
        let generator = CurveCryptoNG6pMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();
        let upper_pool_id = format!(
            "0X{}",
            WBTC_USDT_POOL_ID
                .strip_prefix("0x")
                .unwrap()
                .to_ascii_uppercase()
        );
        let component = create_component(CURVE_CRYPTONG_6P_HOOK, &upper_pool_id, vec![WBTC, USDT]);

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
                WBTC_USDT_POOL_ID
                    .strip_prefix("0x")
                    .unwrap()
            ))
        );
    }

    #[test]
    fn test_generate_requests_rejects_missing_hooks_attribute() {
        let generator = CurveCryptoNG6pMetadataGenerator::new("http://localhost:8545".to_string());
        let mut component =
            create_component(CURVE_CRYPTONG_6P_HOOK, WBTC_USDT_POOL_ID, vec![WBTC, USDT]);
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
        let generator = CurveCryptoNG6pMetadataGenerator::new("http://localhost:8545".to_string());
        let block = create_test_block();

        for bad_id in ["0x1234", "0x€€€€", "not_a_pool_id"] {
            let component = create_component(CURVE_CRYPTONG_6P_HOOK, bad_id, vec![WBTC, USDT]);
            let err = generator
                .generate_requests(&component, &block)
                .err()
                .expect("should fail on invalid PoolId");
            assert!(matches!(err, MetadataError::GenerationFailed(_)));
        }
    }

    #[test]
    fn test_parse_balance_response_all_six_pools_mainnet_parity() {
        let generator = CurveCryptoNG6pMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveCryptoNG6pMetadataResponseParser;
        let block = create_test_block();

        // Real Ethereum mainnet pseudoTotalValueLocked(poolId) payloads at block 26537880,
        // verified 0-wei identical to the underlying Curve CryptoNG pools:
        // - TricryptoUSDT (0xf5f5B97624542D72A9E06f04804Bf81baA15e2B4)
        // - TricryptoUSDC (0x7F86Bf177Dd4F3494b841a37e810A34dD56c829B)
        // - cbBTC/crvUSD  (0x83f24023d15d835a213df24fd309c47dAb5BEb32)
        let fixtures = [
            (
                WBTC_USDT_POOL_ID,
                WBTC,
                USDT,
                "000000000000000000000000000000000000000000000000000000014a29582c",
                "00000000000000000000000000000000000000000000000000000305bbcfedd6",
            ),
            (
                WETH_USDT_POOL_ID,
                WETH,
                USDT,
                "00000000000000000000000000000000000000000000006bdaf06a450f55db1c",
                "00000000000000000000000000000000000000000000000000000305bbcfedd6",
            ),
            (
                WBTC_WETH_POOL_ID,
                WBTC,
                WETH,
                "000000000000000000000000000000000000000000000000000000014a29582c",
                "00000000000000000000000000000000000000000000006bdaf06a450f55db1c",
            ),
            (
                WBTC_USDC_POOL_ID,
                WBTC,
                USDC,
                "00000000000000000000000000000000000000000000000000000000835048dd",
                "000000000000000000000000000000000000000000000000000001329111df6e",
            ),
            (
                USDC_WETH_POOL_ID,
                USDC,
                WETH,
                "000000000000000000000000000000000000000000000000000001329111df6e",
                "00000000000000000000000000000000000000000000002ad8f77f0d74be61c3",
            ),
            (
                CBBTC_CRVUSD_POOL_ID,
                CBBTC,
                CRVUSD,
                "00000000000000000000000000000000000000000000000000000004d3c22973",
                "0000000000000000000000000000000000000000000330ec456c07b69c0bb1d6",
            ),
        ];

        for (pool_id, token_0, token_1, expected_0, expected_1) in fixtures {
            let lower_response = json!(format!("0x{expected_0}{expected_1}"));
            let upper_response =
                json!(format!("0X{}{}", expected_0.to_ascii_uppercase(), expected_1.to_ascii_uppercase()));

            for (tokens, response) in [
                (vec![token_1, token_0], &lower_response),
                (vec![token_0, token_1], &upper_response),
            ] {
                let component = create_component(CURVE_CRYPTONG_6P_HOOK, pool_id, tokens);
                let request = &generator
                    .generate_balance_only_requests(&component, &block)
                    .unwrap()[0];

                let parsed = parser
                    .parse_response(&component, request, response)
                    .expect("should parse Curve CryptoNG 6p balances");

                match parsed {
                    MetadataValue::Balances(balances) => {
                        assert_eq!(balances.len(), 2);
                        assert_eq!(balances.get(&Bytes::from(token_0)), Some(&Bytes::from(expected_0)));
                        assert_eq!(balances.get(&Bytes::from(token_1)), Some(&Bytes::from(expected_1)));
                    }
                    MetadataValue::Limits(_) => panic!("Expected MetadataValue::Balances"),
                }
            }
        }
    }

    #[test]
    fn test_parse_balance_response_rejects_short_non_hex_and_multibyte_utf8_payloads() {
        let generator = CurveCryptoNG6pMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveCryptoNG6pMetadataResponseParser;
        let component =
            create_component(CURVE_CRYPTONG_6P_HOOK, WBTC_USDT_POOL_ID, vec![WBTC, USDT]);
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
    fn test_parse_balance_response_rejects_too_few_or_duplicate_tokens() {
        let generator = CurveCryptoNG6pMetadataGenerator::new("http://localhost:8545".to_string());
        let parser = CurveCryptoNG6pMetadataResponseParser;
        let block = create_test_block();
        let response = json!(
            "0x000000000000000000000000000000000000000000000000000000014a29582c\
               00000000000000000000000000000000000000000000000000000305bbcfedd6"
        );

        let single_token =
            create_component(CURVE_CRYPTONG_6P_HOOK, WBTC_USDT_POOL_ID, vec![WBTC]);
        let req_single = &generator
            .generate_balance_only_requests(&single_token, &block)
            .unwrap()[0];
        let err = parser
            .parse_response(&single_token, req_single, &response)
            .unwrap_err();
        assert!(matches!(err, MetadataError::MissingData(_, _)));

        let dup_tokens =
            create_component(CURVE_CRYPTONG_6P_HOOK, WBTC_USDT_POOL_ID, vec![WBTC, WBTC]);
        let req_dup = &generator
            .generate_balance_only_requests(&dup_tokens, &block)
            .unwrap()[0];
        let err = parser
            .parse_response(&dup_tokens, req_dup, &response)
            .unwrap_err();
        assert!(matches!(err, MetadataError::GenerationFailed(_)));
    }

    #[test]
    fn test_register_curve_cryptong_6p_integrations_routes_case_insensitively() {
        let mut generator_registry = MetadataGeneratorRegistry::new();
        let mut parser_registry = MetadataResponseParserRegistry::new();
        let mut provider_registry = ProviderRegistry::new();

        register_curve_cryptong_6p_integrations(
            &mut generator_registry,
            &mut parser_registry,
            &mut provider_registry,
            "http://localhost:8545",
        );

        let block = create_test_block();
        let upper_hook = format!(
            "0x{}",
            CURVE_CRYPTONG_6P_HOOK
                .strip_prefix("0x")
                .unwrap()
                .to_ascii_uppercase()
        );

        for hook_addr in [CURVE_CRYPTONG_6P_HOOK, upper_hook.as_str()] {
            let component = create_component(hook_addr, WBTC_USDT_POOL_ID, vec![WBTC, USDT]);
            let generator = generator_registry
                .get_generator_for_component(&component)
                .expect("registry lookup should succeed")
                .expect("Curve CryptoNG 6p hook should resolve to a registered generator");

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
            WBTC_USDT_POOL_ID,
            vec![WBTC, USDT],
        );
        assert!(generator_registry
            .get_generator_for_component(&unknown)
            .expect("registry lookup should succeed")
            .is_none());
    }
}
