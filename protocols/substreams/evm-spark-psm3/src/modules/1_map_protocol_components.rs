use anyhow::Result;
use substreams_ethereum::pb::eth;
use tycho_substreams::{models::ImplementationType, prelude::*};

use crate::{config::Config, tracking::Tracking};

/// The PSM3 component, emitted in the anchor transaction. Fails when the params do not parse or
/// the anchor block lacks the anchor transaction.
#[substreams::handlers::map]
pub fn map_protocol_components(
    params: String,
    block: eth::v2::Block,
) -> Result<BlockTransactionProtocolComponents> {
    protocol_components(&Config::parse(&params)?, &block)
}

fn protocol_components(
    config: &Config,
    block: &eth::v2::Block,
) -> Result<BlockTransactionProtocolComponents> {
    let Tracking::AnchorBlock(anchor) = Tracking::of(config, block)? else {
        return Ok(BlockTransactionProtocolComponents { tx_components: vec![] });
    };
    // The token order is part of the package's output (Readme.md, Component).
    let component = ProtocolComponent::new(&config.component_id())
        .with_tokens(&[config.usdc, config.usds, config.susds])
        // The indexer registers every protocol type of an extractor as `FinancialType::Swap`
        // (tycho-indexer main.rs, `ProtocolTypeConfig::new(name, FinancialType::Swap)`).
        .as_swap_type("spark_psm3", ImplementationType::Custom);
    Ok(BlockTransactionProtocolComponents {
        tx_components: vec![TransactionProtocolComponents {
            tx: Some(anchor.into()),
            components: vec![component],
        }],
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use substreams::hex;
    use tycho_substreams::models::{ChangeType, FinancialType};

    use super::*;
    use crate::testing::{arbitrum_config, block, hash, tx};

    #[test]
    fn test_component_is_created_in_the_anchor_transaction() {
        let config = arbitrum_config();
        let anchor_hash = config.creation_tx.0;
        let creation = block(
            302358827,
            vec![tx(hash(1), 2, 0, 9, vec![]), tx(anchor_hash, 3, 10, 19, vec![])],
        );
        let out = protocol_components(&config, &creation).unwrap();
        assert_eq!(out.tx_components.len(), 1);
        let created = &out.tx_components[0];
        let created_tx = created.tx.as_ref().unwrap();
        assert_eq!(created_tx.index, 3);
        assert_eq!(created_tx.hash, anchor_hash.to_vec());
        assert_eq!(created.components.len(), 1);
        let component = &created.components[0];
        assert_eq!(component.id, "0x2b05f8e1cacc6974fd79a673a341fe1f58d27266");
        assert_eq!(
            component.tokens,
            vec![
                hex!("af88d065e77c8cc2239327c5edb3a432268e5831").to_vec(), // USDC
                hex!("6491c05a82219b8d1479057361ff1654749b876b").to_vec(), // USDS
                hex!("ddb46999f8891663a8f2828d25298f70416d7610").to_vec(), // sUSDS
            ]
        );
        assert!(component.static_att.is_empty());
        assert!(component.contracts.is_empty());
        assert_eq!(component.change, ChangeType::Creation as i32);
        let protocol_type = component
            .protocol_type
            .as_ref()
            .unwrap();
        assert_eq!(protocol_type.name, "spark_psm3");
        assert_eq!(protocol_type.financial_type, FinancialType::Swap as i32);
        assert_eq!(protocol_type.implementation_type, ImplementationType::Custom as i32);
    }

    #[rstest]
    #[case::before_the_anchor(302358826)]
    #[case::after_the_anchor(302358828)]
    fn test_other_blocks_create_nothing(#[case] number: u64) {
        let config = arbitrum_config();
        let out = protocol_components(&config, &block(number, vec![])).unwrap();
        assert!(out.tx_components.is_empty());
    }
}
