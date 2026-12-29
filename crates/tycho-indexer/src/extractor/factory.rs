use std::{
    collections::HashMap,
    path::Path,
    str::FromStr,
    sync::{Arc, RwLock},
};

use anyhow::Context;
use aws_config::meta::region::RegionProviderChain;
use aws_sdk_s3::Client;
use chrono::Duration;
use prost::Message;
use serde::Deserialize;
use tokio::{runtime::Handle, sync::oneshot};
use tracing::info;
use tycho_common::{
    models::{
        blockchain::Block, Address, Chain, ExtractorIdentity, FinancialType, ImplementationType,
        ProtocolType,
    },
    storage::{BlockIdentifier, ChainGateway, StorageError},
    Bytes,
};
use tycho_ethereum::{
    rpc::EthereumRpcClient,
    services::{
        account_extractor::EVMAccountExtractor, entrypoint_tracer::tracer::EVMEntrypointService,
        token_pre_processor::EthereumTokenPreProcessor,
    },
};
use tycho_storage::postgres::{cache::CachedGateway, InstancePlan};

use crate::{
    extractor::{
        chain_state::ChainState,
        dynamic_contract_indexer::{
            dci::DynamicContractIndexer, hooks::hooks_dci_builder::UniswapV4HookDCIBuilder,
        },
        pause::PauseRegistry,
        post_processors::POST_PROCESSOR_REGISTRY,
        protocol_cache::ProtocolMemoryCache,
        protocol_extractor::{ExtractorPgGateway, ProtocolExtractor, ResumeFrom},
        runner::{compute_start_block, DCIPlugin, ExtractorRunner, RunnerState},
        writer_status::WriterStatus,
        ExtractionError, Extractor,
    },
    pb::sf::substreams::v1::Package,
    substreams::{stream::SubstreamsStream, SubstreamsAuth, SubstreamsEndpoint},
};

#[derive(Debug, Deserialize, Clone)]
pub struct ProtocolTypeConfig {
    name: String,
    financial_type: FinancialType,
}

impl ProtocolTypeConfig {
    pub fn new(name: String, financial_type: FinancialType) -> Self {
        Self { name, financial_type }
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DCIType {
    /// RPC DCI plugin — uses the RPC endpoint to fetch account data.
    #[serde(rename = "rpc")]
    #[expect(clippy::upper_case_acronyms, reason = "public API; renaming is a breaking change")]
    RPC,
    /// UniswapV4Hooks DCI plugin — wraps RPC DCI and generates hook entry points for tracing.
    UniswapV4Hooks { pool_manager_address: String },
}

/// An account the indexer writes before it starts streaming, so that a test can index from a
/// block after the account's creation.
///
/// Written as `<address>` to read the account's full storage, or as `<address>:<slot>:<slot>` to
/// read only the listed slots (`<address>:` reads none). In a YAML config it is either that
/// string or a map with `address` and `slots`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "InitializedAccountConfig")]
pub struct InitializedAccount {
    pub address: Address,
    /// The 32-byte storage slots to read with `eth_getStorageAt`. `None` reads the full storage
    /// with `debug_storageRangeAt`, which some nodes do not serve. An empty list reads no
    /// storage.
    pub slots: Option<Vec<Bytes>>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum InitializedAccountError {
    #[error("initialized account `{spec}`: {reason}")]
    InvalidHex { spec: String, reason: String },
    #[error("initialized account address `{0}` is not 20 bytes")]
    AddressLength(String),
    #[error("initialized account storage slot `{0}` is longer than 32 bytes")]
    SlotLength(String),
    #[error("initialized account `{0}` lists an empty storage slot")]
    EmptySlot(String),
}

#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "an address, or a map with `address` and `slots`; quote hex values, e.g. \"0x5\""
)]
enum InitializedAccountConfig {
    Spec(String),
    Slots { address: String, slots: Vec<String> },
}

impl TryFrom<InitializedAccountConfig> for InitializedAccount {
    type Error = InitializedAccountError;

    fn try_from(config: InitializedAccountConfig) -> Result<Self, Self::Error> {
        match config {
            InitializedAccountConfig::Spec(spec) => spec.parse(),
            InitializedAccountConfig::Slots { address, slots } => {
                listed(&address, slots.iter().map(String::as_str))
            }
        }
    }
}

impl FromStr for InitializedAccount {
    type Err = InitializedAccountError;

    fn from_str(spec: &str) -> Result<Self, Self::Err> {
        let Some((address, slots)) = spec.split_once(':') else {
            return Ok(Self { address: parse_account_address(spec)?, slots: None });
        };
        if slots.is_empty() {
            return listed(address, []);
        }
        listed(address, slots.split(':'))
    }
}

/// An account that reads only the listed storage slots.
fn listed<'a>(
    address: &str,
    slots: impl IntoIterator<Item = &'a str>,
) -> Result<InitializedAccount, InitializedAccountError> {
    let slots = slots
        .into_iter()
        .map(|slot| parse_storage_slot(address, slot))
        .collect::<Result<_, _>>()?;
    Ok(InitializedAccount { address: parse_account_address(address)?, slots: Some(slots) })
}

impl From<Address> for InitializedAccount {
    fn from(address: Address) -> Self {
        Self { address, slots: None }
    }
}

fn parse_hex(spec: &str) -> Result<Bytes, InitializedAccountError> {
    Bytes::from_str(spec).map_err(|err| InitializedAccountError::InvalidHex {
        spec: spec.to_string(),
        reason: err.to_string(),
    })
}

fn parse_account_address(spec: &str) -> Result<Address, InitializedAccountError> {
    let address = parse_hex(spec)?;
    if address.len() != 20 {
        return Err(InitializedAccountError::AddressLength(spec.to_string()));
    }
    Ok(address)
}

/// Parses a storage slot and left-pads it to 32 bytes, so `0x5` names slot 5.
fn parse_storage_slot(address: &str, spec: &str) -> Result<Bytes, InitializedAccountError> {
    if spec.is_empty() {
        return Err(InitializedAccountError::EmptySlot(address.to_string()));
    }
    let digits = spec.strip_prefix("0x").unwrap_or(spec);
    let even_digits = if digits.len() % 2 == 1 { format!("0{digits}") } else { digits.to_string() };
    let slot = Bytes::from_str(&even_digits).map_err(|err| {
        InitializedAccountError::InvalidHex { spec: spec.to_string(), reason: err.to_string() }
    })?;
    if slot.len() > 32 {
        return Err(InitializedAccountError::SlotLength(spec.to_string()));
    }
    Ok(slot.lpad(32, 0))
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct ExtractorConfig {
    pub name: String,
    #[serde(deserialize_with = "deserialize_chain")]
    pub chain: Chain,
    pub implementation_type: ImplementationType,
    pub sync_batch_size: usize,
    pub start_block: i64,
    pub stop_block: Option<i64>,
    pub protocol_types: Vec<ProtocolTypeConfig>,
    pub spkg: String,
    pub module_name: String,
    #[serde(default)]
    pub initialized_accounts: Vec<InitializedAccount>,
    #[serde(default)]
    pub initialized_accounts_block: u64,
    #[serde(default)]
    pub dci_plugin: Option<DCIType>,
    #[serde(default)]
    pub post_processor: Option<String>,
    #[serde(default)]
    pub max_restarts: Option<u32>,
}

impl ExtractorConfig {
    #[expect(
        clippy::too_many_arguments,
        reason = "constructor takes one argument per field of the extractor YAML config"
    )]
    pub fn new(
        name: String,
        chain: Chain,
        implementation_type: ImplementationType,
        sync_batch_size: usize,
        start_block: i64,
        stop_block: Option<i64>,
        protocol_types: Vec<ProtocolTypeConfig>,
        spkg: String,
        module_name: String,
        initialized_accounts: Vec<InitializedAccount>,
        initialized_accounts_block: u64,
        post_processor: Option<String>,
        dci_plugin: Option<DCIType>,
        max_restarts: Option<u32>,
    ) -> Self {
        Self {
            name,
            chain,
            implementation_type,
            sync_batch_size,
            start_block,
            stop_block,
            protocol_types,
            spkg,
            module_name,
            initialized_accounts,
            initialized_accounts_block,
            post_processor,
            dci_plugin,
            max_restarts,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The chain this extractor runs on, as resolved from config against the custom-chain registry
    /// at parse time.
    pub fn chain(&self) -> Chain {
        self.chain
    }
}

/// Deserializes a chain from a bare name. Built-in names map to their variant; any other name is
/// resolved via [`Chain::custom`] against the process-wide custom-chain registry, so an unknown
/// name fails here. The registry must be installed (from `chains.yaml`) before parsing.
fn deserialize_chain<'de, D>(deserializer: D) -> Result<Chain, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let name = String::deserialize(deserializer)?;
    match Chain::builtin_from_str(&name) {
        Some(chain) => Ok(chain),
        None => Chain::custom(&name).map_err(serde::de::Error::custom),
    }
}

/// Holds the config and all dependencies needed to build an extractor from scratch.
///
/// Designed for repeated use: each call to `build_runner` produces a fresh `ProtocolExtractor`
/// with a new `ReorgBuffer` and DCI plugin — suitable for restart after failure.
///
/// Reused across restarts:
/// - `protocol_cache`: one chain-wide instance shared by every extractor, populated once by the
///   caller; Arc-based so cloning is cheap and all runs share the same live cache. The TTL
///   mechanism refreshes stale entries automatically.
/// - `chain_state`: estimated once at construction (block number via RPC); `Copy` so each run gets
///   its own copy at no cost.
/// - `cached_gw`: each `build_runner` call binds a fresh gateway to the active instance with the
///   extractor's label, via `for_instance()` (fresh `open_tx`; shared write channel to
///   `DBCacheWriteExecutor`).
/// - `token_pre_processor`, `rpc_client`: stateless RPC wrappers.
/// - `pause_registry`: one per process, shared by every extractor.
pub struct ExtractorFactory {
    pub(super) config: ExtractorConfig,
    endpoint_url: String,
    s3_bucket: Option<String>,
    auth: SubstreamsAuth,
    chain: Chain,
    cached_gw: CachedGateway,
    token_pre_processor: EthereumTokenPreProcessor,
    rpc_client: EthereumRpcClient,
    database_insert_batch_size: usize,
    pub(super) partial_blocks: bool,
    runtime_handle: Option<Handle>,
    protocol_cache: ProtocolMemoryCache,
    chain_state: ChainState,
    writer_status: WriterStatus,
    /// Where the next build resumes, taken by that build. A build without one reads its cursor
    /// from the database.
    next_resume: std::sync::Mutex<Option<ResumeFrom>>,
    pause_registry: Arc<RwLock<PauseRegistry>>,
}

impl ExtractorFactory {
    /// Creates the factory, making one RPC call to fetch the current block number.
    ///
    /// The `protocol_cache` holds the whole chain's token and component universe, so callers
    /// must pass one shared, already populated instance to every factory on the chain instead
    /// of populating one per extractor. Both `chain_state` and the cache are reused across all
    /// subsequent restarts.
    #[expect(
        clippy::too_many_arguments,
        reason = "wires every dependency of an extractor; the dependencies are distinct and owned by the caller"
    )]
    pub async fn create(
        config: ExtractorConfig,
        endpoint_url: String,
        s3_bucket: Option<String>,
        auth: SubstreamsAuth,
        chain: Chain,
        cached_gw: CachedGateway,
        token_pre_processor: EthereumTokenPreProcessor,
        rpc_client: EthereumRpcClient,
        database_insert_batch_size: usize,
        partial_blocks: bool,
        runtime_handle: Option<Handle>,
        protocol_cache: ProtocolMemoryCache,
        pause_registry: Arc<RwLock<PauseRegistry>>,
    ) -> Result<Self, ExtractionError> {
        let block_number = rpc_client
            .get_block_number()
            .await
            .map_err(|e| ExtractionError::Setup(format!("Failed to get block number: {e}")))?;
        let chain_state = ChainState::new(
            chrono::Local::now().naive_utc(),
            block_number,
            chain.block_time_secs(),
        );

        Ok(Self {
            config,
            endpoint_url,
            s3_bucket,
            auth,
            chain,
            cached_gw,
            token_pre_processor,
            rpc_client,
            database_insert_batch_size,
            partial_blocks,
            runtime_handle,
            protocol_cache,
            chain_state,
            writer_status: WriterStatus::leader(),
            next_resume: std::sync::Mutex::new(None),
            pause_registry,
        })
    }

    /// Makes the next extractor this factory builds resume from `resume` instead of the cursor
    /// in the database. A build after it reads the database again, unless this is called again.
    pub fn resume_next_build_from(&self, resume: ResumeFrom) {
        *self
            .next_resume
            .lock()
            .expect("next resume lock poisoned") = Some(resume);
    }

    /// Takes the resume point set with [`Self::resume_next_build_from`], or
    /// [`ResumeFrom::Database`] without one.
    fn take_next_resume(&self) -> ResumeFrom {
        self.next_resume
            .lock()
            .expect("next resume lock poisoned")
            .take()
            .unwrap_or(ResumeFrom::Database)
    }

    /// Makes every extractor this factory builds commit or follow according to
    /// `writer_status`. Without this call the extractors commit as the only writer.
    pub fn with_writer_status(mut self, writer_status: WriterStatus) -> Self {
        self.writer_status = writer_status;
        self
    }

    /// Returns the writer status the extractors of this factory commit or follow by.
    pub(super) fn writer_status(&self) -> &WriterStatus {
        &self.writer_status
    }

    /// Builds a fresh, ready-to-run [`ExtractorRunner`].
    ///
    /// Creates a fresh gateway instance, constructs the DCI plugin if configured, and establishes
    /// the Substreams stream from the last committed block (or the config start block on first
    /// run). The protocol cache and chain state are reused from factory construction.
    pub(crate) async fn build_runner(
        &self,
        runner_state: RunnerState,
        stop_rx: oneshot::Receiver<()>,
    ) -> Result<ExtractorRunner, ExtractionError> {
        // The label comes from the package this build streams, so a package replaced on disk
        // never writes into the instance of the former one.
        let (spkg, label) = load_labelled_spkg(&self.config, self.s3_bucket.as_deref()).await?;
        let instance = match self
            .cached_gw
            .plan_instance(&self.config.name, &label)
            .await?
        {
            InstancePlan::Run(instance) => instance,
            plan @ (InstancePlan::Activate(_) |
            InstancePlan::Create |
            InstancePlan::Switch(_) |
            InstancePlan::CatchUp(_)) => {
                return Err(ExtractionError::Setup(format!(
                    "Extractor {} cannot run instance {label} yet: the database writer has not \
                     made it active ({plan:?})",
                    self.config.name
                )));
            }
        };
        let fresh_gw = self.cached_gw.for_instance(instance);

        // Protocol types from config.
        let protocol_types: HashMap<String, ProtocolType> = self
            .config
            .protocol_types
            .iter()
            .map(|pt| {
                (
                    pt.name.clone(),
                    ProtocolType::new(
                        pt.name.clone(),
                        pt.financial_type.clone(),
                        None,
                        self.config.implementation_type.clone(),
                    ),
                )
            })
            .collect();

        // Storage gateway for this extractor.
        let gw = ExtractorPgGateway::new(
            &self.config.name,
            &self.config.name,
            self.config.chain,
            self.config.sync_batch_size,
            fresh_gw.clone(),
        );

        // Optional post-processor.
        let post_processor = self
            .config
            .post_processor
            .as_deref()
            .map(|name| {
                POST_PROCESSOR_REGISTRY
                    .get(name)
                    .cloned()
                    .ok_or_else(|| {
                        ExtractionError::Setup(format!(
                            "Post processor '{name}' not found in registry"
                        ))
                    })
            })
            .transpose()?;

        // The protocol extractor reads its cursor before the DCI plugin loads its state, so
        // the stream never starts above the block of that state.
        let mut extractor =
            ProtocolExtractor::<ExtractorPgGateway, EthereumTokenPreProcessor, DCIPlugin<_>>::new(
                gw,
                self.database_insert_batch_size,
                &self.config.name,
                self.config.chain,
                self.chain_state,
                self.config.name.clone(),
                self.protocol_cache.clone(),
                protocol_types,
                self.token_pre_processor.clone(),
                post_processor,
                self.writer_status.clone(),
                self.take_next_resume(),
            )
            .await?;

        // Optional DCI plugin.
        let dci_plugin = match self.config.dci_plugin.as_ref() {
            None => None,
            Some(DCIType::RPC) => {
                let mut rpc_dci = Self::create_rpc_dci(
                    &self.rpc_client,
                    self.config.chain,
                    self.config.name.clone(),
                    &fresh_gw,
                )?;
                rpc_dci.initialize().await?;
                Some(DCIPlugin::Standard(rpc_dci))
            }
            Some(DCIType::UniswapV4Hooks { pool_manager_address }) => {
                // random address to deploy our mini router to
                let router_address = Address::from("0x2e234DAe75C793f67A35089C9d99245E1C58470b");
                let pool_manager = Address::from(pool_manager_address.as_str());

                let base_dci = Self::create_rpc_dci(
                    &self.rpc_client,
                    self.config.chain,
                    self.config.name.clone(),
                    &fresh_gw,
                )?;

                let mut hooks_dci = UniswapV4HookDCIBuilder::new(
                    base_dci,
                    &self.rpc_client,
                    router_address,
                    pool_manager,
                    fresh_gw.clone(),
                    self.config.chain,
                )
                .pause_after_retries(3)
                .max_retries(5)
                .build()?;

                hooks_dci.initialize().await?;
                Some(DCIPlugin::UniswapV4Hooks(Box::new(hooks_dci)))
            }
        };

        if let Some(dci_plugin) = dci_plugin {
            extractor = extractor.with_dci_plugin(dci_plugin);
        }
        extractor = extractor.with_pause_registry(self.pause_registry.clone());
        let extractor = Arc::new(extractor);

        let endpoint = Arc::new(
            SubstreamsEndpoint::new(&self.endpoint_url, &self.auth)
                .await
                .map_err(|err| ExtractionError::SubstreamsError(err.to_string()))?,
        );

        // Determine the start block.
        //
        // We resume from (last_committed + 1) rather than using a cursor so that a restarted
        // extractor always replays at least from the last finalized block. The cursor is only
        // maintained inside SubstreamsStream for hot reconnections within a single run.
        let last_block = extractor
            .get_last_processed_block()
            .await;
        let start_block = compute_start_block(last_block.as_ref(), self.config.start_block)?;
        if let Some(block) = &last_block {
            info!(
                start_block,
                last_committed_block = block.number,
                config_start_block = self.config.start_block,
                "Fresh start: resuming from block after last committed"
            );
        } else {
            // A new extractor stamps its first block against the block before it, like the
            // extractors that already processed that block.
            let first_block = u64::try_from(start_block).map_err(|_negative| {
                ExtractionError::Setup(format!("start block {start_block} must not be negative"))
            })?;
            let blocks =
                earlier_blocks_in_second(&self.rpc_client, self.config.chain, first_block).await?;
            let Some((first, earlier)) = blocks.split_last() else {
                return Err(ExtractionError::Setup(format!("No block {first_block} on the node")));
            };
            check_stored_block(&fresh_gw, first).await?;
            if let Some(before) = earlier.last() {
                info!(
                    start_block,
                    reference_ts = %before.ts,
                    "New extractor: stamps its first block after the block before it"
                );
                extractor
                    .set_block_before_start(before.clone())
                    .await;
            }
        }

        let stream = SubstreamsStream::new(
            endpoint,
            None, // No cursor on fresh start.
            Some(spkg),
            self.config.module_name.clone(),
            start_block,
            u64::try_from(self.config.stop_block.unwrap_or(0)).map_err(|_overflow| {
                ExtractionError::Setup(format!(
                    "stop block {:?} must not be negative",
                    self.config.stop_block
                ))
            })?,
            false, // final_block_only: not exposed in config, always false.
            extractor.get_id().to_string(),
            self.partial_blocks,
        );

        Ok(ExtractorRunner::new(
            extractor,
            stream,
            runner_state,
            stop_rx,
            self.runtime_handle.clone(),
            self.partial_blocks,
        ))
    }

    pub fn extractor_id(&self) -> ExtractorIdentity {
        ExtractorIdentity::new(self.chain, &self.config.name)
    }

    /// Creates a RPC-based `DynamicContractIndexer` with account extractor and tracer configured.
    ///
    /// The returned indexer is not initialized: the caller must call `initialize` on it, or on
    /// the plugin that wraps it, before it processes a block.
    fn create_rpc_dci(
        rpc_client: &EthereumRpcClient,
        chain: Chain,
        extractor_name: String,
        cached_gw: &CachedGateway,
    ) -> Result<
        DynamicContractIndexer<EVMAccountExtractor, EVMEntrypointService, CachedGateway>,
        ExtractionError,
    > {
        let account_extractor = EVMAccountExtractor::new(rpc_client, chain);

        let tracer_rpc_client = if let Ok(tracer_rpc_url) = std::env::var("TRACE_RPC_URL") {
            EthereumRpcClient::new(&tracer_rpc_url).map_err(|err| {
                ExtractionError::Setup(format!(
                    "Failed to create RPC client for {tracer_rpc_url}: {err}"
                ))
            })?
        } else {
            rpc_client.clone()
        };

        let max_retries = std::env::var("TRACE_MAX_RETRIES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3);

        let retry_delay_ms = std::env::var("TRACE_RETRY_DELAY_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(200);

        let tracer =
            EVMEntrypointService::new_with_config(&tracer_rpc_client, max_retries, retry_delay_ms);

        let rpc_dci = DynamicContractIndexer::new(
            chain,
            extractor_name,
            cached_gw.clone(),
            account_extractor,
            tracer,
        );
        Ok(rpc_dci)
    }
}

/// Most blocks before a block that [`earlier_blocks_in_second`] reads in its second.
const MAX_BLOCKS_PER_SECOND: usize = 1_000;

/// Reads from the node the blocks of the second of block `number`, up to and including
/// `number`, oldest first, with the timestamp every extractor stamps on them.
///
/// On a fast chain several blocks share one second. Each extractor stamps such a block one
/// microsecond after the block before it, so the i-th block of a second gets the second plus
/// i µs. The stamp depends only on the chain, never on what is stored.
pub async fn earlier_blocks_in_second(
    rpc: &EthereumRpcClient,
    chain: Chain,
    number: u64,
) -> Result<Vec<Block>, ExtractionError> {
    let read = |number| async move {
        rpc.get_block(number, chain)
            .await
            .map_err(|err| ExtractionError::Setup(err.to_string()))
    };
    let last = read(number).await?;
    let second = last.ts;

    let mut blocks = vec![last];
    for earlier in (0..number).rev() {
        let block = read(earlier).await?;
        if block.ts != second {
            break;
        }
        if blocks.len() > MAX_BLOCKS_PER_SECOND {
            return Err(ExtractionError::Setup(format!(
                "More than {MAX_BLOCKS_PER_SECOND} blocks share the second of block {number}"
            )));
        }
        blocks.push(block);
    }
    blocks.reverse();

    let mut ts = second;
    for block in &mut blocks {
        block.ts = ts;
        ts += Duration::microseconds(1);
    }
    Ok(blocks)
}

/// Fails when `block` is stored with another timestamp.
///
/// A new extractor and account initialisation stamp their first block from the node. Versions refer
/// to their block by timestamp, so a stored row with another timestamp would make them refer to a
/// timestamp that no stored block has. The blocks after the first one are stamped from it, so one
/// check at start is enough.
pub async fn check_stored_block(
    gateway: &(impl ChainGateway + Sync),
    block: &Block,
) -> Result<(), ExtractionError> {
    match gateway
        .get_block(&BlockIdentifier::Hash(block.hash.clone()))
        .await
    {
        Ok(stored) if stored.ts != block.ts => Err(ExtractionError::Setup(format!(
            "Block {} ({}) is stored with timestamp {}, but the chain gives it {}: correct the \
             stored timestamp",
            block.number, block.hash, stored.ts, block.ts
        ))),
        Ok(_) | Err(StorageError::NotFound(..)) => Ok(()),
        Err(err) => Err(ExtractionError::Storage(err)),
    }
}

/// Reads the spkg of `config`'s extractor, downloading it from `s3_bucket` first when the file is
/// missing. Returns it with the label of the instance the extractor runs: the version of the
/// package, as `substreams.yaml` sets it under `package.version`.
///
/// # Errors
///
/// Returns [`ExtractionError::Setup`] when the spkg is missing or has no package version, and
/// [`ExtractionError::SubstreamsError`] when the file cannot be read or decoded.
pub async fn load_labelled_spkg(
    config: &ExtractorConfig,
    s3_bucket: Option<&str>,
) -> Result<(Package, String), ExtractionError> {
    let path = &config.spkg;
    ensure_spkg(path, s3_bucket).await?;
    let content = std::fs::read(path).map_err(|err| {
        ExtractionError::SubstreamsError(format!("Failed to read spkg {path}: {err}"))
    })?;
    let spkg = Package::decode(content.as_ref()).map_err(|err| {
        ExtractionError::SubstreamsError(format!("Failed to decode spkg {path}: {err}"))
    })?;
    // Substreams lists the package itself first, before the packages it imports.
    let version = spkg
        .package_meta
        .first()
        .map(|meta| meta.version.clone())
        .filter(|version| !version.is_empty());
    let Some(label) = version else {
        return Err(ExtractionError::Setup(format!(
            "spkg {path} of extractor {} has no package version; set package.version in its \
             substreams.yaml",
            config.name
        )));
    };
    Ok((spkg, label))
}

async fn ensure_spkg(spkg_path: &str, s3_bucket: Option<&str>) -> Result<(), ExtractionError> {
    if !Path::new(spkg_path).exists() {
        download_file_from_s3(
            s3_bucket.ok_or_else(|| {
                ExtractionError::Setup(format!("Missing spkg and s3 bucket config for {spkg_path}"))
            })?,
            spkg_path,
            Path::new(spkg_path),
        )
        .await
        .map_err(|e| {
            ExtractionError::Setup(format!("Failed to download {spkg_path} from s3. {e}"))
        })?;
    }
    Ok(())
}

async fn download_file_from_s3(
    bucket: &str,
    key: &str,
    download_path: &Path,
) -> anyhow::Result<()> {
    info!("Downloading file from s3: {}/{} to {:?}", bucket, key, download_path);

    let region_provider = RegionProviderChain::default_provider().or_else("eu-central-1");
    let config = aws_config::from_env()
        .region(region_provider)
        .load()
        .await;
    let client = Client::new(&config);

    let resp = client
        .get_object()
        .bucket(bucket)
        .key(key)
        .send()
        .await?;

    let data = resp
        .body
        .collect()
        .await
        .with_context(|| format!("Failed to read S3 response body for {key}"))?;

    if let Some(parent) = download_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directories for {parent:?}"))?;
    }

    std::fs::write(download_path, data.into_bytes())
        .with_context(|| format!("Failed to write {download_path:?}"))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDateTime;

    use super::*;
    use crate::{
        pb::sf::substreams::v1::PackageMetadata,
        testing::{
            mock_node::{block_response, node},
            MockGateway,
        },
    };

    const SECOND: i64 = 1_700_000_000;

    fn ts_at(second: i64, micros: i64) -> NaiveDateTime {
        chrono::DateTime::from_timestamp(second, 0)
            .expect("valid timestamp")
            .naive_utc() +
            Duration::microseconds(micros)
    }

    fn block(number: u64, ts: NaiveDateTime) -> Block {
        Block::new(
            number,
            Chain::Ethereum,
            Bytes::from(number).lpad(32, 0),
            Bytes::from(number.saturating_sub(1)).lpad(32, 0),
            ts,
        )
    }

    fn config_with_spkg(spkg: &str) -> ExtractorConfig {
        ExtractorConfig {
            name: "vm:test".to_string(),
            spkg: spkg.to_string(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn test_spkg_label_is_the_package_version() {
        let config = config_with_spkg("test/spkg/substreams-ethereum-quickstart-v1.0.0.spkg");

        let (_, label) = load_labelled_spkg(&config, None)
            .await
            .unwrap();

        assert_eq!(label, "v1.0.0");
    }

    #[rstest::rstest]
    #[case::no_package_version(Package::default().encode_to_vec(), "no package version")]
    #[case::empty_package_version(
        Package { package_meta: vec![PackageMetadata::default()], ..Default::default() }
            .encode_to_vec(),
        "no package version"
    )]
    #[case::not_a_package(vec![0xff], "Failed to decode")]
    #[tokio::test]
    async fn test_unusable_spkg_fails_and_names_the_file(
        #[case] content: Vec<u8>,
        #[case] expected: &str,
    ) {
        let name = format!("tycho-{}-{}.spkg", std::process::id(), content.len());
        let file = std::env::temp_dir().join(name);
        std::fs::write(&file, content).unwrap();
        let path = file.to_str().unwrap();

        let result = load_labelled_spkg(&config_with_spkg(path), None).await;

        std::fs::remove_file(&file).unwrap();
        let err = result.unwrap_err().to_string();
        assert!(err.contains(expected) && err.contains(path), "{err}");
    }

    #[tokio::test]
    async fn test_missing_spkg_without_a_bucket_fails() {
        let result = load_labelled_spkg(&config_with_spkg("test/spkg/missing.spkg"), None).await;

        assert!(matches!(result, Err(ExtractionError::Setup(_))));
    }

    // The node of `test_extractors_starting_at_different_blocks_stamp_the_same` in
    // `protocol_extractor.rs`: there every extractor stamps block 8 at S and block 10 at S + 2 µs.
    #[tokio::test]
    async fn test_earlier_blocks_in_second_stops_at_earlier_second() {
        let (_server, rpc) = node(&[(7, SECOND - 1), (8, SECOND), (9, SECOND), (10, SECOND)]).await;

        let blocks = earlier_blocks_in_second(&rpc, Chain::Ethereum, 10)
            .await
            .unwrap();

        assert_eq!(
            blocks,
            vec![
                block(8, ts_at(SECOND, 0)),
                block(9, ts_at(SECOND, 1)),
                block(10, ts_at(SECOND, 2))
            ]
        );
    }

    #[tokio::test]
    async fn test_earlier_blocks_in_second_with_block_before_in_earlier_second() {
        let (_server, rpc) = node(&[(9, SECOND - 1), (10, SECOND)]).await;

        let blocks = earlier_blocks_in_second(&rpc, Chain::Ethereum, 10)
            .await
            .unwrap();

        assert_eq!(blocks, vec![block(10, ts_at(SECOND, 0))]);
    }

    #[tokio::test]
    async fn test_earlier_blocks_in_second_down_to_block_zero() {
        let (_server, rpc) = node(&[(0, SECOND), (1, SECOND), (2, SECOND)]).await;

        let blocks = earlier_blocks_in_second(&rpc, Chain::Ethereum, 2)
            .await
            .unwrap();

        assert_eq!(
            blocks,
            vec![
                block(0, ts_at(SECOND, 0)),
                block(1, ts_at(SECOND, 1)),
                block(2, ts_at(SECOND, 2))
            ]
        );
    }

    #[tokio::test]
    async fn test_earlier_blocks_in_second_of_block_zero() {
        let (_server, rpc) = node(&[(0, SECOND)]).await;

        let blocks = earlier_blocks_in_second(&rpc, Chain::Ethereum, 0)
            .await
            .unwrap();

        assert_eq!(blocks, vec![block(0, ts_at(SECOND, 0))]);
    }

    #[tokio::test]
    async fn test_earlier_blocks_in_second_with_too_many_blocks_fails() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/")
            .with_body(block_response(5_000, SECOND))
            .create_async()
            .await;
        let rpc = EthereumRpcClient::new(&server.url()).unwrap();

        let res = earlier_blocks_in_second(&rpc, Chain::Ethereum, 5_000).await;

        assert!(matches!(res, Err(ExtractionError::Setup(_))));
    }

    #[tokio::test]
    async fn test_earlier_blocks_in_second_node_error_fails() {
        let (_server, rpc) = node(&[(10, SECOND)]).await;

        let res = earlier_blocks_in_second(&rpc, Chain::Ethereum, 10).await;

        assert!(matches!(res, Err(ExtractionError::Setup(_))));
    }

    /// A gateway whose `get_block` returns `stored`.
    fn gateway(stored: Result<Block, StorageError>) -> MockGateway {
        let mut gateway = MockGateway::new();
        gateway
            .expect_get_block()
            .return_once(move |_| stored);
        gateway
    }

    #[tokio::test]
    async fn test_check_stored_block_not_stored() {
        let gateway = gateway(Err(StorageError::NotFound("Block".into(), "10".into())));

        let res = check_stored_block(&gateway, &block(10, ts_at(SECOND, 2))).await;

        assert!(res.is_ok());
    }

    #[tokio::test]
    async fn test_check_stored_block_with_same_timestamp() {
        let gateway = gateway(Ok(block(10, ts_at(SECOND, 2))));

        let res = check_stored_block(&gateway, &block(10, ts_at(SECOND, 2))).await;

        assert!(res.is_ok());
    }

    #[tokio::test]
    async fn test_check_stored_block_with_other_timestamp_fails() {
        let gateway = gateway(Ok(block(10, ts_at(SECOND, 0))));

        let res = check_stored_block(&gateway, &block(10, ts_at(SECOND, 2))).await;

        assert!(matches!(res, Err(ExtractionError::Setup(_))));
    }

    #[tokio::test]
    async fn test_check_stored_block_storage_error_fails() {
        let gateway = gateway(Err(StorageError::Unexpected("connection lost".into())));

        let res = check_stored_block(&gateway, &block(10, ts_at(SECOND, 2))).await;

        assert!(matches!(res, Err(ExtractionError::Storage(_))));
    }

    #[test]
    fn test_extractor_config_without_dci_plugin() {
        let yaml = r#"
name: uniswap_v2
chain: ethereum
implementation_type: Custom
sync_batch_size: 1000
start_block: 10008300
protocol_types:
  - name: uniswap_v2_pool
    financial_type: Swap
spkg: substreams/ethereum-uniswap-v2/ethereum-uniswap-v2-v0.3.0.spkg
module_name: map_pool_events
"#;

        let config: ExtractorConfig =
            serde_yaml::from_str(yaml).expect("Failed to deserialize YAML");

        assert_eq!(config.name, "uniswap_v2");
        assert!(config.dci_plugin.is_none());
    }

    #[test]
    fn test_dci_extractor_config() {
        let yaml = r#"
name: uniswap_v3
chain: ethereum
implementation_type: Custom
sync_batch_size: 1000
start_block: 12369621
protocol_types:
  - name: uniswap_v3_pool
    financial_type: Swap
spkg: substreams/ethereum-uniswap-v3/ethereum-uniswap-v3-logs-only-0.1.1.spkg
module_name: map_protocol_changes
dci_plugin:
  type: rpc
"#;

        let config: ExtractorConfig =
            serde_yaml::from_str(yaml).expect("Failed to deserialize YAML");

        assert_eq!(config.name, "uniswap_v3");
        assert!(
            matches!(config.dci_plugin, Some(DCIType::RPC)),
            "Expected RPC DCI plugin but got {:?}",
            config.dci_plugin
        );
    }

    #[test]
    fn test_uniswap_v4_hooks_dci_extractor_config() {
        let yaml = r#"
name: uniswap_v4
chain: ethereum
implementation_type: Custom
sync_batch_size: 1000
start_block: 21688329
protocol_types:
  - name: uniswap_v4_pool
    financial_type: Swap
spkg: substreams/ethereum-uniswap-v4/ethereum-uniswap-v4-v0.2.1.spkg
module_name: map_protocol_changes
dci_plugin:
  type: uniswap_v4_hooks
  router_address: "0x2e234DAe75C793f67A35089C9d99245E1C58470b"
  pool_manager_address: "0x000000000004444c5dc75cB358380D2e3dE08A90"
"#;

        let config: ExtractorConfig =
            serde_yaml::from_str(yaml).expect("Failed to deserialize YAML");

        assert_eq!(config.name, "uniswap_v4");
        assert_eq!(config.chain, Chain::Ethereum);
        assert_eq!(config.sync_batch_size, 1000);
        assert_eq!(config.start_block, 21688329);
        assert_eq!(config.protocol_types.len(), 1);
        assert_eq!(config.protocol_types[0].name, "uniswap_v4_pool");

        let dci_plugin = config
            .dci_plugin
            .expect("Expected dci_plugin to be set");
        match dci_plugin {
            DCIType::UniswapV4Hooks { pool_manager_address } => {
                assert_eq!(pool_manager_address, "0x000000000004444c5dc75cB358380D2e3dE08A90");
            }
            DCIType::RPC => panic!("Expected UniswapV4Hooks DCI plugin but got RPC"),
        }
    }

    const FACTORY: &str = "0xd2002373543ce3527023c75e7518c274a51ce712";

    fn slot(n: u8) -> Bytes {
        Bytes::from([n]).lpad(32, 0)
    }

    #[rstest::rstest]
    #[case::address_only(FACTORY.to_string(), None)]
    #[case::empty_list(format!("{FACTORY}:"), Some(vec![]))]
    #[case::padded(format!("{FACTORY}:0x5:0x0c"), Some(vec![slot(5), slot(12)]))]
    fn test_initialized_account_spec(#[case] spec: String, #[case] slots: Option<Vec<Bytes>>) {
        let account: InitializedAccount = spec.parse().unwrap();

        assert_eq!(
            account,
            InitializedAccount { address: Bytes::from_str(FACTORY).unwrap(), slots }
        );
    }

    /// A 33-byte slot, one byte longer than a storage slot.
    fn long_slot() -> String {
        format!("0x{}", "11".repeat(33))
    }

    #[rstest::rstest]
    #[case::short_address(
        "0x1234".to_string(),
        InitializedAccountError::AddressLength("0x1234".into())
    )]
    #[case::long_slot(
        format!("{FACTORY}:{}", long_slot()),
        InitializedAccountError::SlotLength(long_slot())
    )]
    #[case::bad_hex(
        format!("{FACTORY}:0xzz"),
        InitializedAccountError::InvalidHex {
            spec: "0xzz".into(),
            reason: Bytes::from_str("zz").unwrap_err().to_string(),
        }
    )]
    #[case::empty_slot(
        format!("{FACTORY}::0x5"),
        InitializedAccountError::EmptySlot(FACTORY.into())
    )]
    fn test_initialized_account_rejects_malformed_spec(
        #[case] spec: String,
        #[case] expected: InitializedAccountError,
    ) {
        assert_eq!(spec.parse::<InitializedAccount>(), Err(expected));
    }

    #[test]
    fn test_extractor_config_reads_both_initialized_account_forms() {
        let yaml = format!(
            r#"
name: vm:curve
chain: base
implementation_type: Vm
sync_batch_size: 1
start_block: 2368721
protocol_types:
  - name: curve_pool
    financial_type: Swap
spkg: ethereum-curve.spkg
module_name: map_protocol_changes
initialized_accounts:
  - "{FACTORY}"
  - address: "{FACTORY}"
    slots: []
  - address: "{FACTORY}"
    slots: ["0x5"]
initialized_accounts_block: 2368721
"#
        );

        let config: ExtractorConfig =
            serde_yaml::from_str(&yaml).expect("Failed to deserialize YAML");

        let slots: Vec<_> = config
            .initialized_accounts
            .into_iter()
            .map(|account| account.slots)
            .collect();
        assert_eq!(slots, vec![None, Some(vec![]), Some(vec![slot(5)])]);
    }

    #[rstest::rstest]
    #[case::short_address(r#"{ address: "0x1234", slots: [] }"#, "not 20 bytes")]
    #[case::empty_slot(r#"{ address: "FACTORY", slots: [""] }"#, "empty storage slot")]
    #[case::unquoted_slot(r#"{ address: "FACTORY", slots: [0x5] }"#, "quote hex values")]
    #[case::missing_slots(r#"{ address: "FACTORY" }"#, "quote hex values")]
    fn test_extractor_config_rejects_an_invalid_initialized_account(
        #[case] account: &str,
        #[case] message: &str,
    ) {
        let account = account.replace("FACTORY", FACTORY);
        let yaml = format!(
            r#"
name: vm:curve
chain: base
implementation_type: Vm
sync_batch_size: 1
start_block: 2368721
protocol_types: []
spkg: ethereum-curve.spkg
module_name: map_protocol_changes
initialized_accounts:
  - {account}
"#
        );

        let err = serde_yaml::from_str::<ExtractorConfig>(&yaml).unwrap_err();

        assert!(err.to_string().contains(message), "{err}");
    }
}
