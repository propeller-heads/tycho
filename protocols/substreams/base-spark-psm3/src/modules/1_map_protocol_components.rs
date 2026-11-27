use anyhow::Result;
use substreams_ethereum::pb::eth;
use tycho_substreams::{
    models::{ChangeType, FinancialType, ImplementationType, ProtocolComponent, ProtocolType},
    prelude::*,
};

use crate::config::Config;

/// Emits the PSM3 component in its anchor transaction: id the PSM's address, tokens USDC, USDS and
/// sUSDS. There is one PSM3 per manifest and no factory.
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
    let Some(tx) = config.creation_tx_in(block)? else {
        return Ok(BlockTransactionProtocolComponents { tx_components: vec![] });
    };
    Ok(BlockTransactionProtocolComponents {
        tx_components: vec![TransactionProtocolComponents {
            tx: Some(tx.into()),
            components: vec![component(config)],
        }],
    })
}

fn component(config: &Config) -> ProtocolComponent {
    ProtocolComponent {
        id: config.component_id(),
        tokens: vec![config.usdc.to_vec(), config.usds.to_vec(), config.susds.to_vec()],
        contracts: vec![],
        // Tycho does not keep the order of a component's tokens, so the one token the PSM prices
        // through the oracle rate is named. The address is a PSM immutable.
        static_att: vec![Attribute {
            name: "susds".into(),
            value: config.susds.to_vec(),
            change: ChangeType::Creation.into(),
        }],
        change: ChangeType::Creation.into(),
        protocol_type: Some(ProtocolType {
            name: "spark_psm3".to_string(),
            financial_type: FinancialType::Psm.into(),
            attribute_schema: vec![],
            implementation_type: ImplementationType::Custom.into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use substreams::hex;

    use super::*;

    const PARAMS: &str = "psm=0x2b05f8e1cacc6974fd79a673a341fe1f58d27266&\
        oracle=0xee2816c1e1eed14d444552654ed3027abc033a36&\
        usdc=0xaf88d065e77c8cc2239327c5edb3a432268e5831&\
        usds=0x6491c05a82219b8d1479057361ff1654749b876b&\
        susds=0xddb46999f8891663a8f2828d25298f70416d7610&\
        creation_block=302358827&\
        creation_tx=0xda081744e96d58dac502f64e214eb97750e67074fbc580f143b739db24efa1f1&\
        pocket=0x2b05f8e1cacc6974fd79a673a341fe1f58d27266&\
        ssr=1000000003734875566854894261&chi=1034312133337101533824066774&rho=1738621523&\
        usdc_balance=0&usds_balance=0&susds_balance=0";

    fn block(number: u64) -> eth::v2::Block {
        eth::v2::Block {
            number,
            transaction_traces: vec![eth::v2::TransactionTrace {
                hash: hex!("da081744e96d58dac502f64e214eb97750e67074fbc580f143b739db24efa1f1")
                    .to_vec(),
                index: 3,
                status: 1,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn creates_the_psm_in_its_anchor_transaction() {
        let out = protocol_components(&Config::parse(PARAMS).unwrap(), &block(302358827)).unwrap();
        assert_eq!(out.tx_components.len(), 1);
        let created = &out.tx_components[0];
        assert_eq!(created.tx.as_ref().unwrap().index, 3);
        let component = &created.components[0];
        assert_eq!(component.id, "0x2b05f8e1cacc6974fd79a673a341fe1f58d27266");
        assert_eq!(
            component.tokens,
            vec![
                hex!("af88d065e77c8cc2239327c5edb3a432268e5831").to_vec(),
                hex!("6491c05a82219b8d1479057361ff1654749b876b").to_vec(),
                hex!("ddb46999f8891663a8f2828d25298f70416d7610").to_vec(),
            ]
        );
        assert_eq!(component.static_att[0].name, "susds");
        assert_eq!(
            component.static_att[0].value,
            hex!("ddb46999f8891663a8f2828d25298f70416d7610").to_vec()
        );
        assert_eq!(
            component
                .protocol_type
                .as_ref()
                .unwrap()
                .name,
            "spark_psm3"
        );
    }

    #[test]
    fn other_blocks_create_nothing() {
        let out = protocol_components(&Config::parse(PARAMS).unwrap(), &block(302358828)).unwrap();
        assert!(out.tx_components.is_empty());
    }
}
