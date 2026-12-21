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

    /// Encodes `value` as minimal big-endian two's complement bytes, as the Substreams package
    /// does for every numeric Uniswap V3 attribute (`BigInt::to_signed_bytes_be`).
    fn signed_be(value: impl Into<num_bigint::BigInt>) -> Bytes {
        Bytes::from(value.into().to_signed_bytes_be())
    }

    fn token(address: &str, decimals: u32, chain: Chain) -> Token {
        Token::new(&Bytes::from_str(address).unwrap(), "T", decimals, 0, &[], chain, 100)
    }

    /// A Lista V3 pool (spacing 1) as read on chain at a pinned block: every initialized tick
    /// within 40 tick-bitmap words of the current tick.
    struct ListaV3Pool {
        id: &'static str,
        chain: Chain,
        fee: u32,
        tick: i32,
        sqrt_price_x96: u128,
        liquidity: u128,
        ticks: &'static [(i32, i128)],
        /// Address and decimals of token0 and token1.
        tokens: [(&'static str, u32); 2],
    }

    /// Net liquidity of the only position of `ETH_FEE_1_POOL` at block 26678000.
    const ETH_FEE_1_NET: i128 = 398862937433597;

    /// Lista V3 USDC/USDT fee 1 on Ethereum at block 26678000.
    const ETH_FEE_1_POOL: ListaV3Pool = ListaV3Pool {
        id: "0xdcf7612fca2093a607e797238f47f804eca25728",
        chain: Chain::Ethereum,
        fee: 1,
        tick: 6,
        sqrt_price_x96: 79254103503113317867405991097,
        liquidity: ETH_FEE_1_NET.unsigned_abs(),
        ticks: &[(-7, ETH_FEE_1_NET), (20, -ETH_FEE_1_NET)],
        tokens: [
            ("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48", 6), // USDC
            ("0xdac17f958d2ee523a2206206994597c13d831ec7", 6), // USDT
        ],
    };

    /// Lista V3 USDT/USDC fee 2 on BSC at block 140600000.
    const BSC_FEE_2_POOL: ListaV3Pool = ListaV3Pool {
        id: "0x46ee2c5f2b9de7c6e08ffe3bde8dd88a46d6f568",
        chain: Chain::Bsc,
        fee: 2,
        tick: -7,
        sqrt_price_x96: 79200790028145237236379911684,
        liquidity: 923447522073217512608727527,
        ticks: &[
            (-15, 525377800253947370599349519),
            (-9, 398069721819270142009378008),
            (-4, -398069721819270142009378008),
            (0, -525377800253947370599349519),
        ],
        tokens: [
            ("0x55d398326f99059ff775485246999027b3197955", 18), // USDT
            ("0x8ac76a51cc950d9822d68b83fe1ad97b32cd580d", 18), // USDC
        ],
    };

    impl ListaV3Pool {
        fn token0(&self) -> Token {
            token(self.tokens[0].0, self.tokens[0].1, self.chain)
        }

        fn token1(&self) -> Token {
            token(self.tokens[1].0, self.tokens[1].1, self.chain)
        }

        fn snapshot(&self) -> ComponentWithState {
            self.snapshot_with_ticks(self.ticks)
        }

        /// Builds the pool's `lista_v3` snapshot with the given ticks, encoding each attribute as
        /// the Substreams package emits it.
        fn snapshot_with_ticks(&self, ticks: &[(i32, i128)]) -> ComponentWithState {
            let mut component = usv3_component();
            component.id = self.id.to_string();
            component.chain = self.chain;
            component.protocol_system = "lista_v3".to_string();
            component.protocol_type_name = "lista_v3_pool".to_string();
            component.tokens = self
                .tokens
                .iter()
                .map(|(address, _)| Bytes::from(*address))
                .collect();
            component.static_attributes = HashMap::from([
                ("fee".to_string(), signed_be(self.fee)),
                ("tick_spacing".to_string(), signed_be(1)),
            ]);
            let mut attributes: HashMap<String, Bytes> = ticks
                .iter()
                .map(|(index, net)| (format!("ticks/{index}/net-liquidity"), signed_be(*net)))
                .collect();
            attributes.insert("liquidity".to_string(), signed_be(self.liquidity));
            attributes.insert("sqrt_price_x96".to_string(), signed_be(self.sqrt_price_x96));
            attributes.insert("tick".to_string(), signed_be(self.tick));
            ComponentWithState {
                state: ProtocolComponentState {
                    component_id: self.id.to_string(),
                    attributes,
                    balances: HashMap::new(),
                },
                component,
                component_tvl: None,
                entrypoints: Vec::new(),
            }
        }
    }

    /// Decodes real Lista V3 pool states with fee 1 and fee 2 (spacing 1) and checks the quotes
    /// against Lista's own QuoterV2 (`quoteExactInputSingle`) at the same block: Ethereum
    /// QuoterV2 `0xE043af034c0c920994f8e3eE9aFa1173Fe8403DB` at 26678000 and BSC QuoterV2
    /// `0x6B61a2C67c45B40d754e4e7c1c565590685C03E2` at 140600000. The 100,000 USDT sell on BSC
    /// crosses the initialized tick -9.
    #[tokio::test]
    #[rstest]
    #[case::fee_1_zero_for_one(ETH_FEE_1_POOL, true, "1000000", "1000653")]
    #[case::fee_1_zero_for_one_large(ETH_FEE_1_POOL, true, "100000000000", "100040305356")]
    #[case::fee_1_one_for_zero(ETH_FEE_1_POOL, false, "1000000000", "999341974")]
    #[case::fee_2_zero_for_one(
        BSC_FEE_2_POOL,
        true,
        "1000000000000000000000",
        "999306060279840817058"
    )]
    #[case::fee_2_zero_for_one_crossing_tick(
        BSC_FEE_2_POOL,
        true,
        "100000000000000000000000",
        "99919887459426080584251"
    )]
    #[case::fee_2_one_for_zero(BSC_FEE_2_POOL, false, "1000000000000000000", "1000689334480698778")]
    async fn test_lista_v3_sub_bps_fee_pools_decode_and_quote(
        #[case] pool: ListaV3Pool,
        #[case] zero_for_one: bool,
        #[case] amount_in: &str,
        #[case] expected_amount_out: &str,
    ) {
        use num_bigint::BigUint;
        use tycho_common::simulation::protocol_sim::ProtocolSim;

        let (token_0, token_1) = (pool.token0(), pool.token1());
        let (token_in, token_out) =
            if zero_for_one { (&token_0, &token_1) } else { (&token_1, &token_0) };

        let state = try_decode_snapshot_with_defaults::<UniswapV3State>(pool.snapshot())
            .await
            .unwrap();
        let result = state
            .get_amount_out(BigUint::from_str(amount_in).unwrap(), token_in, token_out)
            .unwrap();

        assert_eq!(result.amount, BigUint::from_str(expected_amount_out).unwrap());
    }

    mod lista_v3_stream {
        //! A `lista_v3` component through the real `TychoStreamDecoder`, in the confirmed-block
        //! update shapes the `ethereum-uniswap-v3-logs-only` package sends: snapshot, swap delta,
        //! liquidity change with tick deletion and creation, `protocol_fees`-only delta,
        //! balance-only delta, and a snapshot without ticks.
        use std::collections::HashSet;

        use tycho_client::feed::{
            synchronizer::{Snapshot, StateSyncMessage},
            FeedMessage,
        };
        use tycho_common::models::{
            blockchain::{Block, BlockAggregatedChanges},
            protocol::{ComponentBalance, ProtocolComponentStateDelta},
        };

        use super::*;
        use crate::{
            evm::decoder::{StreamDecodeError, TychoStreamDecoder},
            protocol::models::Update,
        };

        const POOL: ListaV3Pool = ETH_FEE_1_POOL;
        /// `sqrtPriceX96After` of Lista QuoterV2 for 100,000 USDC -> USDT at block 26678000.
        const SQRT_PRICE_AFTER_SWAP: u128 = 79234231991305968909947846424;
        /// The tick of `SQRT_PRICE_AFTER_SWAP`: floor(log_1.0001((sqrtP / 2^96)^2)).
        const TICK_AFTER_SWAP: i32 = 1;
        /// Net liquidity of the position minted in the re-range step, twice the burned one.
        const MINTED_NET: i128 = 2 * ETH_FEE_1_NET;

        fn message(
            number: u64,
            snapshot: Option<ComponentWithState>,
            deltas: Option<BlockAggregatedChanges>,
        ) -> FeedMessage<BlockHeader> {
            FeedMessage {
                state_msgs: HashMap::from([(
                    "lista_v3".to_string(),
                    StateSyncMessage {
                        header: BlockHeader { number, ..Default::default() },
                        snapshots: Snapshot {
                            states: snapshot
                                .map(|s| HashMap::from([(POOL.id.to_string(), s)]))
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

        fn changes(number: u64) -> BlockAggregatedChanges {
            BlockAggregatedChanges {
                extractor: "lista_v3".to_string(),
                chain: POOL.chain,
                block: Block { number, chain: POOL.chain, ..Default::default() },
                ..Default::default()
            }
        }

        fn state_delta(
            number: u64,
            updated: Vec<(&str, Bytes)>,
            deleted: Vec<&str>,
        ) -> BlockAggregatedChanges {
            BlockAggregatedChanges {
                state_deltas: HashMap::from([(
                    POOL.id.to_string(),
                    ProtocolComponentStateDelta::new(
                        POOL.id,
                        updated
                            .into_iter()
                            .map(|(name, value)| (name.to_string(), value))
                            .collect(),
                        deleted
                            .into_iter()
                            .map(str::to_string)
                            .collect::<HashSet<_>>(),
                    ),
                )]),
                ..changes(number)
            }
        }

        async fn stream_decoder(skip_failures: bool) -> TychoStreamDecoder<BlockHeader> {
            let mut decoder = TychoStreamDecoder::new(POOL.chain);
            decoder.register_decoder::<UniswapV3State>("lista_v3");
            decoder.skip_state_decode_failures(skip_failures);
            decoder
                .set_tokens(HashMap::from([
                    (Bytes::from(POOL.tokens[0].0), POOL.token0()),
                    (Bytes::from(POOL.tokens[1].0), POOL.token1()),
                ]))
                .await;
            decoder
        }

        /// The pool's decoded state in `update`; the pool must be in it.
        fn pool_state(update: &Update) -> &UniswapV3State {
            update
                .states
                .get(POOL.id)
                .expect("the update carries the pool")
                .as_any()
                .downcast_ref::<UniswapV3State>()
                .expect("a lista_v3 component decodes into a UniswapV3State")
        }

        fn expected_state(
            liquidity: u128,
            sqrt_price: u128,
            tick: i32,
            ticks: &[(i32, i128)],
        ) -> UniswapV3State {
            UniswapV3State::new(
                liquidity,
                U256::from(sqrt_price),
                FeeTier::new(POOL.fee, 1).unwrap(),
                tick,
                ticks
                    .iter()
                    .map(|(index, net)| TickInfo::new(*index, *net).unwrap())
                    .collect(),
            )
            .unwrap()
        }

        #[tokio::test]
        async fn test_lista_v3_update_shapes_through_stream_decoder() {
            let decoder = stream_decoder(false).await;

            // Snapshot: the decoded state is the pool's (its quotes against QuoterV2 are the
            // `test_lista_v3_sub_bps_fee_pools_decode_and_quote` cases).
            let update = decoder
                .decode(&message(100, Some(POOL.snapshot()), None))
                .await
                .expect("snapshot decodes");
            assert_eq!(
                pool_state(&update),
                &expected_state(POOL.liquidity, POOL.sqrt_price_x96, POOL.tick, POOL.ticks)
            );

            // Swap: `sqrt_price_x96` and `tick` change; the package also sends the Swap event's
            // in-range `liquidity`, unchanged here.
            let swap = state_delta(
                101,
                vec![
                    ("sqrt_price_x96", signed_be(SQRT_PRICE_AFTER_SWAP)),
                    ("tick", signed_be(TICK_AFTER_SWAP)),
                    ("liquidity", signed_be(POOL.liquidity)),
                ],
                vec![],
            );
            let update = decoder
                .decode(&message(101, None, Some(swap)))
                .await
                .expect("swap delta decodes");
            let after_swap =
                expected_state(POOL.liquidity, SQRT_PRICE_AFTER_SWAP, TICK_AFTER_SWAP, POOL.ticks);
            assert_eq!(pool_state(&update), &after_swap);

            // Burn of the [-7, 20] position and Mint of [-30, 50] with twice its liquidity, both
            // in range: the package deletes the ticks whose net returns to 0, creates the new
            // ones and sends the new in-range `liquidity`.
            let rerange = state_delta(
                102,
                vec![
                    ("ticks/-30/net-liquidity", signed_be(MINTED_NET)),
                    ("ticks/50/net-liquidity", signed_be(-MINTED_NET)),
                    ("liquidity", signed_be(MINTED_NET)),
                ],
                vec!["ticks/-7/net-liquidity", "ticks/20/net-liquidity"],
            );
            let update = decoder
                .decode(&message(102, None, Some(rerange)))
                .await
                .expect("tick deletion and creation decode");
            let after_rerange = expected_state(
                MINTED_NET.unsigned_abs(),
                SQRT_PRICE_AFTER_SWAP,
                TICK_AFTER_SWAP,
                &[(-30, MINTED_NET), (50, -MINTED_NET)],
            );
            assert_eq!(pool_state(&update), &after_rerange);

            // SetFeeProtocol: only `protocol_fees/*` change, which no reader uses. The delta must
            // not fail the stream and must leave the state unchanged.
            let set_fee_protocol = state_delta(
                103,
                vec![
                    ("protocol_fees/token0", signed_be(5)),
                    ("protocol_fees/token1", signed_be(5)),
                ],
                vec![],
            );
            let update = decoder
                .decode(&message(103, None, Some(set_fee_protocol)))
                .await
                .expect("a protocol_fees-only delta decodes");
            assert_eq!(pool_state(&update), &after_rerange);

            // Collect / Flash / CollectProtocol: balances only. Balances feed TVL, not pricing.
            let token0_address = Bytes::from(POOL.tokens[0].0);
            let balances_only = BlockAggregatedChanges {
                component_balances: HashMap::from([(
                    POOL.id.to_string(),
                    HashMap::from([(
                        token0_address.clone(),
                        ComponentBalance::new(
                            token0_address,
                            signed_be(5_000_000u64),
                            5_000_000.0,
                            Bytes::zero(32),
                            POOL.id,
                        ),
                    )]),
                )]),
                ..changes(104)
            };
            let update = decoder
                .decode(&message(104, None, Some(balances_only)))
                .await
                .expect("a balance-only delta decodes");
            assert_eq!(pool_state(&update), &after_rerange);
        }

        /// A pool initialized but never minted (or with every position burned) arrives without
        /// any `ticks/` attribute. The decoder rejects it: fatal for the stream unless
        /// `skip_state_decode_failures` is set, in which case the pool is left out.
        #[tokio::test]
        #[rstest]
        #[case::fatal(false)]
        #[case::skipped(true)]
        async fn test_lista_v3_snapshot_without_ticks(#[case] skip_failures: bool) {
            let decoder = stream_decoder(skip_failures).await;

            let result = decoder
                .decode(&message(100, Some(POOL.snapshot_with_ticks(&[])), None))
                .await;

            match result {
                Err(StreamDecodeError::Fatal(err)) => {
                    assert!(!skip_failures, "failure must be skipped, got {err}");
                    assert!(err.contains("tick_liquidities"), "{err}");
                }
                Ok(update) => {
                    assert!(skip_failures, "a pool without ticks must not decode");
                    assert!(!update.states.contains_key(POOL.id));
                    assert!(!update.new_pairs.contains_key(POOL.id));
                }
            }
        }
    }
}
