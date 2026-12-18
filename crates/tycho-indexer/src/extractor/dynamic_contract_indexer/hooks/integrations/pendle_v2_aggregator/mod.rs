use tycho_common::Bytes;

use crate::extractor::dynamic_contract_indexer::hooks::{
    component_metadata::{
        MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
    },
    integrations::pendle_v2_aggregator::metadata_generator::{
        PendleV2AggregatorMetadataGenerator, PendleV2AggregatorMetadataResponseParser,
        GENERATOR_NAME, PENDLE_V2_AGGREGATOR_HOOKS,
    },
};

pub(super) mod metadata_generator;

pub(super) fn register_pendle_v2_aggregator_integrations(
    generator_registry: &mut MetadataGeneratorRegistry,
    parser_registry: &mut MetadataResponseParserRegistry,
    _provider_registry: &mut ProviderRegistry,
    rpc_url: &str,
) {
    for &hook_address in PENDLE_V2_AGGREGATOR_HOOKS {
        generator_registry.register_hook_generator(
            Bytes::from(hook_address),
            Box::new(PendleV2AggregatorMetadataGenerator::new(rpc_url.to_string())),
        );
    }

    parser_registry.register_parser(
        GENERATOR_NAME.to_string(),
        Box::new(PendleV2AggregatorMetadataResponseParser),
    );
}
