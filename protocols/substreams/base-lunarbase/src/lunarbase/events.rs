use std::fmt;

use substreams_ethereum::{pb::eth, Event};
use tycho_substreams::prelude as tycho;

use crate::{
    abi::pool::events as pool_events,
    lunarbase::state::{attribute, attrs},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LunarBaseEvent {
    StateUpdated { anchor_price_x96: [u8; 20], fee_ask_x24: u32, fee_bid_x24: u32 },
    Sync { reserve_x: u128, reserve_y: u128 },
    BlockDelaySet { block_delay: u64 },
    MaxPunishmentX24Set { max_punishment_x24: u32 },
    PunishmentApplied { fee_ask_x24: u32, fee_bid_x24: u32 },
    TwapGuardSet { enabled: bool, threshold_ppm: u32 },
    Paused,
    Unpaused,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogDecodeError {
    Decode { event: &'static str, message: String },
    IntegerOverflow(&'static str),
}

impl fmt::Display for LogDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode { event, message } => write!(f, "{event}: {message}"),
            Self::IntegerOverflow(field) => write!(f, "{field} exceeds its ABI integer width"),
        }
    }
}

impl std::error::Error for LogDecodeError {}

pub fn decode_lunarbase_state_log(
    log: &eth::v2::Log,
) -> Result<Option<LunarBaseEvent>, LogDecodeError> {
    if log.topics.is_empty() {
        return Ok(None);
    }

    if matches_event::<pool_events::StateUpdated>(log, &topics::STATE_UPDATED)? {
        let event = pool_events::StateUpdated::decode(log)
            .map_err(|message| LogDecodeError::Decode { event: "StateUpdated", message })?;
        return Ok(Some(LunarBaseEvent::StateUpdated {
            anchor_price_x96: bigint_to_u160("StateUpdated.anchorPrice", &event.anchor_price)?,
            fee_ask_x24: bigint_to_u24("StateUpdated.feeAskX24", &event.fee_ask_x24)?,
            fee_bid_x24: bigint_to_u24("StateUpdated.feeBidX24", &event.fee_bid_x24)?,
        }));
    }

    if matches_event::<pool_events::Sync>(log, &topics::SYNC)? {
        let event = pool_events::Sync::decode(log)
            .map_err(|message| LogDecodeError::Decode { event: "Sync", message })?;
        return Ok(Some(LunarBaseEvent::Sync {
            reserve_x: bigint_to_u128("Sync.reserveX", &event.reserve_x)?,
            reserve_y: bigint_to_u128("Sync.reserveY", &event.reserve_y)?,
        }));
    }

    if matches_event::<pool_events::BlockDelaySet>(log, &topics::BLOCK_DELAY_SET)? {
        let event = pool_events::BlockDelaySet::decode(log)
            .map_err(|message| LogDecodeError::Decode { event: "BlockDelaySet", message })?;
        return Ok(Some(LunarBaseEvent::BlockDelaySet {
            block_delay: bigint_to_u48("BlockDelaySet.blockDelay", &event.block_delay)?,
        }));
    }

    if matches_event::<pool_events::MaxPunishmentX24Set>(log, &topics::MAX_PUNISHMENT_X24_SET)? {
        let event = pool_events::MaxPunishmentX24Set::decode(log)
            .map_err(|message| LogDecodeError::Decode { event: "MaxPunishmentX24Set", message })?;
        return Ok(Some(LunarBaseEvent::MaxPunishmentX24Set {
            max_punishment_x24: bigint_to_u24(
                "MaxPunishmentX24Set.maxPunishmentX24",
                &event.max_punishment_x24,
            )?,
        }));
    }

    if matches_event::<pool_events::PunishmentApplied>(log, &topics::PUNISHMENT_APPLIED)? {
        let event = pool_events::PunishmentApplied::decode(log)
            .map_err(|message| LogDecodeError::Decode { event: "PunishmentApplied", message })?;
        bigint_to_u24("PunishmentApplied.punishmentX24", &event.punishment_x24)?;
        return Ok(Some(LunarBaseEvent::PunishmentApplied {
            fee_ask_x24: bigint_to_u24("PunishmentApplied.feeAskX24", &event.fee_ask_x24)?,
            fee_bid_x24: bigint_to_u24("PunishmentApplied.feeBidX24", &event.fee_bid_x24)?,
        }));
    }

    if log.topics.first().map(Vec::as_slice) == Some(topics::TWAP_GUARD_SET.as_slice()) {
        // The signature is unpublished. Six data words: Uniswap pool, helper, reference token,
        // window, tolerance and threshold in ppm, the last four packed into one slot. The
        // tolerance only scales the helper's output, which the simulator refuses to quote.
        let Ok::<[u8; 192], _>(data) = log.data.as_slice().try_into() else {
            return Err(LogDecodeError::Decode {
                event: "TwapGuardSet",
                message: format!("expected 192 data bytes, got {}", log.data.len()),
            });
        };
        if log.topics.len() != 1 {
            return Err(LogDecodeError::Decode {
                event: "TwapGuardSet",
                message: format!("expected 1 topic, got {}", log.topics.len()),
            });
        }
        let reference_token = word_value(&data, 2, 20, "TwapGuardSet.referenceToken")?;
        let window = word_value(&data, 3, 4, "TwapGuardSet.window")?;
        let threshold = word_value(&data, 5, 4, "TwapGuardSet.thresholdPpm")?;
        // eth_call overrides at Base 63929152: a zero window or reference token leaves quotes
        // native, while a zero threshold with both set applies the TWAP adjustment to every input.
        let is_set = |value: &[u8]| value.iter().any(|byte| *byte != 0);
        return Ok(Some(LunarBaseEvent::TwapGuardSet {
            enabled: is_set(reference_token) && is_set(window),
            threshold_ppm: u32::from_be_bytes([
                threshold[0],
                threshold[1],
                threshold[2],
                threshold[3],
            ]),
        }));
    }

    if matches_event::<pool_events::Paused>(log, &topics::PAUSED)? {
        pool_events::Paused::decode(log)
            .map_err(|message| LogDecodeError::Decode { event: "Paused", message })?;
        return Ok(Some(LunarBaseEvent::Paused));
    }

    if matches_event::<pool_events::Unpaused>(log, &topics::UNPAUSED)? {
        pool_events::Unpaused::decode(log)
            .map_err(|message| LogDecodeError::Decode { event: "Unpaused", message })?;
        return Ok(Some(LunarBaseEvent::Unpaused));
    }

    Ok(None)
}

pub fn event_attributes(event: &LunarBaseEvent, block_number: u64) -> Vec<tycho::Attribute> {
    match event {
        LunarBaseEvent::StateUpdated { anchor_price_x96, fee_ask_x24, fee_bid_x24 } => vec![
            attribute(attrs::ANCHOR_PRICE_X96, anchor_price_x96.to_vec()),
            attribute(attrs::FEE_ASK_X24, fee_ask_x24.to_be_bytes().to_vec()),
            attribute(attrs::FEE_BID_X24, fee_bid_x24.to_be_bytes().to_vec()),
            attribute(attrs::LATEST_UPDATE_BLOCK, block_number.to_be_bytes().to_vec()),
        ],
        LunarBaseEvent::Sync { reserve_x, reserve_y } => vec![
            attribute(attrs::RESERVE_X, reserve_x.to_be_bytes().to_vec()),
            attribute(attrs::RESERVE_Y, reserve_y.to_be_bytes().to_vec()),
        ],
        LunarBaseEvent::BlockDelaySet { block_delay } => {
            vec![attribute(attrs::BLOCK_DELAY, block_delay.to_be_bytes().to_vec())]
        }
        LunarBaseEvent::MaxPunishmentX24Set { max_punishment_x24 } => {
            vec![attribute(
                attrs::MAX_PUNISHMENT_X24,
                max_punishment_x24
                    .to_be_bytes()
                    .to_vec(),
            )]
        }
        // Swaps increase directional fees but do not refresh the operator's price.
        LunarBaseEvent::PunishmentApplied { fee_ask_x24, fee_bid_x24 } => vec![
            attribute(attrs::FEE_ASK_X24, fee_ask_x24.to_be_bytes().to_vec()),
            attribute(attrs::FEE_BID_X24, fee_bid_x24.to_be_bytes().to_vec()),
        ],
        LunarBaseEvent::TwapGuardSet { enabled, threshold_ppm } => vec![
            attribute(attrs::TWAP_GUARD_ENABLED, vec![u8::from(*enabled)]),
            attribute(attrs::TWAP_THRESHOLD_PPM, threshold_ppm.to_be_bytes().to_vec()),
        ],
        LunarBaseEvent::Paused => vec![attribute(attrs::PAUSED, vec![1u8])],
        LunarBaseEvent::Unpaused => vec![attribute(attrs::PAUSED, vec![0u8])],
    }
}

/// The low `width` bytes of ABI word `index`, if its higher bytes are zero.
fn word_value<'a>(
    data: &'a [u8; 192],
    index: usize,
    width: usize,
    field: &'static str,
) -> Result<&'a [u8], LogDecodeError> {
    let (padding, value) = data[index * 32..(index + 1) * 32].split_at(32 - width);
    if padding.iter().any(|byte| *byte != 0) {
        return Err(LogDecodeError::IntegerOverflow(field));
    }
    Ok(value)
}

fn matches_event<E: Event>(log: &eth::v2::Log, topic: &[u8; 32]) -> Result<bool, LogDecodeError> {
    if log.topics.first().map(Vec::as_slice) != Some(topic.as_slice()) {
        return Ok(false);
    }
    if !E::match_log(log) {
        return Err(LogDecodeError::Decode {
            event: E::NAME,
            message: format!(
                "invalid event shape: {} topics, {} data bytes",
                log.topics.len(),
                log.data.len()
            ),
        });
    }
    Ok(true)
}

fn bigint_to_u24(
    name: &'static str,
    value: &substreams::scalar::BigInt,
) -> Result<u32, LogDecodeError> {
    value
        .to_string()
        .parse::<u32>()
        .ok()
        .filter(|value| *value <= 0x00ff_ffff)
        .ok_or(LogDecodeError::IntegerOverflow(name))
}

fn bigint_to_u48(
    name: &'static str,
    value: &substreams::scalar::BigInt,
) -> Result<u64, LogDecodeError> {
    value
        .to_string()
        .parse::<u64>()
        .ok()
        .filter(|value| *value <= 0x0000_ffff_ffff_ffff)
        .ok_or(LogDecodeError::IntegerOverflow(name))
}

fn bigint_to_u160(
    name: &'static str,
    value: &substreams::scalar::BigInt,
) -> Result<[u8; 20], LogDecodeError> {
    let value = value
        .to_string()
        .parse::<num_bigint::BigUint>()
        .map_err(|_| LogDecodeError::IntegerOverflow(name))?;
    let bytes = value.to_bytes_be();
    if bytes.len() > 20 {
        return Err(LogDecodeError::IntegerOverflow(name));
    }
    let mut result = [0; 20];
    result[20 - bytes.len()..].copy_from_slice(&bytes);
    Ok(result)
}

fn bigint_to_u128(
    name: &'static str,
    value: &substreams::scalar::BigInt,
) -> Result<u128, LogDecodeError> {
    value
        .to_string()
        .parse()
        .map_err(|_| LogDecodeError::IntegerOverflow(name))
}

#[cfg(test)]
mod tests {
    use ethabi::{ethereum_types::U256, ParamType, Token};

    use super::*;
    use crate::lunarbase::indexed;

    fn event_log(
        name: &str,
        types: &[ParamType],
        indexed: &[Token],
        data: &[Token],
    ) -> eth::v2::Log {
        let mut topics = vec![ethabi::long_signature(name, types)
            .as_bytes()
            .to_vec()];
        topics.extend(
            indexed
                .iter()
                .map(|token| ethabi::encode(std::slice::from_ref(token))),
        );
        eth::v2::Log { topics, data: ethabi::encode(data), ..Default::default() }
    }

    fn state_log(anchor: U256, ask: u32, bid: u32) -> eth::v2::Log {
        event_log(
            "StateUpdated",
            &[ParamType::Uint(160), ParamType::Uint(24), ParamType::Uint(24)],
            &[],
            &[Token::Uint(anchor), Token::Uint(ask.into()), Token::Uint(bid.into())],
        )
    }

    fn punishment_log(x_to_y: bool, punishment: u32, ask: u32, bid: u32) -> eth::v2::Log {
        event_log(
            "PunishmentApplied",
            &[ParamType::Bool, ParamType::Uint(24), ParamType::Uint(24), ParamType::Uint(24)],
            &[Token::Bool(x_to_y)],
            &[Token::Uint(punishment.into()), Token::Uint(ask.into()), Token::Uint(bid.into())],
        )
    }

    #[test]
    fn ignores_caller_fee_policy_events() {
        let multiplier = event_log(
            "BlacklistFeeMultiplierSet",
            &[ParamType::Uint(256)],
            &[],
            &[Token::Uint(100.into())],
        );
        assert_eq!(decode_lunarbase_state_log(&multiplier).unwrap(), None);
        for whitelisted in [true, false] {
            let whitelist = event_log(
                "WhitelistSet",
                &[ParamType::Address, ParamType::Bool],
                &[Token::Address([0x42; 20].into())],
                &[Token::Bool(whitelisted)],
            );
            assert_eq!(decode_lunarbase_state_log(&whitelist).unwrap(), None);
        }
    }

    #[test]
    fn state_updated_preserves_the_full_uint160_price() {
        for anchor in [U256::zero(), U256::one(), U256::one() << 128, (U256::one() << 160) - 1] {
            let log = state_log(anchor, 1, 0x00ff_ffff);
            let event = decode_lunarbase_state_log(&log)
                .unwrap()
                .unwrap();
            let attributes = event_attributes(&event, 42);
            let price = &attributes
                .iter()
                .find(|attr| attr.name == attrs::ANCHOR_PRICE_X96)
                .unwrap()
                .value;
            assert_eq!(price.len(), 20);
            assert_eq!(U256::from_big_endian(price), anchor);
        }
    }

    #[test]
    fn integers_outside_the_abi_width_fail_decoding() {
        assert_eq!(
            decode_lunarbase_state_log(&state_log(U256::one() << 160, 1, 2)),
            Err(LogDecodeError::IntegerOverflow("StateUpdated.anchorPrice")),
        );
        assert_eq!(
            decode_lunarbase_state_log(&state_log(U256::one(), 1 << 24, 2)),
            Err(LogDecodeError::IntegerOverflow("StateUpdated.feeAskX24")),
        );
    }

    #[test]
    fn punishment_updates_both_absolute_fees_without_refreshing_the_price() {
        for x_to_y in [true, false] {
            let event = decode_lunarbase_state_log(&punishment_log(x_to_y, 5, 20, 30))
                .unwrap()
                .unwrap();
            assert_eq!(
                event,
                LunarBaseEvent::PunishmentApplied { fee_ask_x24: 20, fee_bid_x24: 30 }
            );
            let attributes = event_attributes(&event, 123);
            assert_eq!(attributes.len(), 2);
            assert!(attributes
                .iter()
                .all(|attr| attr.name != attrs::LATEST_UPDATE_BLOCK));
            assert_eq!(attributes[0].value, 20u32.to_be_bytes());
            assert_eq!(attributes[1].value, 30u32.to_be_bytes());
        }
    }

    #[test]
    fn max_punishment_preserves_disabled_and_full_fee_sentinel_values() {
        for cap in [0u32, 0x00ff_ffff] {
            let log = event_log(
                "MaxPunishmentX24Set",
                &[ParamType::Uint(24)],
                &[],
                &[Token::Uint(cap.into())],
            );
            let event = decode_lunarbase_state_log(&log)
                .unwrap()
                .unwrap();
            assert_eq!(event, LunarBaseEvent::MaxPunishmentX24Set { max_punishment_x24: cap });
            let attributes = event_attributes(&event, 42);
            assert_eq!(attributes[0].name, attrs::MAX_PUNISHMENT_X24);
            assert_eq!(attributes[0].value, cap.to_be_bytes());
        }
    }

    #[test]
    fn malformed_recognized_events_fail_instead_of_being_ignored() {
        let mut truncated_state = state_log(U256::one(), 1, 2);
        truncated_state.data.pop();
        assert!(matches!(
            decode_lunarbase_state_log(&truncated_state),
            Err(LogDecodeError::Decode { event: "StateUpdated", .. })
        ));

        let mut missing_direction = punishment_log(true, 1, 2, 3);
        missing_direction.topics.pop();
        assert!(matches!(
            decode_lunarbase_state_log(&missing_direction),
            Err(LogDecodeError::Decode { event: "PunishmentApplied", .. })
        ));

        let mut paused =
            event_log("Paused", &[ParamType::Address], &[], &[Token::Address(Default::default())]);
        paused.data.clear();
        assert!(matches!(
            decode_lunarbase_state_log(&paused),
            Err(LogDecodeError::Decode { event: "Paused", .. })
        ));
        assert_eq!(decode_lunarbase_state_log(&eth::v2::Log::default()), Ok(None));
        assert_eq!(
            decode_lunarbase_state_log(&eth::v2::Log {
                topics: vec![vec![0; 32]],
                ..Default::default()
            }),
            Ok(None)
        );
    }

    #[test]
    fn unchanged_events_still_update_reserves_staleness_and_pause() {
        let fixtures = [
            (
                event_log(
                    "Sync",
                    &[ParamType::Uint(128), ParamType::Uint(128)],
                    &[],
                    &[Token::Uint(100.into()), Token::Uint(200.into())],
                ),
                LunarBaseEvent::Sync { reserve_x: 100, reserve_y: 200 },
            ),
            (
                event_log("BlockDelaySet", &[ParamType::Uint(48)], &[], &[Token::Uint(7.into())]),
                LunarBaseEvent::BlockDelaySet { block_delay: 7 },
            ),
            (
                event_log(
                    "Paused",
                    &[ParamType::Address],
                    &[],
                    &[Token::Address(Default::default())],
                ),
                LunarBaseEvent::Paused,
            ),
            (
                event_log(
                    "Unpaused",
                    &[ParamType::Address],
                    &[],
                    &[Token::Address(Default::default())],
                ),
                LunarBaseEvent::Unpaused,
            ),
        ];
        for (log, expected) in fixtures {
            assert_eq!(decode_lunarbase_state_log(&log), Ok(Some(expected)));
        }
    }

    // Base 64132080, transaction
    // 0x1d9a20e299482ed54583319d0f299ac53113711090e44db977002c634a4eee5a.
    fn twap_guard_log() -> eth::v2::Log {
        eth::v2::Log {
            topics: vec![hex::decode(
                "2ff7b8391ba0de7c9e81d2786b8cfc183395833646bbf83b02077e6d8979966d",
            )
            .unwrap()],
            data: hex::decode(concat!(
                "000000000000000000000000d0b53d9277642d899df5c87a3966a349a798f224",
                "0000000000000000000000006e1eea88a43a84fe60b2035d985548b0947ee2d0",
                "0000000000000000000000004200000000000000000000000000000000000006",
                "0000000000000000000000000000000000000000000000000000000000000003",
                "0000000000000000000000000000000000000000000000000000000000000000",
                "000000000000000000000000000000000000000000000000000000000000c9f8",
            ))
            .unwrap(),
            ..Default::default()
        }
    }

    #[test]
    fn twap_guard_sets_threshold_ppm() {
        let event = decode_lunarbase_state_log(&twap_guard_log())
            .unwrap()
            .unwrap();
        assert_eq!(event, LunarBaseEvent::TwapGuardSet { enabled: true, threshold_ppm: 51_704 });
        let attributes = event_attributes(&event, 42);
        assert_eq!(attributes.len(), 2);
        assert_eq!(attributes[0].name, attrs::TWAP_GUARD_ENABLED);
        assert_eq!(attributes[0].value, vec![1]);
        assert_eq!(attributes[1].name, attrs::TWAP_THRESHOLD_PPM);
        assert_eq!(attributes[1].value, 51_704u32.to_be_bytes());
    }

    #[test]
    fn bsc_twap_guard_log_has_the_base_layout() {
        // BSC 134946027, tx 0x9a0a08d3539c35ec2baed7875a9e53f4d428e3d9f633d4c388d633b2ce49d98b.
        let log = eth::v2::Log {
            data: hex::decode(concat!(
                "000000000000000000000000172fcd41e0913e95784454622d1c3724f546f849",
                "0000000000000000000000001a05aed5471b1babd47458c491af4fc526d8571e",
                "000000000000000000000000bb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c",
                "0000000000000000000000000000000000000000000000000000000000000001",
                "0000000000000000000000000000000000000000000000000000000000000000",
                "000000000000000000000000000000000000000000000000000000000000d6d8",
            ))
            .unwrap(),
            ..twap_guard_log()
        };
        assert_eq!(
            decode_lunarbase_state_log(&log),
            Ok(Some(LunarBaseEvent::TwapGuardSet { enabled: true, threshold_ppm: 55_000 }))
        );
    }

    #[test]
    fn twap_guard_needs_window_and_reference_token() {
        let mut zero_threshold = twap_guard_log();
        zero_threshold.data[188..].fill(0);
        assert_eq!(
            decode_lunarbase_state_log(&zero_threshold),
            Ok(Some(LunarBaseEvent::TwapGuardSet { enabled: true, threshold_ppm: 0 }))
        );
        for word in [2, 3] {
            let mut cleared = twap_guard_log();
            cleared.data[word * 32..(word + 1) * 32].fill(0);
            assert_eq!(
                decode_lunarbase_state_log(&cleared),
                Ok(Some(LunarBaseEvent::TwapGuardSet { enabled: false, threshold_ppm: 51_704 })),
                "word {word}"
            );
        }
    }

    #[test]
    fn malformed_twap_guard_fails() {
        let mut truncated = twap_guard_log();
        truncated.data.pop();
        let mut indexed = twap_guard_log();
        indexed.topics.push(vec![0; 32]);
        for log in [truncated, indexed] {
            assert!(matches!(
                decode_lunarbase_state_log(&log),
                Err(LogDecodeError::Decode { event: "TwapGuardSet", .. })
            ));
        }
        for (byte, field) in [
            (187, "TwapGuardSet.thresholdPpm"),
            (123, "TwapGuardSet.window"),
            (75, "TwapGuardSet.referenceToken"),
        ] {
            let mut wide = twap_guard_log();
            wide.data[byte] = 1;
            assert_eq!(
                decode_lunarbase_state_log(&wide),
                Err(LogDecodeError::IntegerOverflow(field))
            );
        }
    }

    #[test]
    fn transaction_event_order_preserves_operator_resets_and_later_punishment() {
        let mut builder = tycho::TransactionChangesBuilder::new(&tycho::Transaction::default());
        builder.add_entity_change(&indexed::initial_entity_change("0xpool"));
        let logs = [
            state_log(U256::one() << 96, 10, 20),
            punishment_log(true, 5, 10, 25),
            punishment_log(false, 2, 12, 25),
            state_log(U256::one() << 129, 1, 2),
            punishment_log(true, 4, 1, 6),
        ];
        for log in logs {
            let event = decode_lunarbase_state_log(&log)
                .unwrap()
                .unwrap();
            builder.add_entity_change(&indexed::entity_change_for_event("0xpool", &event, 100));
        }
        let changes = builder.build().unwrap();
        assert_eq!(changes.entity_changes.len(), 1);
        let attributes = &changes.entity_changes[0].attributes;
        let value = |name: &str| {
            &attributes
                .iter()
                .find(|attr| attr.name == name)
                .unwrap()
                .value
        };
        assert_eq!(*value(attrs::FEE_ASK_X24), 1u32.to_be_bytes());
        assert_eq!(*value(attrs::FEE_BID_X24), 6u32.to_be_bytes());
        assert_eq!(*value(attrs::LATEST_UPDATE_BLOCK), 100u64.to_be_bytes());
        assert_eq!(U256::from_big_endian(value(attrs::ANCHOR_PRICE_X96)), U256::one() << 129);
    }
}

mod topics {
    // Keccak-256 of the canonical event signatures. Match the signature before validating the
    // payload so malformed state events cannot be silently treated as unrelated events.
    // StateUpdated(uint160,uint24,uint24)
    pub const STATE_UPDATED: [u8; 32] = [
        0x8a, 0xcb, 0x81, 0x1d, 0x2c, 0x51, 0x06, 0x78, 0x5f, 0x84, 0x7f, 0xaf, 0x03, 0xce, 0x16,
        0x0d, 0x2e, 0xb1, 0x24, 0xb8, 0x63, 0x2e, 0xb4, 0x2d, 0x46, 0x6f, 0x46, 0xc0, 0x87, 0x03,
        0x3d, 0x61,
    ];
    // Sync(uint128,uint128)
    pub const SYNC: [u8; 32] = [
        0x99, 0xe9, 0x3f, 0xd9, 0x4a, 0x51, 0xb8, 0x0d, 0x7d, 0xd7, 0xec, 0x3f, 0x69, 0xc4, 0xf0,
        0x9a, 0x43, 0xe7, 0x52, 0x3f, 0x5a, 0x45, 0xca, 0x09, 0xb8, 0x8a, 0x17, 0x8d, 0x9d, 0xaa,
        0xed, 0x1e,
    ];
    // BlockDelaySet(uint48)
    pub const BLOCK_DELAY_SET: [u8; 32] = [
        0x67, 0x3f, 0x92, 0x80, 0x46, 0x7e, 0xf1, 0xd6, 0x77, 0xed, 0xd6, 0xa2, 0x16, 0x30, 0xcf,
        0x32, 0x80, 0x68, 0xa1, 0xdc, 0x8d, 0xa6, 0x42, 0x05, 0xc1, 0xbc, 0x79, 0x85, 0x5c, 0x6b,
        0x23, 0x07,
    ];
    // MaxPunishmentX24Set(uint24)
    pub const MAX_PUNISHMENT_X24_SET: [u8; 32] = [
        0xe0, 0x2e, 0xc3, 0x45, 0x87, 0x0a, 0x39, 0x71, 0xf9, 0x2a, 0x7f, 0x69, 0xac, 0xa9, 0xe0,
        0xf2, 0xd6, 0xe5, 0x56, 0x7a, 0x73, 0x8e, 0x25, 0x78, 0xd5, 0xae, 0x70, 0x60, 0x05, 0x64,
        0x55, 0xcd,
    ];
    // PunishmentApplied(bool,uint24,uint24,uint24)
    pub const PUNISHMENT_APPLIED: [u8; 32] = [
        0x54, 0xd2, 0x92, 0x1c, 0x59, 0xb3, 0x6f, 0xc4, 0xf1, 0x6e, 0xba, 0x1d, 0x38, 0x01, 0x5e,
        0x1b, 0x5e, 0xf8, 0x07, 0x1f, 0x7e, 0xaf, 0xf2, 0xb7, 0xa4, 0x0f, 0x27, 0x63, 0x2e, 0xa3,
        0x88, 0x33,
    ];
    // Unpublished guard configuration event, emitted with every observed write of guard slot
    // 0x3bf4445d3b122585696962966a4b4a362ad9b24f7e61362e4aff8c184eac0302 (Base 61189172 and
    // 64132080, BSC 134946027 and 136557773).
    pub const TWAP_GUARD_SET: [u8; 32] = [
        0x2f, 0xf7, 0xb8, 0x39, 0x1b, 0xa0, 0xde, 0x7c, 0x9e, 0x81, 0xd2, 0x78, 0x6b, 0x8c, 0xfc,
        0x18, 0x33, 0x95, 0x83, 0x36, 0x46, 0xbb, 0xf8, 0x3b, 0x02, 0x07, 0x7e, 0x6d, 0x89, 0x79,
        0x96, 0x6d,
    ];
    // Paused(address)
    pub const PAUSED: [u8; 32] = [
        0x62, 0xe7, 0x8c, 0xea, 0x01, 0xbe, 0xe3, 0x20, 0xcd, 0x4e, 0x42, 0x02, 0x70, 0xb5, 0xea,
        0x74, 0x00, 0x0d, 0x11, 0xb0, 0xc9, 0xf7, 0x47, 0x54, 0xeb, 0xdb, 0xfc, 0x54, 0x4b, 0x05,
        0xa2, 0x58,
    ];
    // Unpaused(address)
    pub const UNPAUSED: [u8; 32] = [
        0x5d, 0xb9, 0xee, 0x0a, 0x49, 0x5b, 0xf2, 0xe6, 0xff, 0x9c, 0x91, 0xa7, 0x83, 0x4c, 0x1b,
        0xa4, 0xfd, 0xd2, 0x44, 0xa5, 0xe8, 0xaa, 0x4e, 0x53, 0x7b, 0xd3, 0x8a, 0xea, 0xe4, 0xb0,
        0x73, 0xaa,
    ];
}
