use tycho_common::Bytes;

use crate::extractor::dynamic_contract_indexer::hooks::{
    component_metadata::{
        MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
    },
    integrations::curve_stableng_w4_9p::metadata_generator::{
        CurveStableNGW49pMetadataGenerator, CurveStableNGW49pMetadataResponseParser,
        CURVE_STABLENG_W4_9P_HOOK, GENERATOR_NAME,
    },
};

pub(super) mod metadata_generator;

pub(super) fn register_curve_stableng_w4_9p_integrations(
    generator_registry: &mut MetadataGeneratorRegistry,
    parser_registry: &mut MetadataResponseParserRegistry,
    _provider_registry: &mut ProviderRegistry,
    rpc_url: &str,
) {
    generator_registry.register_hook_generator(
        Bytes::from(CURVE_STABLENG_W4_9P_HOOK),
        Box::new(CurveStableNGW49pMetadataGenerator::new(rpc_url.to_string())),
    );

    parser_registry.register_parser(
        GENERATOR_NAME.to_string(),
        Box::new(CurveStableNGW49pMetadataResponseParser),
    );
}
