//! Reads each pool's state with `eth_call`, where the indexer cannot trace the resolver.
//!
//! On a block that can change a pool, every pool gets three attributes, read at the end of the
//! block:
//! - `pool_reserves_adjusted`: the resolver's raw `getPoolReservesAdjusted` answer;
//! - `block_timestamp`: the block's timestamp, as an eight-byte big-endian `u64`;
//! - `liquidity_storage`: the storage words Liquidity's swap checks read for the pool, as 84-byte
//!   records of account (20 bytes), slot (32, big-endian) and value (32, big-endian).
use std::{collections::HashMap, num::NonZeroU64};

use anyhow::{anyhow, Result};
use itertools::Itertools;
use prost::Message;
use serde::{Deserialize, Serialize};
use substreams::{
    hex,
    store::{StoreGet, StoreGetRaw},
};
use substreams_ethereum::{pb::eth, rpc::RpcBatch};
use substreams_helper::hex::Hexable;
use tiny_keccak::{Hasher, Keccak};
use tycho_substreams::prelude::*;

use crate::abi::{dex_implementation, multicall3, reserves_resolver};

/// When `map_protocol_changes` reads each pool's state.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResolverCalls {
    /// First block to read on. Earlier blocks emit no pool state.
    pub start_block: u64,
    /// Reads every pool on blocks that are a multiple of this, besides blocks that change
    /// Liquidity or a pool: center price oracles change without either.
    pub refresh_blocks: NonZeroU64,
}

impl ResolverCalls {
    /// Whether `block` can change a pool's state: it writes storage of Liquidity or of a pool,
    /// initializes a pool, or is a periodic refresh.
    pub fn reads_on(
        &self,
        block: &eth::v2::Block,
        initializes_pools: bool,
        is_tracked: impl Fn(&[u8]) -> bool,
    ) -> bool {
        block.number >= self.start_block &&
            (block
                .number
                .is_multiple_of(self.refresh_blocks.get()) ||
                initializes_pools ||
                changes_storage_of(block, is_tracked))
    }
}

/// Whether `address` is Liquidity, at `liquidity`, or a pool `is_pool` holds: pool ids are their
/// dex address as `0x`-prefixed lowercase hex.
pub fn is_tracked(address: &[u8], liquidity: &[u8], is_pool: impl Fn(&str) -> bool) -> bool {
    address == liquidity || is_pool(&address.to_vec().to_hex())
}

/// Multicall3, at the same address on every chain it is deployed on.
const MULTICALL3: [u8; 20] = hex!("cA11bde05977b3631167028862bE2a173976CA11");
/// Liquidity's key for native ETH.
const LIQUIDITY_NATIVE_KEY: [u8; 20] = hex!("EeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE");
/// Liquidity's mapping slots of `_exchangePricesAndConfig`, `_totalAmounts` and `_configs2`,
/// keyed by token.
const TOKEN_MAPPING_SLOTS: [u8; 3] = [5, 7, 11];
/// Liquidity's mapping slots of `_userSupplyData` and `_userBorrowData`, keyed by user, then
/// token.
const USER_MAPPING_SLOTS: [u8; 2] = [8, 9];
/// The dex's `dexVariables` and `dexVariables2` slots.
const DEX_SLOTS: [u8; 2] = [0, 1];

/// Length of a `liquidity_storage` record: account, slot and value.
const STORAGE_RECORD_LEN: usize = 20 + 32 + 32;

/// A storage word: account and slot.
type StorageKey = ([u8; 20], [u8; 32]);

/// The storage words Liquidity's swap checks read for `dex`: its own `dexVariables` and
/// `dexVariables2`, and for each of `tokens` (Tycho's addresses, native ETH as zero) Liquidity's
/// price, totals and `_configs2` words and the dex's supply and borrow words.
fn pool_storage_keys(
    liquidity: [u8; 20],
    dex: [u8; 20],
    tokens: &[Vec<u8>],
) -> Result<Vec<StorageKey>> {
    let mut keys = Vec::with_capacity(DEX_SLOTS.len() + tokens.len() * 5);
    for slot in DEX_SLOTS {
        keys.push((dex, uint_slot(slot)));
    }
    for token in tokens {
        let token: [u8; 20] = token
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!("token 0x{} is not an address", hex::encode(token)))?;
        let token = if token == [0; 20] { LIQUIDITY_NATIVE_KEY } else { token };
        for slot in TOKEN_MAPPING_SLOTS {
            keys.push((liquidity, mapping_slot(&token, uint_slot(slot))));
        }
        for slot in USER_MAPPING_SLOTS {
            keys.push((liquidity, mapping_slot(&token, mapping_slot(&dex, uint_slot(slot)))));
        }
    }
    Ok(keys)
}

fn uint_slot(slot: u8) -> [u8; 32] {
    let mut word = [0; 32];
    word[31] = slot;
    word
}

/// The slot of `key`'s entry in a Solidity mapping at `base`.
fn mapping_slot(key: &[u8; 20], base: [u8; 32]) -> [u8; 32] {
    let mut hasher = Keccak::v256();
    hasher.update(&[0; 12]);
    hasher.update(key);
    hasher.update(&base);
    let mut slot = [0; 32];
    hasher.finalize(&mut slot);
    slot
}

/// Whether a call in `block` that was not reverted wrote storage of an address `tracked` accepts.
fn changes_storage_of(block: &eth::v2::Block, tracked: impl Fn(&[u8]) -> bool) -> bool {
    block
        .transactions()
        .flat_map(|tx| tx.calls.iter())
        .filter(|call| !call.state_reverted)
        .flat_map(|call| call.storage_changes.iter())
        .any(|change| tracked(&change.address))
}

/// A pool to read: its id, dex address and storage words.
pub struct PoolRead {
    id: String,
    dex: [u8; 20],
    storage: Vec<StorageKey>,
}

impl PoolRead {
    /// The initialized pool `id` (its dex address), as `component_store` holds it, with the
    /// Liquidity contract at `liquidity`.
    pub fn from_store(
        id: &str,
        component_store: &StoreGetRaw,
        liquidity: [u8; 20],
    ) -> Result<Self> {
        let component = component_store
            .get_last(id)
            .map(|raw| ProtocolComponent::decode(raw.as_slice()))
            .transpose()?
            .ok_or_else(|| anyhow!("pool {id} is initialized but not stored"))?;
        let dex: [u8; 20] = hex::decode(id.trim_start_matches("0x"))?
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!("pool id {id} is not an address"))?;
        let storage = pool_storage_keys(liquidity, dex, &component.tokens)?;
        Ok(Self { id: id.to_string(), dex, storage })
    }
}

/// Reads each of `reads` through `resolver` at the end of `block` and emits its state on the
/// block's last transaction (see the module docs).
///
/// A pool whose resolver call reverts is left out and keeps the state it last had.
pub fn emit_pool_states(
    block: &eth::v2::Block,
    resolver: &[u8],
    reads: &[PoolRead],
    transaction_changes: &mut HashMap<u64, TransactionChangesBuilder>,
) -> Result<()> {
    let Some(tx) = block.transactions().last() else {
        return Ok(());
    };
    let words = read_storage(block, reads)?;

    let mut batch = RpcBatch::new();
    for read in reads {
        batch = batch.add(
            reserves_resolver::functions::GetPoolReservesAdjusted { pool: read.dex.to_vec() },
            resolver.to_vec(),
        );
    }
    let responses = batch
        .execute()
        .map_err(|e| anyhow!("resolver calls at block {}: {e}", block.number))?
        .responses;
    if responses.len() != reads.len() {
        return Err(anyhow!(
            "resolver calls at block {} answered {} of {} pools",
            block.number,
            responses.len(),
            reads.len()
        ));
    }

    let timestamp = block
        .timestamp_seconds()
        .to_be_bytes()
        .to_vec();
    let builder = transaction_changes
        .entry(tx.index as u64)
        .or_insert_with(|| TransactionChangesBuilder::new(&tx.into()));
    for (read, response) in reads.iter().zip(responses) {
        if response.failed {
            substreams::log::info!(
                "resolver call reverted for pool {} at block {}",
                read.id,
                block.number
            );
            continue;
        }
        let mut storage = Vec::with_capacity(read.storage.len() * STORAGE_RECORD_LEN);
        for key in &read.storage {
            storage.extend_from_slice(&key.0);
            storage.extend_from_slice(&key.1);
            storage.extend_from_slice(&words[key]);
        }
        builder.add_entity_change(&EntityChanges {
            component_id: read.id.clone(),
            attributes: vec![
                update("pool_reserves_adjusted", response.raw),
                update("block_timestamp", timestamp.clone()),
                update("liquidity_storage", storage),
            ],
        });
    }
    Ok(())
}

fn update(name: &str, value: Vec<u8>) -> Attribute {
    Attribute { name: name.to_string(), value, change: ChangeType::Update.into() }
}

/// Reads every storage word of `reads` in one Multicall3 call, through each account's
/// `readFromStorage`.
fn read_storage(
    block: &eth::v2::Block,
    reads: &[PoolRead],
) -> Result<HashMap<StorageKey, [u8; 32]>> {
    let keys: Vec<StorageKey> = reads
        .iter()
        .flat_map(|read| read.storage.iter().copied())
        .unique()
        .collect();
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let calls = keys
        .iter()
        .map(|(account, slot)| {
            let data = dex_implementation::functions::ReadFromStorage { slot: *slot }.encode();
            (account.to_vec(), false, data)
        })
        .collect();
    let response = RpcBatch::new()
        .add(multicall3::functions::Aggregate3 { calls }, MULTICALL3.to_vec())
        .execute()
        .map_err(|e| anyhow!("storage reads at block {}: {e}", block.number))?
        .responses
        .pop()
        .ok_or_else(|| anyhow!("storage reads at block {} got no answer", block.number))?;
    if response.failed {
        return Err(anyhow!("storage reads reverted at block {}", block.number));
    }
    let answers = multicall3::functions::Aggregate3::output(&response.raw)
        .map_err(|e| anyhow!("storage reads at block {}: {e}", block.number))?;
    if answers.len() != keys.len() {
        return Err(anyhow!(
            "storage reads at block {} answered {} of {} words",
            block.number,
            answers.len(),
            keys.len()
        ));
    }
    let mut words = HashMap::with_capacity(keys.len());
    for (key, (_, data)) in keys.into_iter().zip(answers) {
        let word: [u8; 32] = data
            .as_slice()
            .try_into()
            .map_err(|_| {
                anyhow!(
                    "readFromStorage of slot 0x{} on 0x{} answered {} bytes at block {}",
                    hex::encode(key.1),
                    hex::encode(key.0),
                    data.len(),
                    block.number
                )
            })?;
        words.insert(key, word);
    }
    Ok(words)
}

#[cfg(test)]
mod test {
    use super::*;

    fn block_writing(address: [u8; 20], reverted: bool) -> eth::v2::Block {
        eth::v2::Block {
            number: 10,
            transaction_traces: vec![eth::v2::TransactionTrace {
                status: eth::v2::TransactionTraceStatus::Succeeded as i32,
                calls: vec![eth::v2::Call {
                    state_reverted: reverted,
                    storage_changes: vec![eth::v2::StorageChange {
                        address: address.to_vec(),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn calls(start_block: u64) -> ResolverCalls {
        ResolverCalls { start_block, refresh_blocks: NonZeroU64::new(240).unwrap() }
    }

    #[test]
    fn tracks_liquidity_and_the_pools_the_store_holds() {
        let liquidity = [1; 20];
        let dex = [0xab; 20];
        // Pool ids as `map_dex_deployed` builds them.
        let pools = [dex.to_vec().to_hex()];
        let is_pool = |id: &str| pools.iter().any(|pool| pool == id);

        assert!(is_tracked(&dex, &liquidity, is_pool));
        assert!(is_tracked(&liquidity, &liquidity, is_pool));
        assert!(!is_tracked(&[2; 20], &liquidity, is_pool));
    }

    #[test]
    fn refuses_unknown_and_zero_parameters() {
        let parse = serde_qs::from_str::<ResolverCalls>;

        assert!(parse("start_block=1&refresh_blocks=240").is_ok());
        assert!(parse("start_block=1&refresh_blocks=240&refresh_block=1").is_err());
        assert!(parse("start_block=1&refresh_blocks=0").is_err());
    }

    #[test]
    fn reads_on_a_block_writing_a_tracked_address() {
        let block = block_writing([7; 20], false);

        assert!(calls(0).reads_on(&block, false, |address| address == [7; 20]));
        assert!(!calls(0).reads_on(&block, false, |address| address == [8; 20]));
    }

    #[test]
    fn ignores_writes_of_reverted_calls() {
        let block = block_writing([7; 20], true);

        assert!(!calls(0).reads_on(&block, false, |address| address == [7; 20]));
    }

    #[test]
    fn reads_on_pool_initialization_and_refresh_blocks() {
        let mut block = block_writing([7; 20], true);
        assert!(calls(0).reads_on(&block, true, |_| false));

        block.number = 480;
        assert!(calls(0).reads_on(&block, false, |_| false));
    }

    #[test]
    fn reads_nothing_before_the_start_block() {
        let block = block_writing([7; 20], false);

        assert!(!calls(11).reads_on(&block, true, |_| true));
    }

    /// The slots of the WBTC/cbBTC dex 0x3c0441b42195f4ad6aa9a0978e06096ea616cda7, as
    /// `cast index` gives them (the simulation's `test_read_liquidity_state` reads the same).
    #[test]
    fn pool_storage_keys_match_the_contract_layout() {
        let liquidity = hex!("52aa899454998be5b000ad077a46bbe360f4e497");
        let dex = hex!("3c0441b42195f4ad6aa9a0978e06096ea616cda7");
        let wbtc = hex!("2260FAC5E5542a773Aa44fBCfeDf7C193bc2C599").to_vec();
        let cbbtc = hex!("cbB7C0000aB88B473b1f5aFd9ef808440eed33Bf").to_vec();

        let keys = pool_storage_keys(liquidity, dex, &[wbtc, cbbtc]).unwrap();

        let accounts: Vec<[u8; 20]> = keys
            .iter()
            .map(|(account, _)| *account)
            .collect();
        let slots: Vec<String> = keys
            .iter()
            .map(|(_, slot)| hex::encode(slot))
            .collect();
        assert_eq!(accounts[..2], [dex, dex]);
        assert!(accounts[2..]
            .iter()
            .all(|account| *account == liquidity));
        assert_eq!(
            slots,
            [
                "0000000000000000000000000000000000000000000000000000000000000000",
                "0000000000000000000000000000000000000000000000000000000000000001",
                "2f97bae778107453c9fa4e71a644cd0a05ed4723a03b3b8af2d1b088c870a29b",
                "3f9b8dcb97128ce409f77600de29c63fea2c77a8987811b1205b1130b823c51f",
                "41e46d0d786119b6332a6c3930e0a75af8e85d5f44b9dd87b484c015aefc2df5",
                "4c963a24781ecdad234172093d5c3d8a0ba79cc48b1dce73a4388d3c1649b434",
                "ad02a2f803082225a74699195cb769dc66ddce79989e567137f644cf4a7e374c",
                "65712334a6cd5c4420e4fbfbf777a12bad4b6cb599c88eddb329888a71aba446",
                "b53c69e074591432553dc13a2ab9109fdfcaa2f89f04c66644fce0fd7bfeae8a",
                "3392adfe4245ab1b5a1b8b017adc2b82f1b1ccf5511d5ae50755190d54b327f8",
                "eacf12c8b06f31be4812f6fd8acf48bea5b3e0ae28eb4be40258e3d6f086ed54",
                "16d38c208d40dfaf8afae1023288be0b11c38b99ff23628fe065d27415d21b57",
            ]
        );
    }

    #[test]
    fn pool_storage_keys_use_liquiditys_native_key() {
        let liquidity = [1; 20];
        let dex = [2; 20];

        let native = pool_storage_keys(liquidity, dex, &[vec![0; 20]]).unwrap();
        let eeee = pool_storage_keys(liquidity, dex, &[LIQUIDITY_NATIVE_KEY.to_vec()]).unwrap();

        assert_eq!(native, eeee);
    }

    #[test]
    fn pool_storage_keys_refuse_a_malformed_token() {
        let error = pool_storage_keys([1; 20], [2; 20], &[vec![0; 19]]).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("is not an address"),
            "{error}"
        );
    }
}
