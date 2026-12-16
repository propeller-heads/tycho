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

#[cfg(test)]
mod tests {
    use super::*;

    fn transfer_log(token: Address, from: Address, to: Address, value: u64) -> Log {
        let topic = keccak256("Transfer(address,address,uint256)");
        Log {
            inner: alloy::primitives::Log {
                address: token,
                data: alloy::primitives::LogData::new_unchecked(
                    vec![topic, from.into_word(), to.into_word()],
                    U256::from(value)
                        .to_be_bytes::<32>()
                        .to_vec()
                        .into(),
                ),
            },
            ..Default::default()
        }
    }

    #[test]
    fn sum_of_transfers_sums_the_events_to_the_receiver() {
        let (token, from, to) =
            (Address::repeat_byte(1), Address::repeat_byte(2), Address::repeat_byte(3));
        let elsewhere = Address::repeat_byte(4);
        let logs = [
            transfer_log(token, from, to, 70),
            transfer_log(token, from, elsewhere, 5),
            transfer_log(token, from, to, 20),
            transfer_log(elsewhere, from, to, 1000),
        ];
        assert_eq!(sum_of_transfers(token, from, to, &logs), Some(U256::from(90)));
    }

    #[test]
    fn sum_of_transfers_tells_no_event_apart_from_nothing_received() {
        let (token, from, to) =
            (Address::repeat_byte(1), Address::repeat_byte(2), Address::repeat_byte(3));
        assert_eq!(sum_of_transfers(token, from, to, &[]), None);
        let elsewhere = [transfer_log(token, from, Address::repeat_byte(4), 5)];
        assert_eq!(sum_of_transfers(token, from, to, &elsewhere), Some(U256::ZERO));
    }

    #[test]
    fn mapping_entries_follow_the_solidity_layout() {
        // `balanceOf[0x...01]` in a mapping at slot 0, as `cast index address 0x...01 0`.
        assert_eq!(
            mapping_entry(Address::with_last_byte(1), B256::ZERO),
            alloy::primitives::b256!(
                "ada5013122d395ba3c54772283fb069b10426056ef8ca54750cb9bb552a59e7d"
            )
        );
    }

    #[test]
    fn reads_revert_data_from_the_error_field() {
        let data = Revert { reason: "Trading not open".to_string() }.abi_encode();
        let result = SimCall {
            error: Some(SimCallError {
                message: "execution reverted: Trading not open".to_string(),
                data: Some(Bytes::from(data)),
            }),
            ..Default::default()
        };
        assert_eq!(result.revert_reason(), "Trading not open");
        let out_of_gas = SimCall {
            error: Some(SimCallError { message: "out of gas".to_string(), data: None }),
            ..Default::default()
        };
        assert_eq!(out_of_gas.revert_reason(), "out of gas");
    }
}
