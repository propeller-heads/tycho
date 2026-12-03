use tycho_common::Bytes;

use crate::extractor::dynamic_contract_indexer::hooks::{
    component_metadata::{
        MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
    },
    integrations::curve_stableng_oseth_reth::metadata_generator::{
        CurveStableNGOsEthREthMetadataGenerator, CurveStableNGOsEthREthMetadataResponseParser,
        CURVE_STABLENG_OSETH_RETH_HOOK, GENERATOR_NAME,
    },
};

pub(super) mod metadata_generator;

pub(super) fn register_curve_stableng_oseth_reth_integrations(
    generator_registry: &mut MetadataGeneratorRegistry,
    parser_registry: &mut MetadataResponseParserRegistry,
    _provider_registry: &mut ProviderRegistry,
    rpc_url: &str,
) {
    generator_registry.register_hook_generator(
        Bytes::from(CURVE_STABLENG_OSETH_RETH_HOOK),
        Box::new(CurveStableNGOsEthREthMetadataGenerator::new(rpc_url.to_string())),
    );

    parser_registry.register_parser(
        GENERATOR_NAME.to_string(),
        Box::new(CurveStableNGOsEthREthMetadataResponseParser),
    );
}
