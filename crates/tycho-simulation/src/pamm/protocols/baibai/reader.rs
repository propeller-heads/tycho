//! Reads BaiBai v2.2 pairs over JSON-RPC: all pair data at one block, from one multicall.
//!
//! Each steady-state poll is one JSON-RPC batch sent as one HTTP request at the latest block:
//! - One `eth_getStorageAt` reading `BaibaiEntrypoint`'s EIP-1967 implementation slot, checked
//!   against the pinned `BaibaiRouterV2` implementation before any multicall answer is decoded.
//! - One `eth_getStorageAt` per registered `(base, vault)` reading word 0 of
//!   `PropVaultBase._pairs[base]` (slot 4) to check the `_CUSTOM_PRICER` status flag (`0x80`).
//! - One `Multicall3.aggregate3` reading the block number, timestamp, chain id, wiring between
//!   `BaibaiEntrypoint` and `PropVaultFactory` (`factory`, `quoteToken`, `ROUTER`, `QUOTE_TOKEN`,
//!   `DEFAULT_PRICER`), the routing table (`routedBases` when auto-discovering, plus `vaultsFor`
//!   for every tracked base), and for each registered `(base, vault)` its `isFactoryVault`,
//!   `isApprovedVault`, `getPairState(base)` and `callerSurchargePips(taker, base)`.
//!
//! When the routing table is uncached (first poll) or changes between polls (a base or vault is
//! registered or deregistered), the reader refreshes the routes and re-runs the single atomic
//! batch so every returned snapshot comes from one block.

use std::sync::{Arc, RwLock};

use alloy::{
    eips::BlockId,
    primitives::{b256, keccak256, Address, Bytes as AlloyBytes, B256, U256},
    providers::{
        bindings::IMulticall3::{
            aggregate3Call, getBlockNumberCall, getChainIdCall, getCurrentBlockTimestampCall,
            Call3, Result as Call3Result,
        },
        Provider, RootProvider, MULTICALL3_ADDRESS,
    },
    rpc::{
        client::BatchRequest,
        types::{TransactionInput, TransactionRequest},
    },
    sol,
    sol_types::SolCall,
};
use reqwest::Url;
use tracing::{debug, warn};

use crate::{
    pamm::protocols::baibai::{Deployment, MAX_VAULTS_PER_BASE},
    snapshot_feed::errors::FeedError,
};

/// EIP-1967's implementation slot, `keccak256("eip1967.proxy.implementation") - 1`.
pub(super) const IMPLEMENTATION_SLOT: B256 =
    b256!("360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc");

/// Storage slot of `PropVaultBase._pairs` (`mapping(address base => Pair)`).
pub(super) const PAIRS_MAPPING_SLOT: u64 = 4;

/// `PropVaultBase._CUSTOM_PRICER` bit (bit 7) in `Pair.status` (bits 168..175 of `_pairs[base]`
/// word 0). `PropVaultBase._prepare` branches on this flag rather than `Pair.pricer`.
pub(super) const STATUS_CUSTOM_PRICER: u8 = 0x80;

/// Storage slot of `PropVaultBase._pairs[base]` word 0 (`keccak256(abi.encode(base, 4))`).
pub(super) fn pair_storage_slot(base: Address) -> B256 {
    let mut buf = [0u8; 64];
    buf[12..32].copy_from_slice(base.as_slice());
    buf[56..64].copy_from_slice(&PAIRS_MAPPING_SLOT.to_be_bytes());
    keccak256(buf)
}

/// Extracts `Pair.status` (bits 168..175) from word 0 of `PropVaultBase._pairs[base]`.
pub(super) fn pair_status_from_word(word: U256) -> u8 {
    let shifted: U256 = word >> 168usize;
    (shifted & U256::from(0xFFu8)).to::<u8>()
}

/// Maximum topology-refresh loops inside a single poll before yielding a transient connection
/// error to retry on the next poll.
const MAX_TOPOLOGY_RETRIES: usize = 3;

/// Number of header/wiring calls at the start of every multicall (`SETTINGS_CALLS`).
const SETTINGS_CALLS: usize = 8;

/// Number of per-`(base, vault)` calls in a state multicall.
const VAULT_CALLS: usize = 4;

// BaiBai v2.2 router, factory and PropVault views (`IBaibaiV2.sol`).
//
// `PairConfig` has 28 static fields, exceeding `alloy::sol!`'s 24-element tuple bound. Because
// every field of `PairConfig` is static, its ABI encoding is 28 contiguous 32-byte words —
// wire-identical to `bytes32[28]` — which `DecodedPairConfig::from_words` decodes with explicit
// width checks.
sol! {
    #[derive(Debug)]
    struct TokenState {
        int128 cumAtoms;
        uint128 protocolFeesOwed;
        uint128 bucketAvail;
        uint128 bucketCap;
        uint64 refillRatePerSec;
        uint40 lastRefillTs;
    }

    #[derive(Debug)]
    struct PairStateView {
        bytes32[28] config;
        TokenState baseState;
        TokenState quoteState;
        uint256 word;
        int256 netAtoms;
        uint256 freeBaseBalance;
        uint256 freeQuoteBalance;
        bool b20Paused;
        bytes quoteData;
    }

    function factory() external view returns (address);
    function quoteToken() external view returns (address);
    function routedBases() external view returns (address[] memory);
    function vaultsFor(address base) external view returns (address[] memory);
    function ROUTER() external view returns (address);
    function QUOTE_TOKEN() external view returns (address);
    function DEFAULT_PRICER() external view returns (address);
    function isFactoryVault(address vault) external view returns (bool);
    function isApprovedVault(address vault) external view returns (bool);
    function getPairState(address base) external view returns (PairStateView memory);
    function callerSurchargePips(address caller, address base) external view returns (uint32);
}

/// Fields of `IBaibaiV2Types.PairConfig` read by the feed, decoded from its 28 static ABI words.
struct DecodedPairConfig {
    ref_sqrt_x96: U256,
    ref_epoch: u8,
    band_ppm: u32,
    offset_step_ppb: u32,
    lot: u128,
    age_step_pips: u16,
    age_slope_pips_per_block: u16,
    protocol_fee_pips: u16,
    b20_registry: Address,
    listed: bool,
    paused: bool,
    min_cliff_blocks: u16,
    max_age_blocks: u16,
    priority_tip_floor_mwei: u16,
    priority_pips_per_mwei: u16,
    priority_cap_pips: u16,
    pricer: Address,
    pricer_version: u16,
}

impl DecodedPairConfig {
    fn from_words(w: &[B256; 28]) -> Result<Self, FeedError> {
        let addr = |idx: usize, name: &str| -> Result<Address, FeedError> {
            let word = w[idx];
            if word[..12].iter().any(|&b| b != 0) {
                return Err(FeedError::Parsing(format!(
                    "BaiBai PairConfig.{name} has dirty upper bytes"
                )));
            }
            Ok(Address::from_word(word))
        };
        let uint = |idx: usize, bits: usize, name: &str| -> Result<U256, FeedError> {
            let v = U256::from_be_bytes(w[idx].0);
            if bits < 256 && v >= (U256::from(1u8) << bits) {
                return Err(FeedError::Parsing(format!(
                    "BaiBai PairConfig.{name} overflows uint{bits}"
                )));
            }
            Ok(v)
        };
        let flag = |idx: usize, name: &str| -> Result<bool, FeedError> {
            match uint(idx, 256, name)? {
                v if v.is_zero() => Ok(false),
                v if v == U256::from(1u8) => Ok(true),
                v => Err(FeedError::Parsing(format!("BaiBai PairConfig.{name} invalid bool {v}"))),
            }
        };
        Ok(Self {
            ref_sqrt_x96: uint(1, 160, "refSqrtX96")?,
            ref_epoch: uint(2, 8, "refEpoch")?.to::<u8>(),
            band_ppm: uint(3, 32, "bandPpm")?.to::<u32>(),
            offset_step_ppb: uint(4, 32, "offsetStepPpb")?.to::<u32>(),
            lot: uint(5, 96, "lot")?.to::<u128>(),
            age_step_pips: uint(6, 16, "ageStepPips")?.to::<u16>(),
            age_slope_pips_per_block: uint(7, 16, "ageSlopePipsPerBlock")?.to::<u16>(),
            protocol_fee_pips: uint(8, 16, "protocolFeePips")?.to::<u16>(),
            b20_registry: addr(12, "b20Registry")?,
            listed: flag(16, "listed")?,
            paused: flag(17, "paused")?,
            min_cliff_blocks: uint(18, 16, "minCliffBlocks")?.to::<u16>(),
            max_age_blocks: uint(19, 16, "maxAgeBlocks")?.to::<u16>(),
            priority_tip_floor_mwei: uint(20, 16, "priorityTipFloorMwei")?.to::<u16>(),
            priority_pips_per_mwei: uint(21, 16, "priorityPipsPerMwei")?.to::<u16>(),
            priority_cap_pips: uint(22, 16, "priorityCapPips")?.to::<u16>(),
            pricer: addr(26, "pricer")?,
            pricer_version: uint(27, 16, "pricerVersion")?.to::<u16>(),
        })
    }
}

/// Pair availability status reported by `PropVault.getPairState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VaultAvailability {
    Live,
    Unlisted,
    Paused,
    B20Paused,
}

/// One registered vault's snapshot for one base token at the read's block.
#[derive(Debug, Clone)]
pub(super) struct VaultPairRead {
    pub vault: Address,
    pub approved: bool,
    pub availability: VaultAvailability,
    pub pair_status: u8,
    pub pricer: Address,
    pub pricer_version: u16,
    pub b20_registry: Address,
    pub ref_sqrt_x96: U256,
    pub ref_epoch: u8,
    pub band_ppm: u32,
    pub offset_step_ppb: u32,
    pub lot: u128,
    pub min_cliff_blocks: u16,
    pub max_age_blocks: u16,
    pub age_step_pips: u16,
    pub age_slope_pips_per_block: u16,
    pub protocol_fee_pips: u16,
    pub priority_tip_floor_mwei: u16,
    pub priority_pips_per_mwei: u16,
    pub priority_cap_pips: u16,
    pub caller_surcharge_pips: u32,
    pub cum_atoms: i128,
    pub protocol_fees_owed: u128,
    pub base_bucket_avail: U256,
    pub quote_bucket_avail: U256,
    pub free_base: U256,
    pub free_quote: U256,
    pub word: U256,
    pub quote_data_len: usize,
}

/// All registered vaults for one base token, in router registration order.
#[derive(Debug, Clone)]
pub(super) struct PairRead {
    pub base: Address,
    pub vaults: Vec<VaultPairRead>,
}

/// Everything one atomic read returned, at one block.
#[derive(Debug, Clone)]
pub(super) struct BookRead {
    pub block_number: u64,
    pub timestamp: u64,
    pub pairs: Vec<PairRead>,
}

type RouteTable = Vec<(Address, Vec<Address>)>;

enum ReadOutcome {
    Complete(BookRead),
    /// The set of routed bases changed; discover `vaultsFor` for these bases.
    BasesChanged(Vec<Address>),
    /// The vaults registered for one or more tracked bases changed.
    VaultsChanged(RouteTable),
}

#[derive(Clone, derive_more::Debug)]
pub(super) struct BaibaiReader {
    #[debug(skip)]
    provider: RootProvider,
    /// Removed from transport errors before they are reported: see [`Self::connection_error`].
    #[debug(skip)]
    rpc_url: String,
    deployment: Deployment,
    /// Explicit base tokens configured by the caller, or `None` to discover from
    /// `BaibaiRouterV2.routedBases()`.
    bases: Option<Vec<Address>>,
    /// The caller whose `callerSurchargePips(taker, base)` is read on each vault.
    taker: Address,
    /// Cached `(base, vaults)` routing table verified on every poll so steady-state polls need
    /// only one HTTP request.
    #[debug(skip)]
    cached_routes: Arc<RwLock<Option<RouteTable>>>,
}

impl BaibaiReader {
    pub(super) fn new(
        rpc_url: Url,
        deployment: Deployment,
        bases: Option<Vec<Address>>,
        taker: Address,
    ) -> Self {
        Self {
            rpc_url: rpc_url.to_string(),
            provider: RootProvider::new_http(rpc_url),
            deployment,
            bases,
            taker,
            cached_routes: Arc::new(RwLock::new(None)),
        }
    }

    /// Reads every routed (or configured) base at the latest block. Fails fatally when the
    /// entrypoint proxy runs an unpinned implementation, when the node serves another chain, or
    /// when the deployment's wiring or getters no longer match BaiBai v2.2.
    pub(super) async fn read(&self) -> Result<BookRead, FeedError> {
        for _ in 0..MAX_TOPOLOGY_RETRIES {
            let routes = {
                self.cached_routes
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            };
            let routes = match routes {
                Some(routes) => routes,
                None => {
                    let discovered = self.discover_routes(None).await?;
                    *self
                        .cached_routes
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = Some(discovered.clone());
                    discovered
                }
            };
            match self.read_with_routes(&routes).await? {
                ReadOutcome::Complete(book) => return Ok(book),
                ReadOutcome::BasesChanged(new_bases) => {
                    debug!(
                        bases = new_bases.len(),
                        "BaiBai routedBases changed; refreshing vault topology"
                    );
                    let discovered = self
                        .discover_routes(Some(new_bases))
                        .await?;
                    *self
                        .cached_routes
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = Some(discovered);
                }
                ReadOutcome::VaultsChanged(new_routes) => {
                    debug!("BaiBai vaultsFor changed; re-reading snapshot with updated routes");
                    *self
                        .cached_routes
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = Some(new_routes);
                }
            }
        }
        Err(FeedError::Connection("BaiBai routing topology changed repeatedly during poll".into()))
    }

    /// Discovers `(base, vaults)` from `BaibaiRouterV2`. If `known_bases` is `None` and no
    /// explicit bases were configured, reads `routedBases()` first.
    async fn discover_routes(
        &self,
        known_bases: Option<Vec<Address>>,
    ) -> Result<RouteTable, FeedError> {
        let bases = match known_bases.or_else(|| self.bases.clone()) {
            Some(bases) => bases,
            None => self.read_routed_bases().await?,
        };
        if bases.is_empty() {
            return Ok(Vec::new());
        }
        let mut calls = Vec::with_capacity(SETTINGS_CALLS + bases.len());
        calls.extend(self.settings_calls());
        for &base in &bases {
            calls.push(call(self.deployment.entrypoint, vaultsForCall { base }.abi_encode(), true));
        }
        let (answers, _) = self.aggregate(calls, &[]).await?;
        let (settings_answers, route_answers) = answers.split_at(SETTINGS_CALLS);
        let _ = self.decode_settings(settings_answers)?;
        let mut table = Vec::with_capacity(bases.len());
        for (base, answer) in bases.into_iter().zip(route_answers) {
            let vaults = decode_vaults_for(base, answer)?;
            table.push((base, vaults));
        }
        Ok(table)
    }

    async fn read_routed_bases(&self) -> Result<Vec<Address>, FeedError> {
        let mut calls = Vec::with_capacity(SETTINGS_CALLS + 1);
        calls.extend(self.settings_calls());
        calls.push(call(self.deployment.entrypoint, routedBasesCall {}.abi_encode(), true));
        let (answers, _) = self.aggregate(calls, &[]).await?;
        let (settings_answers, rest) = answers.split_at(SETTINGS_CALLS);
        let _ = self.decode_settings(settings_answers)?;
        let [bases_answer] = rest else {
            return Err(FeedError::Parsing("BaiBai multicall answered too few calls".into()));
        };
        setting::<routedBasesCall>(bases_answer, "entrypoint's routedBases")
    }

    /// One atomic batch verifying settings, topology (`routedBases` / `vaultsFor`), factory
    /// membership/approval, `_pairs[base]` status flags, and every `(base, vault)` state at the
    /// latest block.
    async fn read_with_routes(&self, routes: &RouteTable) -> Result<ReadOutcome, FeedError> {
        let auto_discover = self.bases.is_none();
        let vault_pairs: usize = routes
            .iter()
            .map(|(_, vaults)| vaults.len())
            .sum();
        let mut calls = Vec::with_capacity(
            SETTINGS_CALLS + usize::from(auto_discover) + routes.len() + vault_pairs * VAULT_CALLS,
        );
        let mut storage_reads = Vec::with_capacity(vault_pairs);
        calls.extend(self.settings_calls());
        if auto_discover {
            calls.push(call(self.deployment.entrypoint, routedBasesCall {}.abi_encode(), true));
        }
        for (base, _) in routes {
            calls.push(call(
                self.deployment.entrypoint,
                vaultsForCall { base: *base }.abi_encode(),
                true,
            ));
        }
        for (base, vaults) in routes {
            let slot = pair_storage_slot(*base);
            for &vault in vaults {
                calls.extend(self.vault_calls(*base, vault));
                storage_reads.push((vault, slot));
            }
        }

        let (answers, status_words) = self
            .aggregate(calls, &storage_reads)
            .await?;
        let (settings_answers, rest) = answers.split_at(SETTINGS_CALLS);
        let (block_number, timestamp) = self.decode_settings(settings_answers)?;

        let rest = if auto_discover {
            let Some((bases_answer, tail)) = rest.split_first() else {
                return Err(FeedError::Parsing("BaiBai multicall answered too few calls".into()));
            };
            let current_bases =
                setting::<routedBasesCall>(bases_answer, "entrypoint's routedBases")?;
            let cached_bases: Vec<Address> = routes
                .iter()
                .map(|(base, _)| *base)
                .collect();
            if current_bases != cached_bases {
                return Ok(ReadOutcome::BasesChanged(current_bases));
            }
            tail
        } else {
            rest
        };

        let (vaults_for_answers, state_answers) = rest.split_at(routes.len());
        let mut updated_routes = Vec::with_capacity(routes.len());
        let mut routes_changed = false;
        for ((base, cached_vaults), answer) in routes.iter().zip(vaults_for_answers) {
            let current_vaults = decode_vaults_for(*base, answer)?;
            if &current_vaults != cached_vaults {
                routes_changed = true;
            }
            updated_routes.push((*base, current_vaults));
        }
        if routes_changed {
            return Ok(ReadOutcome::VaultsChanged(updated_routes));
        }

        let mut cursor = state_answers;
        let mut status_cursor = status_words.as_slice();
        let mut pairs = Vec::with_capacity(routes.len());
        for (base, vaults) in routes {
            if vaults.is_empty() {
                debug!(%base, "skipping base with no registered BaiBai vaults");
                continue;
            }
            let mut decoded_vaults = Vec::with_capacity(vaults.len());
            let mut pair_reverted = false;
            for &vault in vaults {
                if cursor.len() < VAULT_CALLS || status_cursor.is_empty() {
                    return Err(FeedError::Parsing(
                        "BaiBai multicall answered too few vault calls".into(),
                    ));
                }
                let (chunk, next) = cursor.split_at(VAULT_CALLS);
                cursor = next;
                let (&status_word, next_status) = status_cursor.split_first().unwrap();
                status_cursor = next_status;
                match decode_vault_pair(*base, vault, chunk, status_word)? {
                    Some(decoded) => decoded_vaults.push(decoded),
                    // Fail closed for the whole pair when any registered vault's getter reverts,
                    // without tearing down the feed for other healthy bases.
                    None => pair_reverted = true,
                }
            }
            if !pair_reverted {
                pairs.push(PairRead { base: *base, vaults: decoded_vaults });
            }
        }

        Ok(ReadOutcome::Complete(BookRead { block_number, timestamp, pairs }))
    }

    /// Block, timestamp, chain id, and the v2.2 wiring between `BaibaiEntrypoint` and
    /// `PropVaultFactory`.
    fn settings_calls(&self) -> [Call3; SETTINGS_CALLS] {
        let Deployment { entrypoint, factory, .. } = self.deployment;
        [
            call(MULTICALL3_ADDRESS, getBlockNumberCall {}.abi_encode(), false),
            call(MULTICALL3_ADDRESS, getCurrentBlockTimestampCall {}.abi_encode(), false),
            call(MULTICALL3_ADDRESS, getChainIdCall {}.abi_encode(), false),
            call(entrypoint, factoryCall {}.abi_encode(), true),
            call(entrypoint, quoteTokenCall {}.abi_encode(), true),
            call(factory, ROUTERCall {}.abi_encode(), true),
            call(factory, QUOTE_TOKENCall {}.abi_encode(), true),
            call(factory, DEFAULT_PRICERCall {}.abi_encode(), true),
        ]
    }

    /// Checks chain id first (on another chain the deployment addresses have no code), then
    /// verifies all v2.2 wiring against `self.deployment`, returning `(block_number, timestamp)`.
    fn decode_settings(&self, answers: &[Call3Result]) -> Result<(u64, u64), FeedError> {
        let Deployment { chain, entrypoint, factory, kinked_curve_pricer, quote, .. } =
            self.deployment;
        let [block_number, timestamp, chain_id, ep_factory, ep_quote, fac_router, fac_quote, fac_pricer] =
            answers
        else {
            return Err(FeedError::Parsing("BaiBai multicall answered too few calls".into()));
        };
        let served = to_u64(setting::<getChainIdCall>(chain_id, "chain id")?, "chain id")?;
        if served != chain.id() {
            return Err(FeedError::Fatal(format!(
                "BaiBai: the RPC node serves chain {served}, not the deployment's chain {}",
                chain.id()
            )));
        }
        wired::<factoryCall>(ep_factory, "entrypoint's factory", factory)?;
        wired::<quoteTokenCall>(ep_quote, "entrypoint's quoteToken", quote)?;
        wired::<ROUTERCall>(fac_router, "factory's ROUTER", entrypoint)?;
        wired::<QUOTE_TOKENCall>(fac_quote, "factory's QUOTE_TOKEN", quote)?;
        wired::<DEFAULT_PRICERCall>(fac_pricer, "factory's DEFAULT_PRICER", kinked_curve_pricer)?;
        let block_number = setting::<getBlockNumberCall>(block_number, "block number")?;
        let timestamp = setting::<getCurrentBlockTimestampCall>(timestamp, "timestamp")?;
        Ok((to_u64(block_number, "block number")?, to_u64(timestamp, "timestamp")?))
    }

    /// Factory membership/approval + vault pair state + taker surcharge for one `(base, vault)`.
    fn vault_calls(&self, base: Address, vault: Address) -> [Call3; VAULT_CALLS] {
        let factory = self.deployment.factory;
        [
            call(factory, isFactoryVaultCall { vault }.abi_encode(), true),
            call(factory, isApprovedVaultCall { vault }.abi_encode(), true),
            call(vault, getPairStateCall { base }.abi_encode(), true),
            call(vault, callerSurchargePipsCall { caller: self.taker, base }.abi_encode(), true),
        ]
    }

    /// Sends `calls` in one `aggregate3` at the latest block, batched with a read of
    /// `BaibaiEntrypoint`'s EIP-1967 implementation slot and any per-`(vault, base)` storage reads
    /// (`_pairs[base]` word 0). Fails fatally when the proxy runs an implementation other than its
    /// pin before decoding the multicall or storage answers.
    async fn aggregate(
        &self,
        calls: Vec<Call3>,
        storage_reads: &[(Address, B256)],
    ) -> Result<(Vec<Call3Result>, Vec<U256>), FeedError> {
        let expected = calls.len();
        let request = TransactionRequest::default()
            .to(MULTICALL3_ADDRESS)
            .input(TransactionInput::new(
                aggregate3Call { calls }
                    .abi_encode()
                    .into(),
            ));
        let latest = BlockId::latest();
        let client = self.provider.client();
        let mut batch = BatchRequest::new(client);
        let multicall = batch
            .add_call::<_, AlloyBytes>("eth_call", &(request, latest))
            .map_err(|e| self.connection_error("multicall", e))?;
        let slot = U256::from_be_bytes(IMPLEMENTATION_SLOT.0);
        let impl_read = batch
            .add_call::<_, U256>("eth_getStorageAt", &(self.deployment.entrypoint, slot, latest))
            .map_err(|e| self.connection_error("implementation slot", e))?;
        let mut extra_reads = Vec::with_capacity(storage_reads.len());
        for &(target, storage_slot) in storage_reads {
            let slot_u256 = U256::from_be_bytes(storage_slot.0);
            let read = batch
                .add_call::<_, U256>("eth_getStorageAt", &(target, slot_u256, latest))
                .map_err(|e| self.connection_error("pair status slot", e))?;
            extra_reads.push(read);
        }
        batch
            .send()
            .await
            .map_err(|e| self.connection_error("batch", e))?;

        let word = impl_read
            .await
            .map_err(|e| self.connection_error("implementation slot", e))?;
        let found = Address::from_word(B256::from(word));
        if found !=
            self.deployment
                .entrypoint_implementation
        {
            return Err(FeedError::Fatal(format!(
                "BaiBai: the Entrypoint proxy {} runs implementation {found}, not the pinned {}; \
                 the deployment was upgraded and the integration needs verifying against the new \
                 implementation",
                self.deployment.entrypoint,
                self.deployment
                    .entrypoint_implementation
            )));
        }

        let raw = multicall
            .await
            .map_err(|e| self.connection_error("multicall", e))?;
        let answers = aggregate3Call::abi_decode_returns(&raw)
            .map_err(|e| FeedError::Parsing(format!("BaiBai multicall: {e}")))?;
        if answers.len() != expected {
            return Err(FeedError::Parsing(format!(
                "BaiBai multicall answered {} of {expected} calls",
                answers.len()
            )));
        }
        let mut words = Vec::with_capacity(extra_reads.len());
        for read in extra_reads {
            words.push(
                read.await
                    .map_err(|e| self.connection_error("pair status slot", e))?,
            );
        }
        Ok((answers, words))
    }

    /// A transport failure, with the RPC URL removed: it commonly carries a key, and the HTTP
    /// client's errors quote the URL they failed on.
    fn connection_error(&self, what: &str, error: impl std::fmt::Display) -> FeedError {
        let error = error
            .to_string()
            .replace(&self.rpc_url, "<rpc url>");
        FeedError::Connection(format!("BaiBai {what}: {error}"))
    }
}

fn call(target: Address, data: Vec<u8>, allow_failure: bool) -> Call3 {
    Call3 { target, allowFailure: allow_failure, callData: AlloyBytes::from(data) }
}

fn decode_vaults_for(base: Address, answer: &Call3Result) -> Result<Vec<Address>, FeedError> {
    if !answer.success {
        return Err(deployment_changed(format!(
            "the entrypoint's vaultsFor getter reverted for {base}"
        )));
    }
    let vaults = decode::<vaultsForCall>(answer, "vaultsFor")?;
    if vaults.len() > MAX_VAULTS_PER_BASE {
        return Err(deployment_changed(format!(
            "{base} has {} registered vaults, more than MAX_VAULTS ({MAX_VAULTS_PER_BASE})",
            vaults.len()
        )));
    }
    Ok(vaults)
}

fn decode_vault_pair(
    base: Address,
    vault: Address,
    answers: &[Call3Result],
    status_word: U256,
) -> Result<Option<VaultPairRead>, FeedError> {
    let [is_factory_ans, is_approved_ans, state_ans, surcharge_ans] = answers else {
        return Err(FeedError::Parsing("BaiBai multicall answered too few vault calls".into()));
    };
    for (getter, answer) in [
        ("factory's isFactoryVault", is_factory_ans),
        ("factory's isApprovedVault", is_approved_ans),
    ] {
        if !answer.success {
            return Err(deployment_changed(format!(
                "the {getter} getter reverted for vault {vault} base {base}"
            )));
        }
    }
    let is_factory = decode::<isFactoryVaultCall>(is_factory_ans, "isFactoryVault")?;
    if !is_factory {
        return Err(deployment_changed(format!(
            "entrypoint routed base {base} to non-factory vault {vault}"
        )));
    }
    let approved = decode::<isApprovedVaultCall>(is_approved_ans, "isApprovedVault")?;
    // Vaults are immutable and deployment wiring is verified above; a reverting per-pair vault
    // getter (e.g. a base token whose `balanceOf` reverts inside `getPairState`) skips only this
    // pair instead of tearing down the whole feed.
    for (getter, answer) in
        [("vault's getPairState", state_ans), ("vault's callerSurchargePips", surcharge_ans)]
    {
        if !answer.success {
            warn!(
                %base,
                %vault,
                getter,
                "skipping BaiBai pair after vault getter reverted"
            );
            return Ok(None);
        }
    }
    let view = decode::<getPairStateCall>(state_ans, "getPairState")?;
    let caller_surcharge_pips =
        decode::<callerSurchargePipsCall>(surcharge_ans, "callerSurchargePips")?;

    let cfg = DecodedPairConfig::from_words(&view.config)?;
    let availability = if !cfg.listed {
        VaultAvailability::Unlisted
    } else if cfg.paused {
        VaultAvailability::Paused
    } else if view.b20Paused {
        VaultAvailability::B20Paused
    } else {
        VaultAvailability::Live
    };

    Ok(Some(VaultPairRead {
        vault,
        approved,
        availability,
        pair_status: pair_status_from_word(status_word),
        pricer: cfg.pricer,
        pricer_version: cfg.pricer_version,
        b20_registry: cfg.b20_registry,
        ref_sqrt_x96: cfg.ref_sqrt_x96,
        ref_epoch: cfg.ref_epoch,
        band_ppm: cfg.band_ppm,
        offset_step_ppb: cfg.offset_step_ppb,
        lot: cfg.lot,
        min_cliff_blocks: cfg.min_cliff_blocks,
        max_age_blocks: cfg.max_age_blocks,
        age_step_pips: cfg.age_step_pips,
        age_slope_pips_per_block: cfg.age_slope_pips_per_block,
        protocol_fee_pips: cfg.protocol_fee_pips,
        priority_tip_floor_mwei: cfg.priority_tip_floor_mwei,
        priority_pips_per_mwei: cfg.priority_pips_per_mwei,
        priority_cap_pips: cfg.priority_cap_pips,
        caller_surcharge_pips,
        cum_atoms: view.baseState.cumAtoms,
        protocol_fees_owed: view.quoteState.protocolFeesOwed,
        base_bucket_avail: U256::from(view.baseState.bucketAvail),
        quote_bucket_avail: U256::from(view.quoteState.bucketAvail),
        free_base: view.freeBaseBalance,
        free_quote: view.freeQuoteBalance,
        word: view.word,
        quote_data_len: view.quoteData.len(),
    }))
}

fn setting<C: SolCall>(answer: &Call3Result, what: &str) -> Result<C::Return, FeedError> {
    if !answer.success {
        return Err(deployment_changed(format!("the {what} getter reverted")));
    }
    decode::<C>(answer, what)
}

fn wired<C: SolCall<Return = Address>>(
    answer: &Call3Result,
    what: &str,
    expected: Address,
) -> Result<(), FeedError> {
    let found = setting::<C>(answer, what)?;
    if found != expected {
        return Err(deployment_changed(format!("the {what} is {found}, not {expected}")));
    }
    Ok(())
}

fn deployment_changed(what: impl std::fmt::Display) -> FeedError {
    FeedError::Fatal(format!(
        "BaiBai: {what}; the deployment changed and the integration needs updating"
    ))
}

fn to_u64(value: U256, what: &str) -> Result<u64, FeedError> {
    value
        .try_into()
        .map_err(|e| FeedError::Parsing(format!("BaiBai {what} {value}: {e}")))
}

fn decode<C: SolCall>(answer: &Call3Result, what: &str) -> Result<C::Return, FeedError> {
    C::abi_decode_returns(&answer.returnData)
        .map_err(|e| FeedError::Parsing(format!("BaiBai {what}: {e}")))
}

#[cfg(test)]
mod tests {
    use alloy::primitives::{address, uint};

    use super::*;

    #[test]
    fn pair_storage_slot_and_status_match_on_chain_layout() {
        let weth = address!("4200000000000000000000000000000000000006");
        let nvdac = address!("b20000000000000000000078ee7ce2fE4908108C");
        assert_eq!(
            pair_storage_slot(weth),
            b256!("3f674467df582d3de9c81a51d703d3b3f62f0ca41078e222c2b763fb3b660de8")
        );
        assert_eq!(
            pair_storage_slot(nvdac),
            b256!("2383c32a78a8d2f7ee4137581dae95ca8647f225cf4600851110362dff765396")
        );
        // Live Base block 64,740,000 `_pairs[base]` word 0 for WETH (status 0x09) and NVDAc (0x0d).
        let weth_word =
            uint!(0x00c800c80018001100000906ae1d9382252493e2139f3a3125e2f7f7380e10ec_U256);
        let nvdac_word =
            uint!(0x006400c80294001100000d070e8ab076f3b499dd41acfda9f6d90cd1ad5b6796_U256);
        assert_eq!(pair_status_from_word(weth_word), 0x09);
        assert_eq!(pair_status_from_word(nvdac_word), 0x0d);
        assert_eq!(pair_status_from_word(weth_word) & STATUS_CUSTOM_PRICER, 0);
        assert_eq!(
            pair_status_from_word(weth_word | (U256::from(STATUS_CUSTOM_PRICER) << 168)) &
                STATUS_CUSTOM_PRICER,
            STATUS_CUSTOM_PRICER
        );
    }
}
