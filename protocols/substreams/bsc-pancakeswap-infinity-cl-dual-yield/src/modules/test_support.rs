//! Test fixtures shared by the modules: a store fake with the engine's ordinal semantics
//! (`get_at(ord)` sees every write at or below `ord`, `get_last` sees them all), the deployment,
//! and pool and storage-word builders.
use num_bigint::BigInt;
use substreams::store::StoreGet;
use substreams_ethereum::pb::eth::v2::Log;

use super::dual_yield::{Bucket, HookDeployment, PoolView};

pub(crate) struct FakeStore<T> {
    writes: Vec<(String, u64, T)>,
}

impl<T: Clone> FakeStore<T> {
    pub(crate) fn with(writes: Vec<(&str, u64, T)>) -> Self {
        Self {
            writes: writes
                .into_iter()
                .map(|(k, o, v)| (k.to_string(), o, v))
                .collect(),
        }
    }
}

impl<T: Clone> StoreGet<T> for FakeStore<T> {
    fn new(_idx: u32) -> Self {
        Self { writes: vec![] }
    }

    fn get_at<K: AsRef<str>>(&self, ord: u64, key: K) -> Option<T> {
        self.writes
            .iter()
            .filter(|(k, o, _)| k == key.as_ref() && *o <= ord)
            .max_by_key(|(_, o, _)| *o)
            .map(|(_, _, v)| v.clone())
    }

    fn get_last<K: AsRef<str>>(&self, key: K) -> Option<T> {
        self.get_at(u64::MAX, key)
    }

    fn get_first<K: AsRef<str>>(&self, key: K) -> Option<T> {
        self.writes
            .iter()
            .filter(|(k, _, _)| k == key.as_ref())
            .min_by_key(|(_, o, _)| *o)
            .map(|(_, _, v)| v.clone())
    }

    fn has_at<K: AsRef<str>>(&self, ord: u64, key: K) -> bool {
        self.get_at(ord, key).is_some()
    }

    fn has_last<K: AsRef<str>>(&self, key: K) -> bool {
        self.get_last(key).is_some()
    }

    fn has_first<K: AsRef<str>>(&self, key: K) -> bool {
        self.get_first(key).is_some()
    }
}

/// What every test calls the deployment's contracts.
pub(crate) const POOL_MANAGER: [u8; 20] = [0xa0; 20];
pub(crate) const HOOK: [u8; 20] = [0x8b; 20];
pub(crate) const DEPLOYMENT: HookDeployment =
    HookDeployment { pool_manager: POOL_MANAGER, vault: [0x23; 20], hook: HOOK };

/// A `store_dual_yield_state` holding `(key, ordinal, value)` writes.
pub(crate) fn state_store(writes: &[(String, u64, Vec<u8>)]) -> FakeStore<Vec<u8>> {
    FakeStore::with(
        writes
            .iter()
            .map(|(key, ordinal, value)| (key.as_str(), *ordinal, value.clone()))
            .collect(),
    )
}

/// A pool at price 1 (`sqrtPriceX96 = 2^96`) and `tick`, with `(tickLower, tickUpper, L)` buckets.
pub(crate) fn view(tick: i32, paused: bool, buckets: &[(i32, i32, u128)]) -> PoolView {
    PoolView {
        sqrt_price: BigInt::from(1u8) << 96,
        tick,
        paused,
        buckets: buckets
            .iter()
            .map(|&(tick_lower, tick_upper, liquidity)| Bucket {
                tick_lower,
                tick_upper,
                liquidity,
            })
            .collect(),
    }
}

/// A `BucketConfig` storage word.
pub(crate) fn bucket_word(tick_lower: i32, tick_upper: i32, liquidity: u128) -> Vec<u8> {
    let mut word = vec![0u8; 32];
    word[10..26].copy_from_slice(&liquidity.to_be_bytes());
    word[26..29].copy_from_slice(&tick_upper.to_be_bytes()[1..]);
    word[29..32].copy_from_slice(&tick_lower.to_be_bytes()[1..]);
    word
}

/// A `price_key` value: `tick` at price 1.
pub(crate) fn price(tick: i32) -> Vec<u8> {
    let mut out = tick.to_be_bytes().to_vec();
    out.extend([1u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    out
}

/// `Initialize`'s topic, the `TOPIC_ID` of the CL package's private binding.
const INITIALIZE_TOPIC: [u8; 32] = [
    0x42, 0x6c, 0xc6, 0x2f, 0xe6, 0xa3, 0x3a, 0x40, 0xba, 0x27, 0x88, 0xc2, 0xc8, 0x7a, 0x9c, 0x34,
    0xee, 0x45, 0x82, 0xb9, 0x5b, 0xc9, 0xfa, 0x5a, 0x7b, 0xb7, 0xae, 0x70, 0xb7, 0x50, 0xb9, 0x9c,
];

/// The pool manager's `Initialize` of a `DualYieldHook` pool with currencies `0x11…` and
/// `0x22…`, fee 1, tick spacing 1, `sqrtPriceX96 = 2^96` and tick -11.
pub(crate) fn initialize_log(pool_id: [u8; 32], ordinal: u64) -> Log {
    let mut data = vec![0u8; 12];
    data.extend(HOOK);
    data.extend([0u8; 31].iter().chain([1u8].iter()));
    let mut parameters = [0u8; 32];
    parameters[29] = 1;
    parameters[31] = 0xd5;
    data.extend(parameters);
    let mut price = [0u8; 32];
    price[19] = 1;
    data.extend(price);
    data.extend(
        [0xff; 28]
            .iter()
            .chain(&(-11i32).to_be_bytes()),
    );
    Log {
        address: POOL_MANAGER.to_vec(),
        topics: vec![
            INITIALIZE_TOPIC.to_vec(),
            pool_id.to_vec(),
            [[0u8; 12].as_slice(), &TOKEN0].concat(),
            [[0u8; 12].as_slice(), &TOKEN1].concat(),
        ],
        data,
        ordinal,
        ..Default::default()
    }
}

pub(crate) const TOKEN0: [u8; 20] = [0x11; 20];
pub(crate) const TOKEN1: [u8; 20] = [0x22; 20];
