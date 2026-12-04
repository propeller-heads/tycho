//! Where DollarStore keeps the state a pair quotes from, and how its slots decode.
//!
//! The store uses ERC-7201 namespaced storage (`CoreStorage`, `RegistryStorage`, `QueueStorage`)
//! and OpenZeppelin's namespaced `PausableUpgradeable`, behind an ERC-1967 proxy. The constants and
//! offsets below follow the verified implementation `0x921b754eed24a38834ee2addc96fdd60f500b2d9`;
//! the tests pin them to values read from mainnet with `cast storage`.
use tiny_keccak::{Hasher, Keccak};

pub type Word = [u8; 32];

const fn word(hex: &str) -> Word {
    let bytes = hex.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = (nibble(bytes[2 * i]) << 4) | nibble(bytes[2 * i + 1]);
        i += 1;
    }
    out
}

const fn nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("lowercase hex expected"),
    }
}

/// `CoreStorage` (erc7201:dollarstore.storage.core): +5 pegTolerance, +6 maxStaleness.
pub const CORE: Word = word("c72eb56e05ced7e0a40e05cca6aa6995ee70ea8f0f95a16f21cb4c65ab532d00");
/// `RegistryStorage` (erc7201:dollarstore.storage.registry): +0 assetConfig, +1 pools, +2 reserves.
pub const REGISTRY: Word = word("cd62d958bde512a10a72d01f1689da2c81a5ee45a5235501c7bc17aa3a0b8c00");
/// `QueueStorage` (erc7201:dollarstore.storage.queue): +1 queues, +2 positions.
pub const QUEUE: Word = word("fbabd0aa65a6bff5e4ec944816eb089ff547bf5b8c1c45635a7a10ce2c5cc500");
/// OpenZeppelin `PausableUpgradeable` (erc7201:openzeppelin.storage.Pausable): `_paused`, byte 0.
pub const PAUSABLE: Word = word("cd5ed15c6e187e77e9aee88184c21f4f2182ab5827cb3b7e07fbedcd63f03300");
/// ERC-1967 implementation slot of the proxy.
pub const IMPLEMENTATION: Word =
    word("360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc");
/// `RegistryStorage.Pool` is six fields and a `uint256[32]` gap.
const POOL_SLOTS: u64 = 38;
/// `QueueStorage.MAX_QUEUE_POSITIONS`: no queue walk goes further.
pub const MAX_QUEUE_POSITIONS: usize = 150;
/// `SwapRouteLib.MAX_INLINE_SETTLE`: same-direction positions a swap settles from reserves before
/// it may fill from them.
pub const MAX_INLINE_SETTLE: usize = 8;
/// `RegistryStorage.PoolStatus.WindingDown`: a spoke that refuses spoke to hub swaps.
pub const POOL_STATUS_WINDING_DOWN: u128 = 1;

pub fn keccak(parts: &[&[u8]]) -> Word {
    let mut hasher = Keccak::v256();
    for part in parts {
        hasher.update(part);
    }
    let mut out = [0u8; 32];
    hasher.finalize(&mut out);
    out
}

/// `slot + n`, wrapping as the EVM does.
pub fn add(slot: &Word, n: u64) -> Word {
    let mut out = *slot;
    let mut carry = n as u128;
    for byte in out.iter_mut().rev() {
        if carry == 0 {
            break;
        }
        let sum = *byte as u128 + (carry & 0xff);
        *byte = sum as u8;
        carry = (carry >> 8) + (sum >> 8);
    }
    out
}

pub fn address_word(address: &[u8]) -> Word {
    let mut out = [0u8; 32];
    out[12..].copy_from_slice(address);
    out
}

pub fn uint_word(value: u64) -> Word {
    let mut out = [0u8; 32];
    out[24..].copy_from_slice(&value.to_be_bytes());
    out
}

/// `keccak256(abi.encode(key, base))`: the slot of `key` in a mapping at `base`.
pub fn mapping(key: &Word, base: &Word) -> Word {
    keccak(&[key, base])
}

/// `assetConfig[asset]`: slot 0 packs poolId, decimals, scalingFactor, priceFeed and listed;
/// slot 1 holds depositPaused (byte 0).
pub fn asset_config(asset: &[u8]) -> Word {
    mapping(&address_word(asset), &REGISTRY)
}

/// `pools[index]`: +0 kind (byte 0) and paused (byte 1), +2 dlrsReserve, +3 minDlrsReserve,
/// +5 receiptToken (bytes 0-19) and status (byte 20).
pub fn pool(index: u16) -> Word {
    add(&keccak(&[&add(&REGISTRY, 1)]), POOL_SLOTS * index as u64)
}

/// `reserves[pool][asset]`.
pub fn reserve(pool: u16, asset: &[u8]) -> Word {
    let inner = mapping(&uint_word(pool as u64), &add(&REGISTRY, 2));
    mapping(&address_word(asset), &inner)
}

/// `queues[queueKey(offer, want, pool)]`: +0 head, +2 positionCount, +3 totalDepth.
pub fn queue(offer: &[u8], want: &[u8], pool: u16) -> Word {
    let key = keccak(&[&address_word(offer), &address_word(want), &uint_word(pool as u64)]);
    mapping(&key, &add(&QUEUE, 1))
}

/// `positions[id]`: +3 offerAmount, +5 next.
pub fn position(id: u64) -> Word {
    mapping(&uint_word(id), &add(&QUEUE, 2))
}

/// Bytes `[from, from + len)` of a word, counted from its low-order end, as an integer.
pub fn field(value: &Word, from: usize, len: usize) -> u128 {
    value[32 - from - len..32 - from]
        .iter()
        .fold(0u128, |acc, b| (acc << 8) | *b as u128)
}

/// The low 8 bytes of a word, for values the store keeps far below 2^64 (ids, pool ids).
pub fn low_u64(value: &Word) -> u64 {
    field(value, 0, 8) as u64
}

/// The decoded first slot of an `assetConfig`.
#[derive(Debug, PartialEq)]
pub struct AssetConfig {
    pub pool_id: u16,
    pub scaling: u64,
    pub feed: Vec<u8>,
    pub listed: bool,
}

pub fn decode_asset_config(slot0: &Word) -> AssetConfig {
    AssetConfig {
        pool_id: field(slot0, 0, 2) as u16,
        scaling: field(slot0, 3, 8) as u64,
        feed: slot0[1..21].to_vec(),
        listed: slot0[0] != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(hex: &str) -> Word {
        word(hex.strip_prefix("0x").unwrap())
    }

    const USDC: &str = "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
    const USDS: &str = "dc035d45d973e3ec169d2276ddab16f1e407384f";
    const USDG: &str = "e343167631d89b6ffc58b88d6b7fb0228795491d";

    fn addr(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    // Slots and values below are from `cast index` / `cast storage` against mainnet.

    #[test]
    fn asset_config_slot_and_layout() {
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
        assert_eq!(field(&value, 2, 1), 6, "decimals");
    }

    #[test]
    fn deposit_paused_is_the_next_slot() {
        // USDS deposits were paused at block 26451925; slot 1 reads 1 at 26451930 and 0 before.
        assert_eq!(
            add(&asset_config(&addr(USDS)), 1),
            w("0xd14350f395a860dc44cfb77a05e6b8e08729ac0fb47d8551ed8281a13687cc81")
        );
    }

    #[test]
    fn pool_slots() {
        // Spoke pool 1 at block 26400200: kind 1, dlrsReserve 1109731.909855, min 1.
        let base = pool(1);
        assert_eq!(base, w("0xabcd37381c40bb8eb6d5d5113aa5268e6695a9d2900ad2628ca71a9f2c9831b8"));
        let slot0 = w("0x0000000000000000000000000000000000000000000000000000000000000001");
        assert_eq!(field(&slot0, 0, 1), 1, "kind spoke");
        assert_eq!(field(&slot0, 1, 1), 0, "not paused");
    }

    #[test]
    fn reserve_slot() {
        // reserves[0][USDC] = 2498271.237530 at block 26400200.
        assert_eq!(
            reserve(0, &addr(USDC)),
            w("0x00c3033b15b38a5ee5297f7797325d50bfa7ae59988bb91bb4e19cc680393f0c")
        );
    }

    #[test]
    fn queue_and_position_slots() {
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
    fn add_carries() {
        let mut slot = [0u8; 32];
        slot[31] = 0xff;
        let sum = add(&slot, 1);
        assert_eq!((sum[30], sum[31]), (1, 0));
        assert_eq!(add(&[0xff; 32], 1), [0u8; 32]);
    }
}
