//! Decodes and encodes EVM data: call results, revert reasons, words, storage slots and event
//! logs.

use std::collections::BTreeMap;

use alloy::{
    primitives::{keccak256, Address, Bytes, B256, U256, U64},
    rpc::types::{state::StateOverride, Log},
    sol_types::{Panic, Revert, SolError},
};
use serde::Deserialize;

/// Human-readable revert reason from revert `data`; `message` is the node's error text, used
/// only when there is no data.
pub fn revert_reason(data: &[u8], message: Option<&str>) -> String {
    if data.is_empty() {
        return match message {
            Some(m) if !m.contains("execution reverted") => m.to_string(),
            Some(_) | None => "reverted without a reason".to_string(),
        };
    }
    if let Ok(revert) = Revert::abi_decode(data) {
        return revert.reason;
    }
    if let Ok(panic) = Panic::abi_decode(data) {
        return format!("panic {:#x}", panic.code);
    }
    format!("custom error {}", Bytes::copy_from_slice(&data[..data.len().min(4)]))
}

/// Interprets up to the first 32 bytes as a big-endian uint256; shorter data reads as zero.
pub fn first_word(data: &[u8]) -> U256 {
    data.get(..32)
        .map(U256::from_be_slice)
        .unwrap_or_default()
}

/// Storage slot of `key`'s entry in the Solidity mapping at `slot`.
pub fn mapping_entry(key: Address, slot: B256) -> B256 {
    keccak256([key.into_word().as_slice(), slot.as_slice()].concat())
}

/// `Swap` events of Uniswap V2 and V3 style pools.
pub fn swap_topics() -> [B256; 2] {
    [
        keccak256("Swap(address,uint256,uint256,uint256,uint256,address)"),
        keccak256("Swap(address,address,int256,int256,uint160,uint128,int24)"),
    ]
}

/// Sum of `token`'s `Transfer` events from `from` to `to` in `logs`; `None` when the token
/// logged no standard `Transfer` from `from` at all, as older tokens without indexed event
/// parameters do.
pub fn sum_of_transfers(token: Address, from: Address, to: Address, logs: &[Log]) -> Option<U256> {
    let topic = keccak256("Transfer(address,address,uint256)");
    let mut total = None;
    for log in logs {
        let topics = log.topics();
        let from_sender = log.address() == token &&
            topics.len() == 3 &&
            topics[0] == topic &&
            Address::from_word(topics[1]) == from;
        if !from_sender {
            continue;
        }
        let sum = total.get_or_insert(U256::ZERO);
        if Address::from_word(topics[2]) == to {
            *sum = sum.saturating_add(first_word(log.data().data.as_ref()));
        }
    }
    total
}

/// Storage slots and their values, by contract.
pub type StorageByAddress = BTreeMap<Address, BTreeMap<B256, B256>>;

/// Adds the slots of `storage` to the state differences in `state`.
pub fn add_storage_overrides(state: &mut StateOverride, storage: &StorageByAddress) {
    for (address, slots) in storage {
        let diff = state
            .entry(*address)
            .or_default()
            .state_diff
            .get_or_insert_with(Default::default);
        diff.extend(
            slots
                .iter()
                .map(|(slot, value)| (*slot, *value)),
        );
    }
}

/// One call's result from `eth_simulateV1`. Kept separate from alloy's type because providers
/// put revert data in `error.data`, which alloy's type drops.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimCall {
    pub return_data: Bytes,
    #[serde(default)]
    pub logs: Vec<Log>,
    pub status: U64,
    #[serde(default)]
    pub error: Option<SimCallError>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SimCallError {
    pub message: String,
    #[serde(default)]
    pub data: Option<Bytes>,
}

impl SimCall {
    pub fn succeeded(&self) -> bool {
        !self.status.is_zero()
    }

    /// The revert reason, from `error.data` or `returnData`, whichever carries it.
    pub fn revert_reason(&self) -> String {
        let data = match &self.error {
            Some(SimCallError { data: Some(data), .. }) if self.return_data.is_empty() => data,
            Some(_) | None => &self.return_data,
        };
        let message = self
            .error
            .as_ref()
            .map(|e| e.message.as_str());
        revert_reason(data, message)
    }
}
