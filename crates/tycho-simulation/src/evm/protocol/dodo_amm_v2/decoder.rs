use std::collections::HashMap;

use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use crate::{
    evm::protocol::dodo_amm_v2::state::{decode_reserve, DodoAmmV2State, FEE_PRECISION_BPS},
    protocol::{
        errors::InvalidSnapshotError,
        models::{DecoderContext, TryFromWithBlock},
    },
};

/// Reads the static `fee` attribute, the pair's `feeRate` in basis points. The package writes it
/// as `BigInt::to_signed_bytes_be`, which prefixes a zero sign byte to a value whose top bit is
/// set, so leading zeros are skipped; a set top bit is a negative fee. The pair's own bound is
/// 10000 (`createPair` reverts above it), whatever the package's filter indexes.
fn decode_fee(value: &Bytes) -> Result<u32, String> {
    if value.is_empty() || value[0] & 0x80 != 0 {
        return Err(format!("fee {value} is not a non-negative integer"));
    }
    let magnitude = &value[value
        .iter()
        .take_while(|byte| **byte == 0)
        .count()..];
    if magnitude.len() > 4 {
        return Err(format!("fee {value} is wider than any fee a pair can have"));
    }
    let fee_bps = magnitude
        .iter()
        .fold(0u32, |fee, byte| (fee << 8) | u32::from(*byte));
    if fee_bps > FEE_PRECISION_BPS {
        return Err(format!("fee {fee_bps} bps is above {FEE_PRECISION_BPS}"));
    }
    Ok(fee_bps)
}

impl TryFromWithBlock<ComponentWithState, BlockHeader> for DodoAmmV2State {
    type Error = InvalidSnapshotError;

    /// Decodes a `ComponentWithState` into a `DodoAmmV2State`. Errors with a
    /// `InvalidSnapshotError` if the reserve0 or reserve1 attribute or the static fee attribute is
    /// missing, or holds a value the pair cannot have.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        _block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        _all_tokens: &HashMap<Bytes, Token>,
        _decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let reserve = |name: &str| {
            let value = snapshot
                .state
                .attributes
                .get(name)
                .ok_or_else(|| InvalidSnapshotError::MissingAttribute(name.to_string()))?;
            decode_reserve(name, value).map_err(InvalidSnapshotError::ValueError)
        };
        let fee = snapshot
            .component
            .static_attributes
            .get("fee")
            .ok_or_else(|| InvalidSnapshotError::MissingAttribute("fee".to_string()))?;
        let fee_bps = decode_fee(fee).map_err(InvalidSnapshotError::ValueError)?;
        Self::new(reserve("reserve0")?, reserve("reserve1")?, fee_bps)
            .map_err(InvalidSnapshotError::ValueError)
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, str::FromStr};

    use alloy::primitives::aliases::U112;
    use rstest::rstest;
    use tycho_client::feed::synchronizer::ComponentWithState;
    use tycho_common::{
        models::protocol::{ProtocolComponent, ProtocolComponentState},
        Bytes,
    };

    use super::super::state::DodoAmmV2State;
    use crate::{
        evm::protocol::test_utils::try_decode_snapshot_with_defaults,
        protocol::errors::InvalidSnapshotError,
    };

    fn snapshot(
        attributes: HashMap<String, Bytes>,
        static_attributes: HashMap<String, Bytes>,
    ) -> ComponentWithState {
        ComponentWithState {
            state: ProtocolComponentState {
                component_id: "State1".to_owned(),
                attributes,
                balances: HashMap::new(),
            },
            component: ProtocolComponent { static_attributes, ..Default::default() },
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    fn reserves(reserve0: Vec<u8>) -> HashMap<String, Bytes> {
        HashMap::from([
            ("reserve0".to_string(), Bytes::from(reserve0)),
            ("reserve1".to_string(), Bytes::from(vec![0x07, 0xd0])),
        ])
    }

    fn fee(value: Vec<u8>) -> HashMap<String, Bytes> {
        HashMap::from([("fee".to_string(), Bytes::from(value))])
    }

    #[rstest]
    #[case::fee_5(vec![0x05], 5)]
    #[case::fee_30(vec![0x1e], 30)]
    // 200 as to_signed_bytes_be writes it: a zero sign byte before 0xc8.
    #[case::fee_with_sign_byte(vec![0x00, 0xc8], 200)]
    #[case::fee_1000(vec![0x03, 0xe8], 1000)]
    #[case::fee_10000(vec![0x27, 0x10], 10_000)]
    #[case::fee_zero(vec![0x00], 0)]
    #[case::fee_zero_padded_word([vec![0x00; 31], vec![0x05]].concat(), 5)]
    #[tokio::test]
    async fn test_try_from_reads_fee_and_reserves(#[case] fee_bytes: Vec<u8>, #[case] exp: u32) {
        let state = try_decode_snapshot_with_defaults::<DodoAmmV2State>(snapshot(
            reserves(vec![0x03, 0xe8]),
            fee(fee_bytes),
        ))
        .await
        .unwrap();

        assert_eq!(state, DodoAmmV2State::new(U112::from(1000), U112::from(2000), exp).unwrap());
    }

    #[rstest]
    #[case::missing_reserve0("reserve0")]
    #[case::missing_reserve1("reserve1")]
    #[tokio::test]
    async fn test_try_from_missing_attribute(#[case] missing_attribute: &str) {
        let mut attributes = reserves(vec![0x03, 0xe8]);
        attributes.remove(missing_attribute);

        let result =
            try_decode_snapshot_with_defaults::<DodoAmmV2State>(snapshot(attributes, fee(vec![5])))
                .await;

        assert!(matches!(
            result,
            Err(InvalidSnapshotError::MissingAttribute(ref x)) if x == missing_attribute
        ));
    }

    #[tokio::test]
    async fn test_try_from_missing_fee() {
        let result = try_decode_snapshot_with_defaults::<DodoAmmV2State>(snapshot(
            reserves(vec![0x03, 0xe8]),
            HashMap::new(),
        ))
        .await;

        assert!(matches!(
            result,
            Err(InvalidSnapshotError::MissingAttribute(ref x)) if x == "fee"
        ));
    }

    #[rstest]
    #[case::above_10000(vec![0x27, 0x11])]
    #[case::wider_than_u32(vec![0x01, 0x00, 0x00, 0x00, 0x00])]
    #[case::negative(vec![0xff])]
    #[case::empty(vec![])]
    #[tokio::test]
    async fn test_try_from_refuses_fee_no_pair_can_have(#[case] fee_bytes: Vec<u8>) {
        let result = try_decode_snapshot_with_defaults::<DodoAmmV2State>(snapshot(
            reserves(vec![0x03, 0xe8]),
            fee(fee_bytes),
        ))
        .await;

        assert!(matches!(result, Err(InvalidSnapshotError::ValueError(_))));
    }

    #[rstest]
    #[case::zero(vec![0x00], "0")]
    #[case::zero_word(vec![0x00; 32], "0")]
    // 2^112 - 1 as to_signed_bytes_be writes it: a zero sign byte, then 14 bytes of 0xff.
    #[case::uint112_max_with_sign_byte(
        [vec![0x00], vec![0xff; 14]].concat(),
        "5192296858534827628530496329220095"
    )]
    #[case::zero_padded_word([vec![0x00; 29], vec![0x01, 0x00, 0x00]].concat(), "65536")]
    #[tokio::test]
    async fn test_try_from_reads_reserve(#[case] reserve0: Vec<u8>, #[case] expected: &str) {
        let state = try_decode_snapshot_with_defaults::<DodoAmmV2State>(snapshot(
            reserves(reserve0),
            fee(vec![5]),
        ))
        .await
        .unwrap();

        assert_eq!(state.reserve0(), U112::from_str(expected).unwrap());
    }

    #[rstest]
    // 2^112: 0x01 followed by 14 zero bytes.
    #[case::past_uint112([vec![0x01], vec![0x00; 14]].concat())]
    // 2^256: 0x01 followed by 32 zero bytes.
    #[case::past_uint256([vec![0x01], vec![0x00; 32]].concat())]
    #[tokio::test]
    async fn test_try_from_refuses_reserve_the_pair_cannot_store(#[case] reserve0: Vec<u8>) {
        let result = try_decode_snapshot_with_defaults::<DodoAmmV2State>(snapshot(
            reserves(reserve0),
            fee(vec![5]),
        ))
        .await;

        assert!(matches!(result, Err(InvalidSnapshotError::ValueError(_))));
    }

    /// The update shapes the package sends, through the real decoder: what a consumer of the
    /// stream sees. Values from the fee-5 pair 0x4c02826f… on Base, whose swap in block 64979499
    /// (tx 0x72d31a3a…) moved its reserves from the `Sync` of block 64909392.
    mod stream {
        use std::collections::HashMap;

        use alloy::primitives::aliases::U112;
        use num_bigint::BigUint;
        use serde_json::{json, Value};
        use tycho_client::feed::{dto, BlockHeader, FeedMessage};
        use tycho_common::{
            models::{
                blockchain::BlockAggregatedChanges,
                protocol::{ComponentBalance, ProtocolComponentStateDelta},
                token::Token,
                Chain,
            },
            simulation::protocol_sim::ProtocolSim,
            Bytes,
        };

        use crate::evm::{
            decoder::TychoStreamDecoder, protocol::dodo_amm_v2::state::DodoAmmV2State,
        };

        const PAIR: &str = "0x4c02826fb6b8c385074ca959eea42bebee322231";
        const TOKEN0: &str = "0xa4ec5895bdcd4b48a86839aaf0a263125eab997d";
        const TOKEN1: &str = "0xc8c247c166a25972ec0f6f8c1ea04a2141073b07";
        // 7539105581721969097570 and 3032232526433641449284424267, before the swap.
        const RESERVE0_BEFORE: &str = "0x0198b21b86aecea9fb62";
        const RESERVE1_BEFORE: &str = "0x09cc3436a1cc997848f3d24b";
        // 7923874773836746402439 and 2885062782950016037201900181, after it.
        const RESERVE0_AFTER: &str = "0x01ad8dda4c5111ff2a87";
        const RESERVE1_AFTER: &str = "0x095277ceda00c33a0f8ff295";

        async fn decoder() -> TychoStreamDecoder<BlockHeader> {
            let mut decoder = TychoStreamDecoder::new(Chain::Base);
            decoder.register_decoder::<DodoAmmV2State>("dodo_amm_v2");
            let tokens = [TOKEN0, TOKEN1]
                .iter()
                .map(|address| {
                    let address = Bytes::from(*address);
                    let token =
                        Token::new(&address, "T", 18, 0, &[Some(100_000)], Chain::Base, 100);
                    (address, token)
                })
                .collect();
            decoder.set_tokens(tokens).await;
            decoder
        }

        fn balances(reserve0: &str, reserve1: &str) -> Value {
            let balance = |token: &str, balance: &str| {
                json!({
                    "token": token,
                    "balance": balance,
                    "balance_float": 1.0,
                    "modify_tx": "0x72d31a3a34a1d07c5b6a3edf7134f9e932794823575b165880e755ad6a3f0074",
                    "component_id": PAIR
                })
            };
            json!({ PAIR: { TOKEN0: balance(TOKEN0, reserve0), TOKEN1: balance(TOKEN1, reserve1) } })
        }

        /// A message for block `number` carrying `snapshots`, `state_updates` and
        /// `component_balances` as the feed's JSON writes them.
        fn message(
            number: u64,
            snapshots: &Value,
            state_updates: &Value,
            component_balances: &Value,
        ) -> FeedMessage<BlockHeader> {
            let hash = format!("0x{number:064x}");
            let parent_hash = format!("0x{:064x}", number - 1);
            let message = json!({
                "state_msgs": {
                    "dodo_amm_v2": {
                        "header": {
                            "hash": hash,
                            "number": number,
                            "parent_hash": parent_hash,
                            "revert": false,
                            "timestamp": 1_760_000_000u64 + number
                        },
                        "snapshots": { "states": snapshots, "vm_storage": {} },
                        "deltas": {
                            "extractor": "dodo_amm_v2",
                            "chain": "base",
                            "block": {
                                "number": number,
                                "hash": hash,
                                "parent_hash": parent_hash,
                                "chain": "base",
                                "ts": "2025-10-01T00:00:00"
                            },
                            "finalized_block_height": number - 1,
                            "revert": false,
                            "new_tokens": {},
                            "account_updates": {},
                            "state_updates": state_updates,
                            "new_protocol_components": {},
                            "deleted_protocol_components": {},
                            "component_balances": component_balances,
                            "account_balances": {},
                            "component_tvl": {},
                            "dci_update": {
                                "new_entrypoints": {},
                                "new_entrypoint_params": {},
                                "trace_results": {}
                            }
                        },
                        "removed_components": {}
                    }
                },
                "sync_states": {
                    "dodo_amm_v2": {
                        "status": "ready",
                        "hash": hash,
                        "number": number,
                        "parent_hash": parent_hash,
                        "revert": false,
                        "timestamp": 1_760_000_000u64 + number
                    }
                }
            });
            let message: dto::FeedMessage<BlockHeader> =
                serde_json::from_value(message).expect("a feed message");
            FeedMessage::from(message)
        }

        fn snapshot_message() -> FeedMessage<BlockHeader> {
            let snapshots = json!({
                PAIR: {
                    "state": {
                        "component_id": PAIR,
                        "attributes": { "reserve0": RESERVE0_BEFORE, "reserve1": RESERVE1_BEFORE },
                        "balances": { TOKEN0: RESERVE0_BEFORE, TOKEN1: RESERVE1_BEFORE }
                    },
                    "component": {
                        "id": PAIR,
                        "protocol_system": "dodo_amm_v2",
                        "protocol_type_name": "dodo_amm_v2_pool",
                        "chain": "base",
                        "tokens": [TOKEN0, TOKEN1],
                        "contract_ids": [],
                        "static_attributes": { "fee": "0x05" },
                        "change": "Creation",
                        "creation_tx": "0x2d17bc1bae000000000000000000000000000000000000000000000000000000",
                        "created_at": "2025-06-01T00:00:00"
                    },
                    "entrypoints": []
                }
            });
            message(64909392, &snapshots, &json!({}), &json!({}))
        }

        fn reserves_of(state: &dyn ProtocolSim) -> (U112, U112, u32) {
            let state = state
                .as_any()
                .downcast_ref::<DodoAmmV2State>()
                .expect("a DodoAmmV2State");
            (state.reserve0(), state.reserve1(), state.fee_bps())
        }

        fn reserves(reserve0: &str, reserve1: &str) -> (U112, U112, u32) {
            let parse = |hex: &str| U112::from_str_radix(&hex[2..], 16).unwrap();
            (parse(reserve0), parse(reserve1), 5)
        }

        #[tokio::test]
        async fn test_snapshot_then_confirmed_balance_only_and_pending_blocks() {
            let decoder = decoder().await;

            // 1. The snapshot decodes the pair at its fee.
            let update = decoder
                .decode(&snapshot_message())
                .await
                .unwrap();
            assert!(update.new_pairs.contains_key(PAIR));
            assert_eq!(
                reserves_of(update.states[PAIR].as_ref()),
                reserves(RESERVE0_BEFORE, RESERVE1_BEFORE)
            );

            // 2. A confirmed block with the swap's `Sync` and the balances it moved.
            let swap_block = message(
                64979499,
                &json!({}),
                &json!({ PAIR: {
                    "component_id": PAIR,
                    "updated_attributes": { "reserve0": RESERVE0_AFTER, "reserve1": RESERVE1_AFTER },
                    "deleted_attributes": []
                }}),
                &balances(RESERVE0_AFTER, RESERVE1_AFTER),
            );
            let update = decoder
                .decode(&swap_block)
                .await
                .unwrap();
            let after = reserves(RESERVE0_AFTER, RESERVE1_AFTER);
            assert_eq!(reserves_of(update.states[PAIR].as_ref()), after);
            assert!(update.removed_pairs.is_empty());

            // 3. A confirmed block that changes only balances leaves the reserves.
            let balance_only = message(
                64979500,
                &json!({}),
                &json!({}),
                &balances(RESERVE0_BEFORE, RESERVE1_BEFORE),
            );
            let update = decoder
                .decode(&balance_only)
                .await
                .unwrap();
            assert_eq!(reserves_of(update.states[PAIR].as_ref()), after);
            assert!(update.removed_pairs.is_empty());

            // 4. A pending block with another `Sync` and balances, applied to a clone.
            let pending_reserves = |reserve0: u64, reserve1: u64| {
                HashMap::from([
                    ("reserve0".to_string(), Bytes::from(reserve0.to_be_bytes().to_vec())),
                    ("reserve1".to_string(), Bytes::from(reserve1.to_be_bytes().to_vec())),
                ])
            };
            let balance = |token: &str, amount: u64| {
                let token = Bytes::from(token);
                let balance = ComponentBalance::new(
                    token.clone(),
                    Bytes::from(amount.to_be_bytes().to_vec()),
                    amount as f64,
                    Bytes::default(),
                    PAIR,
                );
                (token, balance)
            };
            let pending = HashMap::from([(
                "dodo_amm_v2".to_string(),
                BlockAggregatedChanges {
                    state_deltas: HashMap::from([(
                        PAIR.to_string(),
                        ProtocolComponentStateDelta {
                            component_id: PAIR.to_string(),
                            updated_attributes: pending_reserves(1500, 2000),
                            ..Default::default()
                        },
                    )]),
                    component_balances: HashMap::from([(
                        PAIR.to_string(),
                        HashMap::from([balance(TOKEN0, 1500), balance(TOKEN1, 2000)]),
                    )]),
                    ..Default::default()
                },
            )]);
            let header = BlockHeader { number: 64979501, ..Default::default() };
            let update = decoder
                .apply_deltas_ephemeral(&pending, header.clone())
                .await
                .unwrap();
            assert_eq!(
                reserves_of(update.states[PAIR].as_ref()),
                (U112::from(1500u32), U112::from(2000u32), 5)
            );

            // A pending block that changes only balances leaves the pair out of the update.
            let balance_only_pending = HashMap::from([(
                "dodo_amm_v2".to_string(),
                BlockAggregatedChanges {
                    component_balances: HashMap::from([(
                        PAIR.to_string(),
                        HashMap::from([balance(TOKEN0, 1), balance(TOKEN1, 1)]),
                    )]),
                    ..Default::default()
                },
            )]);
            let update = decoder
                .apply_deltas_ephemeral(&balance_only_pending, header)
                .await
                .unwrap();
            assert!(!update.states.contains_key(PAIR));

            // The pending blocks did not touch the confirmed state: the next confirmed block that
            // changes only balances still returns the reserves of block 64979499, and quotes there.
            let update = decoder
                .decode(&message(
                    64979501,
                    &json!({}),
                    &json!({}),
                    &balances(RESERVE0_AFTER, RESERVE1_AFTER),
                ))
                .await
                .unwrap();
            let state = update.states[PAIR].as_ref();
            assert_eq!(reserves_of(state), after);
            let tokens = decoder_tokens();
            assert!(state
                .get_amount_out(BigUint::from(10u64).pow(18), &tokens[0], &tokens[1])
                .is_ok());
        }

        fn decoder_tokens() -> [Token; 2] {
            [TOKEN0, TOKEN1].map(|address| {
                Token::new(&Bytes::from(address), "T", 18, 0, &[Some(100_000)], Chain::Base, 100)
            })
        }
    }
}
