use std::str::FromStr;

use ethabi::ethereum_types::Address;
use serde::Deserialize;
use substreams::prelude::BigInt;
use substreams_ethereum::pb::eth::v2::{self as eth};
use substreams_helper::{event_handler::EventHandler, hex::Hexable};

use crate::abi::{
    dodo_factory::events::PairCreated as DodoPairCreated, factory::events::PairCreated,
};

use tycho_substreams::prelude::*;

/// Which `PairCreated` event the factory emits.
#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum PairCreatedKind {
    /// Uniswap V2: `PairCreated(address indexed, address indexed, address, uint256)`. Each pair
    /// gets the static `fee` 30 and its `pool_address`; the forks whose fee differs (PancakeSwap
    /// V2 charges 25) do not read that `fee`.
    #[default]
    Uniswap,
    /// DODO AMM V2: `PairCreated(address indexed, address indexed, address, uint256 feeRate,
    /// uint256)`, with a per-pair fee in bps that the factory fixes at creation.
    Dodo,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    factory_address: String,
    protocol_type_name: String,
    /// Defaults to `uniswap`, which every manifest but the DODO one uses.
    #[serde(default)]
    pair_created_kind: PairCreatedKind,
    /// DODO only: pairs whose feeRate is above this (in bps) are not indexed, so their Sync events
    /// are ignored as well. Setting it with the Uniswap kind is an error.
    #[serde(default)]
    max_fee: Option<u64>,
}

impl Params {
    /// Parses the module's params, refusing unknown keys and a `max_fee` the kind cannot apply.
    fn parse(params: &str) -> Result<Self, String> {
        let parsed: Self = serde_qs::from_str(params)
            .map_err(|err| format!("Invalid params {params:?}: {err}"))?;
        if parsed.pair_created_kind == PairCreatedKind::Uniswap && parsed.max_fee.is_some() {
            return Err(format!(
                "Invalid params {params:?}: max_fee needs pair_created_kind=dodo, since Uniswap \
                 pairs carry no fee to compare"
            ));
        }
        Ok(parsed)
    }
}

#[substreams::handlers::map]
pub fn map_pools_created(
    params: String,
    block: eth::Block,
) -> Result<BlockChanges, substreams::errors::Error> {
    let mut new_pools: Vec<TransactionChanges> = vec![];

    let params = Params::parse(&params).map_err(substreams::errors::Error::msg)?;

    get_pools(&block, &mut new_pools, &params);

    let tycho_block: Block = (&block).into();

    Ok(BlockChanges { block: Some(tycho_block), changes: new_pools })
}

fn get_pools(block: &eth::Block, new_pools: &mut Vec<TransactionChanges>, params: &Params) {
    match params.pair_created_kind {
        PairCreatedKind::Uniswap => {
            // Extract new pools from PairCreated events
            let mut on_pair_created =
                |event: PairCreated, tx: &eth::TransactionTrace, _log: &eth::Log| {
                    let static_att = vec![
                        // Trading Fee is hardcoded to 0.3%, saved as int in bps (basis points)
                        Attribute {
                            name: "fee".to_string(),
                            value: BigInt::from(30).to_signed_bytes_be(),
                            change: ChangeType::Creation.into(),
                        },
                        Attribute {
                            name: "pool_address".to_string(),
                            value: event.pair.clone(),
                            change: ChangeType::Creation.into(),
                        },
                    ];
                    new_pools.push(pool_creation(
                        tx,
                        event.pair,
                        event.token0,
                        event.token1,
                        static_att,
                        &params.protocol_type_name,
                    ));
                };
            let mut eh = factory_event_handler(block, params);
            eh.on::<PairCreated, _>(&mut on_pair_created);
            eh.handle_events();
        }
        PairCreatedKind::Dodo => {
            let max_fee = params.max_fee.map(BigInt::from);
            let mut on_pair_created =
                |event: DodoPairCreated, tx: &eth::TransactionTrace, _log: &eth::Log| {
                    if max_fee
                        .as_ref()
                        .is_some_and(|max_fee| event.fee_rate > *max_fee)
                    {
                        return;
                    }
                    // feeRate is in bps, the unit of the Uniswap branch's `fee`, and the factory
                    // sets it only in createPair, so it is static for the pair's life. No
                    // `pool_address`: the component id is the pair address, and nothing reads it.
                    let static_att = vec![Attribute {
                        name: "fee".to_string(),
                        value: event.fee_rate.to_signed_bytes_be(),
                        change: ChangeType::Creation.into(),
                    }];
                    new_pools.push(pool_creation(
                        tx,
                        event.pair,
                        event.token0,
                        event.token1,
                        static_att,
                        &params.protocol_type_name,
                    ));
                };
            let mut eh = factory_event_handler(block, params);
            eh.on::<DodoPairCreated, _>(&mut on_pair_created);
            eh.handle_events();
        }
    }
}

/// Handles events from the factory only: other contracts emit the same PairCreated topics.
fn factory_event_handler<'a>(block: &'a eth::Block, params: &Params) -> EventHandler<'a> {
    let mut eh = EventHandler::new(block);
    eh.filter_by_address(vec![Address::from_str(&params.factory_address).unwrap()]);
    eh
}

/// The changes that create one pair: the component with zero reserves and zero balances.
fn pool_creation(
    tx: &eth::TransactionTrace,
    pair: Vec<u8>,
    token0: Vec<u8>,
    token1: Vec<u8>,
    static_att: Vec<Attribute>,
    protocol_type_name: &str,
) -> TransactionChanges {
    let tycho_tx: Transaction = tx.into();

    TransactionChanges {
        tx: Some(tycho_tx.clone()),
        contract_changes: vec![],
        entity_changes: vec![EntityChanges {
            component_id: pair.to_hex(),
            attributes: vec![
                Attribute {
                    name: "reserve0".to_string(),
                    value: BigInt::from(0).to_signed_bytes_be(),
                    change: ChangeType::Creation.into(),
                },
                Attribute {
                    name: "reserve1".to_string(),
                    value: BigInt::from(0).to_signed_bytes_be(),
                    change: ChangeType::Creation.into(),
                },
            ],
        }],
        component_changes: vec![ProtocolComponent {
            id: pair.to_hex(),
            tokens: vec![token0.clone(), token1.clone()],
            contracts: vec![],
            static_att,
            change: i32::from(ChangeType::Creation),
            protocol_type: Some(ProtocolType {
                name: protocol_type_name.to_string(),
                financial_type: FinancialType::Swap.into(),
                attribute_schema: vec![],
                implementation_type: ImplementationType::Custom.into(),
            }),
            tx: Some(tycho_tx),
        }],
        balance_changes: vec![
            BalanceChange {
                token: token0,
                balance: BigInt::from(0).to_signed_bytes_be(),
                component_id: pair.to_hex().as_bytes().to_vec(),
            },
            BalanceChange {
                token: token1,
                balance: BigInt::from(0).to_signed_bytes_be(),
                component_id: pair.to_hex().as_bytes().to_vec(),
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use substreams::hex;

    const UNISWAP_FACTORY: [u8; 20] = hex!("5c69bee701ef814a2b6a3edd4b1652cb9cc5aa6f");
    const DODO_FACTORY: [u8; 20] = hex!("1909b6842964030af3897bdf8ba760bd91439463");
    const TOKEN0: [u8; 20] = hex!("4200000000000000000000000000000000000006");
    const TOKEN1: [u8; 20] = hex!("b235cf255b48500df4459475e054e7beb25cb772");
    const PAIR: [u8; 20] = hex!("7291d6e8017387260b69c1b2deee55cdb43001cf");
    const TX_HASH: [u8; 32] =
        hex!("738bfca067d29303ced8fdcbb1a0890c846e2cfa0f3bc09e124dd2947796b31e");
    const UNISWAP_PAIR_CREATED_TOPIC: [u8; 32] =
        hex!("0d3648bd0f6ba80134a33ba9275ac585d9d315f0ad8355cddefde31afa28d0e9");
    const DODO_PAIR_CREATED_TOPIC: [u8; 32] =
        hex!("02a388add05de2fde7b4703b9f0156d3da7cb4628368d9f98e0c1671698bbfa6");

    fn word(bytes: &[u8]) -> Vec<u8> {
        let mut word = vec![0u8; 32 - bytes.len()];
        word.extend_from_slice(bytes);
        word
    }

    fn uint_word(value: u64) -> Vec<u8> {
        word(&value.to_be_bytes())
    }

    fn block_with_log(address: &[u8], topic: [u8; 32], data: Vec<u8>) -> eth::Block {
        let log = eth::Log {
            address: address.to_vec(),
            topics: vec![topic.to_vec(), word(&TOKEN0), word(&TOKEN1)],
            data,
            ..Default::default()
        };
        eth::Block {
            number: 37504504,
            header: Some(eth::BlockHeader::default()),
            transaction_traces: vec![eth::TransactionTrace {
                hash: TX_HASH.to_vec(),
                status: eth::TransactionTraceStatus::Succeeded.into(),
                receipt: Some(eth::TransactionReceipt { logs: vec![log], ..Default::default() }),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn uniswap_block() -> eth::Block {
        let data = [word(&PAIR), uint_word(1)].concat();
        block_with_log(&UNISWAP_FACTORY, UNISWAP_PAIR_CREATED_TOPIC, data)
    }

    fn dodo_block(fee_rate: u64) -> eth::Block {
        let data = [word(&PAIR), uint_word(fee_rate), uint_word(13)].concat();
        block_with_log(&DODO_FACTORY, DODO_PAIR_CREATED_TOPIC, data)
    }

    fn run(block: &eth::Block, params: &str) -> Vec<TransactionChanges> {
        let params = Params::parse(params).unwrap();
        let mut new_pools = vec![];
        get_pools(block, &mut new_pools, &params);
        new_pools
    }

    /// The Uniswap branch's output for the pair in `block`, written out field by field rather than
    /// built through `pool_creation`.
    fn expected_uniswap_output(block: &eth::Block) -> TransactionChanges {
        let tx = &block.transaction_traces[0];
        let pair = PAIR.to_vec();
        let tycho_tx: Transaction = tx.into();
        TransactionChanges {
            tx: Some(tycho_tx.clone()),
            contract_changes: vec![],
            entity_changes: vec![EntityChanges {
                component_id: pair.to_hex(),
                attributes: vec![
                    Attribute {
                        name: "reserve0".to_string(),
                        value: BigInt::from(0).to_signed_bytes_be(),
                        change: ChangeType::Creation.into(),
                    },
                    Attribute {
                        name: "reserve1".to_string(),
                        value: BigInt::from(0).to_signed_bytes_be(),
                        change: ChangeType::Creation.into(),
                    },
                ],
            }],
            component_changes: vec![ProtocolComponent {
                id: pair.to_hex(),
                tokens: vec![TOKEN0.to_vec(), TOKEN1.to_vec()],
                contracts: vec![],
                static_att: vec![
                    Attribute {
                        name: "fee".to_string(),
                        value: BigInt::from(30).to_signed_bytes_be(),
                        change: ChangeType::Creation.into(),
                    },
                    Attribute {
                        name: "pool_address".to_string(),
                        value: pair.clone(),
                        change: ChangeType::Creation.into(),
                    },
                ],
                change: i32::from(ChangeType::Creation),
                protocol_type: Some(ProtocolType {
                    name: "uniswap_v2_pool".to_string(),
                    financial_type: FinancialType::Swap.into(),
                    attribute_schema: vec![],
                    implementation_type: ImplementationType::Custom.into(),
                }),
                tx: Some(tycho_tx),
            }],
            balance_changes: vec![
                BalanceChange {
                    token: TOKEN0.to_vec(),
                    balance: BigInt::from(0).to_signed_bytes_be(),
                    component_id: pair.to_hex().as_bytes().to_vec(),
                },
                BalanceChange {
                    token: TOKEN1.to_vec(),
                    balance: BigInt::from(0).to_signed_bytes_be(),
                    component_id: pair.to_hex().as_bytes().to_vec(),
                },
            ],
        }
    }

    #[test]
    fn test_uniswap_pair_output() {
        let block = uniswap_block();
        let params =
            "factory_address=5C69bEe701ef814a2B6a3EDD4B1652CB9cc5aA6f&protocol_type_name=uniswap_v2_pool";

        assert_eq!(run(&block, params), vec![expected_uniswap_output(&block)]);
    }

    #[test]
    fn test_max_fee_with_uniswap_kind_is_rejected() {
        let params = "factory_address=5C69bEe701ef814a2B6a3EDD4B1652CB9cc5aA6f&protocol_type_name=uniswap_v2_pool&max_fee=10";

        let err = Params::parse(params).unwrap_err();
        assert!(err.contains("max_fee needs pair_created_kind=dodo"), "{err}");
    }

    #[test]
    fn test_unknown_params_are_rejected() {
        for typo in ["pair_create_kind=dodo", "maxfee=1000"] {
            let params = format!("factory_address=1909B6842964030aF3897bdf8ba760bD91439463&protocol_type_name=dodo_amm_v2_pool&{typo}");

            let err = Params::parse(&params).unwrap_err();
            assert!(err.contains("unknown field"), "{typo}: {err}");
        }
    }

    /// Every manifest of the package passes `map_pools_created` params that parse, and only the
    /// DODO one sets the new keys.
    #[test]
    fn test_every_manifest_params_parse() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut manifests = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            if !name.ends_with(".yaml") ||
                name == "buf.gen.yaml" ||
                name.starts_with("integration_test")
            {
                continue;
            }
            let manifest = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = manifest
                .lines()
                .filter_map(|line| {
                    line.trim()
                        .strip_prefix("map_pools_created: ")
                })
                .collect();
            assert_eq!(lines.len(), 1, "{name}");
            let params = Params::parse(lines[0]).unwrap_or_else(|err| panic!("{name}: {err}"));
            if name == "base-dodo-amm-v2.yaml" {
                assert_eq!(params.pair_created_kind, PairCreatedKind::Dodo);
                assert_eq!(params.max_fee, Some(1000));
            } else {
                assert_eq!(params.pair_created_kind, PairCreatedKind::Uniswap, "{name}");
                assert_eq!(params.max_fee, None, "{name}");
            }
            manifests += 1;
        }
        assert_eq!(manifests, 14);
    }

    #[test]
    fn test_uniswap_ignores_dodo_event() {
        let params =
            "factory_address=1909B6842964030aF3897bdf8ba760bD91439463&protocol_type_name=uniswap_v2_pool";

        assert!(run(&dodo_block(30), params).is_empty());
    }

    const DODO_PARAMS: &str = "factory_address=1909B6842964030aF3897bdf8ba760bD91439463&protocol_type_name=dodo_amm_v2_pool&pair_created_kind=dodo&max_fee=1000";

    #[test]
    fn test_dodo_pair_gets_fee_rate() {
        // Each feeRate with the bytes `BigInt::to_signed_bytes_be` writes for it.
        for (fee_rate, fee_bytes) in [(30u64, vec![0x1e]), (1000, vec![0x03, 0xe8])] {
            let block = dodo_block(fee_rate);
            let changes = run(&block, DODO_PARAMS);

            let mut expected = expected_uniswap_output(&block);
            let component = &mut expected.component_changes[0];
            component.static_att = vec![Attribute {
                name: "fee".to_string(),
                value: fee_bytes,
                change: ChangeType::Creation.into(),
            }];
            component
                .protocol_type
                .as_mut()
                .unwrap()
                .name = "dodo_amm_v2_pool".to_string();
            assert_eq!(changes, vec![expected], "feeRate {fee_rate}");
        }
    }

    #[test]
    fn test_dodo_fee_above_max_fee_is_not_indexed() {
        for fee_rate in [1001u64, 1500, 4900] {
            assert!(run(&dodo_block(fee_rate), DODO_PARAMS).is_empty(), "feeRate {fee_rate}");
        }
    }

    #[test]
    fn test_dodo_without_max_fee_indexes_a_fee_above_1000() {
        let params = "factory_address=1909B6842964030aF3897bdf8ba760bD91439463&protocol_type_name=dodo_amm_v2_pool&pair_created_kind=dodo";

        let changes = run(&dodo_block(4900), params);

        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0].component_changes[0].static_att,
            vec![Attribute {
                name: "fee".to_string(),
                value: vec![0x13, 0x24],
                change: ChangeType::Creation.into(),
            }]
        );
    }

    #[test]
    fn test_dodo_ignores_other_factories() {
        let block = block_with_log(
            &hex!("155e23cd2e372680620628cb7715f3f000468b34"),
            DODO_PAIR_CREATED_TOPIC,
            [word(&PAIR), uint_word(30), uint_word(1)].concat(),
        );

        assert!(run(&block, DODO_PARAMS).is_empty());
    }

    #[test]
    fn test_dodo_ignores_uniswap_event() {
        let block = block_with_log(
            &DODO_FACTORY,
            UNISWAP_PAIR_CREATED_TOPIC,
            [word(&PAIR), uint_word(1)].concat(),
        );

        assert!(run(&block, DODO_PARAMS).is_empty());
    }
}
