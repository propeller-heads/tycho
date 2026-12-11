//! The attributes of a pair, derived from the indexed state.
use std::collections::BTreeMap;

use substreams::{
    scalar::BigInt,
    store::{StoreGet, StoreGetRaw},
};
use tycho_substreams::prelude::*;

use crate::{
    chainlink::Round,
    common::{feed_key, pair_id, slot_key},
    slots::{self, Word},
};

/// The indexed state a pair's attributes are derived from: proxy storage slots and feed rounds.
pub(crate) trait State {
    /// The slot's value; zero for a slot never written.
    fn slot(&self, slot: &Word) -> Word;
    /// The feed's round as `store_feed_rounds` keeps it, if any.
    fn round(&self, feed: &[u8]) -> Option<Round>;
}

/// The stores' state at one ordinal.
pub(crate) struct StateAt<'a> {
    pub(crate) slots: &'a StoreGetRaw,
    pub(crate) rounds: &'a StoreGetRaw,
    pub(crate) ordinal: u64,
}

impl State for StateAt<'_> {
    fn slot(&self, slot: &Word) -> Word {
        let mut out = [0u8; 32];
        if let Some(value) = self
            .slots
            .get_at(self.ordinal, slot_key(slot))
        {
            let n = value.len().min(32);
            out[32 - n..].copy_from_slice(&value[value.len() - n..]);
        }
        out
    }

    fn round(&self, feed: &[u8]) -> Option<Round> {
        self.rounds
            .get_at(self.ordinal, feed_key(feed))
            .and_then(|round| Round::decode(&round))
    }
}

/// A big-endian integer without leading zeros, at least one byte.
pub(crate) fn trimmed(bytes: &[u8]) -> Vec<u8> {
    let start = bytes
        .iter()
        .position(|b| *b != 0)
        .unwrap_or(bytes.len().saturating_sub(1));
    bytes[start..].to_vec()
}

pub(crate) fn uint(value: u128) -> Vec<u8> {
    trimmed(&value.to_be_bytes())
}

/// The attributes of the pair `tokens` (sorted), as the native simulation reads them.
pub(crate) fn pair_attributes(
    state: &impl State,
    tokens: &[Vec<u8>; 2],
    reviewed_implementations: &[Vec<u8>],
) -> BTreeMap<String, Vec<u8>> {
    let mut attrs = BTreeMap::new();
    let implementation = slots::ADDRESS
        .bytes(&state.slot(&slots::IMPLEMENTATION))
        .to_vec();
    let reviewed = reviewed_implementations.contains(&implementation);
    let store_paused = slots::PAUSED.get(&state.slot(&slots::PAUSABLE)) != 0;
    attrs.insert("impl_reviewed".to_string(), uint(reviewed as u128));
    attrs.insert("store_paused".to_string(), uint(store_paused as u128));
    let hub_paused = slots::POOL_PAUSED.get(&state.slot(&slots::pool(0))) != 0;
    attrs.insert("hub_paused".to_string(), uint(hub_paused as u128));
    attrs.insert(
        "peg_tolerance".to_string(),
        trimmed(&state.slot(&slots::add(&slots::CORE, slots::CORE_PEG_TOLERANCE))),
    );
    attrs.insert(
        "max_staleness".to_string(),
        trimmed(&state.slot(&slots::add(&slots::CORE, slots::CORE_MAX_STALENESS))),
    );

    let mut spoke_pool = 0u16;
    let mut both_listed = true;
    // Per token: its pool, and whether its deposits are paused.
    let mut offers = [(0u16, false); 2];
    for (i, token) in tokens.iter().enumerate() {
        let p = format!("t{i}_");
        let config_slot = slots::asset_config(token);
        let config = slots::decode_asset_config(&state.slot(&config_slot));
        let deposit_paused = slots::DEPOSIT_PAUSED
            .get(&state.slot(&slots::add(&config_slot, slots::ASSET_DEPOSIT_PAUSED)));
        spoke_pool = spoke_pool.max(config.pool_id);
        both_listed &= config.listed;
        offers[i] = (config.pool_id, deposit_paused != 0);
        let reserve = state.slot(&slots::reserve(config.pool_id, token));
        attrs.insert(p.clone() + "pool_id", uint(config.pool_id as u128));
        attrs.insert(p.clone() + "scaling", uint(config.scaling as u128));
        attrs.insert(p.clone() + "listed", uint(config.listed as u128));
        attrs.insert(p.clone() + "deposit_paused", uint(deposit_paused));
        attrs.insert(p.clone() + "reserve", trimmed(&reserve));
        attrs.insert(p.clone() + "feed", trimmed(&config.feed));
        if let Some(round) = state.round(&config.feed) {
            for (name, word) in round.attributes() {
                attrs.insert(p.clone() + name, trimmed(word));
            }
        }
    }

    let mut spoke_paused = false;
    let mut spoke_winding_down = false;
    if spoke_pool != 0 {
        let base = slots::pool(spoke_pool);
        let slot0 = state.slot(&base);
        spoke_paused = slots::POOL_PAUSED.get(&slot0) != 0;
        attrs.insert("spoke_paused".to_string(), uint(spoke_paused as u128));
        let status = slots::POOL_STATUS
            .get(&state.slot(&slots::add(&base, slots::POOL_RECEIPT_TOKEN_AND_STATUS)));
        spoke_winding_down = status == slots::POOL_STATUS_WINDING_DOWN;
        attrs.insert("spoke_status".to_string(), uint(status));
        attrs.insert(
            "spoke_dlrs_reserve".to_string(),
            trimmed(&state.slot(&slots::add(&base, slots::POOL_DLRS_RESERVE))),
        );
        attrs.insert(
            "spoke_min_dlrs_reserve".to_string(),
            trimmed(&state.slot(&slots::add(&base, slots::POOL_MIN_DLRS_RESERVE))),
        );
    }

    // Tycho's pause model: `paused` is present ([1]) while the pair cannot trade at all, and
    // deleted when it can again. A pair cannot trade while the store is paused, while the
    // implementation is not reviewed, or while the store's own state refuses both directions.
    // `classifyRoute` refuses a direction for an unlisted token, a paused spoke, or a spoke
    // offered while it winds down. `canInflow` refuses it when the offered token's deposits or
    // pool are paused. Two spoke tokens are refused both ways too. The store never leaves such a
    // pair, as it unlists only spokes. The check guards a state it cannot reach.
    // The feed gates depend on the block's time, so the simulation reads them instead.
    let spoke_to_spoke = offers[0].0 != 0 && offers[1].0 != 0;
    let refused = |(pool, deposit_paused): (u16, bool)| {
        let pool_paused = if pool == 0 { hub_paused } else { spoke_paused };
        !both_listed ||
            spoke_to_spoke ||
            spoke_paused ||
            (pool != 0 && spoke_winding_down) ||
            deposit_paused ||
            pool_paused
    };
    if store_paused || !reviewed || (refused(offers[0]) && refused(offers[1])) {
        attrs.insert("paused".to_string(), vec![1]);
    }

    for (name, offer, want) in [("q01", &tokens[0], &tokens[1]), ("q10", &tokens[1], &tokens[0])] {
        let base = slots::queue(offer, want, spoke_pool);
        let head = slots::low_u64(&state.slot(&base));
        attrs.insert(format!("{name}_head"), uint(head as u128));
        attrs.insert(
            format!("{name}_count"),
            trimmed(&state.slot(&slots::add(&base, slots::QUEUE_POSITION_COUNT))),
        );
        attrs.insert(
            format!("{name}_depth"),
            trimmed(&state.slot(&slots::add(&base, slots::QUEUE_TOTAL_DEPTH))),
        );
        let mut current = head;
        for _ in 0..slots::MAX_QUEUE_POSITIONS {
            if current == 0 {
                break;
            }
            let position = slots::position(current);
            let next = slots::low_u64(&state.slot(&slots::add(&position, slots::POSITION_NEXT)));
            attrs.insert(
                format!("pos_{current}_amount"),
                trimmed(&state.slot(&slots::add(&position, slots::POSITION_OFFER_AMOUNT))),
            );
            attrs.insert(format!("pos_{current}_next"), uint(next as u128));
            current = next;
        }
    }
    attrs
}

/// The attribute changes from `before` to `after`.
pub(crate) fn attribute_changes(
    before: &BTreeMap<String, Vec<u8>>,
    after: &BTreeMap<String, Vec<u8>>,
) -> Vec<Attribute> {
    let mut changes = vec![];
    for (name, value) in after {
        let change = match before.get(name) {
            Some(old) if old == value => continue,
            Some(_) => ChangeType::Update,
            None => ChangeType::Creation,
        };
        changes.push(Attribute { name: name.clone(), value: value.clone(), change: change.into() });
    }
    for name in before
        .keys()
        .filter(|name| !after.contains_key(*name))
    {
        changes.push(Attribute {
            name: name.clone(),
            value: vec![],
            change: ChangeType::Deletion.into(),
        });
    }
    changes
}

/// What the pair can pay out in each of its tokens, in token units, as `fillableUnits` computes it
/// for an unbounded swap of the other token without the gates: for token `i`, the escrow of the
/// queue offering token `i`, which the swap fills first, plus the reserve it pays from once up to
/// `MAX_INLINE_SETTLE` earlier same-direction positions are settled from that reserve, or nothing
/// from the reserve if they do not clear. The reserve is `wantReserveAvailable`: a spoke to hub
/// swap is capped by the spoke's DLRS reserve above its minimum. Both are zero while either token
/// is unlisted, as `getQueueDepth` reports a delisted pair's queues. Several pairs can pay from one
/// reserve, and each reports all of it (Readme, Known limitations).
pub(crate) fn pair_balances(attrs: &BTreeMap<String, Vec<u8>>) -> [BigInt; 2] {
    let num = |name: &str| {
        attrs
            .get(name)
            .map_or_else(BigInt::zero, |v| BigInt::from_unsigned_bytes_be(v))
    };
    let listed = !num("t0_listed").is_zero() && !num("t1_listed").is_zero();
    let pool = |i: usize| num(&format!("t{i}_pool_id"));
    [0, 1].map(|i| {
        if !listed {
            return BigInt::zero();
        }
        let other = 1 - i;
        let mut reserve = num(&format!("t{i}_reserve"));
        if pool(i).is_zero() && !pool(other).is_zero() {
            let above_min = num("spoke_dlrs_reserve") - num("spoke_min_dlrs_reserve");
            reserve = reserve.min(above_min.max(BigInt::zero()));
        }
        // The same-direction queue, offering the other token for token `i`, is settled first.
        let mut current = num(&format!("q{other}{i}_head"));
        for _ in 0..slots::MAX_INLINE_SETTLE {
            if current.is_zero() {
                break;
            }
            let amount = num(&format!("pos_{current}_amount"));
            if amount > reserve {
                break;
            }
            reserve = reserve - amount;
            current = num(&format!("pos_{current}_next"));
        }
        if !current.is_zero() {
            reserve = BigInt::zero();
        }
        let escrow = num(&format!("q{i}{other}_depth"));
        (reserve + escrow) * num(&format!("t{i}_scaling"))
    })
}

/// Emits the attribute and balance changes of the store's pair `tokens` from `before` to `after`,
/// under the pair's component id (`pair_id`). A pair created in the
/// transaction has no `before`: every attribute is a creation, together with `balance_owner`, and
/// both balances are emitted, zero included. An existing pair emits only what changed. Tycho's
/// `paused` goes through `change_component_pause_state`, whenever it starts or stops.
pub(crate) fn emit_pair_changes(
    builder: &mut TransactionChangesBuilder,
    store: &[u8],
    tokens: &[Vec<u8>; 2],
    before: Option<&BTreeMap<String, Vec<u8>>>,
    after: &BTreeMap<String, Vec<u8>>,
) {
    let component_id = pair_id(store, &tokens[0], &tokens[1]);
    let mut attributes = attribute_changes(before.unwrap_or(&BTreeMap::new()), after);
    attributes.retain(|attribute| attribute.name != "paused");
    if before.is_none() {
        // The store holds every pair's tokens. The indexer reads a component's balance owner from
        // its state attributes, and the balance lens reads the pair's reserves and queues from it.
        attributes.push(Attribute {
            name: "balance_owner".to_string(),
            value: store.to_vec(),
            change: ChangeType::Creation.into(),
        });
    }
    if !attributes.is_empty() {
        builder
            .add_entity_change(&EntityChanges { component_id: component_id.clone(), attributes });
    }
    let paused = |attrs: &BTreeMap<String, Vec<u8>>| attrs.contains_key("paused");
    if paused(after) != before.is_some_and(paused) {
        builder.change_component_pause_state(&component_id, paused(after));
    }
    let old = before.map(pair_balances);
    let new = pair_balances(after);
    for (i, token) in tokens.iter().enumerate() {
        if old
            .as_ref()
            .is_none_or(|old| old[i] != new[i])
        {
            builder.add_balance_change(&BalanceChange {
                token: token.clone(),
                balance: balance_bytes(&new[i]),
                component_id: component_id.as_bytes().to_vec(),
            });
        }
    }
}

/// A balance as Tycho stores it: big-endian, at least one byte.
pub(crate) fn balance_bytes(balance: &BigInt) -> Vec<u8> {
    // num-bigint writes no leading zeros, and zero as one zero byte.
    balance.to_bytes_be().1
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use itertools::Itertools;

    use super::*;
    use crate::tests::*;

    #[test]
    fn test_a_spoke_to_spoke_pair_is_paused() {
        // Two listed spokes: no listing makes such a pair on chain, as only spokes are unlisted,
        // but the pause covers it.
        let spoke = |pool: u16| {
            let mut config0 = [0u8; 32];
            slots::ASSET_LISTED.set(&mut config0, 1);
            slots::ASSET_POOL_ID.set(&mut config0, pool.into());
            config0
        };
        let mut slots = HashMap::new();
        slots.insert(slots::IMPLEMENTATION, slots::address_word(&addr(REVIEWED)));
        slots.insert(slots::asset_config(&addr(USDG)), spoke(1));
        slots.insert(slots::asset_config(&addr(PYUSD)), spoke(2));
        let state = Recorded { slots, rounds: HashMap::new() };
        let mut tokens = [addr(USDG), addr(PYUSD)];
        tokens.sort();
        assert!(pair_attributes(&state, &tokens, &[addr(REVIEWED)]).contains_key("paused"));
    }

    #[test]
    fn test_trimmed_keeps_one_byte() {
        assert_eq!(trimmed(&[0, 0, 1, 2]), vec![1, 2]);
        assert_eq!(trimmed(&[0, 0]), vec![0]);
        assert_eq!(uint(0), vec![0]);
    }

    #[test]
    fn test_attribute_changes_create_update_and_delete() {
        let before = BTreeMap::from([
            ("a".to_string(), vec![1]),
            ("b".to_string(), vec![2]),
            ("gone".to_string(), vec![3]),
        ]);
        let after = BTreeMap::from([
            ("a".to_string(), vec![1]),
            ("b".to_string(), vec![9]),
            ("new".to_string(), vec![4]),
        ]);
        let changes: Vec<(String, i32)> = attribute_changes(&before, &after)
            .into_iter()
            .map(|a| (a.name, a.change))
            .collect();
        assert_eq!(
            changes,
            vec![
                ("b".to_string(), ChangeType::Update.into()),
                ("new".to_string(), ChangeType::Creation.into()),
                ("gone".to_string(), ChangeType::Deletion.into()),
            ]
        );
    }

    #[test]
    fn test_a_pair_reports_its_payout_reserve_and_the_escrow_a_swap_fills_first() {
        // Hub-hub: each token's own reserve, plus the queue offering it, in token units.
        let hub = listed_pair((0, 0), &[("t0_reserve", 10), ("t1_reserve", 20), ("q01_depth", 3)]);
        assert_eq!(
            pair_balances(&hub),
            [BigInt::from(13), BigInt::from(20) * BigInt::from(1_000_000_000_000u64)]
        );
        // Hub token 0 paid for spoke token 1: capped by the spoke's DLRS reserve above its minimum.
        let spoke = |min: u128| {
            listed_pair(
                (0, 1),
                &[
                    ("t0_reserve", 100),
                    ("spoke_dlrs_reserve", 30),
                    ("spoke_min_dlrs_reserve", min),
                    ("q01_depth", 5),
                ],
            )
        };
        assert_eq!(pair_balances(&spoke(10))[0], BigInt::from(25));
        // A minimum above the DLRS reserve leaves only the escrow.
        assert_eq!(pair_balances(&spoke(40))[0], BigInt::from(5));
        // Unlisted: nothing, as getQueueDepth reports.
        let mut delisted = hub.clone();
        delisted.insert("t1_listed".to_string(), uint(0));
        assert_eq!(pair_balances(&delisted), [BigInt::zero(), BigInt::zero()]);
        assert_eq!(balance_bytes(&BigInt::zero()), vec![0]);
    }

    #[test]
    fn test_an_unreviewed_implementation_or_a_store_pause_marks_every_pair_paused() {
        let reviewed = addr(REVIEWED);
        let tokens = [addr(USDC), addr(USDS)];
        let at = |implementation: &[u8], paused: bool| {
            let mut slots = HashMap::new();
            for token in &tokens {
                let mut listed = [0u8; 32];
                listed[0] = 1;
                slots.insert(slots::asset_config(token), listed);
            }
            slots.insert(slots::IMPLEMENTATION, slots::address_word(implementation));
            if paused {
                slots.insert(slots::PAUSABLE, slots::uint_word(1));
            }
            pair_attributes(
                &Recorded { slots, rounds: HashMap::new() },
                &tokens,
                std::slice::from_ref(&reviewed),
            )
        };
        let normal = at(&reviewed, false);
        assert_eq!(normal["impl_reviewed"], vec![1]);
        assert!(!normal.contains_key("paused"));

        let upgraded = at(&addr(USDG), false);
        assert_eq!(upgraded["impl_reviewed"], vec![0]);
        assert_eq!(upgraded["paused"], vec![1]);

        let paused = at(&reviewed, true);
        assert_eq!(paused["store_paused"], vec![1]);
        assert_eq!(paused["paused"], vec![1]);

        // Unpausing deletes the attribute, as Tycho's pause model asks.
        let changes = attribute_changes(&paused, &normal);
        let unpause = changes
            .iter()
            .find(|a| a.name == "paused")
            .unwrap();
        assert_eq!(unpause.change, i32::from(ChangeType::Deletion));
    }

    #[test]
    fn test_feed_round_words_map_to_their_attributes() {
        // Every recorded round has answeredInRound == roundId, so tell them apart here.
        let usdg_feed = addr(USDG_FEED);
        let mut config0 = [0u8; 32];
        slots::ASSET_LISTED.set(&mut config0, 1);
        slots::ASSET_PRICE_FEED.set_bytes(&mut config0, &usdg_feed);
        slots::ASSET_SCALING.set(&mut config0, 1);
        let mut slots = HashMap::new();
        slots.insert(slots::asset_config(&addr(USDG)), config0);
        let words: Vec<u8> = [1u64, 2, 3, 4, 5, 6]
            .iter()
            .flat_map(|w| slots::uint_word(*w))
            .collect();
        let rounds = HashMap::from([(usdg_feed, words)]);
        let attributes = pair_attributes(
            &Recorded { slots, rounds },
            &[addr(USDC), addr(USDG)],
            &[addr(REVIEWED)],
        );
        for (name, value) in [
            ("t1_feed_round_id", 1u8),
            ("t1_feed_answer", 2),
            ("t1_feed_updated_at", 4),
            ("t1_feed_answered_in_round", 5),
            ("t1_feed_decimals", 6),
        ] {
            assert_eq!(attributes[name], vec![value], "{name}");
        }
    }

    #[test]
    fn test_a_new_pair_emits_every_attribute_and_both_balances() {
        let created = emitted(None, &usdc_reserve_pair(10)).unwrap();
        // The zero balance included.
        let balances: Vec<_> = created
            .balance_changes
            .iter()
            .map(|b| (b.token.clone(), b.balance.clone()))
            .sorted()
            .collect();
        assert_eq!(balances, vec![(addr(USDC), vec![10]), (addr(USDS), vec![0])]);
        let after = usdc_reserve_pair(10);
        let attributes = &created.entity_changes[0].attributes;
        let names: Vec<_> = attributes
            .iter()
            .map(|a| a.name.clone())
            .sorted()
            .collect();
        let expected: Vec<_> = after
            .keys()
            .cloned()
            .chain(["balance_owner".to_string()])
            .sorted()
            .collect();
        assert_eq!(names, expected);
        let owner = attributes
            .iter()
            .find(|a| a.name == "balance_owner")
            .unwrap();
        assert_eq!(owner.value, addr(STORE));
        assert!(attributes
            .iter()
            .all(|a| a.change == i32::from(ChangeType::Creation)));
    }

    #[test]
    fn test_an_existing_pair_emits_only_what_changed() {
        assert!(emitted(Some(&usdc_reserve_pair(10)), &usdc_reserve_pair(10)).is_none());
        let moved = emitted(Some(&usdc_reserve_pair(10)), &usdc_reserve_pair(12)).unwrap();
        let balances: Vec<_> = moved
            .balance_changes
            .iter()
            .map(|b| (b.token.clone(), b.balance.clone()))
            .collect();
        assert_eq!(balances, vec![(addr(USDC), vec![12])]);
        let names: Vec<_> = moved.entity_changes[0]
            .attributes
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, vec!["t0_reserve"]);
    }

    #[test]
    fn test_a_pause_starting_or_stopping_goes_through_the_pause_state() {
        let paused = || {
            let mut pair = usdc_reserve_pair(10);
            pair.insert("paused".to_string(), vec![1]);
            pair
        };
        let pause_change = |changes: TransactionChanges| {
            changes.entity_changes[0]
                .attributes
                .iter()
                .find(|a| a.name == "paused")
                .map(|a| (a.value.clone(), a.change))
        };
        let creation = i32::from(ChangeType::Creation);
        let deletion = i32::from(ChangeType::Deletion);
        let pausing = emitted(Some(&usdc_reserve_pair(10)), &paused()).unwrap();
        assert_eq!(pause_change(pausing), Some((vec![1], creation)));
        let unpausing = emitted(Some(&paused()), &usdc_reserve_pair(10)).unwrap();
        assert_eq!(pause_change(unpausing), Some((vec![0], deletion)));
        // Staying paused emits nothing.
        assert!(emitted(Some(&paused()), &paused()).is_none());
        // A pair created paused starts paused; one created trading emits no `paused`.
        let created_paused = emitted(None, &paused()).unwrap();
        assert_eq!(pause_change(created_paused), Some((vec![1], creation)));
        let created = emitted(None, &usdc_reserve_pair(10)).unwrap();
        assert_eq!(pause_change(created), None);
    }
}
