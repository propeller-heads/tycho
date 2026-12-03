use std::collections::HashMap;

use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use crate::{
    evm::protocol::{cpmm::u112_pair::snapshot_reserve, dodo_amm_v2::state::DodoAmmV2State},
    protocol::{
        errors::InvalidSnapshotError,
        models::{DecoderContext, TryFromWithBlock},
    },
};

/// Reads the static `fee` attribute, the pair's `feeRate` in basis points. The package writes it
/// as `BigInt::to_signed_bytes_be`, so this refuses a set top bit as a negative fee, and
/// `u32::try_from` drops the zero sign byte before a value whose top bit is set.
/// `DodoAmmV2State::try_new` checks the pair's own bound, 10000.
fn decode_fee(value: &Bytes) -> Result<u32, String> {
    let Some(first) = value.first() else {
        return Err("fee is empty".to_string());
    };
    if first & 0x80 != 0 {
        return Err(format!("fee {value} is negative"));
    }
    u32::try_from(value.clone())
        .map_err(|e| format!("fee {value} is wider than any fee a pair can have: {e}"))
}

impl TryFromWithBlock<ComponentWithState, BlockHeader> for DodoAmmV2State {
    type Error = InvalidSnapshotError;

    /// Decodes a `ComponentWithState` into a `DodoAmmV2State`. Errors with a
    /// `InvalidSnapshotError` if the reserve0 or reserve1 attribute or the static fee attribute is
    /// missing, or holds a value the pair cannot have, or if DODO AMM V2 is not supported on the
    /// chain.
    ///
    /// The chain, which sets the swap gas, is `DecoderContext::chain`, which `TychoStreamDecoder`
    /// always sets to its own chain; a context without one falls back to the component's chain.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        _block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        _all_tokens: &HashMap<Bytes, Token>,
        decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let reserve = |name: &str| snapshot_reserve(&snapshot.state.attributes, name);
        let fee = snapshot
            .component
            .static_attributes
            .get("fee")
            .ok_or_else(|| InvalidSnapshotError::MissingAttribute("fee".to_string()))?;
        let fee_bps = decode_fee(fee).map_err(InvalidSnapshotError::ValueError)?;
        let chain = decoder_context
            .chain
            .unwrap_or(snapshot.component.chain);
        Self::try_new(reserve("reserve0")?, reserve("reserve1")?, fee_bps, chain)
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
        models::{
            protocol::{ProtocolComponent, ProtocolComponentState},
            Chain,
        },
        Bytes,
    };

    use super::super::state::DodoAmmV2State;
    use crate::{
        evm::protocol::test_utils::try_decode_snapshot_with_defaults,
        protocol::{
            errors::InvalidSnapshotError,
            models::{DecoderContext, TryFromWithBlock},
        },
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

        assert_eq!(
            state,
            DodoAmmV2State::try_new(U112::from(1000), U112::from(2000), exp, Chain::Ethereum)
                .unwrap()
        );
    }

    /// Decodes a fee-30 pair on `component_chain` with `context_chain` in the decoder context.
    async fn decode_on(
        component_chain: Chain,
        context_chain: Option<Chain>,
    ) -> Result<DodoAmmV2State, InvalidSnapshotError> {
        let mut snapshot = snapshot(reserves(vec![0x03, 0xe8]), fee(vec![0x1e]));
        snapshot.component.chain = component_chain;
        let context = match context_chain {
            Some(chain) => DecoderContext::new().chain(chain),
            None => DecoderContext::new(),
        };
        DodoAmmV2State::try_from_with_header(
            snapshot,
            Default::default(),
            &HashMap::new(),
            &HashMap::new(),
            &context,
        )
        .await
    }

    /// The context's chain, which `TychoStreamDecoder` always sets, wins over the component's;
    /// without one the component's chain is used.
    #[rstest]
    #[case::context_chain(Chain::Base, Some(Chain::Polygon), Chain::Polygon)]
    #[case::component_chain_without_context(Chain::Arbitrum, None, Chain::Arbitrum)]
    #[tokio::test]
    async fn test_try_from_takes_the_chain_from_the_context(
        #[case] component_chain: Chain,
        #[case] context_chain: Option<Chain>,
        #[case] expected: Chain,
    ) {
        let state = decode_on(component_chain, context_chain)
            .await
            .unwrap();

        assert_eq!(
            state,
            DodoAmmV2State::try_new(U112::from(1000), U112::from(2000), 30, expected).unwrap()
        );
    }

    #[rstest]
    #[case::from_context(Chain::Base, Some(Chain::Unichain))]
    #[case::from_component(Chain::Robinhood, None)]
    #[tokio::test]
    async fn test_try_from_refuses_unsupported_chain(
        #[case] component_chain: Chain,
        #[case] context_chain: Option<Chain>,
    ) {
        let result = decode_on(component_chain, context_chain).await;

        assert!(
            matches!(&result, Err(InvalidSnapshotError::ValueError(e)) if e.contains("not supported on chain")),
            "{result:?}"
        );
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
                        "creation_tx": "0x2d17bc1bae95d17e17ab37a787b2dae1e0dbc27aa567ad8579177ff12f46b2b5",
                        "created_at": "2025-06-01T00:00:00"
                    },
                    "entrypoints": []
                }
            });
            message(64909392, &snapshots, &json!({}), &json!({}))
        }

        fn fields_of(state: &dyn ProtocolSim) -> (U112, U112, u32, Chain) {
            let state = state
                .as_any()
                .downcast_ref::<DodoAmmV2State>()
                .expect("a DodoAmmV2State");
            (state.reserve0(), state.reserve1(), state.fee_bps(), state.chain())
        }

        /// The decoder's chain reaches the state, which sets its gas.
        fn expected_fields(reserve0: &str, reserve1: &str) -> (U112, U112, u32, Chain) {
            let parse = |hex: &str| U112::from_str_radix(&hex[2..], 16).unwrap();
            (parse(reserve0), parse(reserve1), 5, Chain::Base)
        }

        /// The swap's block: its `Sync` and the balances it moved.
        fn swap_message() -> FeedMessage<BlockHeader> {
            message(
                64979499,
                &json!({}),
                &json!({ PAIR: {
                    "component_id": PAIR,
                    "updated_attributes": { "reserve0": RESERVE0_AFTER, "reserve1": RESERVE1_AFTER },
                    "deleted_attributes": []
                }}),
                &balances(RESERVE0_AFTER, RESERVE1_AFTER),
            )
        }

        /// A decoder that has decoded the snapshot and the swap's block.
        async fn decoder_after_swap() -> TychoStreamDecoder<BlockHeader> {
            let decoder = decoder().await;
            decoder
                .decode(&snapshot_message())
                .await
                .unwrap();
            decoder
                .decode(&swap_message())
                .await
                .unwrap();
            decoder
        }

        /// Pending changes for the pair: `reserves` as a `Sync` when given, and balances.
        fn pending_changes(
            reserves: Option<(u64, u64)>,
            balances: (u64, u64),
        ) -> HashMap<String, BlockAggregatedChanges> {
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
            let state_deltas = reserves
                .map(|(reserve0, reserve1)| {
                    let updated_attributes = HashMap::from([
                        ("reserve0".to_string(), Bytes::from(reserve0.to_be_bytes().to_vec())),
                        ("reserve1".to_string(), Bytes::from(reserve1.to_be_bytes().to_vec())),
                    ]);
                    HashMap::from([(
                        PAIR.to_string(),
                        ProtocolComponentStateDelta {
                            component_id: PAIR.to_string(),
                            updated_attributes,
                            ..Default::default()
                        },
                    )])
                })
                .unwrap_or_default();
            HashMap::from([(
                "dodo_amm_v2".to_string(),
                BlockAggregatedChanges {
                    state_deltas,
                    component_balances: HashMap::from([(
                        PAIR.to_string(),
                        HashMap::from([balance(TOKEN0, balances.0), balance(TOKEN1, balances.1)]),
                    )]),
                    ..Default::default()
                },
            )])
        }

        fn pending_header() -> BlockHeader {
            BlockHeader { number: 64979501, ..Default::default() }
        }

        #[tokio::test]
        async fn test_snapshot_decodes_the_pair_at_its_fee() {
            let decoder = decoder().await;

            let update = decoder
                .decode(&snapshot_message())
                .await
                .unwrap();

            assert!(update.new_pairs.contains_key(PAIR));
            assert_eq!(
                fields_of(update.states[PAIR].as_ref()),
                expected_fields(RESERVE0_BEFORE, RESERVE1_BEFORE)
            );
        }

        #[tokio::test]
        async fn test_confirmed_sync_moves_the_reserves() {
            let decoder = decoder().await;
            decoder
                .decode(&snapshot_message())
                .await
                .unwrap();

            let update = decoder
                .decode(&swap_message())
                .await
                .unwrap();

            assert_eq!(
                fields_of(update.states[PAIR].as_ref()),
                expected_fields(RESERVE0_AFTER, RESERVE1_AFTER)
            );
            assert!(update.removed_pairs.is_empty());
        }

        #[tokio::test]
        async fn test_confirmed_balance_only_block_keeps_the_reserves() {
            let decoder = decoder_after_swap().await;

            let update = decoder
                .decode(&message(
                    64979500,
                    &json!({}),
                    &json!({}),
                    &balances(RESERVE0_BEFORE, RESERVE1_BEFORE),
                ))
                .await
                .unwrap();

            assert_eq!(
                fields_of(update.states[PAIR].as_ref()),
                expected_fields(RESERVE0_AFTER, RESERVE1_AFTER)
            );
            assert!(update.removed_pairs.is_empty());
        }

        #[tokio::test]
        async fn test_pending_sync_moves_the_reserves() {
            let decoder = decoder_after_swap().await;

            let update = decoder
                .apply_deltas_ephemeral(
                    &pending_changes(Some((1500, 2000)), (1500, 2000)),
                    pending_header(),
                )
                .await
                .unwrap();

            assert_eq!(
                fields_of(update.states[PAIR].as_ref()),
                (U112::from(1500u32), U112::from(2000u32), 5, Chain::Base)
            );
        }

        #[tokio::test]
        async fn test_pending_balance_only_block_leaves_the_pair_out() {
            let decoder = decoder_after_swap().await;

            let update = decoder
                .apply_deltas_ephemeral(&pending_changes(None, (1, 1)), pending_header())
                .await
                .unwrap();

            assert!(!update.states.contains_key(PAIR));
        }

        /// After pending blocks, the next confirmed block that changes only balances still
        /// returns the reserves of block 64979499, and quotes there.
        #[tokio::test]
        async fn test_pending_blocks_leave_the_confirmed_state() {
            let decoder = decoder_after_swap().await;
            decoder
                .apply_deltas_ephemeral(
                    &pending_changes(Some((1500, 2000)), (1500, 2000)),
                    pending_header(),
                )
                .await
                .unwrap();
            decoder
                .apply_deltas_ephemeral(&pending_changes(None, (1, 1)), pending_header())
                .await
                .unwrap();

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
            assert_eq!(fields_of(state), expected_fields(RESERVE0_AFTER, RESERVE1_AFTER));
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
