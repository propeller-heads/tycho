use crate::extractor::dynamic_contract_indexer::hooks::component_metadata::{
    MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
};

pub(super) mod curve_legacy;
pub(super) mod euler;

pub(super) fn register_integrations(
    generator_registry: &mut MetadataGeneratorRegistry,
    parser_registry: &mut MetadataResponseParserRegistry,
    provider_registry: &mut ProviderRegistry,
    rpc_url: String,
) {
    euler::register_euler_integrations(
        generator_registry,
        parser_registry,
        provider_registry,
        rpc_url.clone(),
    );
    curve_legacy::register_curve_legacy_integrations(
        generator_registry,
        parser_registry,
        provider_registry,
        rpc_url,
    );
}
