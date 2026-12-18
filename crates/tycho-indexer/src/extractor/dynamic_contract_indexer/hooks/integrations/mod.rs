use crate::extractor::dynamic_contract_indexer::hooks::component_metadata::{
    MetadataGeneratorRegistry, MetadataResponseParserRegistry, ProviderRegistry,
};

pub(super) mod curve_stableng_w4_9p;
pub(super) mod euler;

pub(super) fn register_integrations(
    generator_registry: &mut MetadataGeneratorRegistry,
    parser_registry: &mut MetadataResponseParserRegistry,
    provider_registry: &mut ProviderRegistry,
    rpc_url: String,
) {
    curve_stableng_w4_9p::register_curve_stableng_w4_9p_integrations(
        generator_registry,
        parser_registry,
        provider_registry,
        &rpc_url,
    );
    euler::register_euler_integrations(
        generator_registry,
        parser_registry,
        provider_registry,
        rpc_url,
    );
}
