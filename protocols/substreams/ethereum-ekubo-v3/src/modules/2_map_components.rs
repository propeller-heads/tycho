use alloy_primitives::{aliases::B32, Address, B256};
use ekubo_sdk::chain::evm::EvmPoolConfig;
use itertools::Itertools;
use substreams::scalar::BigInt;
use substreams_helper::hex::Hexable;
use tycho_substreams::models::{
    Attribute, BalanceChange, BlockChanges, ChangeType, EntityChanges, FinancialType,
    ImplementationType, ProtocolComponent, ProtocolType, TransactionChanges,
};

use crate::{
    abi::mev_capture_v21,
    addresses::CORE_ADDRESS,
    pb::ekubo::{
        block_transaction_events::transaction_events::{pool_log::Event, PoolLog},
        BlockTransactionEvents,
    },
};

#[substreams::handlers::map]
fn map_components(params: String, block_tx_events: BlockTransactionEvents) -> BlockChanges {
    let ve33_address = crate::params::ve33_address(&params);
    let signed_exclusive_swap_address = crate::params::signed_exclusive_swap_address(&params);

    BlockChanges {
        block: None,
        changes: block_tx_events
            .block_transaction_events
            .into_iter()
            .filter_map(|tx_events| {
                let (components, entities, balance_changes): (Vec<_>, Vec<_>, Vec<_>) = tx_events
                    .pool_logs
                    .into_iter()
                    .filter_map(|log| {
                        maybe_create_component(
                            log,
                            block_tx_events.timestamp,
                            ve33_address,
                            signed_exclusive_swap_address,
                        )
                    })
                    .multiunzip();

                (!components.is_empty()).then(|| TransactionChanges {
                    tx: Some(tx_events.transaction.unwrap().into()),
                    balance_changes: balance_changes
                        .into_iter()
                        .flatten()
                        .collect(),
                    contract_changes: vec![],
                    entity_changes: entities,
                    component_changes: components,
                    ..Default::default()
                })
            })
            .collect(),
        ..Default::default()
    }
}

fn maybe_create_component(
    log: PoolLog,
    timestamp: u64,
    ve33_address: Option<Address>,
    signed_exclusive_swap_address: Option<Address>,
) -> Option<(ProtocolComponent, EntityChanges, Vec<BalanceChange>)> {
    let Event::PoolInitialized(pi) = log.event.unwrap() else {
        return None;
    };

    let mut entity_attributes = vec![
        Attribute {
            change: ChangeType::Creation.into(),
            name: "liquidity".to_string(),
            value: 0_u128.to_be_bytes().to_vec(),
        },
        Attribute {
            change: ChangeType::Creation.into(),
            name: "tick".to_string(),
            value: pi.tick.to_be_bytes().to_vec(),
        },
        Attribute {
            change: ChangeType::Creation.into(),
            name: "sqrt_ratio".to_string(),
            value: pi.sqrt_ratio,
        },
        Attribute {
            change: ChangeType::Creation.into(),
            name: "balance_owner".to_string(), /* TODO: We should use AccountBalances
                                                * instead */
            value: CORE_ADDRESS.to_vec(),
        },
    ];

    if pi.has_time_rate_deltas {
        entity_attributes.extend([
            Attribute {
                change: ChangeType::Creation.into(),
                name: "rate_token0".to_string(),
                value: vec![],
            },
            Attribute {
                change: ChangeType::Creation.into(),
                name: "rate_token1".to_string(),
                value: vec![],
            },
            Attribute {
                change: ChangeType::Creation.into(),
                name: "last_time".to_string(),
                value: timestamp.to_be_bytes().to_vec(),
            },
        ]);
    }

    let pool_config = EvmPoolConfig::try_from(
        B256::try_from(pi.config.as_slice()).expect("pool config to be 32 bytes long"),
    )
    .expect("pool config to be valid");

    if Some(pool_config.extension) == ve33_address {
        entity_attributes.push(Attribute {
            change: ChangeType::Creation.into(),
            name: "swap_fee".to_string(),
            value: 0_u64.to_be_bytes().to_vec(),
        });
    }

    let component_id = log.pool_id.to_hex();

    let mut static_att = vec![
        Attribute {
            change: ChangeType::Creation.into(),
            name: "token0".to_string(),
            value: pi.token0.clone(),
        },
        Attribute {
            change: ChangeType::Creation.into(),
            name: "token1".to_string(),
            value: pi.token1.clone(),
        },
        Attribute {
            change: ChangeType::Creation.into(),
            name: "extension".to_string(),
            value: pool_config.extension.to_vec(),
        },
        Attribute {
            change: ChangeType::Creation.into(),
            name: "fee".to_string(),
            value: pool_config.fee.to_be_bytes().to_vec(),
        },
        Attribute {
            change: ChangeType::Creation.into(),
            name: "pool_type_config".to_string(),
            value: B32::from(pool_config.pool_type_config).to_vec(),
        },
    ];

    if pi.is_mev_capture_v21 {
        static_att.extend(mev_capture_v21_config_attributes(pool_config.extension, &component_id));
    }

    if !pi.launch_config.is_empty() {
        static_att.push(Attribute {
            change: ChangeType::Creation.into(),
            name: "launch_config".to_string(),
            value: pi.launch_config,
        });
    }

    if Some(pool_config.extension) == signed_exclusive_swap_address {
        static_att.push(Attribute {
            change: ChangeType::Creation.into(),
            name: "is_exclusive".to_string(),
            value: vec![1u8],
        });
    }

    Some((
        ProtocolComponent {
            id: component_id.clone(),
            tokens: vec![pi.token0.clone(), pi.token1.clone()],
            contracts: vec![],
            change: ChangeType::Creation.into(),
            protocol_type: Some(ProtocolType {
                name: "ekubo_v3_pool".to_string(),
                financial_type: FinancialType::Swap.into(),
                implementation_type: ImplementationType::Custom.into(),
                attribute_schema: vec![],
            }),
            static_att,
        },
        EntityChanges { component_id: component_id.clone(), attributes: entity_attributes },
        vec![
            BalanceChange {
                component_id: component_id.clone().into_bytes(),
                token: pi.token0,
                balance: BigInt::zero().to_signed_bytes_be(),
            },
            BalanceChange {
                component_id: component_id.into_bytes(),
                token: pi.token1,
                balance: BigInt::zero().to_signed_bytes_be(),
            },
        ],
    ))
}

/// The MEVCapture v2.1 extension's immutable configuration (`getConfig`), which
/// quoting needs and which no event carries. Each value is a big-endian
/// attribute of its width in the extension's `Config`: `half_life` and
/// `clamp_ticks` take 4 bytes, `max_fee` 8 bytes, and `slope_k`, `segment_exp`,
/// `j_lin` and `m_gate` 1 byte. `segmentWidthMultiplier` is left out, because
/// it is `2 ** segmentExp`.
///
/// Panics if the call fails, which it can't for the deployed extension.
fn mev_capture_v21_config_attributes(extension: Address, component_id: &str) -> Vec<Attribute> {
    let (
        half_life,
        slope_k,
        segment_exp,
        _segment_width_multiplier,
        j_lin,
        max_fee,
        clamp_ticks,
        m_gate,
    ) = mev_capture_v21::functions::GetConfig {}
        .call(extension.to_vec())
        .unwrap_or_else(|| {
            panic!(
                "getConfig of MEVCapture v2.1 extension {extension} failed for pool {component_id}"
            )
        });

    let uint32 = |value: BigInt| {
        u32::try_from(value.to_u64())
            .expect("getConfig field should be a uint32")
            .to_be_bytes()
            .to_vec()
    };
    let uint8 = |value: BigInt| {
        vec![u8::try_from(value.to_u64()).expect("getConfig field should be a uint8")]
    };

    [
        ("half_life", uint32(half_life)),
        ("slope_k", uint8(slope_k)),
        ("segment_exp", uint8(segment_exp)),
        ("j_lin", uint8(j_lin)),
        ("max_fee", max_fee.to_u64().to_be_bytes().to_vec()),
        ("clamp_ticks", uint32(clamp_ticks)),
        ("m_gate", uint8(m_gate)),
    ]
    .into_iter()
    .map(|(name, value)| Attribute {
        change: ChangeType::Creation.into(),
        name: name.to_string(),
        value,
    })
    .collect()
}
