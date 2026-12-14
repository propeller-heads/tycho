use std::str::FromStr;

use ethabi::ethereum_types::Address;
use serde::Deserialize;
use substreams::scalar::BigInt;
use substreams_ethereum::pb::eth::v2::{self as eth};

use substreams_helper::{event_handler::EventHandler, hex::Hexable};

use crate::abi::factory::events::Pool;

use tycho_substreams::prelude::*;

/// What differs between the DEXs and chains this package is deployed for.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Params {
    /// The DEX's Algebra factory, whose `Pool` events name its pools.
    factory: String,
    /// Protocol type of the pools, which carries the DEX's name: `nami_v4_pool`.
    protocol_type_name: String,
}

#[substreams::handlers::map]
pub fn map_pools_created(params: String, block: eth::Block) -> BlockEntityChanges {
    let params: Params = serde_qs::from_str(&params).expect("invalid map_pools_created params");
    let mut new_pools: Vec<TransactionEntityChanges> = vec![];
    let factory_address = Address::from_str(&params.factory).expect("Invalid factory address");

    get_new_pools(&block, &mut new_pools, factory_address, &params.protocol_type_name);

    BlockEntityChanges { block: None, changes: new_pools }
}

/// Adds a component for each pool the factory's `Pool` event names. Pools of custom deployers,
/// announced with `CustomPool`, are not indexed.
///
/// An Algebra pool has no fee tier: its fee, plugin and plugin flags are set by pool events
/// (`Fee`, `Plugin`, `PluginConfig`) emitted in the creation and initialization transactions, so
/// every attribute starts at zero here and `map_protocol_changes` emits the events' values.
fn get_new_pools(
    block: &eth::Block,
    new_pools: &mut Vec<TransactionEntityChanges>,
    factory_address: Address,
    protocol_type_name: &str,
) {
    let mut on_pool_created = |event: Pool, tx: &eth::TransactionTrace, _log: &eth::Log| {
        let id = event.pool.to_hex();
        new_pools.push(TransactionEntityChanges {
            tx: Some(tx.into()),
            entity_changes: vec![EntityChanges {
                component_id: id.clone(),
                attributes: initial_attributes(),
            }],
            component_changes: vec![ProtocolComponent::new(&id)
                .with_tokens(&[event.token0, event.token1])
                .as_swap_type(protocol_type_name, ImplementationType::Custom)],
            balance_changes: vec![],
        })
    };

    let mut eh = EventHandler::new(block);

    eh.filter_by_address(vec![factory_address]);

    eh.on::<Pool, _>(&mut on_pool_created);
    eh.handle_events();
}

/// The attributes a pool is created with, each at zero. `plugin` is among them, so the pool's
/// first `Plugin` event updates an attribute that exists, whichever transaction it comes in.
fn initial_attributes() -> Vec<Attribute> {
    let zero = |name: &str, value: Vec<u8>| Attribute {
        name: name.to_string(),
        value,
        change: ChangeType::Creation.into(),
    };
    vec![
        zero("liquidity", BigInt::from(0).to_bytes_be().1),
        zero("tick", BigInt::from(0).to_signed_bytes_be()),
        zero("sqrt_price_x96", BigInt::from(0).to_bytes_be().1),
        zero("fee", BigInt::from(0).to_bytes_be().1),
        zero("plugin", Address::zero().as_bytes().to_vec()),
        zero("plugin_config", BigInt::from(0).to_bytes_be().1),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_name_the_factory_and_the_protocol_type() {
        let params: Params = serde_qs::from_str(
            "factory=0xDeDB80903df19f9dB9b393eb66E07511CB9ABdA2&protocol_type_name=nami_v4_pool",
        )
        .expect("the params should parse");

        assert_eq!(
            params,
            Params {
                factory: "0xDeDB80903df19f9dB9b393eb66E07511CB9ABdA2".to_string(),
                protocol_type_name: "nami_v4_pool".to_string(),
            }
        );
    }

    #[test]
    fn pool_is_created_with_every_attribute_at_zero() {
        let attributes = initial_attributes();

        let decoded: Vec<(&str, &[u8], ChangeType)> = attributes
            .iter()
            .map(|attribute| {
                (attribute.name.as_str(), attribute.value.as_slice(), attribute.change())
            })
            .collect();
        assert_eq!(
            decoded,
            [
                ("liquidity", [0u8].as_slice(), ChangeType::Creation),
                ("tick", [0u8].as_slice(), ChangeType::Creation),
                ("sqrt_price_x96", [0u8].as_slice(), ChangeType::Creation),
                ("fee", [0u8].as_slice(), ChangeType::Creation),
                ("plugin", [0u8; 20].as_slice(), ChangeType::Creation),
                ("plugin_config", [0u8].as_slice(), ChangeType::Creation),
            ]
        );
    }

    #[test]
    fn every_manifests_params_parse() {
        for (name, manifest) in [
            ("ethereum", include_str!("../../ethereum-nami-v4.yaml")),
            ("base", include_str!("../../base-nami-v4.yaml")),
            ("robinhood", include_str!("../../robinhood-nami-v4.yaml")),
        ] {
            let params = manifest
                .lines()
                .find_map(|line| {
                    line.trim()
                        .strip_prefix("map_pools_created: ")
                })
                .unwrap_or_else(|| panic!("the {name} manifest sets no map_pools_created params"));
            let params: Params = serde_qs::from_str(params.trim_matches('"'))
                .unwrap_or_else(|error| panic!("the {name} manifest's params: {error}"));
            Address::from_str(&params.factory)
                .unwrap_or_else(|error| panic!("the {name} manifest's factory: {error}"));
            assert_eq!(params.protocol_type_name, "nami_v4_pool", "{name}");
        }
    }

    #[test]
    fn unknown_param_is_rejected() {
        let error = serde_qs::from_str::<Params>("factory=0x00&protocol_type_name=x&dci=true")
            .expect_err("a param the module does not take should be rejected");

        assert!(
            error
                .to_string()
                .contains("unknown field `dci`"),
            "{error}"
        );
    }
}
