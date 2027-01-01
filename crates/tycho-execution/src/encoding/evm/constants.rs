use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
    time::Duration,
};

use tycho_common::{models::Chain, Bytes};

use crate::encoding::errors::EncodingError;

pub const DEFAULT_EXECUTORS_JSON: &str = include_str!("../../../config/executor_addresses.json");
/// Executors that replace the ones in `executor_addresses.json` from their chain's `active_from`
/// on. `active_from` must be later than the executors' activation timestamp on the router.
pub const NEW_EXECUTORS_JSON: &str = include_str!("../../../config/new_executors.json");
pub const DEFAULT_ROUTERS_JSON: &str = include_str!("../../../config/router_addresses.json");
pub const PROTOCOL_SPECIFIC_CONFIG: &str =
    include_str!("../../../config/protocol_specific_addresses.json");

/// Default router addresses keyed by chain, parsed from `config/router_addresses.json`.
pub static DEFAULT_ROUTER_ADDRESSES: LazyLock<HashMap<Chain, Bytes>> = LazyLock::new(|| {
    serde_json::from_str(DEFAULT_ROUTERS_JSON).expect("valid router_addresses.json")
});

/// Returns the default Tycho router address for `chain`, or an error if none is configured.
pub fn get_router_address(chain: &Chain) -> Result<&'static Bytes, EncodingError> {
    DEFAULT_ROUTER_ADDRESSES
        .get(chain)
        .ok_or_else(|| {
            EncodingError::FatalError(format!(
                "No default router address found for chain {chain:?}"
            ))
        })
}

/// The address used by the TychoRouterV3 to represent native ETH.
///
/// Callers must use this address (not `address(0)`) for the `tokenIn` / `tokenOut`
/// parameters when ABI-encoding router function calls that involve native ETH.
/// The encoding pipeline's `EncodedSolution` only contains the inner swap bytes;
/// the outer function arguments — including the token addresses — are the caller's
/// responsibility.
pub static ROUTER_ETH_ADDRESS: LazyLock<Bytes> = LazyLock::new(|| {
    Bytes::from(alloy::primitives::hex!("EeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE").to_vec())
});

/// The number of blocks in the future for which to fetch Angstrom Attestations
///
/// It is important to note that fetching more blocks will send more attestations to the
/// Tycho Router, resulting in a higher gas usage. Fetching fewer blocks may result in attestations
/// expiring if the transaction is not sent fast enough.
pub const ANGSTROM_DEFAULT_BLOCKS_IN_FUTURE: u64 = 10;

/// The endpoint serving Angstrom pool unlock attestations.
pub const ANGSTROM_DEFAULT_API_URL: &str = "https://attestations.angstrom.xyz/getAttestations";

/// The size of a single Angstrom attestation, without its block number prefix.
///
/// The Uniswap V4 executor rejects attestation data that is not a whole number of
/// `8 + ANGSTROM_ATTESTATION_SIZE` byte entries.
pub const ANGSTROM_ATTESTATION_SIZE: usize = 85;

/// The shortest time Ethereum can take to produce a block, which both the refresh interval and
/// the maximum window age derive from.
///
/// Ethereum proposes at most one block every 12 seconds, and a skipped proposal only makes the
/// gap longer. Treating 12 seconds as one block therefore always overestimates how many blocks
/// have elapsed, which is the safe direction for both constants below.
const ETHEREUM_MIN_BLOCK_TIME_SECS: u64 = 12;

/// How many times per block the background prefetcher refreshes the attestation window.
///
/// The window's contents only change when a block is produced, so refreshing more than once per
/// block fetches nothing new. It is still more than once because the refresher has no block feed
/// to align to: sampling twice a block bounds how long it keeps serving the previous block's
/// window after a new one becomes available, without polling the API for the sake of it.
const ANGSTROM_ATTESTATION_REFRESHES_PER_BLOCK: u64 = 2;

/// How long the background prefetcher waits between Angstrom attestation refreshes.
pub const ANGSTROM_ATTESTATION_REFRESH_INTERVAL: Duration =
    Duration::from_secs(ETHEREUM_MIN_BLOCK_TIME_SECS / ANGSTROM_ATTESTATION_REFRESHES_PER_BLOCK);

/// How many of the fetched window's blocks may elapse before the cache refetches while encoding.
///
/// A window fetched during block `N` covers `N` through `N + ANGSTROM_BLOCKS_IN_FUTURE`. Every
/// block that elapses before encoding spends one of those: it removes a block the transaction
/// could still have landed in, and adds an attestation the executor will skip. Keeping this at a
/// single block preserves all but one block of the caller's slack, at the price of refetching
/// inline sooner when the background refresh stalls.
const ANGSTROM_ATTESTATION_MAX_AGE_BLOCKS: u64 = 1;

/// How old a cached Angstrom attestation window may be before it is refetched while encoding.
///
/// Only reached when the background refresh has stopped keeping up: a healthy refresher replaces
/// the window every `ANGSTROM_ATTESTATION_REFRESH_INTERVAL`.
pub const ANGSTROM_ATTESTATION_MAX_AGE: Duration =
    Duration::from_secs(ETHEREUM_MIN_BLOCK_TIME_SECS * ANGSTROM_ATTESTATION_MAX_AGE_BLOCKS);

/// How long a single request to the Angstrom API may take before it is aborted.
///
/// Half the refresh interval, so one timed-out refresh cannot reach the encoding path: the next
/// refresh still replaces the window within `ANGSTROM_ATTESTATION_MAX_AGE` of the previous one
/// (3s aborted + 6s sleep + at most 3s for the retry). The slowest read measured against the
/// live API was 902ms, including DNS and TLS on a cold connection.
pub const ANGSTROM_API_TIMEOUT: Duration =
    Duration::from_secs(ANGSTROM_ATTESTATION_REFRESH_INTERVAL.as_secs() / 2);

/// These protocols support the optimization of grouping swaps.
///
/// This requires special encoding to send call data of multiple swaps to a single executor,
/// as if it were a single swap. The protocol likely uses flash accounting to save gas on token
/// transfers.
pub static GROUPABLE_PROTOCOLS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    let mut set = HashSet::new();
    set.insert("uniswap_v4");
    set.insert("uniswap_v4_hooks");
    set.insert("vm:balancer_v3");
    set.insert("ekubo_v2");
    set.insert("ekubo_v3");
    set
});

/// These groupable protocols use simple concatenation instead of PLE when forming swap groups.
pub static NON_PLE_ENCODED_PROTOCOLS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    let mut set = HashSet::new();
    set.insert("ekubo_v2");
    set.insert("ekubo_v3");
    set
});

/// Uniswap V2 and its forks encode identically, so they share `UniswapV2SwapEncoder`.
pub const UNISWAP_V2_FORKS: &[&str] =
    &["uniswap_v2", "sushiswap_v2", "pancakeswap_v2", "quickswap_v2"];

/// Uniswap V3 and its forks share `UniswapV3SwapEncoder`; see [`UNISWAP_V2_FORKS`].
pub const UNISWAP_V3_FORKS: &[&str] = &[
    "uniswap_v3",
    "pancakeswap_v3",
    "sushiswap_v3",
    "robinswap_v3",
    "gigadex_v3",
    "swaphood_v3",
    "kleos_v3",
    "elyspump_v3",
    "stockiumswap_v3",
    "lista_v3",
];

/// Slipstream deployments and forks. They share `SlipstreamsSwapEncoder`, which packs
/// `tick_spacing` where `UniswapV3SwapEncoder` packs the fee. The pool ABI is Uniswap V3's.
pub const SLIPSTREAMS_FORKS: &[&str] =
    &["aerodrome_slipstreams", "velodrome_slipstreams", "up_v3", "ramses_v3", "aero_cl"];

/// Protocol system prefix carried by components sourced from the pAMM price level stream. The
/// venue suffix is either a configured name (e.g. `pricelevelstream:fermiswap`) or, for
/// auto-detected pAMMs, the venue address (e.g. `pricelevelstream:0x5979…`); every such protocol
/// maps to the generic `PropAMMSwapEncoder`.
pub const PRICE_LEVEL_STREAM_PREFIX: &str = "pricelevelstream:";

/// The executor-config key serving the whole price-level-stream protocol family: any
/// `pricelevelstream:{venue}` protocol without an exact entry of its own falls back to this one,
/// so a single configured executor address covers every pAMM, including auto-detected ones.
pub const PRICE_LEVEL_STREAM_KEY: &str = "pricelevelstream";

/// Protocol system prefix for components executed through a fallback router, which retries a
/// failing primary on the fallback protocol named in the swap's `user_data`. pAMM suffixes follow
/// `PRICE_LEVEL_STREAM_PREFIX`.
pub const FALLBACK_PREFIX: &str = "fallback:";

/// The executor-config key serving the whole fallback protocol family, mirroring
/// `PRICE_LEVEL_STREAM_KEY`.
pub const FALLBACK_KEY: &str = "fallback";

/// Config key of `TychoSubsidizingExecutor` and of its `payer_address`.
pub const SUBSIDY_KEY: &str = "subsidy";

/// Protocol system of the native token wrap/unwrap.
pub const NATIVE_WRAPPER_PROTOCOL_SYSTEM: &str = "native_wrapper";

/// Protocol system of BaiBai components.
pub const BAIBAI_PROTOCOL_SYSTEM: &str = "pamm:baibai";
/// Static attribute of a BaiBai component naming the pair's base token.
pub const BAIBAI_BASE_ATTRIBUTE: &str = "base";
/// Static attribute of a BaiBai component naming the pair's quote token.
pub const BAIBAI_QUOTE_ATTRIBUTE: &str = "quote";

/// BaiBai components executed through `BaibaiFallbackRouter`.
pub const BAIBAI_FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:pamm:baibai";

/// Protocol system of the Efficient PropAMM listing doors: one `IPropAMM` door per listing,
/// executed through the generic `PropAMMExecutor`.
pub const EFFICIENT_PROP_PROTOCOL_SYSTEM: &str = "pamm:efficient_prop";

/// Static attribute under which pAMM components carry the venue address a swap goes to.
pub const PAMM_ADDRESS_ATTRIBUTE: &str = "pamm_address";
/// Protocol system of ElFomoFi components.
pub const ELFOMOFI_PROTOCOL_SYSTEM: &str = "pamm:elfomofi";
/// ElFomoFi components executed through `ElfomofiFallbackRouter`.
pub const ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:pamm:elfomofi";
/// Protocol system of LiquidFi components.
pub const LIQUIDFI_PROTOCOL_SYSTEM: &str = "pamm:liquidfi";
/// Prefix of the static attribute of a LiquidFi component holding a discount voucher's
/// `pricingData` for one direction; the sold token's address follows, as `0x`-prefixed lowercase
/// hex. The feed renews the voucher about once a minute under the same component id, so encode with
/// the component from the snapshot that priced the route.
pub const LIQUIDFI_VOUCHER_ATTRIBUTE_PREFIX: &str = "voucher:";
/// The seconds a LiquidFi voucher must have left for a swap to carry it: the transaction has to
/// land before the deadline for the discount to apply. Below the margin the feed keeps before it
/// stops quoting with a voucher, so a route priced from a fresh snapshot still carries one.
pub const LIQUIDFI_VOUCHER_MIN_REMAINING_SECS: u64 = 15;
/// Protocol system of Hanji components.
pub const HANJI_PROTOCOL_SYSTEM: &str = "pamm:hanji";
/// Static attribute of a Hanji component holding the market's proxy orderbook.
pub const HANJI_ORDERBOOK_ATTRIBUTE: &str = "orderbook";
/// Hanji components executed through `HanjiFallbackRouter`.
pub const HANJI_FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:pamm:hanji";

/// Metric components executed through `MetricFallbackRouter`.
pub const METRIC_FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:rfq:metric";

/// Bebop components executed through `BebopFallbackRouter`.
pub const BEBOP_FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:rfq:bebop";

/// Hashflow components executed through `HashflowFallbackRouter`.
pub const HASHFLOW_FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:rfq:hashflow";

/// Native components executed through `NativeFallbackRouter`.
pub const NATIVE_FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:rfq:native";

/// Liquorice components executed through `LiquoriceFallbackRouter`.
pub const LIQUORICE_FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:rfq:liquorice";

/// Components whose fallback router runs a signed RFQ quote first, approving the venue itself and
/// forwarding the output.
pub const SIGNED_QUOTE_FALLBACK_PROTOCOL_SYSTEMS: [&str; 4] = [
    BEBOP_FALLBACK_PROTOCOL_SYSTEM,
    HASHFLOW_FALLBACK_PROTOCOL_SYSTEM,
    NATIVE_FALLBACK_PROTOCOL_SYSTEM,
    LIQUORICE_FALLBACK_PROTOCOL_SYSTEM,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// `get_encoder` matches on the prefix but looks the executor up under the key, so the two
    /// must name the same family.
    #[test]
    fn test_family_keys_and_prefixes_agree() {
        assert_eq!(format!("{PRICE_LEVEL_STREAM_KEY}:"), PRICE_LEVEL_STREAM_PREFIX);
        assert_eq!(format!("{FALLBACK_KEY}:"), FALLBACK_PREFIX);
        assert!(METRIC_FALLBACK_PROTOCOL_SYSTEM.starts_with(FALLBACK_PREFIX));
        assert!(BEBOP_FALLBACK_PROTOCOL_SYSTEM.starts_with(FALLBACK_PREFIX));
        assert!(HASHFLOW_FALLBACK_PROTOCOL_SYSTEM.starts_with(FALLBACK_PREFIX));
        assert!(NATIVE_FALLBACK_PROTOCOL_SYSTEM.starts_with(FALLBACK_PREFIX));
        assert!(LIQUORICE_FALLBACK_PROTOCOL_SYSTEM.starts_with(FALLBACK_PREFIX));
    }

    /// The timings only keep inline fetches off the encoding path while a timed-out refresh plus
    /// the retry that follows it still fit inside the maximum window age.
    #[test]
    fn test_one_timed_out_refresh_cannot_stale_the_window() {
        let slowest_recovery =
            ANGSTROM_API_TIMEOUT + ANGSTROM_ATTESTATION_REFRESH_INTERVAL + ANGSTROM_API_TIMEOUT;

        assert!(
            slowest_recovery <= ANGSTROM_ATTESTATION_MAX_AGE,
            "a single timed-out refresh leaves the window stale for {slowest_recovery:?}, past \
             the {ANGSTROM_ATTESTATION_MAX_AGE:?} maximum age"
        );
    }
}
