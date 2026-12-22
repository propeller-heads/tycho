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
    /// Uniswap V2: `PairCreated(address indexed, address indexed, address, uint256)`.
    #[default]
    Uniswap,
    /// DODO AMM V2: `PairCreated(address indexed, address indexed, address, uint256 feeRate,
    /// uint256)`.
    Dodo,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    factory_address: Address,
    protocol_type_name: String,
    /// Defaults to `uniswap`.
    #[serde(default)]
    pair_created_kind: PairCreatedKind,
}

impl Params {
    /// Parses the module's params, refusing unknown keys.
    fn parse(params: &str) -> Result<Self, String> {
        serde_qs::from_str(params).map_err(|err| format!("Invalid params {params:?}: {err}"))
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
                    let static_att = [
                        // Trading Fee is hardcoded to 0.3%, saved as int in bps (basis points)
                        ("fee", BigInt::from(30).to_signed_bytes_be()),
                        ("pool_address", event.pair.clone()),
                    ];
                    new_pools.push(pool_creation(
                        tx,
                        event.pair,
                        event.token0,
                        event.token1,
                        &static_att,
                        &params.protocol_type_name,
                    ));
                };
            let mut eh = factory_event_handler(block, params);
            eh.on::<PairCreated, _>(&mut on_pair_created);
            eh.handle_events();
        }
        PairCreatedKind::Dodo => {
            let mut on_pair_created =
                |event: DodoPairCreated, tx: &eth::TransactionTrace, _log: &eth::Log| {
                    // feeRate is in bps, the unit of the Uniswap branch's `fee`. The factory sets
                    // it only in createPair, so it is static for the pair's life
                    // (DODOEX/Uniswap-v2-core@54887d9f, UniswapV2Factory.sol:23-40; the pair's
                    // setFeeRate is onlyFactory, UniswapV2Pair.sol:85-89). No `pool_address`:
                    // the component id is the pair address, and nothing reads it.
                    let static_att = [("fee", event.fee_rate.to_signed_bytes_be())];
                    new_pools.push(pool_creation(
                        tx,
                        event.pair,
                        event.token0,
                        event.token1,
                        &static_att,
                        &params.protocol_type_name,
                    ));
                };
            let mut eh = factory_event_handler(block, params);
            eh.on::<DodoPairCreated, _>(&mut on_pair_created);
            eh.handle_events();
        }
    }
}

/// An event handler that sees the factory's logs only: other contracts emit the same PairCreated
/// topics.
fn factory_event_handler<'a>(block: &'a eth::Block, params: &Params) -> EventHandler<'a> {
    let mut eh = EventHandler::new(block);
    eh.filter_by_address(vec![params.factory_address]);
    eh
}

/// The changes that create one pair: the component with zero reserves and zero balances.
fn pool_creation(
    tx: &eth::TransactionTrace,
    pair: Vec<u8>,
    token0: Vec<u8>,
    token1: Vec<u8>,
    static_att: &[(&str, Vec<u8>)],
    protocol_type_name: &str,
) -> TransactionChanges {
    let tycho_tx: Transaction = tx.into();
    let id = pair.to_hex();

    TransactionChanges {
        tx: Some(tycho_tx.clone()),
        contract_changes: vec![],
        entity_changes: vec![EntityChanges {
            component_id: id.clone(),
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
        component_changes: vec![ProtocolComponent::new(&id, &tycho_tx)
            .with_tokens(&[&token0, &token1])
            .with_attributes(static_att)
            .as_swap_type(protocol_type_name, ImplementationType::Custom)],
        balance_changes: vec![
            BalanceChange {
                token: token0,
                balance: BigInt::from(0).to_signed_bytes_be(),
                component_id: id.as_bytes().to_vec(),
            },
            BalanceChange {
                token: token1,
                balance: BigInt::from(0).to_signed_bytes_be(),
                component_id: id.into_bytes(),
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ethabi::{encode, Token};
    use rstest::rstest;
    use substreams::hex;

    const UNISWAP_FACTORY: [u8; 20] = hex!("5c69bee701ef814a2b6a3edd4b1652cb9cc5aa6f");
    const DODO_FACTORY: [u8; 20] = hex!("1909b6842964030af3897bdf8ba760bd91439463");
    const TOKEN0: [u8; 20] = hex!("4200000000000000000000000000000000000006");
    const TOKEN1: [u8; 20] = hex!("b235cf255b48500df4459475e054e7beb25cb772");
    const PAIR: [u8; 20] = hex!("7291d6e8017387260b69c1b2deee55cdb43001cf");
    const TX_HASH: [u8; 32] =
        hex!("738bfca067d29303ced8fdcbb1a0890c846e2cfa0f3bc09e124dd2947796b31e");
    /// keccak256("PairCreated(address,address,address,uint256)").
    const UNISWAP_PAIR_CREATED_TOPIC: [u8; 32] =
        hex!("0d3648bd0f6ba80134a33ba9275ac585d9d315f0ad8355cddefde31afa28d0e9");
    /// keccak256("PairCreated(address,address,address,uint256,uint256)").
    const DODO_PAIR_CREATED_TOPIC: [u8; 32] =
        hex!("02a388add05de2fde7b4703b9f0156d3da7cb4628368d9f98e0c1671698bbfa6");

    fn address_token(bytes: &[u8; 20]) -> Token {
        Token::Address(Address::from(*bytes))
    }

    fn uint(value: u64) -> Token {
        Token::Uint(value.into())
    }

    /// The log data of a Uniswap PairCreated: the pair and the pair count.
    fn uniswap_data() -> Vec<u8> {
        encode(&[address_token(&PAIR), uint(1)])
    }

    /// The log data of a DODO PairCreated: the pair, its feeRate and the pair count.
    fn dodo_data(fee_rate: u64) -> Vec<u8> {
        encode(&[address_token(&PAIR), uint(fee_rate), uint(13)])
    }

    fn block_with_log(address: &[u8], topic: [u8; 32], data: Vec<u8>) -> eth::Block {
        let log = eth::Log {
            address: address.to_vec(),
            topics: vec![
                topic.to_vec(),
                encode(&[address_token(&TOKEN0)]),
                encode(&[address_token(&TOKEN1)]),
            ],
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
        block_with_log(&UNISWAP_FACTORY, UNISWAP_PAIR_CREATED_TOPIC, uniswap_data())
    }

    fn dodo_block(fee_rate: u64) -> eth::Block {
        block_with_log(&DODO_FACTORY, DODO_PAIR_CREATED_TOPIC, dodo_data(fee_rate))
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
        // `PAIR` as Tycho's component id: lowercase hex with a `0x` prefix.
        let id = "0x7291d6e8017387260b69c1b2deee55cdb43001cf";
        let tycho_tx: Transaction = tx.into();
        TransactionChanges {
            tx: Some(tycho_tx.clone()),
            contract_changes: vec![],
            entity_changes: vec![EntityChanges {
                component_id: id.to_string(),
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
                id: id.to_string(),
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
                        value: PAIR.to_vec(),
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
                    component_id: id.as_bytes().to_vec(),
                },
                BalanceChange {
                    token: TOKEN1.to_vec(),
                    balance: BigInt::from(0).to_signed_bytes_be(),
                    component_id: id.as_bytes().to_vec(),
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
    fn test_unknown_params_are_rejected() {
        let params = "factory_address=1909B6842964030aF3897bdf8ba760bD91439463&protocol_type_name=dodo_amm_v2_pool&pair_create_kind=dodo";

        let err = Params::parse(params).unwrap_err();
        assert!(err.contains("unknown field `pair_create_kind`"), "{err}");
    }

    #[rstest]
    #[case::capitalised("Dodo")]
    #[case::other_protocol("sushiswap")]
    fn test_unknown_pair_created_kind_is_rejected(#[case] kind: &str) {
        let params = format!("factory_address=1909B6842964030aF3897bdf8ba760bD91439463&protocol_type_name=dodo_amm_v2_pool&pair_created_kind={kind}");

        let err = Params::parse(&params).unwrap_err();
        assert!(err.contains(&format!("unknown variant `{kind}`")), "{err}");
    }

    #[rstest]
    #[case::odd_length(
        "1909B6842964030aF3897bdf8ba760bD9143946",
        "invalid length 39, expected a (both 0x-prefixed or not) hex string or byte array \
         containing 20 bytes"
    )]
    #[case::not_hex("1909B6842964030aF3897bdf8ba760bD9143946Z", "invalid hex character: Z, at 39")]
    #[case::too_short(
        "1909B6842964030aF3897bdf8ba760bD914394",
        "invalid length 38, expected a (both 0x-prefixed or not) hex string or byte array \
         containing 20 bytes"
    )]
    #[case::padded(
        "%201909B6842964030aF3897bdf8ba760bD91439463",
        "invalid length 41, expected a (both 0x-prefixed or not) hex string or byte array \
         containing 20 bytes"
    )]
    fn test_malformed_factory_address_is_rejected(#[case] address: &str, #[case] reason: &str) {
        let params = format!("factory_address={address}&protocol_type_name=uniswap_v2_pool");

        let err = Params::parse(&params).unwrap_err();
        assert_eq!(err, format!("Invalid params {params:?}: {reason}"));
    }

    /// Every manifest of the package passes `map_pools_created` params that parse, and only the
    /// DODO ones set `pair_created_kind`: one per chain DODO AMM V2 is deployed on. The others are
    /// Uniswap V2 and its forks without a fee per pair.
    #[test]
    fn test_every_manifest_params_parse() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let (mut uniswap_kind, mut dodo_kind) = (0, 0);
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
            if name.ends_with("-dodo-amm-v2.yaml") {
                assert_eq!(params.pair_created_kind, PairCreatedKind::Dodo);
                dodo_kind += 1;
            } else {
                assert_eq!(params.pair_created_kind, PairCreatedKind::Uniswap, "{name}");
                uniswap_kind += 1;
            }
        }
        assert_eq!((uniswap_kind, dodo_kind), (13, 5));
    }

    const DODO_PARAMS: &str = "factory_address=1909B6842964030aF3897bdf8ba760bD91439463&protocol_type_name=dodo_amm_v2_pool&pair_created_kind=dodo";

    /// Each feeRate with the bytes `BigInt::to_signed_bytes_be` writes for it.
    #[rstest]
    // createPair accepts a feeRate of 0.
    #[case::fee_0(0, vec![0x00])]
    #[case::fee_30(30, vec![0x1e])]
    #[case::fee_1000(1000, vec![0x03, 0xe8])]
    #[case::fee_4900(4900, vec![0x13, 0x24])]
    // The largest feeRate createPair accepts.
    #[case::fee_10000(10000, vec![0x27, 0x10])]
    fn test_dodo_pair_gets_fee_rate(#[case] fee_rate: u64, #[case] fee_bytes: Vec<u8>) {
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
        assert_eq!(changes, vec![expected]);
    }

    /// A log the params' factory and pair-created kind do not match creates nothing.
    #[rstest]
    #[case::uniswap_ignores_dodo_event(
        dodo_block(30),
        "factory_address=1909B6842964030aF3897bdf8ba760bD91439463&protocol_type_name=uniswap_v2_pool"
    )]
    #[case::dodo_ignores_other_factories(
        block_with_log(
            &hex!("155e23cd2e372680620628cb7715f3f000468b34"),
            DODO_PAIR_CREATED_TOPIC,
            dodo_data(30),
        ),
        DODO_PARAMS
    )]
    #[case::dodo_ignores_uniswap_event(
        block_with_log(&DODO_FACTORY, UNISWAP_PAIR_CREATED_TOPIC, uniswap_data()),
        DODO_PARAMS
    )]
    fn test_unmatched_log_creates_nothing(#[case] block: eth::Block, #[case] params: &str) {
        assert!(run(&block, params).is_empty());
    }
}
