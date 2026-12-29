//! What every module of this package shares about `DualYieldHook`.
//!
//! A `DualYieldHook` pool keeps its liquidity outside the pool manager. Each pool has a
//! `DualYieldPoolVault` clone holding a table of buckets (`tickLower`, `tickUpper`, `L`). The hook
//! adds every bucket a swap reaches in `beforeSwap` and removes it in `afterSwap`, so the pool
//! manager's own ticks and liquidity are zero between transactions (or hold positions the hook
//! deferred, which the bucket table already includes). This package therefore derives the pool's
//! ticks, in-range liquidity and balances from the bucket table and the pool price, and ignores the
//! pool manager's `ModifyLiquidity` events for these pools.
//!
//! Solidity references are the verified sources of `DualYieldHook`
//! (`0x8BE8c1eE2a0A401e89d681c4Db05DA60e49F2BAC`) and `DualYieldPoolVault` (implementation
//! `0xEeDe316103821b616758757Eb907dB0e41011E3B`) on BscScan. Neither is upgradeable: the hook has
//! no proxy, and every pool vault is an EIP-1167 clone of the implementation, which the hook holds
//! as an immutable.
use std::collections::BTreeMap;

use anyhow::anyhow;
use base_pancakeswap_infinity_cl::{
    abi::cl_pool_manager::events::{Initialize, Swap},
    modules::uni_math::calculate_token_amounts,
};
use num_bigint::BigInt;
use pancakeswap_infinity_substreams::params::decode_address;
use serde::Deserialize;
use substreams::store::StoreGet;
use substreams_ethereum::{
    pb::eth::v2::{self as eth, Log},
    Event,
};
use substreams_helper::hex::Hexable;

/// `keccak256("PoolRegistered(bytes32,address)")`: `event PoolRegistered(PoolId indexed poolId,
/// address indexed poolVault)`, emitted by `registerPool` after it initializes the pool.
pub(crate) const POOL_REGISTERED: [u8; 32] = [
    0x94, 0x6e, 0x67, 0xea, 0xf3, 0x97, 0x72, 0x14, 0x64, 0xcb, 0x56, 0xb8, 0xb0, 0xac, 0x3a, 0x23,
    0x14, 0x89, 0x9a, 0x24, 0x48, 0x44, 0xb0, 0xbc, 0xd6, 0xd2, 0x29, 0xda, 0xec, 0xde, 0x17, 0x21,
];

/// Hook slot 3 packs `globalInflowPaused` (byte offset 0) and `globalOutflowPaused` (offset 1).
pub(crate) const HOOK_PAUSE_SLOT: [u8; 32] = slot(3);
/// Pool vault slot 5 packs `inflowPaused` at byte offset 0, then `outflowPaused`,
/// `protocolFeeShareBps`, `cooldownBlocks`, `yieldMoveGas` and `yieldVault0`.
pub(crate) const VAULT_PAUSE_SLOT: [u8; 32] = slot(5);
/// Pool vault slot 9 is `BucketConfig[] _buckets`: the length here, element `i` at
/// `keccak256(9) + i`. A `BucketConfig` packs into one slot.
pub(crate) const BUCKETS_LENGTH_SLOT: [u8; 32] = slot(9);
/// `keccak256(uint256(9))`, the slot of bucket 0.
pub(crate) const BUCKETS_BASE_SLOT: [u8; 32] = [
    0x6e, 0x15, 0x40, 0x17, 0x1b, 0x6c, 0x0c, 0x96, 0x0b, 0x71, 0xa7, 0x02, 0x0d, 0x9f, 0x60, 0x07,
    0x7f, 0x6a, 0xf9, 0x31, 0xa8, 0xbb, 0xf5, 0x90, 0xda, 0x02, 0x23, 0xda, 0xcf, 0x75, 0xc7, 0xaf,
];
/// `BucketMath.MAX_BUCKETS`: no table the vault stores is longer.
pub(crate) const MAX_BUCKETS: u8 = 48;

const fn slot(index: u8) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[31] = index;
    out
}

/// The manifest params of every module, hex addresses without `0x`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDeployment {
    pool_manager: String,
    vault: String,
    hook: String,
}

/// The contracts a `DualYieldHook` deployment consists of.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HookDeployment {
    /// The `CLPoolManager`, the emitter of `Initialize`, `Swap` and `ProtocolFeeUpdated`.
    pub(crate) pool_manager: [u8; 20],
    /// The Infinity `Vault`, `balance_owner` of every CL component.
    pub(crate) vault: [u8; 20],
    /// The `DualYieldHook`.
    pub(crate) hook: [u8; 20],
}

impl HookDeployment {
    /// Parses `pool_manager=<hex>&vault=<hex>&hook=<hex>`. Every error names `module`, the
    /// handler the string was passed to.
    pub(crate) fn parse(module: &str, params: &str) -> Result<Self, anyhow::Error> {
        let invalid = |err: anyhow::Error| anyhow!("Invalid {module} params {params:?}: {err}");
        let raw: RawDeployment = serde_qs::from_str(params).map_err(|err| invalid(anyhow!(err)))?;
        Ok(Self {
            pool_manager: decode_address("pool_manager", &raw.pool_manager).map_err(invalid)?,
            vault: decode_address("vault", &raw.vault).map_err(invalid)?,
            hook: decode_address("hook", &raw.hook).map_err(invalid)?,
        })
    }
}

/// Key of `store_dual_yield_pools` marking a registered pool; its value is the pool vault.
pub(crate) fn pool_key(pool_id: &str) -> String {
    format!("pool:{pool_id}")
}

/// Key of `store_dual_yield_pools` holding the id of the pool a pool vault serves.
pub(crate) fn vault_key(vault: &[u8]) -> String {
    format!("vault:{}", vault.to_hex())
}

/// Key of `store_dual_yield_pools` holding every registered pool id, in registration order.
pub(crate) const POOLS_KEY: &str = "pools";

/// `(pool id as 0x-hex, pool vault)` of a `PoolRegistered` log the hook emitted.
pub(crate) fn decode_pool_registered(log: &Log, hook: &[u8]) -> Option<(String, Vec<u8>)> {
    if log.address != hook || log.topics.len() != 3 || log.topics[0] != POOL_REGISTERED {
        return None;
    }
    Some((log.topics[1].to_hex(), log.topics[2][12..].to_vec()))
}

/// Key of `store_dual_yield_state` holding the pool's price, as `encode_price` writes it.
pub(crate) fn price_key(pool_id: &str) -> String {
    format!("price:{pool_id}")
}

/// Key of `store_dual_yield_state` holding `currency0` followed by `currency1`, 20 bytes each.
pub(crate) fn tokens_key(pool_id: &str) -> String {
    format!("tokens:{pool_id}")
}

/// Key of `store_dual_yield_state` holding the pool vault's `inflowPaused`, one byte.
pub(crate) fn inflow_paused_key(pool_id: &str) -> String {
    format!("inflow_paused:{pool_id}")
}

/// Key of `store_dual_yield_state` holding the storage word of `_buckets.length`.
pub(crate) fn bucket_count_key(pool_id: &str) -> String {
    format!("bucket_count:{pool_id}")
}

/// Key of `store_dual_yield_state` holding the storage word of `_buckets[index]`.
pub(crate) fn bucket_key(pool_id: &str, index: u8) -> String {
    format!("bucket:{pool_id}:{index}")
}

/// Key of `store_dual_yield_state` holding the hook's `globalInflowPaused`, one byte.
pub(crate) const GLOBAL_INFLOW_PAUSED_KEY: &str = "global_inflow_paused";

/// Which pools a state write concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scope {
    Pool(String),
    AllPools,
}

/// One write to `store_dual_yield_state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StateWrite {
    pub(crate) ordinal: u64,
    pub(crate) key: String,
    pub(crate) value: Vec<u8>,
    pub(crate) scope: Scope,
}

/// The `store_dual_yield_state` writes a transaction makes, in ordinal order.
///
/// Every writer of the tracked state runs inside a call to the hook: the pool vault's setters are
/// `onlyHook`, the hook's pause flags are set by its owner functions, and a pool's price moves
/// only in a swap, which calls `beforeSwap`. A transaction that calls the hook nowhere is skipped
/// before any store lookup. The price is read from the pool manager's `Initialize` and `Swap`
/// logs; the rest from storage writes of calls that did not revert.
pub(crate) fn tx_writes<S: StoreGet<Vec<String>>>(
    tx: &eth::TransactionTrace,
    deployment: &HookDeployment,
    pools: &S,
) -> Vec<StateWrite> {
    if tx.status != 1 ||
        !tx.calls
            .iter()
            .any(|call| call.address == deployment.hook)
    {
        return vec![];
    }

    let mut writes = vec![];
    if let Some(receipt) = tx.receipt.as_ref() {
        for log in &receipt.logs {
            writes.extend(log_writes(log, &deployment.pool_manager, pools));
        }
    }
    for call in tx
        .calls
        .iter()
        .filter(|call| !call.state_reverted)
    {
        for change in &call.storage_changes {
            writes.extend(storage_write(change, &deployment.hook, pools));
        }
    }
    // Logs and storage writes come from two lists; the store needs them in one ordinal order.
    writes.sort_by_key(|write| write.ordinal);
    writes
}

/// The pool's price after an `Initialize` or `Swap`, and its tokens from `Initialize`.
fn log_writes<S: StoreGet<Vec<String>>>(
    log: &Log,
    pool_manager: &[u8],
    pools: &S,
) -> Vec<StateWrite> {
    if log.address != pool_manager {
        return vec![];
    }
    let (pool_id, sqrt_price, tick, tokens) = if let Some(event) = Initialize::match_and_decode(log)
    {
        let mut tokens = event.currency0.clone();
        tokens.extend(&event.currency1);
        (event.id.to_vec().to_hex(), event.sqrt_price_x96, event.tick, Some(tokens))
    } else if let Some(event) = Swap::match_and_decode(log) {
        (event.id.to_vec().to_hex(), event.sqrt_price_x96, event.tick, None)
    } else {
        return vec![];
    };
    // The pool is registered later in the same transaction as its `Initialize`, so membership is
    // read at the end of the block. Pool ids are unique, so nothing earlier can match by mistake.
    if !pools.has_last(pool_key(&pool_id)) {
        return vec![];
    }

    let scope = Scope::Pool(pool_id.clone());
    let mut writes = vec![StateWrite {
        ordinal: log.ordinal,
        key: price_key(&pool_id),
        value: encode_price(&sqrt_price, &tick),
        scope: scope.clone(),
    }];
    if let Some(tokens) = tokens {
        writes.push(StateWrite {
            ordinal: log.ordinal,
            key: tokens_key(&pool_id),
            value: tokens,
            scope,
        });
    }
    writes
}

fn storage_write<S: StoreGet<Vec<String>>>(
    change: &eth::StorageChange,
    hook: &[u8],
    pools: &S,
) -> Option<StateWrite> {
    if change.address == hook {
        return (change.key == HOOK_PAUSE_SLOT).then(|| StateWrite {
            ordinal: change.ordinal,
            key: GLOBAL_INFLOW_PAUSED_KEY.to_string(),
            value: vec![low_byte(&change.new_value)],
            scope: Scope::AllPools,
        });
    }

    // Low slots such as 5 and 9 are written by many contracts. The slot is checked first, as it
    // is cheaper than the store lookup, which then drops every contract that is not a pool vault.
    let slot = VaultSlot::of(&change.key)?;
    let pool_id = pools
        .get_last(vault_key(&change.address))?
        .into_iter()
        .next()?;
    let (key, value) = match slot {
        VaultSlot::Pause => (inflow_paused_key(&pool_id), vec![low_byte(&change.new_value)]),
        VaultSlot::BucketCount => (bucket_count_key(&pool_id), change.new_value.clone()),
        VaultSlot::Bucket(index) => (bucket_key(&pool_id, index), change.new_value.clone()),
    };
    Some(StateWrite { ordinal: change.ordinal, key, value, scope: Scope::Pool(pool_id) })
}

/// The pool vault slots this package follows.
enum VaultSlot {
    Pause,
    BucketCount,
    Bucket(u8),
}

impl VaultSlot {
    fn of(key: &[u8]) -> Option<Self> {
        if key == VAULT_PAUSE_SLOT {
            Some(Self::Pause)
        } else if key == BUCKETS_LENGTH_SLOT {
            Some(Self::BucketCount)
        } else {
            bucket_index(key).map(Self::Bucket)
        }
    }
}

/// The index of the bucket stored at `key`, if `key` is one of the first `MAX_BUCKETS` element
/// slots of `_buckets`. The base slot's last byte is `0xaf`, so adding up to 47 carries nowhere.
pub(crate) fn bucket_index(key: &[u8]) -> Option<u8> {
    if key.len() != 32 || key[..31] != BUCKETS_BASE_SLOT[..31] {
        return None;
    }
    let index = key[31].checked_sub(BUCKETS_BASE_SLOT[31])?;
    (index < MAX_BUCKETS).then_some(index)
}

/// The lowest-order byte of a storage word, where Solidity packs the first variable of a slot.
fn low_byte(word: &[u8]) -> u8 {
    word.last().copied().unwrap_or(0)
}

/// `tick` (4 bytes, big-endian, signed) followed by `sqrtPriceX96` (unsigned, big-endian).
fn encode_price(
    sqrt_price: &substreams::scalar::BigInt,
    tick: &substreams::scalar::BigInt,
) -> Vec<u8> {
    let tick: i32 = tick.to_i32();
    let mut out = tick.to_be_bytes().to_vec();
    out.extend(sqrt_price.to_bytes_be().1);
    out
}

/// One entry of the bucket table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bucket {
    pub(crate) tick_lower: i32,
    pub(crate) tick_upper: i32,
    pub(crate) liquidity: u128,
}

/// Decodes a `BucketConfig` slot: `int24 tickLower` in bytes [29, 32), `int24 tickUpper` in
/// [26, 29) and `uint128 L` in [10, 26), counting from the high-order end of the word.
pub(crate) fn decode_bucket(word: &[u8]) -> Bucket {
    let mut padded = [0u8; 32];
    let len = word.len().min(32);
    padded[32 - len..].copy_from_slice(&word[word.len() - len..]);
    let int24 = |bytes: &[u8]| i32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]) << 8 >> 8;
    let mut liquidity = [0u8; 16];
    liquidity.copy_from_slice(&padded[10..26]);
    Bucket {
        tick_lower: int24(&padded[29..32]),
        tick_upper: int24(&padded[26..29]),
        liquidity: u128::from_be_bytes(liquidity),
    }
}

/// What the simulation needs of a pool, as of one ordinal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PoolView {
    pub(crate) sqrt_price: BigInt,
    pub(crate) tick: i32,
    pub(crate) paused: bool,
    pub(crate) buckets: Vec<Bucket>,
}

/// The pool as `store_dual_yield_state` holds it at `ordinal`, or the default (no liquidity,
/// not paused) before its `Initialize`.
pub(crate) fn read_pool<S: StoreGet<Vec<u8>>>(store: &S, ordinal: u64, pool_id: &str) -> PoolView {
    let Some(price) = store.get_at(ordinal, price_key(pool_id)) else {
        return PoolView::default();
    };
    let flag = |key: String| {
        store
            .get_at(ordinal, key)
            .is_some_and(|value| {
                value
                    .first()
                    .is_some_and(|byte| *byte != 0)
            })
    };
    // A pool without a bucket count has never had a bucket. The vault stores at most
    // `MAX_BUCKETS`, and writes each element in the transaction that grows the length, so a
    // longer length or a missing element means this package missed a write.
    let count = store
        .get_at(ordinal, bucket_count_key(pool_id))
        .map_or(0, |word| low_byte(&word));
    assert!(count <= MAX_BUCKETS, "pool {pool_id} has {count} buckets, more than {MAX_BUCKETS}");
    let buckets = (0..count)
        .map(|index| {
            let key = bucket_key(pool_id, index);
            let word = store
                .get_at(ordinal, &key)
                .unwrap_or_else(|| panic!("no {key} below the bucket count {count}"));
            decode_bucket(&word)
        })
        .collect();

    PoolView {
        sqrt_price: BigInt::from_bytes_be(num_bigint::Sign::Plus, &price[4..]),
        tick: i32::from_be_bytes([price[0], price[1], price[2], price[3]]),
        paused: flag(inflow_paused_key(pool_id)) || flag(GLOBAL_INFLOW_PAUSED_KEY.to_string()),
        buckets,
    }
}

impl PoolView {
    /// `ticks/{i}/net-liquidity` of the pool with every bucket added: each bucket adds `L` at
    /// its lower tick and removes it at its upper tick. A tick where the buckets cancel out is
    /// left out, as the simulation drops ticks with zero net liquidity.
    pub(crate) fn net_liquidity(&self) -> BTreeMap<i32, BigInt> {
        let mut ticks: BTreeMap<i32, BigInt> = BTreeMap::new();
        for bucket in self
            .buckets
            .iter()
            .filter(|bucket| bucket.liquidity != 0)
        {
            *ticks
                .entry(bucket.tick_lower)
                .or_default() += bucket.liquidity;
            *ticks
                .entry(bucket.tick_upper)
                .or_default() -= bucket.liquidity;
        }
        ticks.retain(|_, net| *net != BigInt::ZERO);
        ticks
    }

    /// Liquidity in range at the pool's tick, as the pool manager counts it: every bucket with
    /// `tickLower <= tick < tickUpper`.
    pub(crate) fn liquidity(&self) -> BigInt {
        self.buckets
            .iter()
            .filter(|bucket| bucket.tick_lower <= self.tick && self.tick < bucket.tick_upper)
            .map(|bucket| BigInt::from(bucket.liquidity))
            .sum()
    }

    /// Tokens the buckets hold at the pool price, each bucket rounded down as removing it would
    /// return: everything a swap to either edge of the table can pay out.
    pub(crate) fn reserves(&self) -> (BigInt, BigInt) {
        let mut reserves = (BigInt::ZERO, BigInt::ZERO);
        for bucket in self
            .buckets
            .iter()
            .filter(|bucket| bucket.liquidity != 0)
        {
            // `BucketMath.mintCost` caps a bucket at the pool's max liquidity per tick, below
            // 2^127, so the negation fits.
            let removal = -i128::try_from(bucket.liquidity).expect("bucket L is below 2^127");
            let (amount0, amount1) = calculate_token_amounts(
                self.sqrt_price.clone(),
                bucket.tick_lower,
                bucket.tick_upper,
                removal,
            )
            .unwrap_or_else(|err| panic!("bucket {bucket:?} has invalid ticks: {err}"));
            reserves.0 -= amount0;
            reserves.1 -= amount1;
        }
        reserves
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use tiny_keccak::{Hasher, Keccak};

    use super::*;
    use crate::modules::test_support::{
        bucket_word, initialize_log, price, state_store, view, FakeStore, DEPLOYMENT, HOOK,
        POOL_MANAGER, TOKEN0, TOKEN1,
    };

    fn keccak(bytes: &[u8]) -> [u8; 32] {
        let mut hasher = Keccak::v256();
        hasher.update(bytes);
        let mut out = [0u8; 32];
        hasher.finalize(&mut out);
        out
    }

    #[test]
    fn constants_are_the_hashes_they_name() {
        assert_eq!(keccak(b"PoolRegistered(bytes32,address)"), POOL_REGISTERED);
        assert_eq!(keccak(&BUCKETS_LENGTH_SLOT), BUCKETS_BASE_SLOT);
    }

    #[rstest]
    #[case::first(0, Some(0))]
    #[case::last(47, Some(47))]
    #[case::past_the_cap(48, None)]
    fn bucket_slots_cover_the_cap(#[case] offset: u8, #[case] expected: Option<u8>) {
        let mut key = BUCKETS_BASE_SLOT;
        key[31] += offset;
        assert_eq!(bucket_index(&key), expected);
    }

    #[test]
    fn other_slots_are_no_bucket() {
        assert_eq!(bucket_index(&BUCKETS_LENGTH_SLOT), None);
        let mut below = BUCKETS_BASE_SLOT;
        below[31] -= 1;
        assert_eq!(bucket_index(&below), None);
        let mut other_word = BUCKETS_BASE_SLOT;
        other_word[0] ^= 1;
        assert_eq!(bucket_index(&other_word), None);
    }

    /// The live table of the USDT/USDC pool at BSC block 140982924: `[-16, 4)` with
    /// `L = 2.14e26`, packed as the vault stores it.
    #[test]
    fn decodes_a_packed_bucket() {
        let liquidity: u128 = 214_000_000_000_000_000_000_000_000;
        let mut word = [0u8; 32];
        word[10..26].copy_from_slice(&liquidity.to_be_bytes());
        word[26..29].copy_from_slice(&4i32.to_be_bytes()[1..]);
        word[29..32].copy_from_slice(&(-16i32).to_be_bytes()[1..]);
        assert_eq!(decode_bucket(&word), Bucket { tick_lower: -16, tick_upper: 4, liquidity });
    }

    const POOL_VAULT: [u8; 20] = [0xda; 20];
    const POOL: &str = "0xaa";

    #[test]
    fn parses_the_deployment() {
        let params = format!(
            "pool_manager={}&vault={}&hook={}",
            hex::encode(POOL_MANAGER),
            hex::encode([0x23; 20]),
            hex::encode(HOOK)
        );
        assert_eq!(HookDeployment::parse("m", &params).unwrap(), DEPLOYMENT);
    }

    /// Every module's params in the manifest parse, the way each handler parses them.
    #[test]
    fn the_manifest_params_parse() {
        let manifest = include_str!("../../bsc-pancakeswap-infinity-cl-dual-yield.yaml");
        let params = &manifest[manifest
            .find("\nparams:\n")
            .expect("the manifest has params")..];
        let modules = [
            "map_dual_yield_pools_created",
            "store_dual_yield_pools",
            "store_dual_yield_state",
            "map_dual_yield_changes",
        ];
        for module in modules {
            let prefix = format!("\n  {module}: \"");
            let start = params
                .find(&prefix)
                .unwrap_or_else(|| panic!("no params for {module}")) +
                prefix.len();
            let value = &params[start..start + params[start..].find('"').unwrap()];
            let deployment = HookDeployment::parse(module, value).unwrap();
            assert_eq!(deployment.hook, hex_literal("8BE8c1eE2a0A401e89d681c4Db05DA60e49F2BAC"));
        }
    }

    fn hex_literal(address: &str) -> [u8; 20] {
        hex::decode(address)
            .unwrap()
            .try_into()
            .unwrap()
    }

    #[rstest]
    #[case::missing_hook("pool_manager=a0&vault=23", "missing field `hook`")]
    #[case::unknown_key("pool_manager=a0&vault=23&hook=8b&hooks=8b", "unknown field `hooks`")]
    #[case::short_address(
        "pool_manager=a0&vault=2323232323232323232323232323232323232323&hook=8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b",
        "expected 20 bytes, got 1"
    )]
    fn rejects_bad_params(#[case] params: &str, #[case] error: &str) {
        let err = HookDeployment::parse("store_dual_yield_state", params)
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("Invalid store_dual_yield_state params"), "{err}");
        assert!(err.contains(error), "{err}");
    }

    fn pools() -> FakeStore<Vec<String>> {
        FakeStore::with(vec![
            (&pool_key(POOL), 1, vec![POOL_VAULT.to_vec().to_hex()]),
            (&vault_key(&POOL_VAULT), 1, vec![POOL.to_string()]),
            (POOLS_KEY, 1, vec![POOL.to_string()]),
        ])
    }

    /// A write of `value` into the word's lowest byte, over an old value that differs from it.
    fn change(address: [u8; 20], key: [u8; 32], value: u8, ordinal: u64) -> eth::StorageChange {
        let mut new_value = vec![0u8; 32];
        new_value[31] = value;
        eth::StorageChange {
            address: address.to_vec(),
            key: key.to_vec(),
            old_value: vec![0xee; 32],
            new_value,
            ordinal,
        }
    }

    fn tx(calls: Vec<eth::Call>) -> eth::TransactionTrace {
        eth::TransactionTrace { status: 1, calls, ..Default::default() }
    }

    fn call(address: [u8; 20], reverted: bool, changes: Vec<eth::StorageChange>) -> eth::Call {
        eth::Call {
            address: address.to_vec(),
            state_reverted: reverted,
            storage_changes: changes,
            ..Default::default()
        }
    }

    #[test]
    fn vault_and_hook_writes_map_to_pool_state() {
        let mut bucket_slot = BUCKETS_BASE_SLOT;
        bucket_slot[31] += 2;
        let writes = tx_writes(
            &tx(vec![
                call(HOOK, false, vec![change(HOOK, HOOK_PAUSE_SLOT, 1, 4)]),
                call(
                    POOL_VAULT,
                    false,
                    vec![
                        change(POOL_VAULT, bucket_slot, 7, 3),
                        change(POOL_VAULT, VAULT_PAUSE_SLOT, 1, 2),
                        change(POOL_VAULT, BUCKETS_LENGTH_SLOT, 3, 5),
                    ],
                ),
            ]),
            &DEPLOYMENT,
            &pools(),
        );
        let word = |value: u8| {
            let mut word = vec![0u8; 32];
            word[31] = value;
            word
        };
        let write = |ordinal, key, value, scope| StateWrite { ordinal, key, value, scope };
        let pool = || Scope::Pool(POOL.to_string());
        assert_eq!(
            writes,
            vec![
                write(2, inflow_paused_key(POOL), vec![1], pool()),
                write(3, bucket_key(POOL, 2), word(7), pool()),
                write(4, GLOBAL_INFLOW_PAUSED_KEY.to_string(), vec![1], Scope::AllPools),
                write(5, bucket_count_key(POOL), word(3), pool()),
            ]
        );
    }

    #[test]
    fn writes_outside_hook_transactions_reverted_calls_and_unknown_vaults_are_skipped() {
        let vault_write = change(POOL_VAULT, VAULT_PAUSE_SLOT, 1, 2);
        // No call to the hook: nothing is read.
        assert!(tx_writes(
            &tx(vec![call(POOL_VAULT, false, vec![vault_write.clone()])]),
            &DEPLOYMENT,
            &pools()
        )
        .is_empty());
        // A reverted call's writes never happened.
        assert!(tx_writes(
            &tx(vec![call(HOOK, true, vec![]), call(POOL_VAULT, true, vec![vault_write])]),
            &DEPLOYMENT,
            &pools()
        )
        .is_empty());
        // Slot 5 of a contract that is no pool vault.
        assert!(tx_writes(
            &tx(vec![call(HOOK, false, vec![change([0x77; 20], VAULT_PAUSE_SLOT, 1, 2)])]),
            &DEPLOYMENT,
            &pools()
        )
        .is_empty());
    }

    fn state(writes: Vec<(String, u64, Vec<u8>)>) -> FakeStore<Vec<u8>> {
        state_store(&writes)
    }

    #[test]
    fn a_pool_reads_as_empty_before_its_initialize() {
        let store = state(vec![(price_key(POOL), 10, price(-11))]);
        assert_eq!(read_pool(&store, 9, POOL), PoolView::default());
        let pool = read_pool(&store, 10, POOL);
        assert_eq!(pool.tick, -11);
        assert_eq!(pool.sqrt_price, BigInt::from(1u8) << 96);
    }

    #[test]
    fn buckets_past_the_length_are_ignored() {
        let mut count = vec![0u8; 32];
        count[31] = 1;
        let store = state(vec![
            (price_key(POOL), 1, price(0)),
            (bucket_count_key(POOL), 1, count),
            (bucket_key(POOL, 0), 1, bucket_word(-16, 4, 5)),
            // A popped bucket the vault zeroed is never read; a stale one would not be either.
            (bucket_key(POOL, 1), 1, bucket_word(4, 8, 9)),
        ]);
        assert_eq!(
            read_pool(&store, 1, POOL).buckets,
            vec![Bucket { tick_lower: -16, tick_upper: 4, liquidity: 5 }]
        );
    }

    #[test]
    #[should_panic(expected = "no bucket:0xaa:1 below the bucket count 2")]
    fn a_bucket_missing_below_the_length_is_an_invariant_violation() {
        let mut count = vec![0u8; 32];
        count[31] = 2;
        let store = state(vec![
            (price_key(POOL), 1, price(0)),
            (bucket_count_key(POOL), 1, count),
            (bucket_key(POOL, 0), 1, bucket_word(-16, 4, 5)),
        ]);
        read_pool(&store, 1, POOL);
    }

    #[test]
    #[should_panic(expected = "pool 0xaa has 49 buckets, more than 48")]
    fn a_length_past_the_cap_is_an_invariant_violation() {
        let mut count = vec![0u8; 32];
        count[31] = 49;
        let store = state(vec![(price_key(POOL), 1, price(0)), (bucket_count_key(POOL), 1, count)]);
        read_pool(&store, 1, POOL);
    }

    #[rstest]
    #[case::open(0, 0, false)]
    #[case::pool_paused(1, 0, true)]
    #[case::globally_paused(0, 1, true)]
    fn either_pause_flag_pauses_the_pool(
        #[case] pool: u8,
        #[case] global: u8,
        #[case] expected: bool,
    ) {
        let store = state(vec![
            (price_key(POOL), 1, price(0)),
            (inflow_paused_key(POOL), 1, vec![pool]),
            (GLOBAL_INFLOW_PAUSED_KEY.to_string(), 1, vec![global]),
        ]);
        assert_eq!(read_pool(&store, 1, POOL).paused, expected);
    }

    #[test]
    fn overlapping_buckets_add_and_cancelling_ticks_drop() {
        let pool = view(0, false, &[(-10, 10, 100), (-10, 20, 50), (20, 30, 50), (40, 50, 0)]);
        let ticks: Vec<(i32, i64)> = pool
            .net_liquidity()
            .into_iter()
            .map(|(tick, net)| (tick, i64::try_from(net).unwrap()))
            .collect();
        // Tick 20 ends one bucket and starts another of the same L, so it nets to zero.
        assert_eq!(ticks, vec![(-10, 150), (10, -100), (30, -50)]);
    }

    #[rstest]
    #[case::inside(0, 150)]
    #[case::at_a_lower_tick(-10, 150)]
    #[case::at_an_upper_tick(10, 50)]
    #[case::below(-11, 0)]
    fn liquidity_counts_buckets_in_range(#[case] tick: i32, #[case] expected: u32) {
        let pool = view(tick, false, &[(-10, 10, 100), (-10, 20, 50)]);
        assert_eq!(pool.liquidity(), BigInt::from(expected));
    }

    #[test]
    fn reserves_split_at_the_price() {
        let liquidity = 1_000_000_000_000_000_000u128;
        // Above the price only token0, below only token1.
        let above = view(0, false, &[(10, 20, liquidity)]).reserves();
        assert!(above.0 > BigInt::ZERO && above.1 == BigInt::ZERO);
        let below = view(0, false, &[(-20, -10, liquidity)]).reserves();
        assert!(below.0 == BigInt::ZERO && below.1 > BigInt::ZERO);
    }

    /// The live USDT/USDC table at BSC block 141013883: `DualYieldPoolVault.quoteMintCost` for
    /// the same bucket and price is the same amount rounded up, here one base unit above the
    /// reserve in each token.
    #[test]
    fn reserves_match_the_vaults_mint_cost_rounded_down() {
        let pool = PoolView {
            sqrt_price: "79189275679366110845695382557"
                .parse()
                .unwrap(),
            tick: -10,
            paused: false,
            buckets: vec![Bucket {
                tick_lower: -16,
                tick_upper: 4,
                liquidity: 214_000_000_000_000_000_000_000_000,
            }],
        };
        let (amount0, amount1) = pool.reserves();
        let mint0: BigInt = "147880824006279379692090"
            .parse()
            .unwrap();
        let mint1: BigInt = "66087321533660181789723"
            .parse()
            .unwrap();
        assert_eq!(amount0, mint0 - 1u8);
        assert_eq!(amount1, mint1 - 1u8);
    }

    /// `keccak256("Swap(bytes32,address,int128,int128,uint160,uint128,int24,uint24,uint16)")`.
    const SWAP_TOPIC: [u8; 32] = [
        0x04, 0x20, 0x6a, 0xd2, 0xb7, 0xc0, 0xf4, 0x63, 0xbf, 0xf3, 0xdd, 0x4f, 0x33, 0xc5, 0x73,
        0x5b, 0x0f, 0x29, 0x57, 0xa3, 0x51, 0xe4, 0xf7, 0x97, 0x63, 0xa4, 0xfa, 0x9e, 0x77, 0x5d,
        0xd2, 0x37,
    ];

    fn word(value: i128) -> Vec<u8> {
        let mut out = vec![if value < 0 { 0xff } else { 0 }; 16];
        out.extend(value.to_be_bytes());
        out
    }

    fn swap_log(emitter: [u8; 20], pool_id: [u8; 32], sqrt_price: u128, tick: i32) -> eth::Log {
        let data = [
            word(-5),
            word(5),
            word(sqrt_price as i128),
            word(1),
            word(tick.into()),
            word(1),
            word(0),
        ]
        .concat();
        eth::Log {
            address: emitter.to_vec(),
            topics: vec![SWAP_TOPIC.to_vec(), pool_id.to_vec(), vec![0u8; 32]],
            data,
            ordinal: 7,
            ..Default::default()
        }
    }

    fn hook_tx_with_logs(logs: Vec<eth::Log>) -> eth::TransactionTrace {
        eth::TransactionTrace {
            status: 1,
            calls: vec![call(HOOK, false, vec![])],
            receipt: Some(eth::TransactionReceipt { logs, ..Default::default() }),
            ..Default::default()
        }
    }

    /// A swap's price and tick come back from the store exactly as the `Swap` log carries them.
    #[test]
    fn swap_price_round_trips_through_the_store() {
        let pool_id = [0xaa; 32];
        let known = FakeStore::with(vec![(&pool_key(&pool_id.to_vec().to_hex()), 1, vec![])]);
        let writes = tx_writes(
            &hook_tx_with_logs(vec![swap_log(
                POOL_MANAGER,
                pool_id,
                79_189_275_679_366_110_845_695_382_557,
                -10,
            )]),
            &DEPLOYMENT,
            &known,
        );
        assert_eq!(writes.len(), 1);
        let store =
            state(vec![(writes[0].key.clone(), writes[0].ordinal, writes[0].value.clone())]);
        let pool = read_pool(&store, 7, &pool_id.to_vec().to_hex());
        assert_eq!(pool.tick, -10);
        assert_eq!(
            pool.sqrt_price,
            "79189275679366110845695382557"
                .parse::<BigInt>()
                .unwrap()
        );
    }

    /// `Initialize` writes the pool's price and its tokens, `currency0` first.
    #[test]
    fn initialize_writes_price_and_tokens() {
        let pool_id = [0xaa; 32];
        let known = FakeStore::with(vec![(&pool_key(&pool_id.to_vec().to_hex()), 1, vec![])]);
        let writes =
            tx_writes(&hook_tx_with_logs(vec![initialize_log(pool_id, 3)]), &DEPLOYMENT, &known);
        let pool = pool_id.to_vec().to_hex();
        let scope = Scope::Pool(pool.clone());
        assert_eq!(
            writes,
            vec![
                StateWrite {
                    ordinal: 3,
                    key: price_key(&pool),
                    value: price(-11),
                    scope: scope.clone()
                },
                StateWrite {
                    ordinal: 3,
                    key: tokens_key(&pool),
                    value: [TOKEN0, TOKEN1].concat(),
                    scope
                },
            ]
        );
    }

    #[test]
    fn swaps_of_unknown_pools_or_other_managers_write_nothing() {
        let pool_id = [0xaa; 32];
        let known = FakeStore::with(vec![(&pool_key(&pool_id.to_vec().to_hex()), 1, vec![])]);
        let unknown = swap_log(POOL_MANAGER, [0xbb; 32], 1 << 96, 0);
        let other_manager = swap_log([0x77; 20], pool_id, 1 << 96, 0);
        assert!(tx_writes(&hook_tx_with_logs(vec![unknown, other_manager]), &DEPLOYMENT, &known)
            .is_empty());
    }

    /// Slot 5 packs `inflowPaused` under `outflowPaused`, `protocolFeeShareBps`, `cooldownBlocks`,
    /// `yieldMoveGas` and `yieldVault0`; only its lowest byte is the inflow flag. Every other field
    /// is non-zero here, `yieldVault0` a placeholder address.
    #[rstest]
    #[case::open(0x00, false)]
    #[case::inflow_paused(0x01, true)]
    fn only_the_low_byte_of_the_pause_slot_pauses(#[case] low_byte: u8, #[case] paused: bool) {
        let mut word = [0u8; 32];
        word[..20].copy_from_slice(&[0x18; 20]); // yieldVault0
        word[20..24].copy_from_slice(&3_500_000u32.to_be_bytes()); // yieldMoveGas
        word[24..28].copy_from_slice(&200u32.to_be_bytes()); // cooldownBlocks
        word[28..30].copy_from_slice(&2_000u16.to_be_bytes()); // protocolFeeShareBps
        word[30] = 0x01; // outflowPaused
        word[31] = low_byte;
        let mut write = change(POOL_VAULT, VAULT_PAUSE_SLOT, 0, 2);
        write.new_value = word.to_vec();
        let writes = tx_writes(
            &tx(vec![call(HOOK, false, vec![]), call(POOL_VAULT, false, vec![write])]),
            &DEPLOYMENT,
            &pools(),
        );
        let store = state(vec![
            (price_key(POOL), 1, price(0)),
            (writes[0].key.clone(), writes[0].ordinal, writes[0].value.clone()),
        ]);
        assert_eq!(read_pool(&store, 2, POOL).paused, paused);
    }
}
