use std::{collections::HashMap, str::FromStr};

use alloy::primitives::{Address, U256};
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use super::state::{
    component_id, decode_balance, AttributeValues, PsmHoldings, SparkPsm3State, SusdsData,
    CHI_ATTRIBUTE, POCKET_ATTRIBUTE, RHO_ATTRIBUTE, SSR_ATTRIBUTE, USDC_POCKET_ALLOWANCE_ATTRIBUTE,
};
use crate::protocol::{
    errors::InvalidSnapshotError,
    models::{DecoderContext, TryFromWithBlock},
};

impl TryFromWithBlock<ComponentWithState, BlockHeader> for SparkPsm3State {
    type Error = InvalidSnapshotError;

    /// Decodes a `spark_psm3` component: its id is the PSM's lowercase address, its tokens are
    /// `[USDC, USDS, sUSDS]` in that order, its attributes are the oracle's `ssr`, `chi` and `rho`
    /// (unsigned big-endian), the 20-byte `pocket` and the unsigned big-endian
    /// `usdc_pocket_allowance`, which the state ignores while the pocket is the PSM, and it carries
    /// a balance for each token.
    /// The state prices at `block`'s timestamp until `apply_block` moves it to a later observed
    /// block.
    ///
    /// # Errors
    /// `MissingAttribute` for an absent attribute; `ValueError` for an id that is not a lowercase
    /// address, a token list other than three known tokens, a missing or over-wide balance, an
    /// attribute of the wrong width, or a token whose `10 ** decimals` does not fit 256 bits.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        all_tokens: &HashMap<Bytes, Token>,
        _decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let id = &snapshot.component.id;
        let psm = Address::from_str(id)
            .ok()
            .filter(|psm| component_id(psm) == *id)
            .ok_or_else(|| {
                InvalidSnapshotError::ValueError(format!(
                    "component id {id} is not a lowercase 0x-prefixed address"
                ))
            })?;

        let values = AttributeValues::decode(&snapshot.state.attributes)
            .map_err(InvalidSnapshotError::ValueError)?;
        let missing = |name: &str| InvalidSnapshotError::MissingAttribute(name.to_string());
        let oracle = SusdsData {
            ssr: values
                .ssr
                .ok_or_else(|| missing(SSR_ATTRIBUTE))?,
            chi: values
                .chi
                .ok_or_else(|| missing(CHI_ATTRIBUTE))?,
            rho: values
                .rho
                .ok_or_else(|| missing(RHO_ATTRIBUTE))?,
        };
        let pocket = values
            .pocket
            .ok_or_else(|| missing(POCKET_ATTRIBUTE))?;
        let usdc_pocket_allowance = values
            .usdc_pocket_allowance
            .ok_or_else(|| missing(USDC_POCKET_ALLOWANCE_ATTRIBUTE))?;

        let [usdc, usds, susds] = <&[Bytes; 3]>::try_from(snapshot.component.tokens.as_slice())
            .map_err(|_not_three| {
                InvalidSnapshotError::ValueError(format!(
                    "component {id} has {} tokens, not [USDC, USDS, sUSDS]",
                    snapshot.component.tokens.len()
                ))
            })?;
        // The package lists the tokens as [USDC, USDS, sUSDS] (its Readme, Component).
        let holdings = PsmHoldings {
            usdc: token_and_balance(&snapshot, all_tokens, usdc)?,
            usds: token_and_balance(&snapshot, all_tokens, usds)?,
            susds: token_and_balance(&snapshot, all_tokens, susds)?,
        };

        SparkPsm3State::try_new(
            psm,
            pocket,
            usdc_pocket_allowance,
            holdings,
            oracle,
            block.timestamp,
        )
    }
}

/// The token at `address` and the snapshot's balance of it.
///
/// The package seeds every balance at creation, so a missing one means a corrupt or stale
/// snapshot, not a zero balance.
fn token_and_balance(
    snapshot: &ComponentWithState,
    all_tokens: &HashMap<Bytes, Token>,
    address: &Bytes,
) -> Result<(Token, U256), InvalidSnapshotError> {
    let token = all_tokens
        .get(address)
        .cloned()
        .ok_or_else(|| InvalidSnapshotError::ValueError(format!("unknown token {address}")))?;
    let raw = snapshot
        .state
        .balances
        .get(address)
        .ok_or_else(|| {
            InvalidSnapshotError::ValueError(format!(
                "missing balance for token {address} on component {}",
                snapshot.component.id
            ))
        })?;
    let balance = decode_balance(address, raw).map_err(InvalidSnapshotError::ValueError)?;
    Ok((token, balance))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::{
        models::protocol::{ProtocolComponent, ProtocolComponentState},
        simulation::protocol_sim::ProtocolSim,
    };

    use super::*;
    use crate::evm::protocol::spark_psm3::test_fixtures::{
        tokens, Deployment, BASE_PSM, BASE_SUSDS, BASE_USDC, BASE_USDS, EXTERNAL_POCKET,
    };

    /// The timestamp of Base block 28017950.
    const TIMESTAMP: u64 = 1_742_825_247;

    fn all_tokens() -> HashMap<Bytes, Token> {
        tokens(Deployment::Base)
            .into_iter()
            .map(|token| (token.address.clone(), token))
            .collect()
    }

    fn base_token(address: &str) -> Token {
        all_tokens()[&Bytes::from_str(address).unwrap()].clone()
    }

    fn uint(value: &str) -> Bytes {
        Bytes::from(
            U256::from_str(value)
                .unwrap()
                .to_be_bytes_trimmed_vec(),
        )
    }

    /// The Base test's component at block 28017950: the attributes the integration test expects
    /// (`getSUSDSData()` and `pocket()` there, and the zero allowance the package emits while the
    /// pocket is the PSM) and the custodians' `balanceOf` there.
    fn snapshot() -> ComponentWithState {
        ComponentWithState {
            state: ProtocolComponentState {
                component_id: BASE_PSM.to_string(),
                attributes: HashMap::from([
                    (
                        SSR_ATTRIBUTE.to_string(),
                        Bytes::from_str("0x033b2e3cb32f424693241a53").unwrap(),
                    ),
                    (
                        CHI_ATTRIBUTE.to_string(),
                        Bytes::from_str("0x0360544526a5928bbf482d63").unwrap(),
                    ),
                    (RHO_ATTRIBUTE.to_string(), Bytes::from_str("0x67e16583").unwrap()),
                    (POCKET_ATTRIBUTE.to_string(), Bytes::from_str(BASE_PSM).unwrap()),
                    (USDC_POCKET_ALLOWANCE_ATTRIBUTE.to_string(), Bytes::from(vec![0u8])),
                ]),
                balances: HashMap::from([
                    (Bytes::from_str(BASE_USDC).unwrap(), uint("14723682269834")),
                    (Bytes::from_str(BASE_USDS).unwrap(), uint("43774875900653464259333335")),
                    (Bytes::from_str(BASE_SUSDS).unwrap(), uint("38013607875194864265268574")),
                ]),
            },
            component: ProtocolComponent {
                id: BASE_PSM.to_string(),
                tokens: [BASE_USDC, BASE_USDS, BASE_SUSDS]
                    .iter()
                    .map(|t| Bytes::from_str(t).unwrap())
                    .collect(),
                ..Default::default()
            },
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    async fn decode(snapshot: ComponentWithState) -> Result<SparkPsm3State, InvalidSnapshotError> {
        let header = BlockHeader { number: 28_017_950, timestamp: TIMESTAMP, ..Default::default() };
        SparkPsm3State::try_from_with_header(
            snapshot,
            header,
            &HashMap::new(),
            &all_tokens(),
            &DecoderContext::default(),
        )
        .await
    }

    /// Quotes and limits at Base block 28017950 match the chain there, so every attribute and
    /// balance landed in its own field: a swapped `ssr` and `chi` would move the sUSDS quote.
    #[tokio::test]
    async fn test_decodes_the_indexed_component() {
        let state = decode(snapshot()).await.unwrap();
        // `previewSwapExactIn(sUSDS, USDS, 1e24)` at Base 28017950.
        let sold = BigUint::from(10u8).pow(24);
        let quote = state
            .get_amount_out(sold, &base_token(BASE_SUSDS), &base_token(BASE_USDS))
            .unwrap();
        assert_eq!(quote.amount, BigUint::from(1_044_910_463_423_287_864_143_308u128));
        // The USDC balance (14723682269834) takes at most (balance + 1) * 1e12 - 1 USDS-wei.
        let (max_in, max_out) = state
            .get_limits(Bytes::from_str(BASE_USDS).unwrap(), Bytes::from_str(BASE_USDC).unwrap())
            .unwrap();
        assert_eq!(max_in, BigUint::from(14_723_682_269_834_999_999_999_999u128));
        assert_eq!(max_out, BigUint::from(14_723_682_269_834u64));
        let (_, max_susds) = state
            .get_limits(Bytes::from_str(BASE_USDS).unwrap(), Bytes::from_str(BASE_SUSDS).unwrap())
            .unwrap();
        assert_eq!(max_susds, BigUint::from(38_013_607_875_194_864_265_268_574u128));
        let (_, max_usds) = state
            .get_limits(Bytes::from_str(BASE_SUSDS).unwrap(), Bytes::from_str(BASE_USDS).unwrap())
            .unwrap();
        assert_eq!(max_usds, BigUint::from(43_774_875_900_653_464_259_333_335u128));
    }

    /// The shape of the block the stream decoder receives after the snapshot.
    #[derive(Clone, Copy, Debug)]
    enum UpdateShape {
        /// Only the allowance attribute changes.
        AttributeOnly,
        /// Only the pocket's USDC balance changes, as in an ordinary swap block.
        BalanceOnly,
        /// Both change in one confirmed block.
        Both,
        /// Both change in a partial (pending) block.
        PendingBoth,
    }

    /// With the pocket moved off the PSM, each shape of update reaches the state through the
    /// stream decoder: USDS -> USDC pays at most min(pocket USDC, allowance), which the update
    /// lowers from 14723682269834 USDC-wei (the balance; the allowance is 20000000000000) to
    /// `max_out_after`. A third block raises the allowance back to 20000000000000, so the bound is
    /// the balance the update left, `max_out_after_raise`: each part of the update shows in one of
    /// the two.
    #[rstest]
    #[case::attribute_only(UpdateShape::AttributeOnly, 5_000_000_000_000, 14_723_682_269_834)]
    #[case::balance_only(UpdateShape::BalanceOnly, 14_723_682_000_000, 14_723_682_000_000)]
    #[case::both(UpdateShape::Both, 5_000_000_000_000, 14_723_682_000_000)]
    #[case::pending_both(UpdateShape::PendingBoth, 5_000_000_000_000, 14_723_682_000_000)]
    #[tokio::test]
    async fn test_the_stream_decoder_applies_each_update_shape(
        #[case] shape: UpdateShape,
        #[case] max_out_after: u64,
        #[case] max_out_after_raise: u64,
    ) {
        use tycho_client::feed::{
            synchronizer::{Snapshot, StateSyncMessage},
            FeedMessage,
        };
        use tycho_common::models::{
            blockchain::BlockAggregatedChanges,
            protocol::{ComponentBalance, ProtocolComponentStateDelta},
            Chain,
        };

        use crate::evm::decoder::TychoStreamDecoder;

        let mut decoder = TychoStreamDecoder::<BlockHeader>::new(Chain::Base);
        decoder.register_decoder::<SparkPsm3State>("spark_psm3");
        decoder.set_tokens(all_tokens()).await;
        let message = |header: BlockHeader, snapshots, deltas| FeedMessage {
            state_msgs: HashMap::from([(
                "spark_psm3".to_string(),
                StateSyncMessage { header, snapshots, deltas, removed_components: HashMap::new() },
            )]),
            sync_states: HashMap::new(),
        };
        let usds_to_usdc_max_out = |update: &crate::protocol::models::Update| {
            update.states[BASE_PSM]
                .get_limits(
                    Bytes::from_str(BASE_USDS).unwrap(),
                    Bytes::from_str(BASE_USDC).unwrap(),
                )
                .unwrap()
                .1
        };

        let mut external = snapshot();
        let attributes = &mut external.state.attributes;
        attributes.insert(POCKET_ATTRIBUTE.to_string(), Bytes::from_str(EXTERNAL_POCKET).unwrap());
        attributes.insert(USDC_POCKET_ALLOWANCE_ATTRIBUTE.to_string(), uint("20000000000000"));
        let snapshot_block =
            BlockHeader { number: 28_017_950, timestamp: TIMESTAMP, ..Default::default() };
        let first = decoder
            .decode(&message(
                snapshot_block,
                Snapshot {
                    states: HashMap::from([(BASE_PSM.to_string(), external)]),
                    vm_storage: HashMap::new(),
                },
                None,
            ))
            .await
            .unwrap();
        assert_eq!(usds_to_usdc_max_out(&first), BigUint::from(14_723_682_269_834u64));

        let usdc = Bytes::from_str(BASE_USDC).unwrap();
        let allowance_delta = |allowance: &str| {
            HashMap::from([(
                BASE_PSM.to_string(),
                ProtocolComponentStateDelta {
                    component_id: BASE_PSM.to_string(),
                    updated_attributes: HashMap::from([(
                        USDC_POCKET_ALLOWANCE_ATTRIBUTE.to_string(),
                        uint(allowance),
                    )]),
                    deleted_attributes: HashSet::new(),
                    created_attributes: HashSet::new(),
                },
            )])
        };
        let balance_delta = HashMap::from([(
            BASE_PSM.to_string(),
            HashMap::from([(
                usdc.clone(),
                ComponentBalance::new(
                    usdc,
                    uint("14723682000000"),
                    14_723_682.0,
                    Bytes::default(),
                    BASE_PSM,
                ),
            )]),
        )]);
        let (state_deltas, component_balances, partial_block_index) = match shape {
            UpdateShape::AttributeOnly => (allowance_delta("5000000000000"), HashMap::new(), None),
            UpdateShape::BalanceOnly => (HashMap::new(), balance_delta, None),
            UpdateShape::Both => (allowance_delta("5000000000000"), balance_delta, None),
            UpdateShape::PendingBoth => (allowance_delta("5000000000000"), balance_delta, Some(0)),
        };
        let next_block = BlockHeader {
            number: 28_017_951,
            timestamp: TIMESTAMP + 2,
            partial_block_index,
            ..Default::default()
        };
        let changes = BlockAggregatedChanges {
            state_deltas,
            component_balances,
            partial_block_index,
            ..Default::default()
        };
        let second = decoder
            .decode(&message(next_block, Snapshot::default(), Some(changes)))
            .await
            .unwrap();
        assert_eq!(usds_to_usdc_max_out(&second), BigUint::from(max_out_after));

        let raise = BlockAggregatedChanges {
            state_deltas: allowance_delta("20000000000000"),
            ..Default::default()
        };
        let third_block =
            BlockHeader { number: 28_017_952, timestamp: TIMESTAMP + 4, ..Default::default() };
        let third = decoder
            .decode(&message(third_block, Snapshot::default(), Some(raise)))
            .await
            .unwrap();
        assert_eq!(usds_to_usdc_max_out(&third), BigUint::from(max_out_after_raise));
    }

    #[rstest]
    #[case::ssr(SSR_ATTRIBUTE)]
    #[case::chi(CHI_ATTRIBUTE)]
    #[case::rho(RHO_ATTRIBUTE)]
    #[case::pocket(POCKET_ATTRIBUTE)]
    #[case::usdc_pocket_allowance(USDC_POCKET_ALLOWANCE_ATTRIBUTE)]
    #[tokio::test]
    async fn test_a_missing_attribute_errors(#[case] name: &str) {
        let mut snapshot = snapshot();
        snapshot.state.attributes.remove(name);
        let err = decode(snapshot).await.unwrap_err();
        assert!(
            matches!(err, InvalidSnapshotError::MissingAttribute(ref missing) if missing == name)
        );
    }

    #[rstest]
    #[case::ssr_wider_than_u128(SSR_ATTRIBUTE, vec![1u8; 17])]
    #[case::rho_wider_than_u64(RHO_ATTRIBUTE, vec![1u8; 9])]
    #[case::pocket_of_32_bytes(POCKET_ATTRIBUTE, vec![0u8; 32])]
    #[tokio::test]
    async fn test_an_attribute_of_the_wrong_width_errors(
        #[case] name: &str,
        #[case] value: Vec<u8>,
    ) {
        let mut snapshot = snapshot();
        snapshot
            .state
            .attributes
            .insert(name.to_string(), Bytes::from(value));
        let attribute = format!("attribute {name}:");
        assert!(matches!(
            decode(snapshot).await,
            Err(InvalidSnapshotError::ValueError(ref message)) if message.starts_with(&attribute)
        ));
    }

    #[rstest]
    #[case::missing_balance(|snapshot: &mut ComponentWithState| {
        snapshot.state.balances.remove(&Bytes::from_str(BASE_SUSDS).unwrap());
    }, "missing balance for token")]
    #[case::balance_wider_than_u256(|snapshot: &mut ComponentWithState| {
        snapshot.state.balances.insert(Bytes::from_str(BASE_USDC).unwrap(), Bytes::from(vec![1u8; 33]));
    }, "does not fit 256 bits")]
    #[case::two_tokens(|snapshot: &mut ComponentWithState| {
        snapshot.component.tokens.pop();
    }, "has 2 tokens")]
    #[case::unknown_token(|snapshot: &mut ComponentWithState| {
        snapshot.component.tokens[2] = Bytes::from_str("0x0000000000000000000000000000000000000001").unwrap();
    }, "unknown token")]
    #[case::id_not_an_address(|snapshot: &mut ComponentWithState| {
        snapshot.component.id = "psm3".to_string();
    }, "is not a lowercase")]
    #[case::id_not_lowercase(|snapshot: &mut ComponentWithState| {
        snapshot.component.id = "0x1601843c5E9bC251A3272907010AFa41Fa18347E".to_string();
    }, "is not a lowercase")]
    #[tokio::test]
    async fn test_a_malformed_component_errors(
        #[case] break_it: fn(&mut ComponentWithState),
        #[case] cause: &str,
    ) {
        let mut snapshot = snapshot();
        break_it(&mut snapshot);
        let err = decode(snapshot).await.unwrap_err();
        assert!(
            matches!(err, InvalidSnapshotError::ValueError(ref message) if message.contains(cause)),
            "{err:?}"
        );
    }
}
