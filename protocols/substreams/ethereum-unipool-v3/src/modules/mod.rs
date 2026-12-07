#[path = "1_map_pairs_created.rs"]
pub mod map_pairs_created;

#[path = "1_map_upgrades.rs"]
pub mod map_upgrades;

#[path = "2_store_pairs.rs"]
pub mod store_pairs;

#[path = "2_store_implementation.rs"]
pub mod store_implementation;

#[path = "3_map_pair_txs.rs"]
pub mod map_pair_txs;

#[path = "3_map_balance_deltas.rs"]
pub mod map_balance_deltas;

#[path = "4_store_pair_slots.rs"]
pub mod store_pair_slots;

#[path = "4_store_balances.rs"]
pub mod store_balances;

#[path = "5_map_protocol_changes.rs"]
pub mod map_protocol_changes;

/// The store key of a pair, by address.
pub fn pair_key(address: &[u8]) -> String {
    format!("pair:{}", hex::encode(address))
}

/// The store key of the pair at a position of the factory's list.
pub fn index_key(index: u64) -> String {
    format!("index:{index}")
}

/// The store key of a token of some pair, by address.
pub fn token_key(address: &[u8]) -> String {
    format!("token:{}", hex::encode(address))
}

/// A component id: the pair's address, `0x`-prefixed lowercase hex.
pub fn component_id(address: &[u8]) -> String {
    format!("0x{}", hex::encode(address))
}

/// The store key of one pair slot.
pub fn slot_key(pair: &[u8], slot: &[u8]) -> String {
    format!("{}{}", hex::encode(pair), hex::encode(slot))
}

/// The store key of the marker that a naming event of the pair named `tick` (`store_pair_slots`).
pub fn named_key(pair: &[u8], tick: i32) -> String {
    format!("{}:t{tick}", hex::encode(pair))
}

/// The store key of the owner of one pair slot, one of a named tick's own (`owners.rs`).
pub fn owner_key(pair: &[u8], slot: &[u8]) -> String {
    format!("{}:o{}", hex::encode(pair), hex::encode(slot))
}
