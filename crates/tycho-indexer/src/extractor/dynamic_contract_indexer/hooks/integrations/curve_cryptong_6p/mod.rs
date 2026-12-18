use tycho_common::Bytes;

use crate::extractor::dynamic_contract_indexer::hooks::{
    component_metadata::{
        MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
    },
    integrations::curve_cryptong_6p::metadata_generator::{
        CurveCryptoNG6pMetadataGenerator, CurveCryptoNG6pMetadataResponseParser,
        CURVE_CRYPTONG_6P_HOOK, GENERATOR_NAME,
    },
};

pub(super) mod metadata_generator;

pub(super) fn register_curve_cryptong_6p_integrations(
    generator_registry: &mut MetadataGeneratorRegistry,
    parser_registry: &mut MetadataResponseParserRegistry,
    _provider_registry: &mut ProviderRegistry,
    rpc_url: &str,
) {
    generator_registry.register_hook_generator(
        Bytes::from(CURVE_CRYPTONG_6P_HOOK),
        Box::new(CurveCryptoNG6pMetadataGenerator::new(rpc_url.to_string())),
    );

    parser_registry.register_parser(
        GENERATOR_NAME.to_string(),
        Box::new(CurveCryptoNG6pMetadataResponseParser),
    );
}
