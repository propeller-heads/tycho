//! Where DollarStore keeps the state a pair quotes from, and how its slots decode.
//!
//! The store uses ERC-7201 namespaced storage (`CoreStorage`, `RegistryStorage`, `QueueStorage`)
//! and OpenZeppelin's namespaced `PausableUpgradeable`, behind an ERC-1967 proxy. The constants and
//! offsets below follow the verified implementation `0x921b754eed24a38834ee2addc96fdd60f500b2d9`;
//! the tests pin them to values read from mainnet with `cast storage`.
use ethabi::ethereum_types::U256;
use substreams::hex;
use tiny_keccak::{Hasher, Keccak};

pub(crate) type Word = [u8; 32];

/// `CoreStorage` (erc7201:dollarstore.storage.core).
pub(crate) const CORE: Word =
    hex!("c72eb56e05ced7e0a40e05cca6aa6995ee70ea8f0f95a16f21cb4c65ab532d00");
/// `RegistryStorage` (erc7201:dollarstore.storage.registry); `assetConfig` is its first slot.
pub(crate) const REGISTRY: Word =
    hex!("cd62d958bde512a10a72d01f1689da2c81a5ee45a5235501c7bc17aa3a0b8c00");
/// `QueueStorage` (erc7201:dollarstore.storage.queue).
pub(crate) const QUEUE: Word =
    hex!("fbabd0aa65a6bff5e4ec944816eb089ff547bf5b8c1c45635a7a10ce2c5cc500");
/// OpenZeppelin `PausableUpgradeable` (erc7201:openzeppelin.storage.Pausable): `_paused`
/// (`PAUSED`).
pub(crate) const PAUSABLE: Word =
    hex!("cd5ed15c6e187e77e9aee88184c21f4f2182ab5827cb3b7e07fbedcd63f03300");
/// ERC-1967 implementation slot of the proxy.
pub(crate) const IMPLEMENTATION: Word =
    hex!("360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc");
/// `RegistryStorage.Pool` is six fields and a `uint256[32]` gap.
const POOL_SLOTS: u64 = 38;

// Slot offsets of the fields read, from the first slot of their struct (`add(&base, OFFSET)`).
/// `CoreStorage.pegTolerance`.
pub(crate) const CORE_PEG_TOLERANCE: u64 = 5;
/// `CoreStorage.maxStaleness`.
pub(crate) const CORE_MAX_STALENESS: u64 = 6;
/// `RegistryStorage.pools`.
const REGISTRY_POOLS: u64 = 1;
/// `RegistryStorage.reserves`.
const REGISTRY_RESERVES: u64 = 2;
/// `AssetConfig`'s second slot, holding `depositPaused` (`DEPOSIT_PAUSED`).
pub(crate) const ASSET_DEPOSIT_PAUSED: u64 = 1;
/// `Pool.dlrsReserve`.
pub(crate) const POOL_DLRS_RESERVE: u64 = 2;
/// `Pool.minDlrsReserve`.
pub(crate) const POOL_MIN_DLRS_RESERVE: u64 = 3;
/// `Pool.receiptToken`, packed with `status` (`POOL_STATUS`).
pub(crate) const POOL_RECEIPT_TOKEN_AND_STATUS: u64 = 5;
/// `QueueStorage.queues`.
const QUEUE_QUEUES: u64 = 1;
/// `QueueStorage.positions`.
const QUEUE_POSITIONS: u64 = 2;
/// `Queue.positionCount`; `head` is the queue's first slot.
pub(crate) const QUEUE_POSITION_COUNT: u64 = 2;
/// `Queue.totalDepth`.
pub(crate) const QUEUE_TOTAL_DEPTH: u64 = 3;
/// `Position.offerAmount`.
pub(crate) const POSITION_OFFER_AMOUNT: u64 = 3;
/// `Position.next`.
pub(crate) const POSITION_NEXT: u64 = 5;

/// A value packed in a slot: `len` bytes from byte `from`, counted from the low-order end.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Field {
    from: usize,
    len: usize,
}

impl Field {
    /// The field as an integer; at most 16 bytes long.
    pub(crate) fn get(self, value: &Word) -> u128 {
        field(value, self.from, self.len)
    }

    /// The field's bytes, such as an address.
    pub(crate) fn bytes(self, value: &Word) -> &[u8] {
        &value[32 - self.from - self.len..32 - self.from]
    }

    /// Writes `field` into the field of `value`; it must fit.
    #[cfg(test)]
    pub(crate) fn set(self, value: &mut Word, field: u128) {
        let bytes = field.to_be_bytes();
        assert!(
            bytes[..16 - self.len]
                .iter()
                .all(|b| *b == 0),
            "{field} does not fit"
        );
        value[32 - self.from - self.len..32 - self.from].copy_from_slice(&bytes[16 - self.len..]);
    }

    /// Writes `bytes` into the field of `value`; they must be as long as it.
    #[cfg(test)]
    pub(crate) fn set_bytes(self, value: &mut Word, bytes: &[u8]) {
        value[32 - self.from - self.len..32 - self.from].copy_from_slice(bytes);
    }
}

/// The address an address slot holds, such as `IMPLEMENTATION`.
pub(crate) const ADDRESS: Field = Field { from: 0, len: 20 };
/// `AssetConfig.poolId`, in its first slot.
pub(crate) const ASSET_POOL_ID: Field = Field { from: 0, len: 2 };
/// `AssetConfig.decimals`, in its first slot. Only the layout test reads it.
#[cfg(test)]
pub(crate) const ASSET_DECIMALS: Field = Field { from: 2, len: 1 };
/// `AssetConfig.scalingFactor`, in its first slot.
pub(crate) const ASSET_SCALING: Field = Field { from: 3, len: 8 };
/// `AssetConfig.priceFeed`, in its first slot.
pub(crate) const ASSET_PRICE_FEED: Field = Field { from: 11, len: 20 };
/// `AssetConfig.listed`, in its first slot.
pub(crate) const ASSET_LISTED: Field = Field { from: 31, len: 1 };
/// `PausableUpgradeable._paused`, in `PAUSABLE`.
pub(crate) const PAUSED: Field = Field { from: 0, len: 1 };
/// `AssetConfig.depositPaused`, in the slot at `ASSET_DEPOSIT_PAUSED`.
pub(crate) const DEPOSIT_PAUSED: Field = Field { from: 0, len: 1 };
/// `Pool.kind`, in the pool's first slot. Only the layout test reads it.
#[cfg(test)]
pub(crate) const POOL_KIND: Field = Field { from: 0, len: 1 };
/// `Pool.paused`, in the pool's first slot after `kind`.
pub(crate) const POOL_PAUSED: Field = Field { from: 1, len: 1 };
/// `Pool.status`, in the slot at `POOL_RECEIPT_TOKEN_AND_STATUS` after the token's 20 bytes.
pub(crate) const POOL_STATUS: Field = Field { from: 20, len: 1 };
/// `QueueStorage.MAX_QUEUE_POSITIONS`: no queue walk goes further.
pub(crate) const MAX_QUEUE_POSITIONS: usize = 150;
/// `SwapRouteLib.MAX_INLINE_SETTLE`: same-direction positions a swap settles from reserves before
/// it may fill from them.
pub(crate) const MAX_INLINE_SETTLE: usize = 8;
/// `RegistryStorage.PoolStatus.WindingDown`: a spoke that refuses spoke to hub swaps.
pub(crate) const POOL_STATUS_WINDING_DOWN: u128 = 1;

pub(crate) fn keccak(parts: &[&[u8]]) -> Word {
    let mut hasher = Keccak::v256();
    for part in parts {
        hasher.update(part);
    }
    let mut out = [0u8; 32];
    hasher.finalize(&mut out);
    out
}

/// `slot + n`, wrapping as the EVM does.
pub(crate) fn add(slot: &Word, n: u64) -> Word {
    let (sum, _) = U256::from_big_endian(slot).overflowing_add(U256::from(n));
    let mut out = [0u8; 32];
    sum.to_big_endian(&mut out);
    out
}

pub(crate) fn address_word(address: &[u8]) -> Word {
    let mut out = [0u8; 32];
    out[12..].copy_from_slice(address);
    out
}

pub(crate) fn uint_word(value: u64) -> Word {
    let mut out = [0u8; 32];
    out[24..].copy_from_slice(&value.to_be_bytes());
    out
}

/// `keccak256(abi.encode(key, base))`: the slot of `key` in a mapping at `base`.
pub(crate) fn mapping(key: &Word, base: &Word) -> Word {
    keccak(&[key, base])
}

/// `assetConfig[asset]`: its first slot packs poolId, decimals, scalingFactor, priceFeed and
/// listed (`decode_asset_config`).
pub(crate) fn asset_config(asset: &[u8]) -> Word {
    mapping(&address_word(asset), &REGISTRY)
}

/// `pools[index]`: its first slot packs `kind` and `paused` (`POOL_PAUSED`).
pub(crate) fn pool(index: u16) -> Word {
    add(&keccak(&[&add(&REGISTRY, REGISTRY_POOLS)]), POOL_SLOTS * index as u64)
}

/// `reserves[pool][asset]`.
pub(crate) fn reserve(pool: u16, asset: &[u8]) -> Word {
    let inner = mapping(&uint_word(pool as u64), &add(&REGISTRY, REGISTRY_RESERVES));
    mapping(&address_word(asset), &inner)
}

/// `queues[queueKey(offer, want, pool)]`, whose first slot is `head`.
pub(crate) fn queue(offer: &[u8], want: &[u8], pool: u16) -> Word {
    let key = keccak(&[&address_word(offer), &address_word(want), &uint_word(pool as u64)]);
    mapping(&key, &add(&QUEUE, QUEUE_QUEUES))
}

/// `positions[id]`.
pub(crate) fn position(id: u64) -> Word {
    mapping(&uint_word(id), &add(&QUEUE, QUEUE_POSITIONS))
}

/// Bytes `[from, from + len)` of a word, counted from its low-order end, as an integer.
fn field(value: &Word, from: usize, len: usize) -> u128 {
    value[32 - from - len..32 - from]
        .iter()
        .fold(0u128, |acc, b| (acc << 8) | *b as u128)
}

/// The low 8 bytes of a word, for values the store keeps far below 2^64 (ids, pool ids).
pub(crate) fn low_u64(value: &Word) -> u64 {
    field(value, 0, 8) as u64
}

/// The decoded first slot of an `assetConfig`.
#[derive(Debug, PartialEq)]
pub(crate) struct AssetConfig {
    pub(crate) pool_id: u16,
    pub(crate) scaling: u64,
    pub(crate) feed: Vec<u8>,
    pub(crate) listed: bool,
}

pub(crate) fn decode_asset_config(slot0: &Word) -> AssetConfig {
    AssetConfig {
        pool_id: ASSET_POOL_ID.get(slot0) as u16,
        scaling: ASSET_SCALING.get(slot0) as u64,
        feed: ASSET_PRICE_FEED.bytes(slot0).to_vec(),
        listed: ASSET_LISTED.get(slot0) != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(value: &str) -> Word {
        hex::decode(value.strip_prefix("0x").unwrap())
            .unwrap()
            .try_into()
            .unwrap()
    }

    use crate::tests::{addr, USDC, USDG, USDS};

    // Slots and values below are from `cast index` / `cast storage` against mainnet.

    #[test]
    fn test_asset_config_slot_and_layout() {
        // cast index address USDC REGISTRY; cast storage <store> <slot> --block 26400200
        assert_eq!(
            asset_config(&addr(USDC)),
            w("0x410ce2939e6988a099f0dd7d7b54d1da7743765eadc2dcb46372840a42aed576")
        );
        let value = w("0x018fffffd4afb6115b954bd326cbe7b4ba576818f60000000000000001060000");
        assert_eq!(
            decode_asset_config(&value),
            AssetConfig {
                pool_id: 0,
                scaling: 1,
                feed: addr("8fffffd4afb6115b954bd326cbe7b4ba576818f6"),
                listed: true,
            }
        );
        assert_eq!(ASSET_DECIMALS.get(&value), 6, "decimals");
    }

    #[test]
    fn test_deposit_paused_is_the_next_slot() {
        // USDS deposits were paused at block 26451925; slot 1 reads 1 at 26451930 and 0 before.
        assert_eq!(
            add(&asset_config(&addr(USDS)), ASSET_DEPOSIT_PAUSED),
            w("0xd14350f395a860dc44cfb77a05e6b8e08729ac0fb47d8551ed8281a13687cc81")
        );
    }

    #[test]
    fn test_pool_slots() {
        // Spoke pool 1 at block 26400200: kind 1, dlrsReserve 1109732.054239, min 1.
        let base = pool(1);
        assert_eq!(base, w("0xabcd37381c40bb8eb6d5d5113aa5268e6695a9d2900ad2628ca71a9f2c9831b8"));
        let slot0 = w("0x0000000000000000000000000000000000000000000000000000000000000001");
        assert_eq!(POOL_KIND.get(&slot0), 1, "kind spoke");
        assert_eq!(POOL_PAUSED.get(&slot0), 0, "not paused");
    }

    #[test]
    fn test_reserve_slot() {
        // reserves[0][USDC] = 2498271.499674 at block 26400200.
        assert_eq!(
            reserve(0, &addr(USDC)),
            w("0x00c3033b15b38a5ee5297f7797325d50bfa7ae59988bb91bb4e19cc680393f0c")
        );
    }

    #[test]
    fn test_queue_and_position_slots() {
        // At block 26300000 the USDC -> USDG line of spoke pool 1 holds position 3 (50 units).
        assert_eq!(
            queue(&addr(USDC), &addr(USDG), 1),
            w("0x794e42015b169a2e90a59c90eb5b7552e36156a7deb894e603602d72d203ed72")
        );
        assert_eq!(
            position(3),
            w("0xd522feecd6f3cf7d39cf542afd0155f67e9489f353dee800885ea4814ea05319")
        );
        // Its first slot: owner, then parked (byte 20) and poolId (bytes 21-22).
        let slot0 = w("0x00000000000000000000010045e2e1821fa12630713daa0b72cb07ad996367ed");
        assert_eq!(field(&slot0, 20, 1), 0, "not parked");
        assert_eq!(field(&slot0, 21, 2), 1, "pool 1");
    }

    #[test]
    fn test_add_carries() {
        let mut slot = [0u8; 32];
        slot[31] = 0xff;
        let sum = add(&slot, 1);
        assert_eq!((sum[30], sum[31]), (1, 0));
        assert_eq!(add(&[0xff; 32], 1), [0u8; 32]);
    }
}
