use std::collections::HashMap;

use alloy::primitives::U256;
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use super::{enums::FeeAmount, fee_tier::FeeTier, state::UniswapV3State};
use crate::{
    evm::protocol::utils::uniswap::{i24_be_bytes_to_i32, tick_list::TickInfo},
    protocol::{
        errors::InvalidSnapshotError,
        models::{DecoderContext, TryFromWithBlock},
    },
};

impl TryFromWithBlock<ComponentWithState, BlockHeader> for UniswapV3State {
    type Error = InvalidSnapshotError;

    /// Decodes a `ComponentWithState` into a `UniswapV3State`. Errors with a `InvalidSnapshotError`
    /// if the snapshot is missing any required attributes, if its fee and tick spacing are out of
    /// range, or if it has no `tick_spacing` attribute and its fee has no `FeeAmount` variant.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        _block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        _all_tokens: &HashMap<Bytes, Token>,
        _decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let liq = snapshot
            .state
            .attributes
            .get("liquidity")
            .ok_or_else(|| InvalidSnapshotError::MissingAttribute("liquidity".to_string()))?
            .clone();

        // This is a hotfix because if the liquidity has never been updated after creation, it's
        // currently encoded as H256::zero(), therefore, we can't decode this as u128.
        // We can remove this once it has been fixed on the tycho side.
        let liq_16_bytes = if liq.len() == 32 {
            // Make sure it only happens for 0 values, otherwise error.
            if liq == Bytes::zero(32) {
                Bytes::from([0; 16])
            } else {
                return Err(InvalidSnapshotError::ValueError(format!(
                    "Liquidity bytes too long for {liq}, expected 16"
                )));
            }
        } else {
            liq
        };

        let liquidity = u128::try_from(liq_16_bytes)?;

        let sqrt_price = U256::from_be_slice(
            snapshot
                .state
                .attributes
                .get("sqrt_price_x96")
                .ok_or_else(|| InvalidSnapshotError::MissingAttribute("sqrt_price".to_string()))?,
        );

        let fee = decode_fee_tier(&snapshot.component.static_attributes)?;

        let tick = snapshot
            .state
            .attributes
            .get("tick")
            .ok_or_else(|| InvalidSnapshotError::MissingAttribute("tick".to_string()))?
            .clone();

        // This is a hotfix because if the tick has never been updated after creation, it's
        // currently encoded as H256::zero(), therefore, we can't decode this as i32. We can
        // remove this this will be fixed on the tycho side.
        let ticks_4_bytes = if tick.len() == 32 {
            // Make sure it only happens for 0 values, otherwise error.
            if tick == Bytes::zero(32) {
                Bytes::from([0; 4])
            } else {
                return Err(InvalidSnapshotError::ValueError(format!(
                    "Tick bytes too long for {tick}, expected 4"
                )));
            }
        } else {
            tick
        };
        let tick = i24_be_bytes_to_i32(&ticks_4_bytes);

        let ticks: Result<Vec<_>, _> = snapshot
            .state
            .attributes
            .iter()
            .filter_map(|(key, value)| {
                if key.starts_with("ticks/") {
                    Some(
                        key.split('/')
                            .nth(1)?
                            .parse::<i32>()
                            .map_err(|err| InvalidSnapshotError::ValueError(err.to_string()))
                            .and_then(|tick_index| {
                                TickInfo::new(tick_index, i128::try_from(value.clone())?).map_err(
                                    |err| InvalidSnapshotError::ValueError(err.to_string()),
                                )
                            }),
                    )
                } else {
                    None
                }
            })
            .collect();

        let mut ticks = match ticks {
            Ok(ticks) if !ticks.is_empty() => ticks
                .into_iter()
                .filter(|t| t.net_liquidity != 0)
                .collect::<Vec<_>>(),
            _ => return Err(InvalidSnapshotError::MissingAttribute("tick_liquidities".to_string())),
        };

        ticks.sort_by_key(|tick| tick.index);

        UniswapV3State::new(liquidity, sqrt_price, fee, tick, ticks)
            .map_err(|err| InvalidSnapshotError::ValueError(err.to_string()))
    }
}

/// Reads the pool's fee and tick spacing from its static attributes.
///
/// The `tick_spacing` attribute is authoritative when present, so any fee the factory enabled is
/// accepted. Without it the spacing is implied by the fee, which only works for the fee amounts
/// [`FeeAmount`] knows about.
fn decode_fee_tier(
    static_attributes: &HashMap<String, Bytes>,
) -> Result<FeeTier, InvalidSnapshotError> {
    let fee = static_attributes
        .get("fee")
        .ok_or_else(|| InvalidSnapshotError::MissingAttribute("fee".to_string()))?;
    let fee = decode_i32("fee", fee)?;

    let Some(tick_spacing) = static_attributes.get("tick_spacing") else {
        return FeeAmount::try_from(fee)
            .map(FeeTier::from)
            .map_err(|()| {
                InvalidSnapshotError::ValueError(format!("Unsupported fee amount {fee}"))
            });
    };
    let tick_spacing = decode_i32("tick_spacing", tick_spacing)?;

    let fee = u32::try_from(fee)
        .map_err(|_out_of_range| InvalidSnapshotError::ValueError(format!("Negative fee {fee}")))?;
    let tick_spacing = u16::try_from(tick_spacing).map_err(|_out_of_range| {
        InvalidSnapshotError::ValueError(format!("Tick spacing {tick_spacing} out of range"))
    })?;
    FeeTier::new(fee, tick_spacing).map_err(|err| InvalidSnapshotError::ValueError(err.to_string()))
}

fn decode_i32(name: &str, value: &Bytes) -> Result<i32, InvalidSnapshotError> {
    i32::try_from(value.clone())
        .map_err(|err| InvalidSnapshotError::ValueError(format!("Attribute {name}: {err}")))
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use chrono::DateTime;
    use rstest::rstest;
    use tycho_common::models::{
        protocol::{ProtocolComponent, ProtocolComponentState},
        Chain, ChangeType,
    };

    use super::*;
    use crate::evm::protocol::test_utils::try_decode_snapshot_with_defaults;

    fn usv3_component() -> ProtocolComponent {
        let creation_time = DateTime::from_timestamp(1622526000, 0)
            .unwrap()
            .naive_utc(); //Sample timestamp

        // Add a static attribute "fee"
        let mut static_attributes: HashMap<String, Bytes> = HashMap::new();
        static_attributes.insert("fee".to_string(), Bytes::from(3000_i32.to_be_bytes().to_vec()));

        ProtocolComponent {
            id: "State1".to_string(),
            protocol_system: "system1".to_string(),
            protocol_type_name: "typename1".to_string(),
            chain: Chain::Ethereum,
            tokens: Vec::new(),
            contract_addresses: Vec::new(),
            static_attributes,
            change: ChangeType::Creation,
            creation_tx: Bytes::from_str("0x0000").unwrap(),
            created_at: creation_time,
        }
    }

    fn usv3_attributes() -> HashMap<String, Bytes> {
        vec![
            ("liquidity".to_string(), Bytes::from(100_u64.to_be_bytes().to_vec())),
            ("sqrt_price_x96".to_string(), Bytes::from(200_u64.to_be_bytes().to_vec())),
            ("tick".to_string(), Bytes::from(300_i32.to_be_bytes().to_vec())),
            ("ticks/60/net_liquidity".to_string(), Bytes::from(400_i128.to_be_bytes().to_vec())),
        ]
        .into_iter()
        .collect::<HashMap<String, Bytes>>()
    }

    #[tokio::test]
    async fn test_usv3_try_from() {
        let snapshot = ComponentWithState {
            state: ProtocolComponentState {
                component_id: "State1".to_owned(),
                attributes: usv3_attributes(),
                balances: HashMap::new(),
            },
            component: usv3_component(),
            component_tvl: None,
            entrypoints: Vec::new(),
        };

        let result = try_decode_snapshot_with_defaults::<UniswapV3State>(snapshot).await;

        assert!(result.is_ok());
        let expected = UniswapV3State::new(
            100,
            U256::from(200),
            FeeAmount::Medium,
            300,
            vec![TickInfo::new(60, 400).unwrap()],
        )
        .unwrap();
        assert_eq!(result.unwrap(), expected);
    }

    #[tokio::test]
    #[rstest]
    #[case::missing_liquidity("liquidity")]
    #[case::missing_sqrt_price("sqrt_price")]
    #[case::missing_tick("tick")]
    #[case::missing_tick_liquidity("tick_liquidities")]
    #[case::missing_fee("fee")]
    async fn test_usv3_try_from_invalid(#[case] missing_attribute: String) {
        // remove missing attribute
        let mut attributes = usv3_attributes();
        attributes.remove(&missing_attribute);

        if missing_attribute == "tick_liquidities" {
            attributes.remove("ticks/60/net_liquidity");
        }

        if missing_attribute == "sqrt_price" {
            attributes.remove("sqrt_price_x96");
        }

        let mut component = usv3_component();
        if missing_attribute == "fee" {
            component
                .static_attributes
                .remove("fee");
        }

        let snapshot = ComponentWithState {
            state: ProtocolComponentState {
                component_id: "State1".to_owned(),
                attributes,
                balances: HashMap::new(),
            },
            component,
            component_tvl: None,
            entrypoints: Vec::new(),
        };

        let result = try_decode_snapshot_with_defaults::<UniswapV3State>(snapshot).await;

        assert!(result.is_err());
        assert!(matches!(
            result.err().unwrap(),
            InvalidSnapshotError::MissingAttribute(attr) if attr == missing_attribute
        ));
    }

    fn usv3_snapshot(static_attributes: &[(&str, Vec<u8>)], tick: i32) -> ComponentWithState {
        let mut component = usv3_component();
        for (name, value) in static_attributes {
            component
                .static_attributes
                .insert(name.to_string(), Bytes::from(value.clone()));
        }
        let mut attributes = usv3_attributes();
        attributes.remove("ticks/60/net_liquidity");
        attributes.insert(
            format!("ticks/{tick}/net_liquidity"),
            Bytes::from(400_i128.to_be_bytes().to_vec()),
        );
        ComponentWithState {
            state: ProtocolComponentState {
                component_id: "State1".to_owned(),
                attributes,
                balances: HashMap::new(),
            },
            component,
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    #[tokio::test]
    #[rstest]
    // Substreams emit `fee` and `tick_spacing` as minimal big-endian signed bytes.
    #[case::fee_outside_fee_amount(vec![0x32], vec![0x0a], 50, 10, 20)]
    #[case::spacing_differs_from_fee_amount(vec![0x00, 0xc8], vec![0x04], 200, 4, 8)]
    #[case::large_fee_small_spacing(vec![0x75, 0x30], vec![0x01], 30_000, 1, 7)]
    async fn test_usv3_try_from_uses_tick_spacing_attribute(
        #[case] fee_bytes: Vec<u8>,
        #[case] tick_spacing_bytes: Vec<u8>,
        #[case] fee: u32,
        #[case] tick_spacing: u16,
        #[case] tick: i32,
    ) {
        let snapshot =
            usv3_snapshot(&[("fee", fee_bytes), ("tick_spacing", tick_spacing_bytes)], tick);

        let result = try_decode_snapshot_with_defaults::<UniswapV3State>(snapshot).await;

        let expected = UniswapV3State::new(
            100,
            U256::from(200),
            FeeTier::new(fee, tick_spacing).unwrap(),
            300,
            vec![TickInfo::new(tick, 400).unwrap()],
        )
        .unwrap();
        assert_eq!(result.unwrap(), expected);
    }

    /// Minimal big-endian two's complement bytes, the encoding the Substreams package uses for
    /// every Uniswap V3 attribute (`BigInt::to_signed_bytes_be`).
    fn signed_be(value: i128) -> Bytes {
        Bytes::from(num_bigint::BigInt::from(value).to_signed_bytes_be())
    }

    /// A snapshot of a live Lista V3 pool, which runs Uniswap V3's pool code with fees below the
    /// smallest `FeeAmount`. Attributes are encoded the way the Substreams package emits them.
    fn lista_v3_snapshot(
        fee: u8,
        tick: i32,
        sqrt_price_x96: &str,
        liquidity: u128,
        ticks: &[(i32, i128)],
    ) -> ComponentWithState {
        let mut component = usv3_component();
        component.protocol_system = "lista_v3".to_string();
        component.protocol_type_name = "lista_v3_pool".to_string();
        component
            .static_attributes
            .insert("fee".to_string(), Bytes::from(vec![fee]));
        component
            .static_attributes
            .insert("tick_spacing".to_string(), Bytes::from(vec![0x01]));
        let mut attributes: HashMap<String, Bytes> = ticks
            .iter()
            .map(|(index, net)| (format!("ticks/{index}/net-liquidity"), signed_be(*net)))
            .collect();
        attributes.insert(
            "liquidity".to_string(),
            signed_be(i128::try_from(liquidity).expect("liquidity fits i128")),
        );
        attributes.insert(
            "sqrt_price_x96".to_string(),
            Bytes::from(
                num_bigint::BigInt::from_str(sqrt_price_x96)
                    .unwrap()
                    .to_signed_bytes_be(),
            ),
        );
        attributes.insert("tick".to_string(), signed_be(tick.into()));
        ComponentWithState {
            state: ProtocolComponentState {
                component_id: "State1".to_owned(),
                attributes,
                balances: HashMap::new(),
            },
            component,
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    fn token(address: &str, decimals: u32) -> Token {
        Token::new(&Bytes::from_str(address).unwrap(), "T", decimals, 0, &[], Chain::Ethereum, 100)
    }

    /// Decodes real Lista V3 pool states with fee 1 and fee 2 (spacing 1) and checks the quotes
    /// against Lista's own QuoterV2 (`quoteExactInputSingle`) at the same block.
    ///
    /// * fee 1: USDC/USDT `0xdcF7612fcA2093a607e797238f47f804eCa25728` on Ethereum, block 26678000,
    ///   QuoterV2 `0xE043af034c0c920994f8e3eE9aFa1173Fe8403DB`.
    /// * fee 2: USDT/USDC `0x46eE2C5F2b9De7C6e08Ffe3Bde8Dd88A46D6f568` on BSC, block 140600000,
    ///   QuoterV2 `0x6B61a2C67c45B40d754e4e7c1c565590685C03E2`. The 100,000 USDT sell crosses the
    ///   initialized tick -9.
    ///
    /// The ticks are every initialized tick within 40 bitmap words of the current tick.
    #[tokio::test]
    #[rstest]
    #[case::fee_1_zero_for_one(1, true, "1000000", "1000653")]
    #[case::fee_1_zero_for_one_large(1, true, "100000000000", "100040305356")]
    #[case::fee_1_one_for_zero(1, false, "1000000000", "999341974")]
    #[case::fee_2_zero_for_one(2, true, "1000000000000000000000", "999306060279840817058")]
    #[case::fee_2_zero_for_one_crossing_tick(
        2,
        true,
        "100000000000000000000000",
        "99919887459426080584251"
    )]
    #[case::fee_2_one_for_zero(2, false, "1000000000000000000", "1000689334480698778")]
    async fn test_lista_v3_sub_bps_fee_pools_decode_and_quote(
        #[case] fee: u8,
        #[case] zero_for_one: bool,
        #[case] amount_in: &str,
        #[case] expected_amount_out: &str,
    ) {
        use num_bigint::BigUint;
        use tycho_common::simulation::protocol_sim::ProtocolSim;

        assert!(fee == 1 || fee == 2, "only fee 1 and fee 2 fixtures exist");
        let (snapshot, token_0, token_1) = if fee == 1 {
            (
                lista_v3_snapshot(
                    1,
                    6,
                    "79254103503113317867405991097",
                    398862937433597,
                    &[(-7, 398862937433597), (20, -398862937433597)],
                ),
                token("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48", 6),
                token("0xdac17f958d2ee523a2206206994597c13d831ec7", 6),
            )
        } else {
            (
                lista_v3_snapshot(
                    2,
                    -7,
                    "79200790028145237236379911684",
                    923447522073217512608727527,
                    &[
                        (-15, 525377800253947370599349519),
                        (-9, 398069721819270142009378008),
                        (-4, -398069721819270142009378008),
                        (0, -525377800253947370599349519),
                    ],
                ),
                token("0x55d398326f99059ff775485246999027b3197955", 18),
                token("0x8ac76a51cc950d9822d68b83fe1ad97b32cd580d", 18),
            )
        };
        let (token_in, token_out) =
            if zero_for_one { (&token_0, &token_1) } else { (&token_1, &token_0) };

        let state = try_decode_snapshot_with_defaults::<UniswapV3State>(snapshot)
            .await
            .unwrap();
        let result = state
            .get_amount_out(BigUint::from_str(amount_in).unwrap(), token_in, token_out)
            .unwrap();

        assert_eq!(result.amount, BigUint::from_str(expected_amount_out).unwrap());
    }

    #[tokio::test]
    async fn test_usv3_try_from_rejects_tick_off_attribute_spacing() {
        // Fee 200 implies spacing 2, so tick 2 is only invalid if the attribute's spacing 4 wins.
        let snapshot = usv3_snapshot(&[("fee", vec![0x00, 0xc8]), ("tick_spacing", vec![0x04])], 2);

        let result = try_decode_snapshot_with_defaults::<UniswapV3State>(snapshot).await;

        assert!(matches!(
            result,
            Err(InvalidSnapshotError::ValueError(err)) if err.contains("not aligned")
        ));
    }

    #[tokio::test]
    #[rstest]
    #[case::negative_fee(vec![0xff], vec![0x01], "Negative fee")]
    #[case::fee_at_denominator(vec![0x0f, 0x42, 0x40], vec![0x01], "must be below")]
    #[case::zero_spacing(vec![0x32], vec![0x00], "must be positive")]
    #[case::negative_spacing(vec![0x32], vec![0xff], "out of range")]
    #[case::spacing_above_u16(vec![0x32], vec![0x01, 0x00, 0x00], "out of range")]
    #[case::spacing_wider_than_i32(vec![0x32], vec![0x01, 0x00, 0x00, 0x00, 0x00], "does not fit into i32")]
    async fn test_usv3_try_from_invalid_tick_spacing_attribute(
        #[case] fee_bytes: Vec<u8>,
        #[case] tick_spacing_bytes: Vec<u8>,
        #[case] expected_error: &str,
    ) {
        let snapshot =
            usv3_snapshot(&[("fee", fee_bytes), ("tick_spacing", tick_spacing_bytes)], 0);

        let result = try_decode_snapshot_with_defaults::<UniswapV3State>(snapshot).await;

        assert!(matches!(
            result,
            Err(InvalidSnapshotError::ValueError(err)) if err.contains(expected_error)
        ));
    }

    #[tokio::test]
    async fn test_usv3_try_from_invalid_fee() {
        // Without a `tick_spacing` attribute only `FeeAmount` fees can be decoded.
        let mut component = usv3_component();
        component
            .static_attributes
            .insert("fee".to_string(), Bytes::from(4000_i32.to_be_bytes().to_vec()));

        let snapshot = ComponentWithState {
            state: ProtocolComponentState {
                component_id: "State1".to_owned(),
                attributes: usv3_attributes(),
                balances: HashMap::new(),
            },
            component,
            component_tvl: None,
            entrypoints: Vec::new(),
        };

        let result = try_decode_snapshot_with_defaults::<UniswapV3State>(snapshot).await;

        assert!(result.is_err());
        assert!(matches!(
            result.err().unwrap(),
            InvalidSnapshotError::ValueError(err) if err == *"Unsupported fee amount 4000"
        ));
    }

    mod lista_v3_stream {
        //! The update shapes a `lista_v3` component reaches consumers through, driven through the
        //! real `TychoStreamDecoder` (DESIGN agreements: snapshot, attribute delta, tick deletion,
        //! `protocol_fees/*`-only delta, balance-only delta, snapshot without ticks).
        use std::collections::HashSet;

        use num_bigint::BigUint;
        use tycho_client::feed::{
            synchronizer::{Snapshot, StateSyncMessage},
            FeedMessage,
        };
        use tycho_common::{
            models::{
                blockchain::{Block, BlockAggregatedChanges},
                protocol::{ComponentBalance, ProtocolComponentStateDelta},
            },
            simulation::protocol_sim::ProtocolSim,
        };

        use super::*;
        use crate::evm::{
            decoder::{StreamDecodeError, TychoStreamDecoder},
            protocol::utils::uniswap::tick_math::get_tick_at_sqrt_ratio,
        };

        /// Lista V3 USDC/USDT fee 1 pool on Ethereum, state at block 26678000.
        const POOL: &str = "0xdcf7612fca2093a607e797238f47f804eca25728";
        const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
        const USDT: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";
        const LIQUIDITY: u128 = 398862937433597;
        /// `LIQUIDITY` as the net liquidity of the position's lower tick.
        const NET: i128 = 398862937433597;
        const SQRT_PRICE: &str = "79254103503113317867405991097";
        /// `sqrtPriceX96After` of Lista QuoterV2 for 100,000 USDC -> USDT at block 26678000.
        const SQRT_PRICE_AFTER_SWAP: &str = "79234231991305968909947846424";

        fn usdc() -> Token {
            token(USDC, 6)
        }

        fn usdt() -> Token {
            token(USDT, 6)
        }

        fn header(number: u64) -> BlockHeader {
            BlockHeader {
                number,
                hash: Bytes::from(number.to_be_bytes().to_vec()).lpad(32, 0),
                parent_hash: Bytes::from((number - 1).to_be_bytes().to_vec()).lpad(32, 0),
                ..Default::default()
            }
        }

        fn snapshot_with_ticks(ticks: &[(i32, i128)]) -> ComponentWithState {
            let mut snapshot = lista_v3_snapshot(1, 6, SQRT_PRICE, LIQUIDITY, ticks);
            snapshot.component.id = POOL.to_string();
            snapshot.component.tokens = vec![Bytes::from(USDC), Bytes::from(USDT)];
            snapshot.state.component_id = POOL.to_string();
            snapshot
        }

        fn message(
            number: u64,
            snapshot: Option<ComponentWithState>,
            deltas: Option<BlockAggregatedChanges>,
        ) -> FeedMessage<BlockHeader> {
            FeedMessage {
                state_msgs: HashMap::from([(
                    "lista_v3".to_string(),
                    StateSyncMessage {
                        header: header(number),
                        snapshots: Snapshot {
                            states: snapshot
                                .map(|s| HashMap::from([(POOL.to_string(), s)]))
                                .unwrap_or_default(),
                            vm_storage: HashMap::new(),
                        },
                        deltas,
                        removed_components: HashMap::new(),
                    },
                )]),
                sync_states: HashMap::new(),
            }
        }

        fn state_delta(
            number: u64,
            updated: Vec<(String, Bytes)>,
            deleted: Vec<String>,
        ) -> BlockAggregatedChanges {
            BlockAggregatedChanges {
                extractor: "lista_v3".to_string(),
                chain: Chain::Ethereum,
                block: Block { number, chain: Chain::Ethereum, ..Default::default() },
                state_deltas: HashMap::from([(
                    POOL.to_string(),
                    ProtocolComponentStateDelta::new(
                        POOL,
                        updated.into_iter().collect(),
                        deleted
                            .into_iter()
                            .collect::<HashSet<_>>(),
                    ),
                )]),
                ..Default::default()
            }
        }

        async fn decoder(skip_failures: bool) -> TychoStreamDecoder<BlockHeader> {
            let mut decoder = TychoStreamDecoder::new(Chain::Ethereum);
            decoder.register_decoder::<UniswapV3State>("lista_v3");
            decoder.skip_state_decode_failures(skip_failures);
            decoder
                .set_tokens(HashMap::from([
                    (Bytes::from(USDC), usdc()),
                    (Bytes::from(USDT), usdt()),
                ]))
                .await;
            decoder
        }

        fn quote(state: &dyn ProtocolSim) -> BigUint {
            state
                .get_amount_out(BigUint::from(1_000_000u64), &usdc(), &usdt())
                .expect("1 USDC quotes")
                .amount
        }

        fn expected_quote(sqrt_price: &str, ticks: &[(i32, i128)]) -> BigUint {
            let sqrt_price = U256::from_str(sqrt_price).unwrap();
            let state = UniswapV3State::new(
                LIQUIDITY,
                sqrt_price,
                FeeTier::new(1, 1).unwrap(),
                get_tick_at_sqrt_ratio(sqrt_price).unwrap(),
                ticks
                    .iter()
                    .map(|(index, net)| TickInfo::new(*index, *net).unwrap())
                    .collect(),
            )
            .unwrap();
            quote(&state)
        }

        fn net_liquidity(net: i128) -> Bytes {
            signed_be(net)
        }

        #[tokio::test]
        async fn test_lista_v3_update_shapes_through_stream_decoder() {
            let decoder = decoder(false).await;
            let ticks = [(-7, NET), (20, -(NET))];

            // Snapshot: decodes into a state that quotes as Lista's QuoterV2 (1 USDC -> 1.000653
            // USDT at block 26678000).
            let update = decoder
                .decode(&message(100, Some(snapshot_with_ticks(&ticks)), None))
                .await
                .expect("snapshot decodes");
            let state = update
                .states
                .get(POOL)
                .expect("the pool reaches consumers");
            assert_eq!(quote(state.as_ref()), BigUint::from(1_000_653u64));

            // Swap: `sqrt_price_x96` and `tick` change (liquidity unchanged in range).
            let sqrt_price = U256::from_str(SQRT_PRICE_AFTER_SWAP).unwrap();
            let tick = get_tick_at_sqrt_ratio(sqrt_price).unwrap();
            let swap = state_delta(
                101,
                vec![
                    (
                        "sqrt_price_x96".to_string(),
                        Bytes::from(
                            num_bigint::BigInt::from_str(SQRT_PRICE_AFTER_SWAP)
                                .unwrap()
                                .to_signed_bytes_be(),
                        ),
                    ),
                    ("tick".to_string(), signed_be(tick.into())),
                ],
                vec![],
            );
            let update = decoder
                .decode(&message(101, None, Some(swap)))
                .await
                .expect("swap delta decodes");
            let state = update
                .states
                .get(POOL)
                .expect("an attribute delta updates the pool");
            let after_swap = expected_quote(SQRT_PRICE_AFTER_SWAP, &ticks);
            assert_eq!(quote(state.as_ref()), after_swap);

            // Burn of the [-7, 20] position and Mint of [-30, 50] with the same liquidity: the
            // package deletes the ticks whose net returns to 0 and creates the new ones.
            let rerange = state_delta(
                102,
                vec![
                    ("ticks/-30/net-liquidity".to_string(), net_liquidity(NET)),
                    ("ticks/50/net-liquidity".to_string(), net_liquidity(-(NET))),
                ],
                vec!["ticks/-7/net-liquidity".to_string(), "ticks/20/net-liquidity".to_string()],
            );
            let update = decoder
                .decode(&message(102, None, Some(rerange)))
                .await
                .expect("tick deletion decodes");
            let state = update
                .states
                .get(POOL)
                .expect("a tick delta updates the pool");
            let wider = [(-30, NET), (50, -(NET))];
            let after_rerange = expected_quote(SQRT_PRICE_AFTER_SWAP, &wider);
            assert_eq!(quote(state.as_ref()), after_rerange);

            // SetFeeProtocol: only `protocol_fees/*` change, which no reader uses. The delta must
            // not fail the stream and must leave the quote unchanged.
            let set_fee_protocol = state_delta(
                103,
                vec![
                    ("protocol_fees/token0".to_string(), Bytes::from(vec![0x05])),
                    ("protocol_fees/token1".to_string(), Bytes::from(vec![0x05])),
                ],
                vec![],
            );
            let update = decoder
                .decode(&message(103, None, Some(set_fee_protocol)))
                .await
                .expect("a protocol_fees-only delta decodes");
            if let Some(state) = update.states.get(POOL) {
                assert_eq!(quote(state.as_ref()), after_rerange);
            }

            // Collect / Flash / CollectProtocol: balances only. Balances feed TVL, not pricing.
            let mut balances_only = BlockAggregatedChanges {
                extractor: "lista_v3".to_string(),
                chain: Chain::Ethereum,
                block: Block { number: 104, chain: Chain::Ethereum, ..Default::default() },
                ..Default::default()
            };
            balances_only.component_balances = HashMap::from([(
                POOL.to_string(),
                HashMap::from([(
                    Bytes::from(USDC),
                    ComponentBalance::new(
                        Bytes::from(USDC),
                        Bytes::from(5_000_000u64.to_be_bytes().to_vec()),
                        5_000_000.0,
                        Bytes::zero(32),
                        POOL,
                    ),
                )]),
            )]);
            let update = decoder
                .decode(&message(104, None, Some(balances_only)))
                .await
                .expect("a balance-only delta decodes");
            if let Some(state) = update.states.get(POOL) {
                assert_eq!(quote(state.as_ref()), after_rerange);
            }
        }

        /// A pool initialized but never minted (or with every position burned) arrives without
        /// any `ticks/` attribute. The decoder rejects it: fatal for the stream unless
        /// `skip_state_decode_failures` is set, in which case the pool is left out.
        #[tokio::test]
        #[rstest]
        #[case::fatal(false)]
        #[case::skipped(true)]
        async fn test_lista_v3_snapshot_without_ticks(#[case] skip_failures: bool) {
            let decoder = decoder(skip_failures).await;

            let result = decoder
                .decode(&message(100, Some(snapshot_with_ticks(&[])), None))
                .await;

            match result {
                Err(StreamDecodeError::Fatal(err)) => {
                    assert!(!skip_failures, "failure must be skipped, got {err}");
                    assert!(err.contains("tick_liquidities"), "{err}");
                }
                Ok(update) => {
                    assert!(skip_failures, "a pool without ticks must not decode");
                    assert!(!update.states.contains_key(POOL));
                }
            }
        }
    }
}
