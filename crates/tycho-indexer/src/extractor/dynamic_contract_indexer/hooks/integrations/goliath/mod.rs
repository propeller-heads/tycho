use tycho_common::Bytes;

use crate::extractor::dynamic_contract_indexer::hooks::{
    component_metadata::{
        MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
    },
    integrations::goliath::metadata_generator::{
        GoliathMetadataGenerator, GoliathMetadataResponseParser, GENERATOR_NAME,
        GOLIATH_PROPAMM_HOOK,
    },
};

pub(super) mod metadata_generator;

pub(super) fn register_goliath_integrations(
    generator_registry: &mut MetadataGeneratorRegistry,
    parser_registry: &mut MetadataResponseParserRegistry,
    _provider_registry: &mut ProviderRegistry,
    rpc_url: &str,
) {
    generator_registry.register_hook_generator(
        Bytes::from(GOLIATH_PROPAMM_HOOK),
        Box::new(GoliathMetadataGenerator::new(rpc_url.to_string())),
    );

    parser_registry.register_parser(
        GENERATOR_NAME.to_string(),
        Box::new(GoliathMetadataResponseParser),
    );
}
