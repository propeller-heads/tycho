use tycho_common::Bytes;

use crate::extractor::dynamic_contract_indexer::hooks::{
    component_metadata::{
        MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
    },
    integrations::curve_legacy::metadata_generator::{
        CurveLegacyMetadataGenerator, CurveLegacyMetadataResponseParser,
        CURVE_LEGACY_AGGREGATOR_HOOK,
    },
};

pub(super) mod metadata_generator;

pub(super) fn register_curve_legacy_integrations(
    generator_registry: &mut MetadataGeneratorRegistry,
    parser_registry: &mut MetadataResponseParserRegistry,
    _provider_registry: &mut ProviderRegistry,
    rpc_url: String,
) {
    generator_registry.register_hook_generator(
        Bytes::from(CURVE_LEGACY_AGGREGATOR_HOOK),
        Box::new(CurveLegacyMetadataGenerator::new(rpc_url)),
    );
    parser_registry
        .register_parser("curve_legacy".to_string(), Box::new(CurveLegacyMetadataResponseParser));
}
