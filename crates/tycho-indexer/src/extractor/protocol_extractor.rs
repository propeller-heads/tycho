use std::{
    collections::{HashMap, HashSet},
    slice,
    str::FromStr,
    sync::{Arc, PoisonError, RwLock},
};

use async_trait::async_trait;
use chrono::{Duration, NaiveDateTime};
use deepsize::DeepSizeOf;
use metrics::{counter, gauge, histogram};
use mockall::automock;
use prost::Message;
use tokio::{sync::Mutex, task::JoinHandle};
use tracing::{debug, error, info, info_span, instrument, trace, warn, Instrument};
use tycho_common::{
    models::{
        blockchain::{
            Block, BlockAggregatedChanges, BlockTag, DCIUpdate, EntryPoint, TracingParams,
            TxWithChanges,
        },
        contract::{Account, AccountBalance, AccountDelta},
        protocol::{
            ComponentBalance, PauseEvent, ProtocolComponent, ProtocolComponentState,
            ProtocolComponentStateDelta,
        },
        token::{Token, TokenOwnerStore},
        Address, Balance, BlockHash, Chain, ChangeType, ComponentId, EntryPointId, ExtractionState,
        ExtractorIdentity, ProtocolType, TxHash,
    },
    storage::{
        BlockIdentifier, ChainGateway, ContractStateGateway, EntryPointGateway,
        ExtractionStateGateway, ExtractorCursor, ProtocolGateway, StorageError,
    },
    traits::TokenPreProcessor,
    Bytes,
};
use tycho_protobuf::{convert::TryFromMessage, pb::tycho::evm::v1 as tycho_pb};
use tycho_storage::postgres::cache::{CachedGateway, WritePriority};

use crate::{
    extractor::{
        chain_state::ChainState,
        models::BlockChanges,
        pause::PauseRegistry,
        protocol_cache::{ProtocolDataCache, ProtocolMemoryCache},
        reorg_buffer::{PurgeOutcome, ReorgBuffer},
        writer_status::{Role, WriterStatus},
        BlockUpdateWithCursor, ExtractionError, Extractor, ExtractorExtension, ExtractorMsg,
    },
    pb::sf::substreams::{
        rpc::v2::{BlockScopedData, BlockUndoSignal, ModulesProgress},
        v1::Clock,
    },
};

/// Where a new extractor resumes.
#[derive(Debug, Clone, PartialEq)]
pub enum ResumeFrom {
    /// When it is built, the extractor reads the writer role and then reads its cursor from the
    /// database.
    Database,
    /// A cursor read earlier, and the writer role read before it. `cursor` is `None` when the
    /// extractor had committed nothing.
    Snapshot { role: Role, cursor: Option<ExtractorCursor> },
}

/// Reads the writer role and then the cursor of the extractor of `gateway`.
///
/// The role comes first. A role changes only from follower to leader, and a process increments
/// the writer epoch before it switches to leader. So a leader role here means the former leader
/// is already fenced, and no other process moves the cursor after this read. A process that
/// becomes the leader after the role read builds the extractor as a follower. The extractor takes
/// over on its next block and reads the cursor again then.
async fn read_resume_point<G: ExtractorGateway>(
    gateway: &G,
    writer: &WriterStatus,
) -> Result<(Role, Option<ExtractorCursor>), ExtractionError> {
    let role = writer.role();
    match gateway.get_cursor().await {
        Err(StorageError::NotFound(_, _)) => Ok((role, None)),
        Ok((cursor, block_hash)) => {
            let block = gateway
                .get_block(block_hash)
                .await
                .map_err(|err| {
                    ExtractionError::Setup(format!("Failed to fetch latest block: {err}"))
                })?;
            Ok((role, Some(ExtractorCursor { cursor, block })))
        }
        Err(err) => Err(ExtractionError::Setup(err.to_string())),
    }
}

pub struct Inner {
    cursor: Vec<u8>,
    last_processed_block: Option<Block>,
    /// The final block height Substreams sent with the newest block, `None` before the first.
    /// Blocks below it are final.
    final_block_height: Option<u64>,
    /// Used to give more informative logs
    last_report_ts: NaiveDateTime,
    last_report_block_number: u64,
    first_message_processed: bool,
}

type BatchCommitHandle = JoinHandle<Result<(), ExtractionError>>;

/// A block drained from the reorg buffer, shared with the commit task.
type DrainedBlock = Arc<BlockUpdateWithCursor<BlockChanges>>;

/// Waits for a database commit task and returns its result.
async fn join_commit_task(handle: BatchCommitHandle) -> Result<(), ExtractionError> {
    match handle.await {
        Ok(result) => result,
        Err(join_err) => Err(ExtractionError::Storage(StorageError::Unexpected(format!(
            "Failed to join database commit task: {join_err}"
        )))),
    }
}

/// Returns each token with a component balance change in `blocks`, paired with the timestamp of
/// the newest block that changes its balance. The leader sets the token's `last_traded` to the
/// same value when it writes the balance.
fn last_traded_in(blocks: &[DrainedBlock]) -> Vec<(Address, NaiveDateTime)> {
    let mut last_traded: HashMap<Address, NaiveDateTime> = HashMap::new();
    for block in blocks {
        let changes = block.block_update();
        for tx in &changes.txs_with_update {
            for token in tx
                .balance_changes
                .values()
                .flat_map(HashMap::keys)
            {
                let ts = last_traded
                    .entry(token.clone())
                    .or_insert(changes.block.ts);
                *ts = (*ts).max(changes.block.ts);
            }
        }
    }
    last_traded.into_iter().collect()
}

/// Most chain time the drained blocks of a following extractor may cover while they wait for the
/// leader to commit them.
///
/// At this span the follower stops taking blocks until the leader's commits release some. It keeps
/// the blocks it retains, because revert lookups read them until the database covers them. This
/// bounds its memory when the leader stops committing for this extractor after the follower
/// opened its stream, for example while the leader's extractor waits in a restart backoff.
///
/// The limit is chain time and not a block count, so it means the same on chains with very
/// different block times. It is larger than the finality delay of every chain (about 13 minutes
/// on Ethereum). The leader commits only finalized blocks, so a follower at the head retains about
/// one finality delay of blocks.
///
/// A follower opens an extractor's stream only while the leader's newest committed block is
/// younger than this span (see [`WriterStatus::needs_stream`]). So it can retain every block from
/// the leader's commit to the head, and it does not pause before it reaches the head.
pub(crate) const FOLLOWER_RETENTION_SPAN: Duration = Duration::hours(1);

/// How often a following extractor at its retention limit checks whether it can continue.
const CAPACITY_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// Age of an extractor's newest block above which its writes count as backfill. Backfill writes
/// run after the writes of extractors at the chain head. The value is generous, so a head
/// extractor that briefly lags keeps its priority, while an extractor that syncs history from an
/// old snapshot is far past it.
const BACKFILL_BLOCK_AGE: Duration = Duration::minutes(10);

/// Returns the priority of the writes an extractor queues while `newest_block` is the newest
/// block it has received: [`WritePriority::Backfill`] while the extractor syncs history, else
/// [`WritePriority::Head`].
///
/// The priority depends on how far the extractor is behind the chain head, not on the age of the
/// blocks it writes. The extractor writes only finalized blocks, and on many chains these are
/// minutes old even at the head. Finality cannot decide it either, because on other chains a
/// block at the head is already final.
fn write_priority(newest_block: &Block, now: NaiveDateTime) -> WritePriority {
    if now.signed_duration_since(newest_block.ts) > BACKFILL_BLOCK_AGE {
        WritePriority::Backfill
    } else {
        WritePriority::Head
    }
}

/// How an extractor handles the finalized blocks it drains from its reorg buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitMode {
    /// Commits drained blocks to the database. Blocks at or below `floor` were committed by a
    /// former leader before this process took over, so they are dropped instead.
    Committing { floor: Option<u64> },
    /// Retains drained blocks until the leader's commits cover them.
    Following,
}

/// The drained blocks a following extractor retains for the leader to commit.
#[derive(Clone, Copy, Debug)]
struct Retention {
    /// Chain time the retained blocks cover, `None` without retained blocks.
    span: Option<Duration>,
    blocks: usize,
}

impl Retention {
    /// Returns whether the extractor may retain another block. It may not once the retained
    /// blocks span [`FOLLOWER_RETENTION_SPAN`] or more.
    fn has_capacity(&self) -> bool {
        self.span
            .is_none_or(|span| span < FOLLOWER_RETENTION_SPAN)
    }
}

#[derive(Default)]
struct GatewayInner<G> {
    inner: Arc<G>,
    commit_handle: Mutex<Option<BatchCommitHandle>>,
    /// Newest block whose writes reached the database (`flushed_block_height`). It can trail the
    /// last drained block: while syncing, the gateway keeps the tail of a drained batch staged
    /// until the next flush.
    committed_block_height: Arc<Mutex<Option<u64>>>,
    commit_batch_size: usize,
}

/// Accumulates partial block changes for a single block.
///
/// Each incoming partial is merged immediately via [`BlockChanges::merge_partial`].
/// When a full block signal arrives (`output == None`), the accumulated block
/// is taken from the buffer and processed as a complete block.
type PartialBlockBuffer = Option<BlockChanges>;

pub struct ProtocolExtractor<G, T, E> {
    gateway: GatewayInner<G>,
    name: String,
    chain: Chain,
    chain_state: ChainState,
    protocol_system: String,
    token_pre_processor: T,
    protocol_cache: ProtocolMemoryCache,
    inner: Arc<Mutex<Inner>>,
    protocol_types: HashMap<String, ProtocolType>,
    /// Allows to attach some custom logic, e.g. to fix encoding bugs without resync.
    post_processor: Option<fn(BlockChanges) -> BlockChanges>,
    reorg_buffer: Mutex<ReorgBuffer<BlockUpdateWithCursor<BlockChanges>>>,
    partial_block_buffer: Mutex<PartialBlockBuffer>,
    dci_plugin: Option<Arc<Mutex<E>>>,
    writer: WriterStatus,
    commit_mode: Mutex<CommitMode>,
    pause_registry: Arc<RwLock<PauseRegistry>>,
}

impl<G, T, E> ProtocolExtractor<G, T, E>
where
    G: ExtractorGateway + 'static,
    T: TokenPreProcessor,
    E: ExtractorExtension,
{
    /// Builds an extractor that resumes after the block of its cursor, and commits or follows
    /// according to the writer role read before that cursor. `resume` gives the cursor and the
    /// role, or tells the extractor to read both now.
    ///
    /// # Errors
    /// Returns an error when reading the cursor or its block fails, or when the protocol types
    /// cannot be stored.
    #[expect(
        clippy::too_many_arguments,
        reason = "takes each dependency of the extractor as a separate argument"
    )]
    pub async fn new(
        gateway: G,
        database_insert_batch_size: usize,
        name: &str,
        chain: Chain,
        chain_state: ChainState,
        protocol_system: String,
        protocol_cache: ProtocolMemoryCache,
        protocol_types: HashMap<String, ProtocolType>,
        token_pre_processor: T,
        post_processor: Option<fn(BlockChanges) -> BlockChanges>,
        writer: WriterStatus,
        resume: ResumeFrom,
    ) -> Result<Self, ExtractionError> {
        let (role, stored) = match resume {
            ResumeFrom::Database => read_resume_point(&gateway, &writer).await?,
            ResumeFrom::Snapshot { role, cursor } => (role, cursor),
        };
        let commit_mode = match role {
            Role::Leader => CommitMode::Committing { floor: None },
            Role::Follower => CommitMode::Following,
        };

        // Register both label sets at zero so the first miss registers as a rise for
        // increase(); a series born at a nonzero value looks flat and no alert fires.
        for component_known in ["true", "false"] {
            counter!(
                "extractor_revert_attr_miss",
                "extractor" => name.to_string(),
                "chain" => chain.to_string(),
                "component_known" => component_known,
            )
            .increment(0);
        }

        counter!(
            "extractor_skipped_components_total",
            "extractor" => name.to_string(),
            "chain" => chain.to_string(),
        )
        .increment(0);

        let (cursor, last_processed_block) = match stored {
            None => {
                warn!(?name, ?chain, "No cursor found, starting from the beginning");
                (vec![], None)
            }
            Some(ExtractorCursor { cursor, block }) => {
                info!(
                    ?name,
                    ?chain,
                    cursor = %String::from_utf8_lossy(&cursor),
                    block_number = block.number,
                    "Found existing cursor! Resuming extractor.."
                );
                (cursor, Some(block))
            }
        };
        let res = ProtocolExtractor {
            gateway: GatewayInner {
                inner: Arc::new(gateway),
                commit_handle: Default::default(),
                committed_block_height: Arc::new(Mutex::new(
                    last_processed_block
                        .as_ref()
                        .map(|block| block.number),
                )),
                commit_batch_size: database_insert_batch_size,
            },
            name: name.to_string(),
            chain,
            chain_state,
            protocol_system,
            token_pre_processor,
            protocol_cache,
            inner: Arc::new(Mutex::new(Inner {
                cursor,
                last_processed_block,
                final_block_height: None,
                last_report_ts: chrono::Utc::now().naive_utc(),
                last_report_block_number: 0,
                first_message_processed: false,
            })),
            protocol_types,
            post_processor,
            reorg_buffer: Mutex::new(ReorgBuffer::new()),
            partial_block_buffer: Mutex::new(None),
            dci_plugin: None,
            writer,
            commit_mode: Mutex::new(commit_mode),
            pause_registry: Arc::default(),
        };

        res.ensure_protocol_types().await?;
        Ok(res)
    }

    /// Makes `plugin` process each block before the extractor buffers it.
    ///
    /// Load the plugin's state from the database after [`Self::new`] has read the cursor. The
    /// stream then starts at or below the block of the plugin's state. The plugin sees some blocks
    /// its state already holds a second time, but it does not miss the blocks committed between
    /// the two reads.
    ///
    /// Known limitation: on a follower, the messages for those blocks can differ from the
    /// leader's. A contract first tracked inside them counts as tracked, so the message carries
    /// only its traced changes and not its full state. A token first stored inside them counts as
    /// a known token, so its contract gets only its traced slots. The database never holds this
    /// difference, because an extractor that commits is built while no other process writes.
    /// Reading the cursor and the plugin's state in one database snapshot would remove it.
    pub fn with_dci_plugin(mut self, plugin: E) -> Self {
        self.dci_plugin = Some(Arc::new(Mutex::new(plugin)));
        self
    }

    /// Reads admin pause events from `registry`, which the other extractors of the process share.
    /// Without it, the extractor reads them from a registry of its own that nothing fills.
    pub fn with_pause_registry(mut self, registry: Arc<RwLock<PauseRegistry>>) -> Self {
        self.pause_registry = registry;
        self
    }

    async fn update_cursor(&self, cursor: String) {
        let mut state = self.inner.lock().await;
        state.cursor = cursor.into();
        state.first_message_processed = true;
    }

    /// Merges a partial block into the buffer, or initializes the buffer if empty.
    async fn buffer_partial_block(&self, msg: &BlockChanges) -> Result<(), ExtractionError> {
        let mut buffer_guard = self.partial_block_buffer.lock().await;
        let updated = if let Some(existing) = buffer_guard.take() {
            existing
                .merge_partial(msg.clone())
                .map_err(|e| ExtractionError::PartialBlockBufferError(e.to_string()))?
        } else {
            msg.clone()
        };
        buffer_guard.replace(updated);
        Ok(())
    }

    /// Returns the ids among `ids` with no component creation in the reorg buffer history
    /// and no component row in the DB.
    ///
    /// The protocol cache is not consulted: it keeps creations of a failed run, so it could label
    /// a ghost as known.
    async fn find_unknown_components(
        &self,
        reorg_buffer: &ReorgBuffer<BlockUpdateWithCursor<BlockChanges>>,
        ids: impl IntoIterator<Item = ComponentId>,
    ) -> Result<HashSet<ComponentId>, ExtractionError> {
        let mut unknown = reorg_buffer.missing_components(ids.into_iter().collect());
        if unknown.is_empty() {
            return Ok(unknown);
        }
        let in_db: HashSet<ComponentId> = self
            .gateway
            .inner
            .get_protocol_components(
                &unknown
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<&str>>(),
            )
            .await
            .map_err(ExtractionError::Storage)?
            .into_iter()
            .map(|component| component.id)
            .collect();
        unknown.retain(|id| !in_db.contains(id));
        Ok(unknown)
    }

    async fn is_first_message(&self) -> bool {
        !self
            .inner
            .lock()
            .await
            .first_message_processed
    }

    async fn update_last_processed_block(&self, block: Block, final_block_height: u64) {
        let mut state = self.inner.lock().await;
        state.last_processed_block = Some(block);
        state.final_block_height = Some(final_block_height);
    }

    /// Sets the block that the first streamed block follows, before the stream starts. The
    /// extractor stamps its first block after this block. The final block height stays unset
    /// until the first message brings it.
    pub(crate) async fn set_block_before_start(&self, block: Block) {
        self.inner
            .lock()
            .await
            .last_processed_block = Some(block);
    }

    /// Reports sync progress if a minute has passed since the last report.
    async fn report_sync_progress(
        &self,
        block: &Block,
        last_report_block_number: u64,
        time_passed: i64,
    ) {
        let current_block = self.chain_state.current_block().await;
        let distance_to_current = current_block.saturating_sub(block.number);
        let blocks_processed = block
            .number
            .saturating_sub(last_report_block_number);
        let blocks_per_minute = blocks_processed as f64 * 60.0 / time_passed as f64;

        let extractor_id = self.get_id();
        gauge!(
            "extractor_sync_block_rate",
            "chain" => extractor_id.chain.to_string(),
            "extractor" => extractor_id.name,
        )
        .set(blocks_per_minute);

        let minutes_remaining = distance_to_current as f64 / blocks_per_minute;
        if let Some(time_remaining) =
            whole_minutes(minutes_remaining).and_then(Duration::try_minutes)
        {
            let hours = time_remaining.num_hours();
            let minutes = (time_remaining.num_minutes()) % 60;
            info!(
                extractor_id = self.name,
                blocks_per_minute = format!("{blocks_per_minute:.2}"),
                blocks_processed,
                height = block.number,
                estimated_current = current_block,
                time_remaining = format!("{:02}h{:02}m", hours, minutes),
                name = "SyncProgress"
            );
        } else {
            warn!("Failed to convert {} minutes to a duration", minutes_remaining,);
            info!(
                extractor_id = self.name,
                blocks_per_minute = format!("{blocks_per_minute:.2}"),
                blocks_processed,
                height = block.number,
                estimated_current = current_block,
                name = "SyncProgress"
            );
        }
    }

    #[instrument(skip_all, fields(chain = % self.chain, name = % self.name, block_number = % msg.block.number))]
    async fn periodically_report_metrics(&self, msg: &BlockChanges, is_syncing: bool) {
        let mut state = self.inner.lock().await;
        let now = chrono::Local::now().naive_utc();

        // On the first call, initialize the last report time and block number
        if state.last_report_block_number == 0 {
            state.last_report_ts = now;
            state.last_report_block_number = msg.block.number;
            return;
        }

        let time_passed = now
            .signed_duration_since(state.last_report_ts)
            .num_seconds();

        if time_passed >= 60 {
            if is_syncing {
                self.report_sync_progress(&msg.block, state.last_report_block_number, time_passed)
                    .await;
            }

            state.last_report_ts = now;
            state.last_report_block_number = msg.block.number;
            drop(state); // Release the lock before doing potentially slow operations

            // Report the memory usage for all buffers and caches
            let reorg_buffer_size = async {
                self.reorg_buffer
                    .lock()
                    .await
                    .deep_size_of()
            }
            .instrument(info_span!("reorg_buffer_size"))
            .await;
            gauge!(
                "extractor_reorg_buffer_size",
                "chain" => self.chain.to_string(),
                "extractor" => self.name.clone(),
            )
            .set(reorg_buffer_size as f64);

            let partial_block_buffer_size = async {
                self.partial_block_buffer
                    .lock()
                    .await
                    .deep_size_of()
            }
            .instrument(info_span!("partial_block_buffer_size"))
            .await;
            gauge!(
                "extractor_partial_block_buffer_size",
                "chain" => self.chain.to_string(),
                "extractor" => self.name.clone(),
            )
            .set(partial_block_buffer_size as f64);

            // As the protocol cache is shared with other extractors, we only index it by chain.
            // Counts, not a deep size: a size walk visits every entry and takes about 1 s on a
            // large cache, during which it blocks an extraction runtime thread.
            gauge!(
                "protocol_cache_tokens",
                "chain" => self.chain.to_string(),
            )
            .set(self.protocol_cache.token_count().await as f64);
            gauge!(
                "protocol_cache_components",
                "chain" => self.chain.to_string(),
            )
            .set(
                self.protocol_cache
                    .component_count()
                    .await as f64,
            );
            if let Some(price_age) = self.protocol_cache.price_age().await {
                gauge!(
                    "protocol_cache_price_age_seconds",
                    "chain" => self.chain.to_string(),
                )
                .set(price_age.num_seconds() as f64);
            }

            if let Some(dci_plugin) = &self.dci_plugin {
                async {
                    let dci = dci_plugin.lock().await;
                    gauge!(
                        "dci_cache_size",
                        "chain" => self.chain.to_string(),
                        "extractor" => self.name.clone(),
                    )
                    .set(dci.cache_size() as f64);
                    dci.emit_cache_metrics(&self.chain.to_string(), &self.name);
                }
                .instrument(info_span!("dci_cache_metrics"))
                .await;
            }
        }
    }

    #[instrument(skip_all, fields(chain = % self.chain, name = % self.name, block_number = % msg.block.number))]
    async fn handle_tvl_changes(
        &self,
        msg: &mut BlockAggregatedChanges,
    ) -> Result<(), ExtractionError> {
        trace!("Calculating tvl changes");
        if msg.component_balances.is_empty() {
            return Ok(());
        }

        let component_ids = msg
            .component_balances
            .keys()
            .cloned()
            .collect::<Vec<_>>();

        let components = self
            .protocol_cache
            .get_protocol_components(self.protocol_system.as_str(), &component_ids)
            .await?;

        let balance_request = components
            .values()
            .flat_map(|pc| pc.tokens.iter().map(|t| (&pc.id, t)))
            .collect::<Vec<_>>();

        // Merge stored balances with new ones
        let balances = {
            let rb = self.reorg_buffer.lock().await;
            let mut balances = self
                .get_component_balances(&rb, &balance_request)
                .await?;
            // we assume the retrieved balances contain all tokens of the component
            // here, doing this merge the other way around would not be safe.
            balances
                .iter_mut()
                .for_each(|(k, bal)| {
                    bal.extend(
                        msg.component_balances
                            .get(k)
                            .cloned()
                            .unwrap_or_else(HashMap::new)
                            .into_iter(),
                    )
                });
            balances
        };

        // collect token decimals and prices to calculate tvl in the next step
        // most of this data should be in the cache.
        let addresses = balances
            .values()
            .flat_map(|b| b.clone().into_keys())
            .collect::<Vec<_>>();

        let prices = self
            .protocol_cache
            .get_token_prices(&addresses)
            .await?
            .into_iter()
            .zip(addresses.iter())
            .filter_map(|(price, address)| {
                if let Some(p) = price {
                    Some((address.clone(), p))
                } else {
                    trace!(?address, "Missing token price!");
                    None
                }
            })
            .collect::<HashMap<_, _>>();

        // calculate new tvl values
        let tvl_updates = balances
            .iter()
            .map(|(cid, bal)| {
                let component_tvl: f64 = bal
                    .iter()
                    .filter_map(|(addr, bal)| {
                        let price = *prices.get(addr)?;
                        let tvl = bal.balance_float / price;
                        Some(tvl)
                    })
                    .sum();
                (cid.clone(), component_tvl)
            })
            .collect::<HashMap<_, _>>();

        msg.component_tvl = tvl_updates;

        Ok(())
    }

    /// Adds the admin pause events queued for this extractor's protocol system to `msg`, and a
    /// pause for each new component of `msg` that is already paused.
    ///
    /// Each unpaused component also gets its stored TVL, unless `msg` carries a newer one, since
    /// clients that filter by TVL need one to track the component again. A component without a
    /// stored TVL gets one with its next balance change.
    ///
    /// # Errors
    /// Returns the storage error if the stored TVL cannot be read. The drained events go back on
    /// the queue, so the next message carries them.
    async fn add_pause_events(
        &self,
        msg: &mut BlockAggregatedChanges,
    ) -> Result<(), ExtractionError> {
        // Events are rarely queued, so check under the read lock and take the write lock, which
        // blocks every other extractor, only to drain them.
        let events = {
            let registry = self
                .pause_registry
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            if registry.has_pending_events(&self.protocol_system) {
                drop(registry);
                let mut registry = self
                    .pause_registry
                    .write()
                    .unwrap_or_else(PoisonError::into_inner);
                let events = registry.drain_events(&self.protocol_system);
                for event in &events {
                    event
                        .clone()
                        .apply(&mut msg.paused_components, &mut msg.unpaused_components);
                }
                self.add_paused_new_components(&registry, msg);
                events
            } else {
                self.add_paused_new_components(&registry, msg);
                Vec::new()
            }
        };
        if msg.paused_components.is_empty() && msg.unpaused_components.is_empty() {
            return Ok(());
        }

        let without_tvl = msg
            .unpaused_components
            .iter()
            .filter(|id| !msg.component_tvl.contains_key(*id))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if !without_tvl.is_empty() {
            let stored_tvl = match self
                .gateway
                .inner
                .get_component_tvls(&without_tvl)
                .await
            {
                Ok(stored_tvl) => stored_tvl,
                Err(err) => {
                    self.pause_registry
                        .write()
                        .unwrap_or_else(PoisonError::into_inner)
                        .requeue_events(&self.protocol_system, events);
                    return Err(err.into());
                }
            };
            msg.component_tvl.extend(stored_tvl);
        }

        self.report_pause_events(msg);
        Ok(())
    }

    /// Adds a pause for each new component of `msg` that is already paused.
    fn add_paused_new_components(
        &self,
        registry: &PauseRegistry,
        msg: &mut BlockAggregatedChanges,
    ) {
        for id in msg.new_protocol_components.keys() {
            if registry.is_paused(&self.protocol_system, id) {
                PauseEvent::Pause(id.clone())
                    .apply(&mut msg.paused_components, &mut msg.unpaused_components);
            }
        }
    }

    fn report_pause_events(&self, msg: &BlockAggregatedChanges) {
        let block_number = msg.block.number;
        for (direction, ids) in
            [("pause", &msg.paused_components), ("unpause", &msg.unpaused_components)]
        {
            for component_id in ids {
                info!(
                    extractor = %self.name,
                    block_number,
                    component_id,
                    direction,
                    "Adding an admin pause event to the message"
                );
            }
            counter!(
                "pause_events_emitted",
                "extractor" => self.name.clone(),
                "direction" => direction,
            )
            .increment(ids.len() as u64);
        }
    }

    /// Returns component balances at the tip of the reorg buffer.
    ///
    /// Will return the requested balances at the tip of the reorg buffer. Might need
    /// to go to storage to retrieve balances that are not stored within the buffer.
    async fn get_component_balances(
        &self,
        reorg_buffer: &ReorgBuffer<BlockUpdateWithCursor<BlockChanges>>,
        reverted_balances_keys: &[(&String, &Bytes)],
    ) -> Result<HashMap<String, HashMap<Bytes, ComponentBalance>>, ExtractionError> {
        // First search in the buffer
        let (buffered_balances, missing_balances_keys) =
            reorg_buffer.lookup_component_balances(reverted_balances_keys);

        let missing_balances_map: HashMap<String, Vec<Bytes>> = missing_balances_keys
            .into_iter()
            .fold(HashMap::new(), |mut map, (c_id, token)| {
                map.entry(c_id).or_default().push(token);
                map
            });

        trace!(?missing_balances_map, "Missing component balance keys after buffer lookup");

        // Then get the missing balances from db
        let missing_balances: HashMap<String, HashMap<Bytes, ComponentBalance>> = self
            .gateway
            .inner
            .get_components_balances(
                &missing_balances_map
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<&str>>(),
            )
            .await?;

        let empty = HashMap::<Bytes, ComponentBalance>::new();

        let combined_balances: HashMap<String, HashMap<Bytes, ComponentBalance>> =
            missing_balances_map
                .iter()
                .map(|(id, tokens)| {
                    let balances_for_id = missing_balances
                        .get(id)
                        .unwrap_or(&empty);
                    let filtered_balances: HashMap<_, _> = tokens
                        .iter()
                        .map(|token| {
                            let balance = balances_for_id
                                .get(token)
                                .cloned()
                                .unwrap_or_else(|| ComponentBalance {
                                    token: token.clone(),
                                    balance: Bytes::new(),
                                    balance_float: 0.0,
                                    modify_tx: Bytes::new(),
                                    component_id: id.to_string(),
                                });
                            (token.clone(), balance)
                        })
                        .collect();
                    (id.clone(), filtered_balances)
                })
                .chain(buffered_balances)
                .map(|(id, balances)| {
                    (
                        id,
                        balances
                            .into_iter()
                            .collect::<HashMap<_, _>>(),
                    )
                })
                .fold(HashMap::new(), |mut acc, (c_id, b_changes)| {
                    acc.entry(c_id)
                        .or_default()
                        .extend(b_changes);
                    acc
                });
        Ok(combined_balances)
    }

    /// Returns account balances at the tip of the reorg buffer.
    ///
    /// Will return the requested balances at the tip of the reorg buffer. Might need
    /// to go to storage to retrieve account balances that are not stored within the buffer.
    async fn get_account_balances(
        &self,
        reorg_buffer: &ReorgBuffer<BlockUpdateWithCursor<BlockChanges>>,
        reverted_balances_keys: &[(&Address, &Address)],
    ) -> Result<HashMap<Address, HashMap<Address, AccountBalance>>, ExtractionError> {
        // First search in the buffer
        let (buffered_balances, missing_balances_keys) =
            reorg_buffer.lookup_account_balances(reverted_balances_keys);

        let missing_balances_map: HashMap<Address, Vec<Address>> = missing_balances_keys
            .into_iter()
            .fold(HashMap::new(), |mut map, (account, token)| {
                map.entry(account)
                    .or_default()
                    .push(token);
                map
            });

        trace!(?missing_balances_map, "Missing account balance keys after buffer lookup");

        // Then get the missing account balances from db
        let missing_balances = self
            .gateway
            .inner
            .get_account_balances(
                &missing_balances_map
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>(),
            )
            .await?;

        let empty = HashMap::<Address, AccountBalance>::new();

        let combined_balances: HashMap<Address, HashMap<Address, AccountBalance>> =
            missing_balances_map
                .iter()
                .map(|(account, tokens)| {
                    let balances_for_account = missing_balances
                        .get(account)
                        .unwrap_or(&empty);
                    let filtered_balances: HashMap<_, _> = tokens
                        .iter()
                        .map(|token| {
                            let balance = balances_for_account
                                .get(token)
                                .cloned()
                                .unwrap_or_else(|| AccountBalance {
                                    token: token.clone(),
                                    balance: Bytes::new(),
                                    modify_tx: Bytes::new(),
                                    account: account.clone(),
                                });
                            (token.clone(), balance)
                        })
                        .collect();
                    (account.clone(), filtered_balances)
                })
                .chain(buffered_balances)
                .map(|(account, balances)| {
                    (
                        account,
                        balances
                            .into_iter()
                            .collect::<HashMap<_, _>>(),
                    )
                })
                .fold(HashMap::new(), |mut acc, (account, b_changes)| {
                    acc.entry(account)
                        .or_default()
                        .extend(b_changes);
                    acc
                });
        Ok(combined_balances)
    }

    #[instrument(skip_all, fields(new_tokens_count))]
    async fn construct_currency_tokens(
        &self,
        msg: &BlockChanges,
    ) -> Result<HashMap<Address, Token>, StorageError> {
        let new_token_addresses = msg
            .protocol_components()
            .into_iter()
            .flat_map(|pc| pc.tokens.into_iter())
            .collect::<Vec<_>>();

        // Separate between known and unkown tokens
        let is_token_known = self
            .protocol_cache
            .has_token(&new_token_addresses)
            .await;
        let (unknown_tokens, known_tokens) = new_token_addresses
            .into_iter()
            .zip(is_token_known)
            .partition::<Vec<_>, _>(|(_, known)| !*known);
        let known_tokens = known_tokens
            .into_iter()
            .map(|(addr, _)| addr)
            .collect::<Vec<_>>();
        let unknown_tokens = unknown_tokens
            .into_iter()
            .map(|(addr, _)| addr)
            .collect::<Vec<_>>();
        // Construct unkown tokens using rpc
        let balance_map: HashMap<Address, (Address, Balance)> = msg
            .txs_with_update
            .iter()
            .flat_map(|tx| {
                tx.protocol_components
                    .iter()
                    // Filtering to keep only components with ChangeType::Creation
                    .filter(|(_, c_change)| c_change.change == ChangeType::Creation)
                    .filter_map(|(c_id, change)| {
                        tx.state_updates
                            .get(&change.id)
                            .and_then(|state| {
                                state
                                    .updated_attributes
                                    .get("balance_owner")
                                    .cloned()
                            })
                            .or_else(|| {
                                change
                                    .contract_addresses
                                    // TODO: Currently, it's assumed that the pool is always the
                                    // first contract in the
                                    // protocol component. This approach is a temporary
                                    // workaround and needs to be revisited for a more robust
                                    // solution.
                                    .first()
                                    .cloned()
                                    .or_else(|| Bytes::from_str(&change.id).ok())
                            })
                            .map(|owner| (c_id, owner))
                    })
                    .filter_map(|(c_id, addr)| {
                        tx.balance_changes
                            .get(c_id)
                            .map(|balances| {
                                balances
                                    .iter()
                                    // We currently only keep the latest created pool for
                                    // it's token
                                    .map(move |(token, balance)| {
                                        (token.clone(), (addr.clone(), balance.balance.clone()))
                                    })
                            })
                    })
                    .flatten()
            })
            .collect::<HashMap<_, _>>();
        let tf = TokenOwnerStore::new(balance_map);
        let existing_tokens = self
            .protocol_cache
            .get_tokens(&known_tokens)
            .await?
            .into_iter()
            .flatten()
            .map(|t| (t.address.clone(), t));

        tracing::Span::current().record("new_tokens_count", unknown_tokens.len());
        if !unknown_tokens.is_empty() {
            debug!(?unknown_tokens, block_number = msg.block.number, "NewTokens");
        }

        let new_tokens: HashMap<Address, Token> = self
            .token_pre_processor
            .get_tokens(unknown_tokens, Arc::new(tf), BlockTag::Number(msg.block.number))
            .await
            .into_iter()
            .map(|t| (t.address.clone(), t))
            .chain(existing_tokens)
            .collect();
        Ok(new_tokens)
    }

    /// Returns how drained blocks are handled now, taking over database commits first when
    /// this process became the leader since the previous block. The takeover's commit runs at
    /// `priority`.
    ///
    /// An extractor with a DCI plugin does not take over. It commits nothing and returns
    /// [`ExtractionError::RestartToTakeOver`]. Its retained blocks and its DCI state come from
    /// this process's own traces. A trace that failed here but not on the former leader, or the
    /// opposite, would make them track other contracts than the database does.
    async fn commit_mode(&self, priority: WritePriority) -> Result<CommitMode, ExtractionError> {
        let mut mode = self.commit_mode.lock().await;
        if *mode == CommitMode::Following && self.writer.role() == Role::Leader {
            if self.dci_plugin.is_some() {
                return Err(ExtractionError::RestartToTakeOver(self.name.clone()));
            }
            *mode = CommitMode::Committing { floor: self.take_over_commits(priority).await? };
        }
        Ok(*mode)
    }

    /// Starts committing after this process became the leader.
    ///
    /// Reads the newest block the former leader committed for this extractor, drops the
    /// retained blocks it covers and queues a commit of the remaining ones. Returns that
    /// block's number, or `None` when no block was ever committed for this extractor.
    ///
    /// Returns [`ExtractionError::ReorgBufferError`] and commits nothing when the first remaining
    /// block does not continue the former leader's newest block.
    async fn take_over_commits(
        &self,
        priority: WritePriority,
    ) -> Result<Option<u64>, ExtractionError> {
        let floor_block = match self.gateway.inner.get_cursor().await {
            Ok((_, block_hash)) => Some(
                self.gateway
                    .inner
                    .get_block(block_hash)
                    .await
                    .map_err(ExtractionError::Storage)?,
            ),
            Err(StorageError::NotFound(_, _)) => None,
            Err(err) => return Err(ExtractionError::Storage(err)),
        };
        let floor = floor_block
            .as_ref()
            .map(|block| block.number);
        let (released, retained) = {
            let mut reorg_buffer = self.reorg_buffer.lock().await;
            let released = floor
                .map(|height| reorg_buffer.release_committed(height))
                .unwrap_or_default();
            (released, reorg_buffer.committing_blocks())
        };
        self.cache_committed_tokens(&released);
        if let (Some(floor), Some(first)) = (&floor_block, retained.first()) {
            let first = &first.block_update().block;
            if first.number != floor.number + 1 {
                return Err(ExtractionError::ReorgBufferError(format!(
                    "Cannot take over commits: the database ends at block {} but the \
                     retained blocks start at {}. Restart the extractor from its cursor.",
                    floor.number, first.number
                )));
            }
            if first.parent_hash != floor.hash {
                return Err(ExtractionError::ReorgBufferError(format!(
                    "Cannot take over commits: the database ends at block {} ({}) but the \
                     retained block {} has parent hash {}. Restart the extractor from its cursor.",
                    floor.number, floor.hash, first.number, first.parent_hash
                )));
            }
        }
        if floor.is_some() {
            *self
                .gateway
                .committed_block_height
                .lock()
                .await = floor;
        }
        info!(
            extractor_id = self.name,
            chain = %self.chain,
            ?floor,
            retained = retained.len(),
            "TakingOverDatabaseCommits"
        );
        self.queue_commit(retained, false, priority)
            .await?;
        Ok(floor)
    }

    /// Buffers `msg` and returns the finalized blocks to commit once a batch is complete.
    ///
    /// Three heights decide what happens to a block:
    /// - `final_block_height`, which Substreams sends with `msg`. Blocks below it are final. Once
    ///   `commit_batch_size` of them are buffered, they move into the committing section and are
    ///   returned for commit.
    /// - The gateway's flushed height, the newest block whose write reached the database. It lags
    ///   the drained blocks, because the commit runs in a background task and, during sync, the
    ///   gateway holds writes across blocks until its batch is large enough. Until a block is
    ///   flushed it stays in the committing section, so revert lookups still find it.
    /// - `floor`, the newest block the former leader committed when this process took over from it,
    ///   else `None`. A process that was behind the former leader drains blocks the database
    ///   already holds, so these are dropped instead of returned.
    ///
    /// The database covers every block at or below the larger of the flushed height and `floor`,
    /// so those leave the committing section.
    async fn drain_for_commit(
        &self,
        msg: &BlockChanges,
        cursor: &str,
        final_block_height: u64,
        floor: Option<u64>,
    ) -> Result<Vec<DrainedBlock>, ExtractionError> {
        let flushed_block_height = self
            .gateway
            .inner
            .flushed_block_height()
            .await;
        let mut reorg_buffer = self.reorg_buffer.lock().await;
        reorg_buffer
            .insert_block(BlockUpdateWithCursor::new(msg.clone(), cursor.to_string()))
            .map_err(ExtractionError::Storage)?;
        let mut drained = Vec::new();
        if reorg_buffer.count_blocks_before(final_block_height) >= self.gateway.commit_batch_size {
            drained = reorg_buffer
                .drain_into_committing(final_block_height)
                .map_err(ExtractionError::Storage)?;
        }
        if let Some(covered) = flushed_block_height.max(floor) {
            reorg_buffer.release_committed(covered);
        }
        if let Some(floor) = floor {
            drained.retain(|block| block.block_update().block.number > floor);
        }
        Ok(drained)
    }

    /// Buffers `msg` like a committing extractor, but writes nothing.
    ///
    /// Drained blocks stay in the committing section until the leader's commits cover them.
    /// Blocks the leader has already committed are dropped first, and their new tokens are cached.
    async fn retain_until_leader_commits(
        &self,
        msg: &BlockChanges,
        cursor: &str,
        final_block_height: u64,
    ) -> Result<(), ExtractionError> {
        let released = {
            let mut reorg_buffer = self.reorg_buffer.lock().await;
            let released = self.release_leader_commits(&mut reorg_buffer);
            reorg_buffer
                .insert_block(BlockUpdateWithCursor::new(msg.clone(), cursor.to_string()))
                .map_err(ExtractionError::Storage)?;
            if reorg_buffer.count_blocks_before(final_block_height) >=
                self.gateway.commit_batch_size
            {
                reorg_buffer
                    .drain_into_committing(final_block_height)
                    .map_err(ExtractionError::Storage)?;
            }
            released
        };
        self.cache_committed_tokens(&released);
        Ok(())
    }

    /// Returns the newest block the database holds for this extractor, as reported on outgoing
    /// messages: the leader's committed height while following, else this process's own.
    ///
    /// The leader may have committed past the blocks this extractor has seen, both while it
    /// follows and when it takes over. So the height never exceeds `final_block_height`.
    ///
    /// Known limitation: a follower that lags the leader by more than the finality delay reports
    /// its own finalized height. A request at its tip then counts as uncommitted, so the RPC reads
    /// the database at `Latest`, which already holds the leader's newer commits, and applies only
    /// this follower's window deltas on top. The answer mixes two versions, and the follower's
    /// next deltas can set attributes back to older values. Reporting the uncapped leader height
    /// as well would let the RPC read versions at or below it from the database at that version.
    async fn reported_committed_height(&self, final_block_height: u64) -> Option<u64> {
        let commit_mode = self.commit_mode.lock().await;
        let following = match *commit_mode {
            CommitMode::Following => true,
            CommitMode::Committing { .. } => false,
        };
        drop(commit_mode);
        let committed = if following {
            self.writer.committed_height(&self.name)
        } else {
            *self
                .gateway
                .committed_block_height
                .lock()
                .await
        };
        committed.map(|height| height.min(final_block_height))
    }

    /// Drops the retained blocks the leader has committed and returns them.
    fn release_leader_commits(
        &self,
        reorg_buffer: &mut ReorgBuffer<BlockUpdateWithCursor<BlockChanges>>,
    ) -> Vec<DrainedBlock> {
        self.writer
            .committed_height(&self.name)
            .map(|height| reorg_buffer.release_committed(height))
            .unwrap_or_default()
    }

    /// Releases the retained blocks the leader has committed since the last release, and caches
    /// their new tokens. Does nothing when the extractor commits itself.
    async fn release_blocks_the_leader_committed(&self) {
        if *self.commit_mode.lock().await != CommitMode::Following {
            return;
        }
        let released = {
            let mut reorg_buffer = self.reorg_buffer.lock().await;
            self.release_leader_commits(&mut reorg_buffer)
        };
        self.cache_committed_tokens(&released);
    }

    /// Returns what a following extractor retains for the leader, or `None` when the extractor
    /// commits itself or this process became the leader.
    async fn retention(&self) -> Option<Retention> {
        if *self.commit_mode.lock().await != CommitMode::Following ||
            self.writer.role() == Role::Leader
        {
            return None;
        }
        let reorg_buffer = self.reorg_buffer.lock().await;
        Some(Retention {
            span: reorg_buffer.committing_span(),
            blocks: reorg_buffer.committing_len(),
        })
    }

    /// Caches the new tokens of blocks the database now covers, and when each token with a
    /// component balance change in them last traded. The leader's own writes update its token
    /// cache in the same way when it commits a block. Doing the same here gives this process the
    /// same tokens and the same "recently traded" filter at the same block.
    fn cache_committed_tokens(&self, blocks: &[DrainedBlock]) {
        let tokens: Vec<Token> = blocks
            .iter()
            .flat_map(|block| {
                block
                    .block_update()
                    .new_tokens
                    .values()
                    .cloned()
            })
            .collect();
        let last_traded = last_traded_in(blocks);
        if tokens.is_empty() && last_traded.is_empty() {
            return;
        }
        self.gateway
            .inner
            .cache_tokens(&tokens, &last_traded);
    }

    /// Commits `blocks_to_commit` at `priority` in a background task, after the previous commit
    /// task ended.
    async fn queue_commit(
        &self,
        blocks_to_commit: Vec<DrainedBlock>,
        is_syncing: bool,
        priority: WritePriority,
    ) -> Result<(), ExtractionError> {
        if let Some(last_block) = blocks_to_commit.last() {
            let mut commit_handle_guard = self.gateway.commit_handle.lock().await;
            let gateway = self.gateway.inner.clone();
            let committed_block_height = self
                .gateway
                .committed_block_height
                .clone();
            let last_block_height = last_block.block_update.block.number;
            let batch_size = blocks_to_commit.len();
            let (extractor_name, chain) = (self.name.clone(), self.chain);

            if let Some(db_commit_handle_to_join) = commit_handle_guard.take() {
                let needs_await = !db_commit_handle_to_join.is_finished();
                let now = chrono::Utc::now().naive_utc();

                join_commit_task(db_commit_handle_to_join)
                    .instrument(info_span!("await_previous_commit"))
                    .await?;

                if needs_await {
                    let wait_time = chrono::Utc::now()
                        .naive_utc()
                        .signed_duration_since(now);
                    trace!(batch_size, block_height = last_block_height, extractor_id = self.name.clone(), chain = %self.chain, wait_time = %wait_time, "CommitTaskAwaited");
                }
            }

            // Detached from the caller because the commit outlives the block that queued it;
            // the caller is recorded as a follows-from link instead. The span wraps the task
            // body, not its `JoinHandle` -- instrumenting the handle would only cover the
            // await and leave every gateway call inside the task without a parent.
            let commit_span = info_span!(
                parent: None,
                "commit_blocks_task",
                batch_size,
                block_height = last_block_height,
                extractor_id = self.name.clone(),
                chain = %self.chain,
            );
            commit_span.follows_from(tracing::Span::current().id());

            let new_handle = tokio::spawn(
                async move {
                    let now = std::time::Instant::now();

                    let mut it = blocks_to_commit.iter().peekable();
                    while let Some(block) = it.next() {
                        let force_db_commit =
                            if is_syncing { false } else { it.peek().is_none() };

                        gateway
                            .advance(block.block_update(), block.cursor(), force_db_commit, priority)
                            .await
                            .map_err(ExtractionError::Storage)?;
                    }

                    if let Some(flushed) = gateway.flushed_block_height().await {
                        let mut guard = committed_block_height.lock().await;
                        *guard = Some(guard.map_or(flushed, |current| current.max(flushed)));
                    }

                    trace!(batch_size, block_height = last_block_height, extractor_id = extractor_name, chain = %chain, "CommitTaskCompleted");

                    histogram!(
                        "database_commit_duration_ms", "chain" => chain.to_string(), "extractor" => extractor_name
                    )
                    .record(now.elapsed().as_millis() as f64);

                    Ok(())
                }
                .instrument(commit_span),
            );

            *commit_handle_guard = Some(new_handle);

            trace!(batch_size, block_height = last_block_height, extractor_id = self.name.clone(), chain = %self.chain, "CommitTaskQueued");
        };
        Ok(())
    }

    /// Commits every final block in the reorg buffer and every staged write, and waits until
    /// the database holds them. Does nothing while following, because the leader commits those
    /// blocks. Skips the blocks a former leader committed before this process took over.
    async fn commit_final_blocks(&self) -> Result<(), ExtractionError> {
        let CommitMode::Committing { floor } = *self.commit_mode.lock().await else {
            return Ok(());
        };
        let Some(final_block_height) = self
            .inner
            .lock()
            .await
            .final_block_height
        else {
            return Ok(());
        };
        let mut drained = self
            .reorg_buffer
            .lock()
            .await
            .drain_into_committing(final_block_height)
            .map_err(ExtractionError::Storage)?;
        if let Some(floor) = floor {
            drained.retain(|block| block.block_update().block.number > floor);
        }
        let drained_blocks = drained.len();
        self.queue_commit(drained, false, WritePriority::Head)
            .await?;
        let commit_task = self
            .gateway
            .commit_handle
            .lock()
            .await
            .take();
        if let Some(commit_task) = commit_task {
            join_commit_task(commit_task).await?;
        }
        self.gateway
            .inner
            .commit_open_transaction()
            .await
            .map_err(ExtractionError::Storage)?;
        let flushed_block_height = self
            .gateway
            .inner
            .flushed_block_height()
            .await;
        info!(
            extractor_id = self.name,
            chain = %self.chain,
            drained_blocks,
            final_block_height,
            ?flushed_block_height,
            "CommittedFinalBlocksBeforeStop"
        );
        Ok(())
    }

    /// Drops every change of a component whose id another active protocol has, ignoring case.
    /// Clients key components by id alone, so they would mix the two.
    ///
    /// Runs on each message before anything else reads it, so neither the database nor a client
    /// sees the component. Later changes of a skipped component are dropped too, also after a
    /// restart, because this protocol never has it.
    ///
    /// Returns the skipped creations, with their states and balances, as a message of their own.
    /// `None` when it skipped no creation.
    async fn skip_components_of_other_protocols(
        &self,
        msg: &mut BlockChanges,
    ) -> Option<BlockChanges> {
        let skipped = self
            .protocol_cache
            .claim_components(
                &self.protocol_system,
                &changed_component_ids(&msg.txs_with_update),
                msg.protocol_components(),
            )
            .await;
        if skipped.is_empty() {
            return None;
        }
        let mut removed = Vec::new();
        for tx in &mut msg.txs_with_update {
            for id in tx.protocol_components.keys() {
                let Some(holder) = skipped.get(id) else { continue };
                warn!(
                    extractor_id = self.name,
                    component = id,
                    holder,
                    block_number = msg.block.number,
                    "SkippedComponent: another active protocol has a component with this id"
                );
                counter!(
                    "extractor_skipped_components_total",
                    "extractor" => self.name.clone(),
                    "chain" => self.chain.to_string(),
                )
                .increment(1);
            }
            let from_tx = remove_components(tx, &skipped);
            if !from_tx.protocol_components.is_empty() {
                removed.push(from_tx);
            }
        }
        if removed.is_empty() {
            return None;
        }
        Some(BlockChanges::new(
            msg.extractor.clone(),
            msg.chain,
            msg.block.clone(),
            msg.finalized_block_height,
            msg.revert,
            removed,
            Vec::new(),
        ))
    }

    /// Process a full block
    ///
    /// This includes updating the reorg buffer, committing finalized blocks or retaining them for
    /// the leader, emitting sync updates and metrics, and aggregating the changes.
    #[instrument(skip_all, fields(block_number = msg.block.number, final_block_height))]
    async fn process_full_block_message(
        &self,
        msg: BlockChanges,
        cursor: String,
        final_block_height: u64,
    ) -> Result<Option<ExtractorMsg>, ExtractionError> {
        let is_syncing = final_block_height == msg.block.number;
        if final_block_height > msg.block.number {
            return Err(ExtractionError::ReorgBufferError(format!(
                "Final block height ({}) greater than block number ({}) are unsupported by the reorg buffer",
                final_block_height, msg.block.number
            )));
        }

        let priority = write_priority(&msg.block, chrono::Utc::now().naive_utc());
        match self.commit_mode(priority).await? {
            CommitMode::Following => {
                self.retain_until_leader_commits(&msg, &cursor, final_block_height)
                    .await?;
            }
            CommitMode::Committing { floor } => {
                let blocks_to_commit = self
                    .drain_for_commit(&msg, &cursor, final_block_height, floor)
                    .await?;
                self.queue_commit(blocks_to_commit, is_syncing, priority)
                    .await?;
            }
        }

        self.update_last_processed_block(msg.block.clone(), final_block_height)
            .await;

        self.periodically_report_metrics(&msg, is_syncing)
            .await;

        self.update_cursor(cursor).await;

        let committed_block_height = self
            .reported_committed_height(final_block_height)
            .await;
        let mut changes = msg.into_aggregated(committed_block_height)?;
        self.handle_tvl_changes(&mut changes)
            .await?;

        if !is_syncing {
            debug!(
                new_components = changes.new_protocol_components.len(),
                new_tokens = changes.new_tokens.len(),
                account_update = changes.account_deltas.len(),
                state_update = changes.state_deltas.len(),
                tvl_changes = changes.component_tvl.len(),
                "ProcessedFullMessage"
            );
        }
        Ok(Some(Arc::new(changes)))
    }
}

/// The ids of every component that `txs` creates or changes.
fn changed_component_ids(txs: &[TxWithChanges]) -> HashSet<&str> {
    let mut ids = HashSet::new();
    for tx in txs {
        ids.extend(
            tx.protocol_components
                .keys()
                .map(String::as_str),
        );
        ids.extend(
            tx.state_updates
                .keys()
                .map(String::as_str),
        );
        ids.extend(
            tx.balance_changes
                .keys()
                .map(String::as_str),
        );
        ids.extend(
            tx.entrypoints
                .keys()
                .map(String::as_str),
        );
        for params in tx.entrypoint_params.values() {
            ids.extend(params.iter().map(|(_, id)| id.as_str()));
        }
    }
    ids
}

/// Removes the components in `skipped` from `tx`, with their states, balances and entry points.
/// Changes of contracts stay: they are keyed by address, and other components can use the same
/// contract. Returns the removed components, states and balances.
fn remove_components(
    tx: &mut TxWithChanges,
    skipped: &HashMap<ComponentId, String>,
) -> TxWithChanges {
    tx.entrypoints
        .retain(|id, _| !skipped.contains_key(id));
    tx.entrypoint_params
        .retain(|_, params| {
            params.retain(|(_, id)| !skipped.contains_key(id));
            !params.is_empty()
        });
    TxWithChanges {
        tx: tx.tx.clone(),
        protocol_components: tx
            .protocol_components
            .extract_if(|id, _| skipped.contains_key(id))
            .collect(),
        state_updates: tx
            .state_updates
            .extract_if(|id, _| skipped.contains_key(id))
            .collect(),
        balance_changes: tx
            .balance_changes
            .extract_if(|id, _| skipped.contains_key(id))
            .collect(),
        ..Default::default()
    }
}

/// Revert class of one (component, attribute) pair, decided by its event history inside
/// the reverted range. The first event picks the variant: a creation means the attr did
/// not exist before the range (`CreatedInRange`), anything else means it did
/// (`ExistedBefore`).
enum AttrRevert {
    /// A prior value exists: restore it from the buffer, then the DB.
    ExistedBefore,
    /// No prior value: revert as a deletion when still alive at the end of the range,
    /// otherwise revert to nothing.
    CreatedInRange { alive: bool },
}

/// The whole minutes of `minutes`, or `None` when it is not finite or does not fit `i64`.
fn whole_minutes(minutes: f64) -> Option<i64> {
    // `i64::MAX as f64` rounds up to 2^63, which is itself out of range, hence the strict bound.
    if !minutes.is_finite() || minutes.abs() >= i64::MAX as f64 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "minutes is finite and within the i64 range, checked above; the fraction is dropped"
    )]
    let whole = minutes as i64;
    Some(whole)
}

/// One event on a (component, attribute) pair, in chronological order.
#[derive(Clone, Copy)]
enum AttrEvent {
    Created,
    Updated,
    Deleted,
}

fn classify<'a>(
    map: &mut HashMap<(&'a String, &'a String), AttrRevert>,
    key: (&'a String, &'a String),
    event: AttrEvent,
) {
    map.entry(key)
        .and_modify(|class| {
            if let AttrRevert::CreatedInRange { alive } = class {
                *alive = !matches!(event, AttrEvent::Deleted);
            }
        })
        .or_insert(match event {
            AttrEvent::Created => AttrRevert::CreatedInRange { alive: true },
            AttrEvent::Updated | AttrEvent::Deleted => AttrRevert::ExistedBefore,
        });
}

#[async_trait]
impl<G, T, E> Extractor for ProtocolExtractor<G, T, E>
where
    G: ExtractorGateway + 'static,
    T: TokenPreProcessor,
    E: ExtractorExtension,
{
    fn get_id(&self) -> ExtractorIdentity {
        ExtractorIdentity::new(self.chain, &self.name)
    }

    /// Make sure that the protocol types are present in the database.
    async fn ensure_protocol_types(&self) -> Result<(), ExtractionError> {
        let protocol_types: Vec<ProtocolType> = self
            .protocol_types
            .values()
            .cloned()
            .collect();
        self.gateway
            .inner
            .ensure_protocol_types(&protocol_types)
            .await?;
        Ok(())
    }

    async fn get_cursor(&self) -> String {
        String::from_utf8(self.inner.lock().await.cursor.clone()).expect("Cursor is utf8")
    }

    async fn get_last_processed_block(&self) -> Option<Block> {
        self.inner
            .lock()
            .await
            .last_processed_block
            .clone()
    }

    #[instrument(skip_all, fields(block_number, partial_block_index, final_block_height))]
    async fn handle_tick_scoped_data(
        &self,
        inp: BlockScopedData,
    ) -> Result<Option<ExtractorMsg>, ExtractionError> {
        let data = inp
            .output
            .as_ref()
            .ok_or_else(|| {
                ExtractionError::DecodeError("Missing output in block scoped data".into())
            })?
            .map_output
            .as_ref()
            .ok_or_else(|| {
                ExtractionError::DecodeError(
                    "Missing map_output in block scoped data's output".into(),
                )
            })?;
        let msg = {
            let msg = if data.type_url.ends_with("BlockChanges") {
                let raw_msg = tycho_pb::BlockChanges::decode(data.value.as_slice())?;
                trace!(?raw_msg, "Received BlockChanges message");
                BlockChanges::try_from_message((
                    raw_msg,
                    &self.name,
                    self.chain,
                    &self.protocol_system,
                    &self.protocol_types,
                    inp.final_block_height,
                    inp.partial_index,
                ))
                .map_err(ExtractionError::from)
            } else {
                return Err(ExtractionError::DecodeError(format!(
                    "Unknown message type: {}",
                    data.type_url
                )));
            };

            let msg = match msg {
                Ok(changes) => {
                    tracing::Span::current().record("block_number", changes.block.number);
                    tracing::Span::current().record("partial_block_index", inp.partial_index);
                    tracing::Span::current().record("final_block_height", inp.final_block_height);
                    changes
                }
                Err(ExtractionError::Empty) => {
                    self.update_cursor(inp.cursor).await;
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };

            let mut msg = if let Some(post_process_f) = self.post_processor {
                post_process_f(msg)
            } else {
                msg
            };

            if let Some(last_processed_block) = self.get_last_processed_block().await {
                if msg.block.ts.and_utc().timestamp() ==
                    last_processed_block
                        .ts
                        .and_utc()
                        .timestamp()
                {
                    // Blockchains with fast block times (e.g., Arbitrum) may produce blocks with
                    // identical timestamps (measured in seconds). To ensure accurate ordering, we
                    // adjust each block's timestamp by adding a microsecond offset
                    // based on the number of blocks with the same timestamp encountered
                    // so far.
                    // Blocks have a granularity of 1 second, so by adding 1 microsecond to the
                    // timestamp of each block with the same timestamp, we ensure ordering
                    // and prevent duplicate timestamps from being processed.
                    msg.block.ts = last_processed_block.ts + Duration::microseconds(1);
                    trace!(
                        "Block with identical timestamp detected; adjusted timestamp from {:?} to {:?}",
                        last_processed_block.ts, msg.block.ts
                    );
                }
            }

            let skipped = self
                .skip_components_of_other_protocols(&mut msg)
                .await;

            // Send message to DCI plugin
            if let Some(dci_plugin) = &self.dci_plugin {
                dci_plugin
                    .lock()
                    .await
                    .process_block_update(&mut msg)
                    .await?;
            }

            msg.new_tokens = self
                .construct_currency_tokens(&msg)
                .await?;
            if let Some(skipped) = skipped {
                // The balances of contracts stay in the message and can use a token that only a
                // skipped component brings. The database refuses a balance without its token.
                for (address, token) in self
                    .construct_currency_tokens(&skipped)
                    .await?
                {
                    msg.new_tokens
                        .entry(address)
                        .or_insert(token);
                }
            }
            self.protocol_cache
                .add_tokens(msg.new_tokens.values().cloned())
                .await?;

            trace!(?msg, "Processing message");

            msg
        };

        // Partial blocks are buffered and emitted immediately but skip reorg buffer and DB commit.
        // Those happen when the full block signal arrives.
        if inp.partial_index.is_some() {
            self.buffer_partial_block(&msg).await?;

            self.update_cursor(inp.cursor).await;

            let committed_block_height = self
                .reported_committed_height(inp.final_block_height)
                .await;
            let mut changes = msg.into_aggregated(committed_block_height)?;
            self.handle_tvl_changes(&mut changes)
                .await?;
            self.add_pause_events(&mut changes)
                .await?;

            debug!(
                new_components = changes.new_protocol_components.len(),
                new_tokens = changes.new_tokens.len(),
                account_update = changes.account_deltas.len(),
                state_update = changes.state_deltas.len(),
                tvl_changes = changes.component_tvl.len(),
                "ProcessedPartialMessage"
            );

            return Ok(Some(Arc::new(changes)));
        };

        let Some(mut changes) = self
            .process_full_block_message(msg, inp.cursor, inp.final_block_height)
            .await?
        else {
            return Ok(None);
        };
        self.add_pause_events(Arc::make_mut(&mut changes))
            .await?;
        Ok(Some(changes))
    }

    async fn collect_and_process_full_block(
        &self,
        cursor: String,
        final_block_height: u64,
        clock: Option<Clock>,
    ) -> Result<Option<ExtractorMsg>, ExtractionError> {
        let msg = self
            .partial_block_buffer
            .lock()
            .await
            .take()
            .ok_or_else(|| {
                let block_num = clock.as_ref().map(|c| c.number).unwrap_or_default();
                ExtractionError::PartialBlockBufferError(format!(
                    "Could not fetch full block data: partial block buffer is empty at block {block_num}"
                ))
            })?;
        // Partial-block subscribers do not receive this message, so the queued pause events stay
        // queued for the next message they do receive.
        self.process_full_block_message(msg, cursor, final_block_height)
            .await
            .map(|opt| {
                // Set partial_block_index to None to indicate that the block is a full block
                opt.map(|mut arc_msg| {
                    Arc::make_mut(&mut arc_msg).partial_block_index = None;
                    arc_msg
                })
            })
    }

    #[instrument(
        skip_all,
        fields(current_block, current_partial_block_index, target_hash, target_number)
    )]
    // Clippy thinks that tuple with Bytes are a mutable type.
    async fn handle_revert(
        &self,
        inp: BlockUndoSignal,
    ) -> Result<Option<ExtractorMsg>, ExtractionError> {
        let block_ref = inp
            .last_valid_block
            .ok_or_else(|| ExtractionError::DecodeError("Revert without block ref".into()))?;

        let block_hash = Bytes::from_str(&block_ref.id).map_err(|err| {
            ExtractionError::DecodeError(format!(
                "Failed to parse {} as block hash: {}",
                block_ref.id, err
            ))
        })?;

        let last_processed_block_number = self
            .get_last_processed_block()
            .await
            .map_or_else(|| "None".to_string(), |b| b.number.to_string());
        let current_partial_block_index = self
            .partial_block_buffer
            .lock()
            .await
            .as_ref()
            .and_then(|b| b.partial_block_index)
            .map_or_else(|| "None".to_string(), |i| i.to_string());

        tracing::Span::current().record("current_block", &last_processed_block_number);
        tracing::Span::current()
            .record("current_partial_block_index", &current_partial_block_index);
        tracing::Span::current().record("target_hash", format!("{block_hash:x}"));
        tracing::Span::current().record("target_number", block_ref.number);

        warn!("Chain reorg detected");

        counter!(
            "extractor_revert",
            "extractor" => self.name.clone(),
            "chain" => self.chain.to_string(),
        )
        .increment(1);

        // It can happen that the first received message is an undo signal. In that case we expect
        // to not have the target block in our buffer, therefore we early return and ignore this
        // revert.
        if self.is_first_message().await {
            info!("First message received was a revert. Nothing to revert in the buffer, ignoring it...");
            self.update_cursor(inp.last_valid_cursor)
                .await;
            return Ok(None);
        }

        // Send revert to DCI plugin.
        // DCI reverts are hash-only: they have no height fallback and would fail on the
        // hash-miss paths handled below. Safe today because DCI cannot run on
        // partial-block chains (its block-layer validation needs parent-hash linkage,
        // which ephemeral partial hashes break), so a DCI extractor never reaches those
        // paths. Revisit when DCI supports a partial-block chain.
        if let Some(dci_plugin) = &self.dci_plugin {
            dci_plugin
                .lock()
                .await
                .process_revert(&block_hash)
                .await?;
        }

        let mut reorg_buffer = self.reorg_buffer.lock().await;

        // Purge the reorg buffer. Hash match is authoritative; height is the fallback for
        // a target we sealed under a stale hash or have not sealed yet (still streaming
        // as partials).
        let mut reverted_state = match reorg_buffer
            .purge_to(&block_hash, block_ref.number)
            .map_err(|e| ExtractionError::ReorgBufferError(e.to_string()))?
        {
            PurgeOutcome::HashMatch(purged) => purged,
            PurgeOutcome::HeightMatch(purged) => {
                warn!(
                    target_number = block_ref.number,
                    "Revert target hash not in reorg buffer; purged from the target height inclusive"
                );
                counter!(
                    "extractor_revert_hash_miss",
                    "extractor" => self.name.clone(),
                    "chain" => self.chain.to_string(),
                    "resolution" => "height_purge",
                )
                .increment(1);
                purged
            }
            PurgeOutcome::TargetAhead => {
                // A target above the sealed buffer is only legitimate when it names the
                // block currently streaming as partials (flashblocks). Anything else
                // violates the stream's history invariant and must stay fatal.
                let pending_partial = self
                    .partial_block_buffer
                    .lock()
                    .await
                    .as_ref()
                    .map(|partial| (partial.block.number, partial.partial_block_index));
                let partial_index = match pending_partial {
                    Some((number, index)) if number == block_ref.number => index,
                    _ => {
                        return Err(ExtractionError::ReorgBufferError(format!(
                            "Could not find block with id `{}`! Revert target {} is above the sealed buffer with no pending partial at that height (pending partial: {:?})",
                            block_hash, block_ref.number, pending_partial,
                        )))
                    }
                };
                warn!(
                    target_number = block_ref.number,
                    ?partial_index,
                    "Revert target hash not in reorg buffer; target is streaming as partials, nothing to purge"
                );
                counter!(
                    "extractor_revert_hash_miss",
                    "extractor" => self.name.clone(),
                    "chain" => self.chain.to_string(),
                    "resolution" => "target_ahead",
                )
                .increment(1);
                Vec::new()
            }
        };

        // Drop pending partials only above the revert target. Partials at the target
        // height are the valid, still-incomplete prefix of the last valid block.
        let dropped_partial = {
            let mut buffer_guard = self.partial_block_buffer.lock().await;
            if buffer_guard
                .as_ref()
                .is_some_and(|partial| partial.block.number > block_ref.number)
            {
                buffer_guard.take()
            } else {
                None
            }
        };
        let mut revert_partial_block_index = None;
        if let Some(partial) = dropped_partial {
            // If we have not reverted any full blocks and the partial block buffer is not empty,
            // mark it as a partial revert to avoid sending to full block subscribers.
            if reverted_state.is_empty() {
                revert_partial_block_index = partial.partial_block_index
            }

            // The partial block's cursor should be the current cursor
            let cursor = self.get_cursor().await;
            reverted_state.push(BlockUpdateWithCursor::new(partial, cursor));
        }

        if reverted_state.is_empty() {
            // Nothing sealed or pending was invalidated: the undo targets the block we
            // are still streaming, or the buffer head itself. Advance the cursor and
            // continue; the parent-hash check on the next insert stays as the safety net.
            info!("Nothing to revert; all buffered state is at or below the revert target");
            self.update_cursor(inp.last_valid_cursor)
                .await;
            return Ok(None);
        }

        // Handle created and deleted components
        let (reverted_components_creations, reverted_components_deletions) =
            reverted_state.iter().fold(
                (HashMap::new(), HashMap::new()),
                |(mut reverted_creations, mut reverted_deletions), block_msg| {
                    block_msg
                        .block_update()
                        .txs_with_update
                        .iter()
                        .for_each(|update| {
                            update
                                .protocol_components
                                .iter()
                                .for_each(|(id, new_component)| {
                                    /*
                                    For each component, only the oldest creation/deletion needs to be reverted. For example, if a component is created then deleted within the reverted
                                    range of blocks, we only want to remove it (so undo its creation).
                                    As here we go through the reverted state from the oldest to the newest, we just insert the first time we meet a component and ignore it if we meet it again after.
                                    */
                                    if !reverted_deletions.contains_key(id) &&
                                        !reverted_creations.contains_key(id)
                                    {
                                        match new_component.change {
                                            ChangeType::Update => {}
                                            ChangeType::Deletion => {
                                                let mut reverted_deletion = new_component.clone();
                                                reverted_deletion.change = ChangeType::Creation;
                                                reverted_deletions
                                                    .insert(id.clone(), reverted_deletion);
                                            }
                                            ChangeType::Creation => {
                                                let mut reverted_creation = new_component.clone();
                                                reverted_creation.change = ChangeType::Deletion;
                                                reverted_creations
                                                    .insert(id.clone(), reverted_creation);
                                            }
                                        }
                                    }
                                });
                        });
                    (reverted_creations, reverted_deletions)
                },
            );
        trace!(?reverted_components_creations, "Reverted components creations");
        // A creation can repeat one that stays, so release only what is stored nowhere else.
        let gone = self
            .find_unknown_components(
                &reorg_buffer,
                reverted_components_creations
                    .keys()
                    .cloned(),
            )
            .await?;
        self.protocol_cache
            .release_components(&self.protocol_system, &gone)
            .await;
        // TODO: For these reverted deletions we need to fetch the whole state (so get it from the
        //  db and apply buffer update)
        trace!(?reverted_components_deletions, "Reverted components deletions");

        // Handle reverted account state
        let reverted_account_state_keys: HashSet<_> = reverted_state
            .iter()
            .flat_map(|block_msg| {
                block_msg
                    .block_update()
                    .txs_with_update
                    .iter()
                    .flat_map(|update| {
                        update
                            .account_deltas
                            .iter()
                            .filter(|(c_id, _)| {
                                !reverted_components_creations.contains_key(&c_id.to_string())
                            })
                            .flat_map(|(c_id, delta)| {
                                delta
                                    .slots
                                    .keys()
                                    .map(move |key| (c_id, key))
                            })
                    })
            })
            .collect();

        let reverted_account_state_keys_vec = reverted_account_state_keys
            .into_iter()
            .collect::<Vec<_>>();

        trace!(?reverted_account_state_keys_vec, "Reverted account state keys");

        // Fetch previous values for every reverted states
        // First search in the buffer
        let (buffered_state, missing) =
            reorg_buffer.lookup_account_state(&reverted_account_state_keys_vec);

        // Then for every missing previous values in the buffer, get the data from our db
        let missing_map: HashMap<Bytes, Vec<Bytes>> =
            missing
                .into_iter()
                .fold(HashMap::new(), |mut acc, (addr, key)| {
                    acc.entry(addr).or_default().push(key);
                    acc
                });

        trace!(?missing_map, "Missing state keys after buffer lookup");

        let missing_contracts = self
            .gateway
            .inner
            .get_contracts(
                &missing_map
                    .keys()
                    .cloned()
                    .collect::<Vec<Address>>(),
            )
            .await
            .map_err(ExtractionError::Storage)?;

        // Then merge the two and cast it to the expected struct
        let combined_states = buffered_state
            .into_iter()
            .chain(
                missing_map
                    .iter()
                    .flat_map(|(address, keys)| {
                        let missing_state = missing_contracts
                            .iter()
                            .find(|state| &state.address == address);
                        keys.iter().map(move |key| {
                            match missing_state {
                                Some(state) => {
                                    // If the state is found, attempt to get the value for the key
                                    state.slots.get(key).map_or_else(
                                        // If the value for this key is not found, return empty
                                        // Bytes
                                        || ((state.address.clone(), key.clone()), Bytes::new()),
                                        // If the key is found, return its value
                                        |value| {
                                            ((state.address.clone(), key.clone()), value.clone())
                                        },
                                    )
                                }
                                None => {
                                    // If the whole account state is not found, return empty Bytes
                                    // for the key
                                    ((address.clone(), key.clone()), Bytes::new())
                                }
                            }
                        })
                    }),
            )
            .collect::<Vec<_>>();

        let account_deltas =
            combined_states
                .into_iter()
                .fold(HashMap::new(), |mut acc, ((addr, key), value)| {
                    acc.entry(addr.clone())
                        .or_insert_with(|| {
                            AccountDelta::new(
                                self.chain,
                                addr,
                                HashMap::new(),
                                None, //TODO: handle balance changes
                                None, //TODO: handle code changes
                                ChangeType::Update,
                            )
                        })
                        .slots
                        .insert(key, Some(value));
                    acc
                });

        // Handle reverted protocol state.
        // One chronological pass (blocks oldest → newest, txs in index order) classifies
        // every touched (component, attribute) pair — see `AttrRevert`.
        let mut reverted_attrs: HashMap<(&String, &String), AttrRevert> = HashMap::new();
        for block_msg in reverted_state.iter() {
            for update in block_msg
                .block_update()
                .txs_with_update
                .iter()
            {
                for (c_id, delta) in update.state_updates.iter() {
                    if reverted_components_creations.contains_key(c_id) {
                        continue;
                    }
                    for attr in delta.created_attributes.iter() {
                        if delta.deleted_attributes.contains(attr) {
                            // Both sets hold the attr: malformed module output, the order
                            // is lost in the same-tx merge. Restoring a prior value is the
                            // safe read, so classify it as an update.
                            classify(&mut reverted_attrs, (c_id, attr), AttrEvent::Updated);
                        } else {
                            classify(&mut reverted_attrs, (c_id, attr), AttrEvent::Created);
                        }
                    }
                    for attr in delta.updated_attributes.keys() {
                        if !delta.created_attributes.contains(attr) {
                            classify(&mut reverted_attrs, (c_id, attr), AttrEvent::Updated);
                        }
                    }
                    for attr in delta.deleted_attributes.iter() {
                        if !delta.created_attributes.contains(attr) {
                            classify(&mut reverted_attrs, (c_id, attr), AttrEvent::Deleted);
                        }
                    }
                }
            }
        }

        let reverted_protocol_state_keys_vec: Vec<(&String, &String)> = reverted_attrs
            .iter()
            .filter(|(_, class)| matches!(class, AttrRevert::ExistedBefore))
            .map(|(&key, _)| key)
            .collect();

        trace!("Reverted state keys {:?}", &reverted_protocol_state_keys_vec);

        // Fetch previous values for every reverted states
        // First search in the buffer
        let (buffered_state, missing) =
            reorg_buffer.lookup_protocol_state(&reverted_protocol_state_keys_vec);

        // Then for every missing previous values in the buffer, get the data from our db
        let missing_map: HashMap<String, Vec<String>> =
            missing
                .into_iter()
                .fold(HashMap::new(), |mut acc, (c_id, key)| {
                    acc.entry(c_id).or_default().push(key);
                    acc
                });

        trace!("Missing state keys after buffer lookup {:?}", &missing_map);

        let missing_components_states = self
            .gateway
            .inner
            .get_protocol_states(
                &missing_map
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<&str>>(),
            )
            .await
            .map_err(ExtractionError::Storage)?;

        let mut not_found: HashMap<String, HashSet<String>> = HashMap::new();
        let mut db_states: HashMap<(String, String), Bytes> = HashMap::new();

        let states_by_id: HashMap<&str, &ProtocolComponentState> = missing_components_states
            .iter()
            .map(|state| (state.component_id.as_str(), state))
            .collect();

        // Misses below mean an upstream module emitted an Update/Deletion for an
        // attribute that never had a Creation, or a malformed delta held the attribute in
        // both sets and it never existed before the range. Either way no prior value
        // exists and the revert deletes it. Substreams output is external input — a miss
        // is a data-quality signal, not a reason to kill the extractor.
        for (component_id, keys) in missing_map {
            let state = states_by_id
                .get(component_id.as_str())
                .copied();
            for key in keys {
                if let Some(value) = state.and_then(|s| s.attributes.get(&key)) {
                    db_states.insert((component_id.clone(), key), value.clone());
                    continue;
                }
                not_found
                    .entry(component_id.clone())
                    .or_default()
                    .insert(key);
            }
        }

        let unknown_components = self
            .find_unknown_components(&reorg_buffer, not_found.keys().cloned())
            .await?;

        // Both count per attribute. An attribute miss belongs to a known component. A
        // component miss belongs to an unknown component.
        let (component_misses, attr_misses): (Vec<_>, Vec<_>) = not_found
            .iter()
            .map(|(id, keys)| (id.as_str(), keys.len()))
            .partition(|(id, _)| unknown_components.contains(*id));
        if !not_found.is_empty() {
            warn!(
                ?attr_misses,
                ?component_misses,
                "Attributes with no prior state in buffer or DB during revert; \
                 reverting them as deletions"
            );
        }
        for (misses, component_known) in [(attr_misses, "true"), (component_misses, "false")] {
            counter!(
                "extractor_revert_attr_miss",
                "extractor" => self.name.clone(),
                "chain" => self.chain.to_string(),
                "component_known" => component_known,
            )
            .increment(
                misses
                    .iter()
                    .map(|(_, n)| *n as u64)
                    .sum(),
            );
        }

        let empty = HashSet::<String>::new();

        let mut state_deltas: HashMap<String, ProtocolComponentStateDelta> = db_states
            .into_iter()
            .chain(buffered_state)
            .fold(HashMap::new(), |mut acc, ((c_id, key), value)| {
                acc.entry(c_id.clone())
                    .or_insert_with(|| ProtocolComponentStateDelta {
                        component_id: c_id.clone(),
                        updated_attributes: HashMap::new(),
                        deleted_attributes: not_found
                            .get(&c_id)
                            .unwrap_or(&empty)
                            .clone(),
                        created_attributes: HashSet::new(),
                    })
                    .updated_attributes
                    .insert(key, value);
                acc
            });

        // Safety net: components with attrs absent from both buffer and DB still need a delta.
        for (c_id, deleted_keys) in &not_found {
            state_deltas
                .entry(c_id.clone())
                .or_insert_with(|| {
                    ProtocolComponentStateDelta::new(c_id, HashMap::new(), deleted_keys.clone())
                });
        }

        // Revert the attributes born inside the range that survived it by emitting
        // deletions — they have no prior state to restore.
        for (&(c_id, attr), class) in reverted_attrs.iter() {
            if !matches!(class, AttrRevert::CreatedInRange { alive: true }) {
                continue;
            }
            state_deltas
                .entry(c_id.clone())
                .or_insert_with(|| {
                    ProtocolComponentStateDelta::new(c_id, HashMap::new(), HashSet::new())
                })
                .deleted_attributes
                .insert(attr.clone());
        }

        // Handle component balance changes
        let reverted_component_balances_keys: HashSet<(&String, Bytes)> = reverted_state
            .iter()
            .flat_map(|block_msg| {
                block_msg
                    .block_update()
                    .txs_with_update
                    .iter()
                    .flat_map(|update| {
                        update
                            .balance_changes
                            .iter()
                            .filter(|(c_id, _)| !reverted_components_creations.contains_key(*c_id))
                            .flat_map(|(id, balance_change)| {
                                balance_change
                                    .keys()
                                    .map(move |token| (id, token.clone()))
                            })
                    })
            })
            .collect();

        let reverted_component_balances_keys_vec = reverted_component_balances_keys
            .iter()
            .map(|(id, token)| (*id, token))
            .collect::<Vec<_>>();

        trace!("Reverted component balance keys {:?}", &reverted_component_balances_keys_vec);

        let combined_component_balances = self
            .get_component_balances(&reorg_buffer, &reverted_component_balances_keys_vec)
            .await?;

        // Handle account balance changes
        let reverted_account_balances_keys: HashSet<(Bytes, Bytes)> = reverted_state
            .iter()
            .flat_map(|block_msg| {
                block_msg
                    .block_update()
                    .txs_with_update
                    .iter()
                    .flat_map(|update| {
                        update
                            .account_balance_changes
                            .iter()
                            .filter(|(account, _)| account_deltas.contains_key(*account))
                            .flat_map(|(account, balance_change)| {
                                balance_change
                                    .keys()
                                    .map(|token| (account.clone(), token.clone()))
                            })
                    })
            })
            .collect();

        let reverted_account_balances_keys_vec = reverted_account_balances_keys
            .iter()
            .map(|(account, token)| (account, token))
            .collect::<Vec<_>>();

        trace!("Reverted account balance keys {:?}", &reverted_account_balances_keys_vec);

        let combined_account_balances = self
            .get_account_balances(&reorg_buffer, &reverted_account_balances_keys_vec)
            .await?;

        let new_latest_block = reorg_buffer
            .get_most_recent_block()
            .ok_or(ExtractionError::ReorgBufferError("Reorg buffer is empty after purge".into()))?;

        // The latest finalized block height is the one of the last block in the reverted_state
        // (i.e. the most recent block that is reverted)
        let finalized_block_height = reverted_state
            .last()
            .ok_or(ExtractionError::ReorgBufferError("Reorg buffer is empty after purge".into()))?
            .block_update
            .finalized_block_height;

        let mut revert_message = BlockAggregatedChanges {
            extractor: self.name.clone(),
            chain: self.chain,
            block: new_latest_block.clone(),
            db_committed_block_height: None,
            finalized_block_height,
            revert: true,
            state_deltas,
            account_deltas,
            new_tokens: HashMap::new(),
            new_protocol_components: reverted_components_deletions,
            deleted_protocol_components: reverted_components_creations,
            component_balances: combined_component_balances,
            account_balances: combined_account_balances,
            component_tvl: HashMap::new(),
            dci_update: DCIUpdate::default(), // TODO: get reverted entrypoint info?
            partial_block_index: revert_partial_block_index,
            paused_components: HashSet::new(),
            unpaused_components: HashSet::new(),
        };
        self.add_pause_events(&mut revert_message)
            .await?;

        debug!("Successfully retrieved all previous states during revert!");

        self.update_last_processed_block(new_latest_block, finalized_block_height)
            .await;
        self.update_cursor(inp.last_valid_cursor)
            .await;

        Ok(Some(Arc::new(revert_message)))
    }

    #[instrument(skip_all)]
    async fn handle_progress(&self, _inp: ModulesProgress) -> Result<(), ExtractionError> {
        Err(ExtractionError::Unknown(
            "handle_progress is not supported by ProtocolExtractor".to_string(),
        ))
    }

    /// Commits every final block in the reorg buffer and every staged write, unless the extractor
    /// follows the leader. See [`ProtocolExtractor::commit_final_blocks`].
    async fn shutdown(&self) -> Result<(), ExtractionError> {
        self.commit_final_blocks().await
    }

    async fn wait_for_capacity(&self) {
        let mut paused = false;
        loop {
            // A paused follower inserts no blocks, so only this release frees the blocks the
            // leader commits meanwhile and ends the pause.
            self.release_blocks_the_leader_committed()
                .await;
            let retention = self.retention().await;
            if retention.is_none_or(|retention| retention.has_capacity()) {
                if paused {
                    info!(
                        extractor_id = self.name,
                        chain = %self.chain,
                        retained_span = ?retention.and_then(|retention| retention.span),
                        retained_blocks = retention.map_or(0, |retention| retention.blocks),
                        "FollowerResumed"
                    );
                }
                return;
            }
            if !paused {
                warn!(
                    extractor_id = self.name,
                    chain = %self.chain,
                    retained_span = ?retention.and_then(|retention| retention.span),
                    retained_blocks = retention.map_or(0, |retention| retention.blocks),
                    limit = %FOLLOWER_RETENTION_SPAN,
                    "FollowerPaused: waiting for the leader to commit retained blocks"
                );
                paused = true;
            }
            tokio::time::sleep(CAPACITY_POLL_INTERVAL).await;
        }
    }
}
pub struct ExtractorPgGateway {
    name: String,
    protocol_system: String,
    chain: Chain,
    db_tx_batch_size: usize,
    state_gateway: CachedGateway,
}

#[automock]
#[async_trait]
pub trait ExtractorGateway: Send + Sync {
    /// Returns the last persisted Substreams cursor together with the hash of the block it was
    /// saved at.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] when no cursor has ever been persisted for this
    /// extractor, i.e. on the very first run before any block has been processed. Callers use
    /// this to distinguish a fresh extractor from a resumed one.
    async fn get_cursor(&self) -> Result<(Vec<u8>, Bytes), StorageError>;

    /// Idempotently registers `new_protocol_types`, inserting any that do not yet exist and
    /// leaving already-present types untouched.
    ///
    /// # Errors
    /// Returns a [`StorageError`] if the protocol types could not be persisted.
    async fn ensure_protocol_types(
        &self,
        new_protocol_types: &[ProtocolType],
    ) -> Result<(), StorageError>;

    /// Persists every change in `changes` for a single block and records `new_cursor` as the
    /// latest processed position.
    ///
    /// All writes for the block are staged within one transaction. When `force_commit` is `true`
    /// the transaction is flushed to the store immediately; otherwise it is only flushed once
    /// enough blocks have accumulated to reach the configured batch size. `priority` orders the
    /// transaction against the writes of other extractors.
    ///
    /// # Errors
    /// Returns a [`StorageError`] if any staged write or the commit fails. On error the block's
    /// changes are not committed.
    async fn advance(
        &self,
        changes: &BlockChanges,
        new_cursor: &str,
        force_commit: bool,
        priority: WritePriority,
    ) -> Result<(), StorageError>;

    /// Returns the height of the newest block whose staged writes reached the store, or
    /// `None` when nothing has been flushed since startup.
    async fn flushed_block_height(&self) -> Option<u64>;

    /// Flushes the writes that [`ExtractorGateway::advance`] staged to the store, however few
    /// they are, and waits for the write. Returns at once when no writes are staged.
    ///
    /// # Errors
    /// Returns a [`StorageError`] if the write fails. The staged writes are then not committed.
    async fn commit_open_transaction(&self) -> Result<(), StorageError>;

    /// Makes `tokens` available to token queries of this process without persisting them, then
    /// records when each token of `last_traded` last traded, for the "recently traded" filter.
    fn cache_tokens(&self, tokens: &[Token], last_traded: &[(Address, NaiveDateTime)]);

    /// Returns the current state of the protocol components identified by `component_ids`.
    ///
    /// Only components that exist in the store are returned: unknown ids are silently omitted
    /// rather than producing an error, so the result may be shorter than `component_ids` (and
    /// empty if none are found).
    ///
    /// # Errors
    /// Returns a [`StorageError`] only on an underlying store failure, never for missing ids.
    async fn get_protocol_states<'a>(
        &self,
        component_ids: &[&'a str],
    ) -> Result<Vec<ProtocolComponentState>, StorageError>;

    /// Returns the protocol components identified by `component_ids`.
    ///
    /// Only components that exist in the store are returned: unknown ids are silently omitted
    /// rather than producing an error, so the result may be shorter than `component_ids` (and
    /// empty if none are found).
    ///
    /// # Errors
    /// Returns a [`StorageError`] only on an underlying store failure, never for missing ids.
    async fn get_protocol_components<'a>(
        &self,
        component_ids: &[&'a str],
    ) -> Result<Vec<ProtocolComponent>, StorageError>;

    /// Returns the contracts at the given `addresses`, including their storage slots.
    ///
    /// Only addresses that exist in the store are returned: unknown addresses are silently
    /// omitted rather than producing an error, so the result may be shorter than `addresses`
    /// (and empty if none are found).
    ///
    /// # Errors
    /// Returns a [`StorageError`] only on an underlying store failure, never for missing
    /// addresses.
    async fn get_contracts(&self, addresses: &[Address]) -> Result<Vec<Account>, StorageError>;

    /// Returns component balances keyed by component id and then by token address.
    ///
    /// Only components that have stored balances appear in the map: unknown or balance-less
    /// `component_ids` are simply absent rather than producing an error, so the map may have
    /// fewer keys than `component_ids` (and be empty if none are found).
    ///
    /// # Errors
    /// Returns a [`StorageError`] only on an underlying store failure, never for missing ids.
    async fn get_components_balances<'a>(
        &self,
        component_ids: &[&'a str],
    ) -> Result<HashMap<String, HashMap<Bytes, ComponentBalance>>, StorageError>;

    /// Returns the block identified by the given hash.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] when no block with that hash exists in the store. Unlike
    /// the collection getters, a missing block is an error because a single value is expected.
    async fn get_block(&self, block_hash: Bytes) -> Result<Block, StorageError>;

    /// Returns account balances keyed by account address and then by token address.
    ///
    /// Only accounts that have stored balances appear in the map: unknown or balance-less
    /// accounts are simply absent rather than producing an error, so the map may have fewer keys
    /// than `accounts` (and be empty if none are found).
    ///
    /// # Errors
    /// Returns a [`StorageError`] only on an underlying store failure, never for missing accounts.
    async fn get_account_balances(
        &self,
        accounts: &[Address],
    ) -> Result<HashMap<Address, HashMap<Address, AccountBalance>>, StorageError>;

    /// Returns the stored TVL of each component in `component_ids`. Components without a stored
    /// TVL are left out of the map.
    ///
    /// # Errors
    /// Returns a [`StorageError`] only on an underlying store failure, never for missing ids.
    async fn get_component_tvls<'a>(
        &self,
        component_ids: &[&'a str],
    ) -> Result<HashMap<ComponentId, f64>, StorageError>;
}

impl ExtractorPgGateway {
    /// `name` keys the extraction state. `protocol_system` limits the reads by component id to
    /// the extractor's own components.
    pub fn new(
        name: &str,
        protocol_system: &str,
        chain: Chain,
        db_tx_batch_size: usize,
        state_gateway: CachedGateway,
    ) -> Self {
        Self {
            name: name.to_owned(),
            protocol_system: protocol_system.to_owned(),
            chain,
            db_tx_batch_size,
            state_gateway,
        }
    }

    #[instrument(skip_all)]
    async fn save_cursor(
        &self,
        new_cursor: &str,
        block_hash: BlockHash,
    ) -> Result<(), StorageError> {
        let state = ExtractionState::new(
            self.name.to_string(),
            self.chain,
            None,
            new_cursor.as_bytes(),
            block_hash,
        );
        self.state_gateway
            .save_state(&state)
            .await?;
        Ok(())
    }

    async fn get_last_extraction_state(&self) -> Result<ExtractionState, StorageError> {
        let state = self
            .state_gateway
            .get_state(&self.name, &self.chain)
            .await?;
        Ok(state)
    }
}

#[async_trait]
impl ExtractorGateway for ExtractorPgGateway {
    async fn get_block(&self, block_hash: Bytes) -> Result<Block, StorageError> {
        self.state_gateway
            .get_block(&BlockIdentifier::Hash(block_hash))
            .await
    }
    async fn get_cursor(&self) -> Result<(Vec<u8>, Bytes), StorageError> {
        let extraction_state = self.get_last_extraction_state().await;
        match extraction_state {
            Ok(state) => Ok((state.cursor, state.block_hash)),
            Err(e) => Err(e),
        }
    }

    async fn ensure_protocol_types(
        &self,
        new_protocol_types: &[ProtocolType],
    ) -> Result<(), StorageError> {
        self.state_gateway
            .add_protocol_types(new_protocol_types)
            .await
    }

    async fn advance(
        &self,
        changes: &BlockChanges,
        new_cursor: &str,
        force_commit: bool,
        priority: WritePriority,
    ) -> Result<(), StorageError> {
        match priority {
            WritePriority::Head => {
                self.state_gateway
                    .start_transaction(&changes.block, Some(self.name.as_str()))
                    .await
            }
            WritePriority::Backfill => {
                self.state_gateway
                    .start_backfill_transaction(&changes.block, Some(self.name.as_str()))
                    .await
            }
        }

        // Insert new tokens
        if !changes.new_tokens.is_empty() {
            let new_tokens = changes
                .new_tokens
                .values()
                .cloned()
                .collect::<Vec<_>>();

            // Commented out to avoid spamming the logs. After https://github.com/propeller-heads/tycho-indexer/commit/94cd54a5a6de99336e467c3abe89b4bcdf5491b2 we are logging every token found in a block, not only new ones.
            // debug!(new_tokens=?new_tokens.iter().map(|t| &t.address).collect::<Vec<_>>(),
            // block_number=changes.block.number, "NewTokens");
            self.state_gateway
                .add_tokens(&new_tokens)
                .await?;
        }

        // Insert block
        self.state_gateway
            .upsert_block(slice::from_ref(&changes.block))
            .await?;

        // Collect transaction aggregated changes
        let mut new_protocol_components: Vec<ProtocolComponent> = vec![];
        let mut state_updates: Vec<(TxHash, ProtocolComponentStateDelta)> = vec![];
        let mut account_changes: Vec<(Bytes, AccountDelta)> = vec![];
        let mut component_balance_changes: Vec<ComponentBalance> = vec![];
        let mut account_balance_changes: Vec<AccountBalance> = vec![];
        let mut new_entrypoints: HashMap<ComponentId, HashSet<EntryPoint>> = HashMap::new();
        let mut new_entrypoint_params: HashMap<
            EntryPointId,
            HashSet<(TracingParams, ComponentId)>,
        > = HashMap::new();

        for tx_update in changes.txs_with_update.iter() {
            trace!(tx_hash = ?tx_update.tx.hash, "Processing tx");

            // Insert transaction
            self.state_gateway
                .upsert_tx(slice::from_ref(&tx_update.tx))
                .await?;

            let hash: TxHash = tx_update.tx.hash.clone();

            // Map new protocol components
            for new_protocol_component in tx_update.protocol_components.values() {
                new_protocol_components.push(new_protocol_component.clone());
            }

            // Map new accounts/contracts
            for account_update in tx_update.account_deltas.values() {
                if account_update.is_creation() {
                    let new: Account = account_update.ref_into_account(&tx_update.tx);
                    info!(block_number = ?changes.block.number, contract_address = ?new.address, "NewContract");

                    // Insert new account static values
                    self.state_gateway
                        .insert_contract(&new)
                        .await?;

                    // Collect new account dynamic values for block-scoped batch insert (necessary
                    // for correct versioning)
                    let mut account_delta_creation = account_update.clone();

                    // Set default dynamic values for creation.
                    account_delta_creation.balance = Some(
                        account_delta_creation
                            .balance
                            .unwrap_or_default(),
                    );
                    account_delta_creation.set_code(
                        account_delta_creation
                            .code()
                            .clone()
                            .unwrap_or_default(),
                    );
                    account_changes.push((tx_update.tx.hash.clone(), account_delta_creation));
                } else if account_update.is_update() {
                    account_changes.push((tx_update.tx.hash.clone(), account_update.clone()));
                } else {
                    // log error
                    error!(?account_update, "Invalid account update type");
                }
            }

            // Map protocol state changes
            state_updates.extend(
                tx_update
                    .state_updates
                    .values()
                    .map(|state_change| (hash.clone(), state_change.clone())),
            );

            // Map component balance changes
            component_balance_changes.extend(
                tx_update
                    .balance_changes
                    .clone()
                    .into_values()
                    .flat_map(|tokens_balances| tokens_balances.into_values()),
            );

            // Map account balance changes
            account_balance_changes.extend(
                tx_update
                    .account_balance_changes
                    .clone()
                    .into_values()
                    .flat_map(|tokens_balances| tokens_balances.into_values()),
            );

            // Map new entrypoints
            for (component_id, entrypoints) in tx_update
                .entrypoints
                .clone()
                .into_iter()
            {
                new_entrypoints
                    .entry(component_id)
                    .or_default()
                    .extend(entrypoints);
            }

            // Map new entrypoint params
            for (entrypoint_id, params) in tx_update
                .clone()
                .entrypoint_params
                .into_iter()
            {
                new_entrypoint_params
                    .entry(entrypoint_id)
                    .or_default()
                    .extend(params);
            }
        }

        // Insert new protocol components
        if !new_protocol_components.is_empty() {
            debug!(
                protocol_components = ?new_protocol_components
                    .iter()
                    .map(|pc| &pc.id)
                    .collect::<Vec<_>>(),
                block_number = changes.block.number,
                "NewProtocolComponents"
            );
            self.state_gateway
                .add_protocol_components(new_protocol_components.as_slice())
                .await?;
        }

        // Insert changed accounts
        if !account_changes.is_empty() {
            self.state_gateway
                .update_contracts(account_changes.as_slice())
                .await?;
        }

        // Insert protocol state changes
        if !state_updates.is_empty() {
            self.state_gateway
                .update_protocol_states(state_updates.as_slice())
                .await?;
        }

        // Insert component balance changes
        if !component_balance_changes.is_empty() {
            self.state_gateway
                .add_component_balances(component_balance_changes.as_slice())
                .await?;
        }

        // Insert account balance changes
        if !account_balance_changes.is_empty() {
            self.state_gateway
                .add_account_balances(account_balance_changes.as_slice())
                .await?;
        }

        // Insert new entrypoints
        if !new_entrypoints.is_empty() {
            self.state_gateway
                .insert_entry_points(&new_entrypoints)
                .await?;
        }

        // Insert new entrypoint params
        if !new_entrypoint_params.is_empty() {
            self.state_gateway
                .insert_entry_point_tracing_params(&new_entrypoint_params)
                .await?;
        }

        // Insert trace results
        if !changes.trace_results.is_empty() {
            self.state_gateway
                .upsert_traced_entry_points(changes.trace_results.as_slice())
                .await?;
        }

        self.save_cursor(new_cursor, changes.block.hash.clone())
            .await?;

        let batch_size = if force_commit { 0 } else { self.db_tx_batch_size };
        self.state_gateway
            .commit_transaction(batch_size)
            .await
    }

    async fn flushed_block_height(&self) -> Option<u64> {
        self.state_gateway
            .flushed_block_height()
    }

    async fn commit_open_transaction(&self) -> Result<(), StorageError> {
        self.state_gateway
            .commit_open_transaction()
            .await
    }

    fn cache_tokens(&self, tokens: &[Token], last_traded: &[(Address, NaiveDateTime)]) {
        self.state_gateway.cache_tokens(tokens);
        self.state_gateway
            .cache_last_traded(&self.chain, last_traded);
    }

    async fn get_protocol_states<'a>(
        &self,
        component_ids: &[&'a str],
    ) -> Result<Vec<ProtocolComponentState>, StorageError> {
        self.state_gateway
            .get_protocol_states(
                &self.chain,
                None,
                Some(self.protocol_system.clone()),
                Some(component_ids),
                false,
                None,
            )
            .await
            .map(|state_data| state_data.entity)
    }

    async fn get_protocol_components<'a>(
        &self,
        component_ids: &[&'a str],
    ) -> Result<Vec<ProtocolComponent>, StorageError> {
        self.state_gateway
            .get_protocol_components(
                &self.chain,
                Some(self.protocol_system.clone()),
                Some(component_ids),
                None,
                None,
            )
            .await
            .map(|component_data| component_data.entity)
    }

    async fn get_contracts(&self, addresses: &[Address]) -> Result<Vec<Account>, StorageError> {
        self.state_gateway
            .get_contracts(&self.chain, &self.protocol_system, Some(addresses), None, true, None)
            .await
            .map(|contract_data| contract_data.entity)
    }

    async fn get_components_balances<'a>(
        &self,
        component_ids: &[&'a str],
    ) -> Result<HashMap<String, HashMap<Bytes, ComponentBalance>>, StorageError> {
        self.state_gateway
            .get_component_balances(&self.chain, &self.protocol_system, Some(component_ids), None)
            .await
    }

    async fn get_account_balances(
        &self,
        accounts: &[Address],
    ) -> Result<HashMap<Address, HashMap<Address, AccountBalance>>, StorageError> {
        self.state_gateway
            .get_account_balances(&self.chain, &self.protocol_system, Some(accounts), None)
            .await
    }

    /// Reads the TVL of this extractor's own components: each protocol keeps its components in
    /// its own instance.
    async fn get_component_tvls<'a>(
        &self,
        component_ids: &[&'a str],
    ) -> Result<HashMap<ComponentId, f64>, StorageError> {
        self.state_gateway
            .get_component_tvls(
                &self.chain,
                Some(self.protocol_system.clone()),
                None,
                Some(component_ids),
                None,
            )
            .await
            .map(|tvls| tvls.entity)
    }
}

#[cfg(test)]
mod test {
    use std::{
        sync::{
            atomic::{AtomicU64, AtomicUsize, Ordering},
            Arc,
        },
        thread::sleep,
    };

    use ::tycho_protobuf::pb::tycho::evm::v1::{
        Attribute, BlockChanges as PbBlockChanges, ChangeType as PbChangeType, EntityChanges,
        ProtocolComponent as PbProtocolComponent, ProtocolType as PbProtocolType,
        TransactionChanges,
    };
    use float_eq::assert_float_eq;
    use futures03::FutureExt;
    use mockall::mock;
    use tycho_common::{models::blockchain::TxWithChanges, traits::TokenOwnerFinding};
    use tycho_storage::postgres::cache::CommittedBlock;

    use super::*;
    use crate::{
        extractor::{factory::earlier_blocks_in_second, MockExtractorExtension},
        pb::sf::substreams::v1::BlockRef,
        testing::{fixtures as pb_fixtures, mock_node::node, MockGateway},
    };

    mock! {
        pub TokenPreProcessor {}

        #[async_trait::async_trait]
        impl TokenPreProcessor for TokenPreProcessor {
            async fn get_tokens(
                &self,
                addresses: Vec<Bytes>,
                token_finder: Arc<dyn TokenOwnerFinding>,
                block: BlockTag,
            ) -> Vec<Token>;
        }
    }

    const EXTRACTOR_NAME: &str = "TestExtractor";
    const TEST_PROTOCOL: &str = "TestProtocol";
    async fn create_extractor_with_writer(
        gw: MockExtractorGateway,
        batch_size: usize,
        chain: Chain,
        writer: WriterStatus,
    ) -> ProtocolExtractor<MockExtractorGateway, MockTokenPreProcessor, MockExtractorExtension>
    {
        create_resuming_extractor(gw, batch_size, chain, writer, ResumeFrom::Database).await
    }

    async fn create_resuming_extractor(
        gw: MockExtractorGateway,
        batch_size: usize,
        chain: Chain,
        writer: WriterStatus,
        resume: ResumeFrom,
    ) -> ProtocolExtractor<MockExtractorGateway, MockTokenPreProcessor, MockExtractorExtension>
    {
        let protocol_types = HashMap::from([("pt_1".to_string(), ProtocolType::default())]);
        let protocol_cache = ProtocolMemoryCache::new(
            chain,
            chrono::Duration::seconds(900),
            Arc::new(MockGateway::new()),
            HashMap::new(),
        );
        let mut preprocessor = MockTokenPreProcessor::new();
        preprocessor
            .expect_get_tokens()
            .returning(|_, _, _| Vec::new());
        ProtocolExtractor::new(
            gw,
            batch_size,
            EXTRACTOR_NAME,
            chain,
            ChainState::default(),
            TEST_PROTOCOL.to_string(),
            protocol_cache,
            protocol_types,
            preprocessor,
            None,
            writer,
            resume,
        )
        .await
        .expect("Failed to create extractor")
    }

    async fn create_extractor_with_chain_and_batch_size(
        gw: MockExtractorGateway,
        batch_size: usize,
        chain: Chain,
    ) -> ProtocolExtractor<MockExtractorGateway, MockTokenPreProcessor, MockExtractorExtension>
    {
        create_extractor_with_writer(gw, batch_size, chain, WriterStatus::leader()).await
    }

    async fn create_extractor_with_batch_size(
        gw: MockExtractorGateway,
        batch_size: usize,
    ) -> ProtocolExtractor<MockExtractorGateway, MockTokenPreProcessor, MockExtractorExtension>
    {
        create_extractor_with_chain_and_batch_size(gw, batch_size, Chain::Ethereum).await
    }

    async fn create_extractor(
        gw: MockExtractorGateway,
    ) -> ProtocolExtractor<MockExtractorGateway, MockTokenPreProcessor, MockExtractorExtension>
    {
        // Default value that flushes the buffer once a single finalized block lands in the buffer.
        // This behavior is consistent with flushing on every finalized block.
        create_extractor_with_batch_size(gw, 1).await
    }

    /// Writer status channels a test drives: the role and the leader's committed blocks.
    struct WriterChannels {
        role: tokio::sync::watch::Sender<Role>,
        heights: tokio::sync::watch::Sender<HashMap<String, CommittedBlock>>,
    }

    impl WriterChannels {
        fn follower() -> (Self, WriterStatus) {
            let (role, role_rx) = tokio::sync::watch::channel(Role::Follower);
            let (heights, heights_rx) = tokio::sync::watch::channel(HashMap::new());
            let (_, confirmed_rx) = tokio::sync::watch::channel(tokio::time::Instant::now());
            (Self { role, heights }, WriterStatus::new(role_rx, heights_rx, confirmed_rx))
        }

        fn leader_committed(&self, height: u64) {
            self.heights
                .send(HashMap::from([(
                    EXTRACTOR_NAME.to_string(),
                    CommittedBlock { number: height, ts: crate::testing::block(height).ts },
                )]))
                .unwrap();
        }

        fn promote(&self) {
            self.role.send(Role::Leader).unwrap();
        }
    }

    /// An empty block `number` whose finalized height trails it by one block.
    fn trailing_block(number: u64) -> BlockChanges {
        BlockChanges::new(
            EXTRACTOR_NAME.to_string(),
            Chain::Ethereum,
            crate::testing::block(number),
            number - 1,
            false,
            vec![],
            vec![],
        )
    }

    async fn process_trailing_blocks(
        extractor: &ProtocolExtractor<
            MockExtractorGateway,
            MockTokenPreProcessor,
            MockExtractorExtension,
        >,
        numbers: std::ops::RangeInclusive<u64>,
    ) -> Option<ExtractorMsg> {
        let mut last = None;
        for number in numbers {
            let msg = trailing_block(number);
            last = extractor
                .process_full_block_message(msg, format!("cursor@{number}"), number - 1)
                .await
                .expect("block should process");
        }
        last
    }

    async fn committing_numbers(
        extractor: &ProtocolExtractor<
            MockExtractorGateway,
            MockTokenPreProcessor,
            MockExtractorExtension,
        >,
    ) -> Vec<u64> {
        extractor
            .reorg_buffer
            .lock()
            .await
            .committing_blocks()
            .iter()
            .map(|block| block.block_update().block.number)
            .collect()
    }

    /// A gateway whose cursor is missing at startup and points at block `takeover_height` when
    /// read again, and that records the number of every block it is asked to commit.
    fn takeover_gateway(
        takeover_height: u64,
    ) -> (MockExtractorGateway, Arc<std::sync::Mutex<Vec<u64>>>) {
        takeover_gateway_at(crate::testing::block(takeover_height))
    }

    /// Like [`takeover_gateway`], with the cursor pointing at `floor`.
    fn takeover_gateway_at(
        floor: Block,
    ) -> (MockExtractorGateway, Arc<std::sync::Mutex<Vec<u64>>>) {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        let cursor_reads = AtomicUsize::new(0);
        let floor_hash = floor.hash.clone();
        gw.expect_get_cursor()
            .returning(move || match cursor_reads.fetch_add(1, Ordering::SeqCst) {
                0 => Err(StorageError::NotFound("ExtractionState".into(), EXTRACTOR_NAME.into())),
                _ => Ok((b"cursor".to_vec(), floor_hash.clone())),
            });
        gw.expect_get_block()
            .returning(move |_| Ok(floor.clone()));
        gw.expect_flushed_block_height()
            .returning(|| None);
        let committed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let committed_clone = committed.clone();
        gw.expect_advance()
            .returning(move |changes, _, _, _| {
                committed_clone
                    .lock()
                    .unwrap()
                    .push(changes.block.number);
                Ok(())
            });
        (gw, committed)
    }

    async fn wait_for_commits(
        extractor: &ProtocolExtractor<
            MockExtractorGateway,
            MockTokenPreProcessor,
            MockExtractorExtension,
        >,
    ) {
        let handle = extractor
            .gateway
            .commit_handle
            .lock()
            .await
            .take();
        if let Some(handle) = handle {
            handle
                .await
                .expect("commit task should not panic")
                .expect("commit should succeed");
        }
    }

    #[test]
    fn test_extractor_behind_the_chain_head_writes_at_backfill_priority() {
        let now: NaiveDateTime = "2026-10-05T12:00:00".parse().unwrap();
        let block_at = |ts: NaiveDateTime| Block { ts, ..Default::default() };
        let priority_at = |ts| write_priority(&block_at(ts), now);

        assert_eq!(priority_at(now - Duration::days(3)), WritePriority::Backfill);
        assert_eq!(
            priority_at(now - BACKFILL_BLOCK_AGE - Duration::seconds(1)),
            WritePriority::Backfill
        );
        assert_eq!(priority_at(now - BACKFILL_BLOCK_AGE), WritePriority::Head);
        assert_eq!(priority_at(now - Duration::seconds(2)), WritePriority::Head);
        assert_eq!(priority_at(now + Duration::seconds(2)), WritePriority::Head, "clock skew");
    }

    /// An empty block `number`, received `age` ago, whose finalized height trails it by one.
    fn trailing_block_aged(number: u64, age: Duration) -> BlockChanges {
        let mut msg = trailing_block(number);
        msg.block.ts = chrono::Utc::now().naive_utc() - age;
        msg
    }

    /// The number and the priority of every block a gateway was asked to commit.
    type CommittedPriorities = Arc<std::sync::Mutex<Vec<(u64, WritePriority)>>>;

    /// A gateway that records the number and the priority of every block it is asked to commit.
    /// Its cursor is missing at startup and points at block `takeover_height` when read again.
    fn priority_gateway(takeover_height: u64) -> (MockExtractorGateway, CommittedPriorities) {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        let cursor_reads = AtomicUsize::new(0);
        gw.expect_get_cursor()
            .returning(move || match cursor_reads.fetch_add(1, Ordering::SeqCst) {
                0 => Err(StorageError::NotFound("ExtractionState".into(), EXTRACTOR_NAME.into())),
                _ => Ok((b"cursor".to_vec(), crate::testing::block(takeover_height).hash)),
            });
        gw.expect_get_block()
            .returning(move |_| Ok(crate::testing::block(takeover_height)));
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_cache_tokens()
            .returning(|_, _| ());
        let committed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let committed_clone = committed.clone();
        gw.expect_advance()
            .returning(move |changes, _, _, priority| {
                committed_clone
                    .lock()
                    .unwrap()
                    .push((changes.block.number, priority));
                Ok(())
            });
        (gw, committed)
    }

    #[tokio::test]
    async fn test_extractor_at_the_chain_head_commits_old_finalized_blocks_at_head_priority() {
        let (gw, committed) = priority_gateway(1);
        let extractor = create_extractor(gw).await;
        let finality_lag = Duration::minutes(18);

        for (number, age) in [(1, finality_lag), (2, finality_lag), (3, Duration::seconds(5))] {
            extractor
                .process_full_block_message(
                    trailing_block_aged(number, age),
                    format!("cursor@{number}"),
                    number - 1,
                )
                .await
                .unwrap();
        }
        wait_for_commits(&extractor).await;

        assert_eq!(*committed.lock().unwrap(), vec![(1, WritePriority::Head)]);
    }

    /// The number of every block a gateway was asked to commit, with whether the commit was
    /// forced, and how many times it flushed its staged writes.
    struct StopCommits {
        advanced: Arc<std::sync::Mutex<Vec<(u64, bool)>>>,
        staged_flushes: Arc<AtomicUsize>,
    }

    /// A gateway that records the blocks it commits and the flushes of its staged writes. Its
    /// cursor is missing at startup and points at block `takeover_height` when read again.
    fn stop_commit_gateway(takeover_height: u64) -> (MockExtractorGateway, StopCommits) {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        let cursor_reads = AtomicUsize::new(0);
        gw.expect_get_cursor()
            .returning(move || match cursor_reads.fetch_add(1, Ordering::SeqCst) {
                0 => Err(StorageError::NotFound("ExtractionState".into(), EXTRACTOR_NAME.into())),
                _ => Ok((b"cursor".to_vec(), crate::testing::block(takeover_height).hash)),
            });
        gw.expect_get_block()
            .returning(move |_| Ok(crate::testing::block(takeover_height)));
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_cache_tokens()
            .returning(|_, _| ());
        let commits = StopCommits {
            advanced: Arc::new(std::sync::Mutex::new(Vec::new())),
            staged_flushes: Arc::new(AtomicUsize::new(0)),
        };
        let advanced = commits.advanced.clone();
        gw.expect_advance()
            .returning(move |changes, _, force_commit, _| {
                advanced
                    .lock()
                    .unwrap()
                    .push((changes.block.number, force_commit));
                Ok(())
            });
        let staged_flushes = commits.staged_flushes.clone();
        gw.expect_commit_open_transaction()
            .returning(move || {
                staged_flushes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            });
        (gw, commits)
    }

    #[tokio::test]
    async fn test_commit_final_blocks_commits_a_partial_batch() {
        let (gw, commits) = stop_commit_gateway(1);
        let extractor = create_extractor_with_batch_size(gw, 10).await;
        process_trailing_blocks(&extractor, 1..=5).await;
        assert!(
            commits
                .advanced
                .lock()
                .unwrap()
                .is_empty(),
            "the batch is not complete yet"
        );

        extractor
            .commit_final_blocks()
            .await
            .expect("final blocks should commit");

        // Block 5 carries final height 4, so blocks 1 to 3 are final and blocks 4 and 5 are not.
        assert_eq!(
            *commits.advanced.lock().unwrap(),
            vec![(1, false), (2, false), (3, true)],
            "the last final block forces the write"
        );
        assert_eq!(
            commits
                .staged_flushes
                .load(Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn test_commit_final_blocks_skips_the_blocks_of_the_former_leader() {
        let (gw, commits) = stop_commit_gateway(2);
        let (channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 10, Chain::Ethereum, writer).await;
        process_trailing_blocks(&extractor, 1..=5).await;
        channels.promote();
        process_trailing_blocks(&extractor, 6..=6).await;

        extractor
            .commit_final_blocks()
            .await
            .expect("final blocks should commit");

        // The former leader committed up to block 2. Block 6 makes blocks 1 to 4 final.
        assert_eq!(*commits.advanced.lock().unwrap(), vec![(3, false), (4, true)]);
    }

    #[tokio::test]
    async fn test_commit_final_blocks_writes_nothing_while_following() {
        let (gw, commits) = stop_commit_gateway(1);
        let (_channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 10, Chain::Ethereum, writer).await;
        process_trailing_blocks(&extractor, 1..=5).await;

        extractor
            .commit_final_blocks()
            .await
            .expect("a follower has nothing to commit");

        assert!(commits
            .advanced
            .lock()
            .unwrap()
            .is_empty());
        assert_eq!(
            commits
                .staged_flushes
                .load(Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn test_commit_final_blocks_writes_nothing_before_the_first_block() {
        let (gw, commits) = stop_commit_gateway(1);
        let extractor = create_extractor_with_batch_size(gw, 10).await;

        extractor
            .commit_final_blocks()
            .await
            .expect("nothing to commit");

        assert!(commits
            .advanced
            .lock()
            .unwrap()
            .is_empty());
        assert_eq!(
            commits
                .staged_flushes
                .load(Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn test_syncing_extractor_commits_at_backfill_priority() {
        let (gw, committed) = priority_gateway(1);
        let extractor = create_extractor(gw).await;
        let age = Duration::days(3);

        for number in 1..=3 {
            extractor
                .process_full_block_message(
                    trailing_block_aged(number, age),
                    format!("cursor@{number}"),
                    number - 1,
                )
                .await
                .unwrap();
        }
        wait_for_commits(&extractor).await;

        assert_eq!(*committed.lock().unwrap(), vec![(1, WritePriority::Backfill)]);
    }

    #[tokio::test]
    async fn test_promoted_follower_at_the_chain_head_takes_over_at_head_priority() {
        let (gw, committed) = priority_gateway(1);
        let (channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 1, Chain::Ethereum, writer).await;
        for number in 1..=4 {
            extractor
                .process_full_block_message(
                    trailing_block_aged(number, Duration::minutes(18)),
                    format!("cursor@{number}"),
                    number - 1,
                )
                .await
                .unwrap();
        }

        channels.promote();
        extractor
            .process_full_block_message(
                trailing_block_aged(5, Duration::seconds(5)),
                "cursor@5".into(),
                4,
            )
            .await
            .unwrap();
        wait_for_commits(&extractor).await;

        let committed = committed.lock().unwrap().clone();
        assert_eq!(
            committed
                .iter()
                .map(|(number, _)| *number)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert!(
            committed
                .iter()
                .all(|(_, priority)| *priority == WritePriority::Head),
            "unexpected priorities: {committed:?}"
        );
    }

    #[tokio::test]
    async fn test_follower_retains_drained_blocks_until_the_leader_commits_them() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .returning(|| Err(StorageError::NotFound("ExtractionState".into(), "x".into())));
        gw.expect_advance().never();
        gw.expect_cache_tokens().never();
        let (channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 1, Chain::Ethereum, writer).await;

        let msg = process_trailing_blocks(&extractor, 1..=4)
            .await
            .unwrap();
        assert_eq!(committing_numbers(&extractor).await, vec![1, 2]);
        assert_eq!(msg.db_committed_block_height, None);

        channels.leader_committed(1);
        let msg = process_trailing_blocks(&extractor, 5..=5)
            .await
            .unwrap();

        assert_eq!(committing_numbers(&extractor).await, vec![2, 3]);
        assert_eq!(msg.db_committed_block_height, Some(1));
    }

    #[tokio::test]
    async fn test_follower_caches_tokens_once_the_leader_commits_their_block() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .returning(|| Err(StorageError::NotFound("ExtractionState".into(), "x".into())));
        gw.expect_advance().never();
        let cached = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cached_clone = cached.clone();
        gw.expect_cache_tokens()
            .returning(move |tokens, _| {
                cached_clone
                    .lock()
                    .unwrap()
                    .extend(tokens.iter().map(|t| t.symbol.clone()))
            });
        let (channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 1, Chain::Ethereum, writer).await;
        let mut first = trailing_block(1);
        let usdc = Bytes::from_str("a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48").unwrap();
        first
            .new_tokens
            .insert(usdc.clone(), Token::new(&usdc, "USDC", 6, 0, &[], Chain::Ethereum, 100));

        extractor
            .process_full_block_message(first, "cursor@1".into(), 0)
            .await
            .unwrap();
        process_trailing_blocks(&extractor, 2..=3).await;
        assert!(cached.lock().unwrap().is_empty(), "tokens must wait for the leader's commit");

        channels.leader_committed(1);
        process_trailing_blocks(&extractor, 4..=4).await;

        assert_eq!(*cached.lock().unwrap(), vec!["USDC".to_string()]);
    }

    /// A drained block whose only transaction changes the balance of each of `tokens`.
    fn drained_block_with_balance_changes(number: u64, tokens: &[&Address]) -> DrainedBlock {
        let mut block = trailing_block(number);
        let tx = tycho_common::models::blockchain::Transaction::new(
            Bytes::from(number).lpad(32, 0),
            block.block.hash.clone(),
            Bytes::zero(20),
            None,
            0,
        );
        let balances = tokens
            .iter()
            .map(|&token| {
                let balance = ComponentBalance::new(
                    token.clone(),
                    Bytes::from(1u8),
                    1.0,
                    tx.hash.clone(),
                    "pool",
                );
                (token.clone(), balance)
            })
            .collect();
        block.txs_with_update = vec![TxWithChanges {
            tx,
            balance_changes: HashMap::from([("pool".to_string(), balances)]),
            ..Default::default()
        }];
        Arc::new(BlockUpdateWithCursor::new(block, format!("cursor@{number}")))
    }

    #[test]
    fn test_last_traded_in_takes_the_newest_block_of_each_token() {
        let usdc = Bytes::from_str("a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48").unwrap();
        let weth = Bytes::from_str("c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2").unwrap();
        let blocks = [
            drained_block_with_balance_changes(1, &[&usdc, &weth]),
            drained_block_with_balance_changes(3, &[&weth]),
            drained_block_with_balance_changes(2, &[&usdc]),
            drained_block_with_balance_changes(4, &[]),
        ];

        let last_traded: HashMap<Address, NaiveDateTime> = last_traded_in(&blocks)
            .into_iter()
            .collect();

        assert_eq!(
            last_traded,
            HashMap::from([
                (usdc, crate::testing::block(2).ts),
                (weth, crate::testing::block(3).ts),
            ])
        );
    }

    #[test]
    fn test_last_traded_in_blocks_without_balance_changes_is_empty() {
        let blocks = [Arc::new(BlockUpdateWithCursor::new(trailing_block(1), "cursor@1".into()))];

        assert!(last_traded_in(&blocks).is_empty());
    }

    #[tokio::test]
    async fn test_promoted_follower_commits_only_blocks_above_the_former_leaders_height() {
        let (gw, committed) = takeover_gateway(2);
        let (channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 1, Chain::Ethereum, writer).await;
        process_trailing_blocks(&extractor, 1..=5).await;
        assert_eq!(committing_numbers(&extractor).await, vec![1, 2, 3]);
        assert!(committed.lock().unwrap().is_empty());

        channels.promote();
        process_trailing_blocks(&extractor, 6..=6).await;
        wait_for_commits(&extractor).await;

        assert_eq!(*committed.lock().unwrap(), vec![3, 4]);
    }

    #[tokio::test]
    async fn test_extractor_promoted_during_its_cursor_read_takes_over_from_the_newer_cursor() {
        let (channels, writer) = WriterChannels::follower();
        let channels = Arc::new(channels);
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        let cursor_reads = AtomicUsize::new(0);
        let promote_on_read = channels.clone();
        gw.expect_get_cursor()
            .returning(move || {
                // The former leader commits blocks 2 and 3 after the first read.
                let height = match cursor_reads.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        promote_on_read.promote();
                        1
                    }
                    _ => 3,
                };
                Ok((b"cursor".to_vec(), crate::testing::block(height).hash))
            });
        gw.expect_get_block().returning(|hash| {
            (1..=3)
                .map(crate::testing::block)
                .find(|block| block.hash == hash)
                .ok_or_else(|| StorageError::NotFound("Block".into(), hash.to_string()))
        });
        gw.expect_flushed_block_height()
            .returning(|| None);
        let committed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let committed_clone = committed.clone();
        gw.expect_advance()
            .returning(move |changes, _, _, _| {
                committed_clone
                    .lock()
                    .unwrap()
                    .push(changes.block.number);
                Ok(())
            });
        let extractor = create_extractor_with_writer(gw, 1, Chain::Ethereum, writer).await;

        process_trailing_blocks(&extractor, 2..=6).await;
        wait_for_commits(&extractor).await;

        assert_eq!(*committed.lock().unwrap(), vec![4]);
    }

    #[tokio::test]
    async fn test_extractor_resumes_from_the_snapshot_cursor_without_reading_the_database() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        gw.expect_get_cursor().never();
        gw.expect_get_block().never();
        let resume = ResumeFrom::Snapshot {
            role: Role::Leader,
            cursor: Some(ExtractorCursor {
                cursor: b"snapshot".to_vec(),
                block: crate::testing::block(5),
            }),
        };

        let extractor =
            create_resuming_extractor(gw, 1, Chain::Ethereum, WriterStatus::leader(), resume).await;

        assert_eq!(extractor.get_cursor().await, "snapshot");
        assert_eq!(
            extractor
                .get_last_processed_block()
                .await,
            Some(crate::testing::block(5))
        );
    }

    #[tokio::test]
    async fn test_extractor_without_a_snapshot_cursor_starts_from_the_beginning() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        gw.expect_get_cursor().never();
        let resume = ResumeFrom::Snapshot { role: Role::Leader, cursor: None };

        let extractor =
            create_resuming_extractor(gw, 1, Chain::Ethereum, WriterStatus::leader(), resume).await;

        assert_eq!(extractor.get_cursor().await, "");
        assert_eq!(
            extractor
                .get_last_processed_block()
                .await,
            None
        );
    }

    /// The snapshot was read while the process was a follower, and the process became the leader
    /// before the build. The extractor follows from the snapshot cursor and takes over from the
    /// newer database cursor on its first block, so it does not commit the former leader's blocks
    /// a second time.
    #[tokio::test]
    async fn test_extractor_read_as_a_follower_in_the_snapshot_takes_over_from_the_database_cursor()
    {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .returning(|| Ok((b"cursor".to_vec(), crate::testing::block(3).hash)));
        gw.expect_get_block()
            .returning(|_| Ok(crate::testing::block(3)));
        gw.expect_flushed_block_height()
            .returning(|| None);
        let committed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let committed_clone = committed.clone();
        gw.expect_advance()
            .returning(move |changes, _, _, _| {
                committed_clone
                    .lock()
                    .unwrap()
                    .push(changes.block.number);
                Ok(())
            });
        let resume = ResumeFrom::Snapshot {
            role: Role::Follower,
            cursor: Some(ExtractorCursor {
                cursor: b"snapshot".to_vec(),
                block: crate::testing::block(1),
            }),
        };
        let extractor =
            create_resuming_extractor(gw, 1, Chain::Ethereum, WriterStatus::leader(), resume).await;

        process_trailing_blocks(&extractor, 2..=6).await;
        wait_for_commits(&extractor).await;

        assert_eq!(*committed.lock().unwrap(), vec![4]);
    }

    #[tokio::test]
    async fn test_promoted_follower_with_a_dci_plugin_restarts_instead_of_taking_over() {
        let mut gw = following_gateway();
        gw.expect_get_block().never();
        let mut dci_plugin = MockExtractorExtension::new();
        dci_plugin
            .expect_cache_size()
            .returning(|| 0);
        dci_plugin
            .expect_emit_cache_metrics()
            .returning(|_, _| ());
        let (channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 1, Chain::Ethereum, writer)
            .await
            .with_dci_plugin(dci_plugin);
        process_trailing_blocks(&extractor, 1..=4).await;
        let retained = committing_numbers(&extractor).await;

        channels.promote();
        let result = extractor
            .process_full_block_message(trailing_block(5), "cursor@5".into(), 4)
            .await;

        assert!(
            matches!(result, Err(ExtractionError::RestartToTakeOver(ref name)) if name == EXTRACTOR_NAME),
            "unexpected result: {result:?}"
        );
        assert_eq!(committing_numbers(&extractor).await, retained);
    }

    fn following_gateway() -> MockExtractorGateway {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .returning(|| Err(StorageError::NotFound("ExtractionState".into(), "x".into())));
        gw.expect_advance().never();
        gw.expect_cache_tokens()
            .returning(|_, _| ());
        gw
    }

    async fn has_capacity_within(
        extractor: &ProtocolExtractor<
            MockExtractorGateway,
            MockTokenPreProcessor,
            MockExtractorExtension,
        >,
        timeout: std::time::Duration,
    ) -> bool {
        tokio::time::timeout(timeout, extractor.wait_for_capacity())
            .await
            .is_ok()
    }

    /// Processes empty blocks `numbers`, each `interval` of chain time after the previous one,
    /// with finality trailing by one block. A following extractor then retains every block except
    /// the last two.
    async fn process_blocks_every(
        extractor: &ProtocolExtractor<
            MockExtractorGateway,
            MockTokenPreProcessor,
            MockExtractorExtension,
        >,
        numbers: std::ops::RangeInclusive<u64>,
        interval: Duration,
    ) {
        let start = crate::testing::block(1).ts;
        for number in numbers {
            let mut msg = trailing_block(number);
            msg.block.ts = start + interval * i32::try_from(number - 1).unwrap();
            extractor
                .process_full_block_message(msg, format!("cursor@{number}"), number - 1)
                .await
                .expect("block should process");
        }
    }

    async fn following_extractor() -> (
        WriterChannels,
        ProtocolExtractor<MockExtractorGateway, MockTokenPreProcessor, MockExtractorExtension>,
    ) {
        let (channels, writer) = WriterChannels::follower();
        let extractor =
            create_extractor_with_writer(following_gateway(), 1, Chain::Ethereum, writer).await;
        (channels, extractor)
    }

    const SHORT_WAIT: std::time::Duration = std::time::Duration::from_millis(50);
    /// Longer than two capacity polls.
    const LONG_WAIT: std::time::Duration = std::time::Duration::from_millis(1_200);

    #[tokio::test]
    async fn test_follower_without_retained_blocks_takes_blocks() {
        let (_channels, extractor) = following_extractor().await;
        process_blocks_every(&extractor, 1..=2, Duration::hours(1)).await;
        assert!(committing_numbers(&extractor)
            .await
            .is_empty());

        assert!(has_capacity_within(&extractor, SHORT_WAIT).await);
    }

    #[tokio::test]
    async fn test_follower_retaining_many_blocks_of_a_short_span_takes_blocks() {
        let (_channels, extractor) = following_extractor().await;

        process_blocks_every(&extractor, 1..=2_002, Duration::milliseconds(100)).await;

        assert_eq!(
            committing_numbers(&extractor)
                .await
                .len(),
            2_000
        );
        assert!(has_capacity_within(&extractor, SHORT_WAIT).await);
    }

    #[tokio::test]
    async fn test_follower_retaining_just_below_the_span_takes_blocks() {
        let (_channels, extractor) = following_extractor().await;

        process_blocks_every(&extractor, 1..=4, FOLLOWER_RETENTION_SPAN - Duration::seconds(1))
            .await;

        assert_eq!(committing_numbers(&extractor).await, vec![1, 2]);
        assert!(has_capacity_within(&extractor, SHORT_WAIT).await);
    }

    #[tokio::test]
    async fn test_follower_at_the_retention_span_waits_for_the_leader() {
        let (channels, extractor) = following_extractor().await;
        process_blocks_every(&extractor, 1..=6, FOLLOWER_RETENTION_SPAN / 3).await;
        assert_eq!(committing_numbers(&extractor).await, vec![1, 2, 3, 4]);

        assert!(
            !has_capacity_within(&extractor, LONG_WAIT).await,
            "retained blocks spanning exactly the limit must pause the follower"
        );

        channels.leader_committed(1);
        assert!(
            has_capacity_within(&extractor, LONG_WAIT).await,
            "the leader's commit must release the follower"
        );
        assert_eq!(committing_numbers(&extractor).await, vec![2, 3, 4]);
    }

    #[tokio::test]
    async fn test_follower_at_the_retention_span_continues_once_promoted() {
        let (channels, extractor) = following_extractor().await;
        process_blocks_every(&extractor, 1..=4, FOLLOWER_RETENTION_SPAN).await;
        assert!(!has_capacity_within(&extractor, SHORT_WAIT).await);

        channels.promote();

        assert!(has_capacity_within(&extractor, LONG_WAIT).await);
    }

    #[tokio::test]
    async fn test_leader_never_waits_for_capacity() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .returning(|| Err(StorageError::NotFound("ExtractionState".into(), "x".into())));
        let extractor = create_extractor(gw).await;

        assert!(has_capacity_within(&extractor, std::time::Duration::from_millis(50)).await);
    }

    #[tokio::test]
    async fn test_takeover_fails_when_retained_blocks_do_not_continue_the_database() {
        let (gw, committed) = takeover_gateway(1);
        let (channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 1, Chain::Ethereum, writer).await;
        process_trailing_blocks(&extractor, 1..=5).await;
        // Drop block 2, so the database ends at block 1 and the retained blocks start at 3.
        extractor
            .reorg_buffer
            .lock()
            .await
            .release_committed(2);

        channels.promote();
        let result = extractor
            .process_full_block_message(trailing_block(6), "cursor@6".into(), 5)
            .await;

        assert!(
            matches!(result, Err(ExtractionError::ReorgBufferError(ref msg)) if msg.contains("start at 3")),
            "unexpected takeover result: {result:?}"
        );
        assert!(committed.lock().unwrap().is_empty(), "nothing may be written over a gap");
    }

    #[tokio::test]
    async fn test_takeover_fails_when_retained_blocks_fork_from_the_database() {
        let mut floor = crate::testing::block(2);
        floor.hash = Bytes::from(0xdead_u64).lpad(32, 0);
        let (gw, committed) = takeover_gateway_at(floor);
        let (channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 1, Chain::Ethereum, writer).await;
        process_trailing_blocks(&extractor, 1..=5).await;

        channels.promote();
        let result = extractor
            .process_full_block_message(trailing_block(6), "cursor@6".into(), 5)
            .await;

        assert!(
            matches!(result, Err(ExtractionError::ReorgBufferError(ref msg)) if msg.contains("Cannot take over") && msg.contains("parent hash")),
            "unexpected takeover result: {result:?}"
        );
        assert!(committed.lock().unwrap().is_empty(), "nothing may be written onto another fork");
    }

    #[tokio::test]
    async fn test_promoted_lagging_follower_drops_blocks_the_former_leader_committed() {
        let (gw, committed) = takeover_gateway(5);
        let (channels, writer) = WriterChannels::follower();
        let extractor = create_extractor_with_writer(gw, 1, Chain::Ethereum, writer).await;
        process_trailing_blocks(&extractor, 1..=3).await;

        channels.promote();
        let msg = process_trailing_blocks(&extractor, 4..=4)
            .await
            .unwrap();
        assert_eq!(
            msg.db_committed_block_height,
            Some(3),
            "the reported commit never exceeds the message's finality"
        );
        process_trailing_blocks(&extractor, 5..=8).await;
        wait_for_commits(&extractor).await;

        assert_eq!(*committed.lock().unwrap(), vec![6]);
        assert_eq!(committing_numbers(&extractor).await, vec![6]);
    }

    #[tokio::test]
    async fn test_get_cursor() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));

        let extractor = create_extractor(gw).await;
        let res = extractor.get_cursor().await;

        assert_eq!(res, "cursor");
    }

    struct LogBuffer(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture_logs() -> (tracing::subscriber::DefaultGuard, Arc<std::sync::Mutex<Vec<u8>>>) {
        let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || LogBuffer(writer.clone()))
            .with_ansi(false)
            .finish();
        (tracing::subscriber::set_default(subscriber), logs)
    }

    async fn extractor_with_estimate(
        estimate: u64,
    ) -> ProtocolExtractor<MockExtractorGateway, MockTokenPreProcessor, MockExtractorExtension>
    {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        let mut extractor = create_extractor(gw).await;
        extractor.chain_state = ChainState::new(chrono::Local::now().naive_utc(), estimate, 1);
        extractor
    }

    async fn sync_progress_logs(block_number: u64, last_report_block_number: u64) -> String {
        let extractor = extractor_with_estimate(100).await;
        let (_guard, logs) = capture_logs();
        let block = Block { number: block_number, ..Default::default() };

        extractor
            .report_sync_progress(&block, last_report_block_number, 60)
            .await;

        let logs = logs.lock().unwrap().clone();
        String::from_utf8(logs).unwrap()
    }

    #[tokio::test]
    async fn sync_progress_above_the_estimate_does_not_wrap() {
        let logs = sync_progress_logs(200, 150).await;

        assert!(!logs.contains("Failed to convert"), "{logs}");
        assert!(logs.contains("00h00m"), "{logs}");
    }

    #[tokio::test]
    async fn sync_progress_at_the_estimate_logs_zero_remaining() {
        let logs = sync_progress_logs(100, 50).await;

        assert!(!logs.contains("Failed to convert"), "{logs}");
        assert!(logs.contains("00h00m"), "{logs}");
    }

    #[tokio::test]
    async fn sync_progress_below_the_last_report_does_not_wrap() {
        let logs = sync_progress_logs(90, 95).await;

        assert!(logs.contains("blocks_processed=0"), "{logs}");
    }

    /// Starts a new extractor at block `first` the way the factory does, with a node that serves
    /// `seconds` as (number, second) pairs, then sends it the blocks from `first` to `last`.
    async fn run_new_extractor(
        seconds: &[(u64, i64)],
        first: u64,
        last: u64,
    ) -> Vec<NaiveDateTime> {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .returning(|| Err(StorageError::NotFound("ExtractionState".into(), "test".into())));
        gw.expect_flushed_block_height()
            .returning(|| None);
        let extractor = create_extractor(gw).await;
        let second_of = |number: u64| {
            seconds
                .iter()
                .find(|(n, _)| *n == number)
                .map(|(_, second)| *second)
                .unwrap()
        };

        // The factory sets the block before `first` in its second as the last processed block.
        let (_server, rpc) = node(seconds).await;
        let blocks = earlier_blocks_in_second(&rpc, Chain::Ethereum, first)
            .await
            .unwrap();
        let (_first, earlier) = blocks.split_last().unwrap();
        if let Some(before) = earlier.last() {
            extractor
                .set_block_before_start(before.clone())
                .await;
        }

        let mut stamps = Vec::new();
        for number in first..=last {
            extractor
                .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                    &tycho_pb::BlockChanges {
                        block: Some(tycho_pb::Block {
                            number,
                            hash: Bytes::from(number).lpad(32, 0).to_vec(),
                            parent_hash: Bytes::from(number - 1)
                                .lpad(32, 0)
                                .to_vec(),
                            ts: u64::try_from(second_of(number)).unwrap(),
                        }),
                        ..Default::default()
                    },
                    Some(&format!("cursor@{number}")),
                    Some(1),
                ))
                .await
                .unwrap();
            stamps.push(
                extractor
                    .get_last_processed_block()
                    .await
                    .unwrap()
                    .ts,
            );
        }
        stamps
    }

    #[tokio::test]
    async fn test_extractors_starting_at_different_blocks_stamp_the_same() {
        // Blocks 8, 9 and 10 share one second; block 7 is in the second before.
        const SECOND: i64 = 1_700_000_000;
        let node = [(7, SECOND - 1), (8, SECOND), (9, SECOND), (10, SECOND)];
        let at = |micros| {
            chrono::DateTime::from_timestamp(SECOND, 0)
                .unwrap()
                .naive_utc() +
                Duration::microseconds(micros)
        };

        let from_10 = run_new_extractor(&node, 10, 10).await;
        let from_8 = run_new_extractor(&node, 8, 10).await;

        assert_eq!(from_10, vec![at(2)]);
        assert_eq!(from_8, vec![at(0), at(1), at(2)]);
    }

    #[tokio::test]
    async fn test_handle_tick_scoped_data() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_advance()
            .times(1)
            .returning(|_, _, _, _| Ok(()));
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));

        let extractor = create_extractor(gw).await;

        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some(format!("cursor@{}", 1).as_str()),
                Some(1),
            ))
            .await
            .map(|o| o.map(|_| ()))
            .unwrap()
            .unwrap();

        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(2)),
                    ..Default::default()
                },
                Some(format!("cursor@{}", 2).as_str()),
                Some(2),
            ))
            .await
            .map(|o| o.map(|_| ()))
            .unwrap()
            .unwrap();

        assert_eq!(extractor.get_cursor().await, "cursor@2");
    }

    /// A transaction that creates the component `id` when `create` is set, and sets its state.
    fn pb_component_changes(id: &str, create: bool) -> tycho_pb::TransactionChanges {
        let creation = tycho_pb::ProtocolComponent {
            id: id.to_string(),
            tokens: vec![],
            contracts: vec![],
            static_att: vec![],
            change: tycho_pb::ChangeType::Creation.into(),
            protocol_type: Some(tycho_pb::ProtocolType {
                name: "pt_1".to_string(),
                financial_type: 0,
                attribute_schema: vec![],
                implementation_type: 0,
            }),
        };
        tycho_pb::TransactionChanges {
            tx: Some(pb_fixtures::pb_transactions(1, 1)),
            component_changes: create
                .then_some(creation)
                .into_iter()
                .collect(),
            entity_changes: vec![tycho_pb::EntityChanges {
                component_id: id.to_string(),
                attributes: vec![tycho_pb::Attribute {
                    name: "reserve".to_string(),
                    value: vec![1],
                    change: tycho_pb::ChangeType::Update.into(),
                }],
            }],
            ..Default::default()
        }
    }

    #[test]
    fn test_component_of_another_protocol_is_skipped_in_every_block() {
        let recorder = metrics_util::debugging::DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        metrics::with_local_recorder(&recorder, || {
            rt.block_on(async {
                let (gw, _) = stop_commit_gateway(1);
                let extractor = create_extractor_with_batch_size(gw, 10).await;
                extractor
                    .protocol_cache
                    .add_components([ProtocolComponent {
                        id: "0xPool".to_string(),
                        protocol_system: "other_protocol".to_string(),
                        ..Default::default()
                    }])
                    .await
                    .unwrap();

                // Block 1 creates both pools, block 2 only changes them.
                for (number, create) in [(1, true), (2, false)] {
                    let block = tycho_pb::BlockChanges {
                        block: Some(pb_fixtures::pb_blocks(number)),
                        changes: vec![
                            pb_component_changes("0xpool", create),
                            pb_component_changes("0xown", create),
                        ],
                        ..Default::default()
                    };
                    let message = extractor
                        .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                            &block,
                            Some("cursor"),
                            Some(number),
                        ))
                        .await
                        .unwrap()
                        .unwrap();

                    let created: Vec<_> = message
                        .new_protocol_components
                        .keys()
                        .collect();
                    let expected: &[&str] = if create { &["0xown"] } else { &[] };
                    assert_eq!(created, expected, "block {number}");
                    let changed: Vec<_> = message.state_deltas.keys().collect();
                    assert_eq!(changed, ["0xown"], "block {number}");
                }
            });
        });

        let skipped: Vec<_> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|(key, ..)| key.key().name() == "extractor_skipped_components_total")
            .map(|(_, _, _, value)| value)
            .collect();
        // Each skipped creation counts once; later changes of the pool do not.
        assert_eq!(skipped, [metrics_util::debugging::DebugValue::Counter(1)]);
    }

    #[rstest::rstest]
    #[case::created_first_in_the_reverted_block(false)]
    #[case::stored_before(true)]
    #[tokio::test]
    async fn test_revert_gives_an_id_back_unless_it_is_stored(#[case] stored: bool) {
        let (mut gw, _) = stop_commit_gateway(1);
        gw.expect_get_protocol_states()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_protocol_components()
            .returning(move |ids| {
                Ok(ids
                    .iter()
                    .filter(|_| stored)
                    .map(|id| ProtocolComponent { id: id.to_string(), ..Default::default() })
                    .collect())
            });
        gw.expect_get_contracts()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_components_balances()
            .returning(|_| Ok(HashMap::new()));
        gw.expect_get_account_balances()
            .returning(|_| Ok(HashMap::new()));
        let extractor = create_extractor_with_batch_size(gw, 10).await;
        for (number, changes) in [(1, vec![]), (2, vec![pb_component_changes("0xpool", true)])] {
            let block = tycho_pb::BlockChanges {
                block: Some(pb_fixtures::pb_blocks(number)),
                changes,
                ..Default::default()
            };
            extractor
                .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                    &block,
                    Some("cursor"),
                    Some(1),
                ))
                .await
                .unwrap();
        }
        let ids = HashSet::from(["0xpool"]);
        let claim = || {
            extractor
                .protocol_cache
                .claim_components("other_protocol", &ids, vec![])
        };

        let before = claim().await;
        extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef { id: format!("0x{:0>64x}", 1_u64), number: 1 }),
                last_valid_cursor: "cursor@1".into(),
            })
            .await
            .unwrap();
        let after = claim().await;

        assert_eq!(before.len(), 1);
        assert_eq!(after.is_empty(), !stored, "{after:?}");
    }

    #[tokio::test]
    async fn test_token_of_a_skipped_creation_is_stored_with_its_owner_analyzed() {
        let (gw, _) = stop_commit_gateway(1);
        let mut extractor = create_extractor_with_batch_size(gw, 10).await;
        // A 32-byte balance and 20-byte addresses, as the messages carry them.
        let (token, owner) = (Bytes::from(1u64).lpad(20, 0), Bytes::from(2u64).lpad(20, 0));
        let balance = Bytes::from(5u64).lpad(32, 0);
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut preprocessor = MockTokenPreProcessor::new();
        preprocessor
            .expect_get_tokens()
            .returning({
                let requests = requests.clone();
                move |addresses, owners, _| {
                    let mut tokens = Vec::new();
                    for address in addresses {
                        let found = futures03::executor::block_on(
                            owners.find_owner(address.clone(), Bytes::from(1u64).lpad(32, 0)),
                        )
                        .unwrap();
                        requests
                            .lock()
                            .unwrap()
                            .push((address.clone(), found));
                        tokens.push(Token::new(&address, "T", 18, 0, &[], Chain::Ethereum, 100));
                    }
                    tokens
                }
            });
        extractor.token_pre_processor = preprocessor;
        extractor
            .protocol_cache
            .add_components([ProtocolComponent {
                id: "0xpool".to_string(),
                protocol_system: "other_protocol".to_string(),
                ..Default::default()
            }])
            .await
            .unwrap();
        let mut changes = pb_component_changes("0xpool", true);
        changes.component_changes[0].tokens = vec![token.to_vec()];
        changes.entity_changes[0]
            .attributes
            .push(tycho_pb::Attribute {
                name: "balance_owner".to_string(),
                value: owner.to_vec(),
                change: tycho_pb::ChangeType::Creation.into(),
            });
        changes.balance_changes = vec![tycho_pb::BalanceChange {
            token: token.to_vec(),
            balance: balance.to_vec(),
            component_id: b"0xpool".to_vec(),
        }];

        let message = extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    changes: vec![changes],
                    ..Default::default()
                },
                Some("cursor"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();

        assert!(message
            .new_protocol_components
            .is_empty());
        assert!(message.component_balances.is_empty());
        assert_eq!(
            message
                .new_tokens
                .keys()
                .collect::<Vec<_>>(),
            [&token]
        );
        // Without the owner the analysis would give the token a bad quality.
        assert_eq!(*requests.lock().unwrap(), [(token, Some((owner, balance)))]);
    }

    #[test]
    fn test_remove_components_drops_balances_and_entry_points_of_the_skipped_ones() {
        let params = || {
            TracingParams::RPCTracer(tycho_common::models::blockchain::RPCTracerParams::new(
                None,
                Bytes::from("0x01"),
            ))
        };
        let entry_point = |id: &str| {
            HashSet::from([EntryPoint::new(id.to_string(), Bytes::from("0x02"), "f()".to_string())])
        };
        let both = |id: &str| id.to_string();
        let mut tx = TxWithChanges {
            balance_changes: HashMap::from([
                (both("skipped"), HashMap::new()),
                (both("kept"), HashMap::new()),
            ]),
            entrypoints: HashMap::from([
                (both("skipped"), entry_point("only_skipped")),
                (both("kept"), entry_point("shared")),
            ]),
            entrypoint_params: HashMap::from([
                (both("only_skipped"), HashSet::from([(params(), both("skipped"))])),
                (
                    both("shared"),
                    HashSet::from([(params(), both("skipped")), (params(), both("kept"))]),
                ),
            ]),
            ..Default::default()
        };

        remove_components(&mut tx, &HashMap::from([(both("skipped"), both("other"))]));

        assert_eq!(
            tx.balance_changes
                .keys()
                .collect::<Vec<_>>(),
            ["kept"]
        );
        assert_eq!(
            tx.entrypoints
                .keys()
                .collect::<Vec<_>>(),
            ["kept"]
        );
        assert_eq!(
            tx.entrypoint_params,
            HashMap::from([(both("shared"), HashSet::from([(params(), both("kept"))]))])
        );
    }

    #[tokio::test]
    async fn test_handle_tick_scoped_respects_batch_async_commit() {
        let mut gw = MockExtractorGateway::new();

        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));

        // Use blocking channels as mock does not support async
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let call_count = Arc::new(AtomicUsize::new(0));
        let call_count_clone = call_count.clone();
        gw.expect_advance()
            .times(4)
            .returning(move |_, _, _, _| {
                rx.recv().unwrap();
                call_count_clone.fetch_add(1, Ordering::SeqCst);
                Ok(())
            });
        gw.expect_flushed_block_height()
            .returning(|| None);

        let commit_batch_size = 2;
        let extractor = create_extractor_with_batch_size(gw, commit_batch_size).await;

        let scoped = |n: u64, fin: u64| {
            pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(n)),
                    ..Default::default()
                },
                Some(&format!("cursor@{n}")),
                Some(fin),
            )
        };
        let commit_task_is_running = async |ex: &ProtocolExtractor<_, _, _>| -> bool {
            let guard = ex.gateway.commit_handle.lock().await;
            guard
                .as_ref()
                .is_some_and(|h| !h.is_finished())
        };
        let commit_task_is_none = async |ex: &ProtocolExtractor<_, _, _>| -> bool {
            ex.gateway
                .commit_handle
                .lock()
                .await
                .is_none()
        };
        let count_before = async |ex: &ProtocolExtractor<_, _, _>, n: u64| -> usize {
            let g = ex.reorg_buffer.lock().await;
            g.count_blocks_before(n)
        };

        // #1 — no database commit yet (counted 0 out of 2 needed to trigger commit)
        extractor
            .handle_tick_scoped_data(scoped(1, 1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call_count.load(Ordering::SeqCst), 0);
        assert!(commit_task_is_none(&extractor).await);
        assert_eq!(count_before(&extractor, 1).await, 0);

        // #2 — no database commit yet (counted 1 out of 2 needed to trigger commit)
        extractor
            .handle_tick_scoped_data(scoped(2, 2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call_count.load(Ordering::SeqCst), 0);
        assert!(commit_task_is_none(&extractor).await);
        assert_eq!(count_before(&extractor, 2).await, 1);

        // #3 — reaches batch size → kicks off first async commit task (which is blocked by channel)
        extractor
            .handle_tick_scoped_data(scoped(3, 3))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call_count.load(Ordering::SeqCst), 0);
        assert!(commit_task_is_running(&extractor).await);
        assert_eq!(count_before(&extractor, 3).await, 0);

        // #4 — no database commit yet (counted 1 out of 2)
        // new tick processing should still succeed despite the commit task being blocked
        extractor
            .handle_tick_scoped_data(scoped(4, 4))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call_count.load(Ordering::SeqCst), 0);
        assert!(commit_task_is_running(&extractor).await);
        assert_eq!(count_before(&extractor, 4).await, 1);

        // #5 — should trigger second commit task, however as the first one is still blocked,
        // this tick processing should also be blocked until the first commit task is done
        let mut fifth_tick_future = extractor.handle_tick_scoped_data(scoped(5, 5));

        // Sleep for a short while to ensure the fifth call processing is blocked
        sleep(std::time::Duration::from_millis(100));

        // Confirm the fifth call is *pending* (blocked on the first commit still running)
        assert!(
            fifth_tick_future
                .as_mut()
                .now_or_never()
                .is_none(),
            "should be pending"
        );
        assert_eq!(call_count.load(Ordering::SeqCst), 0);

        // ---- Unblock first commit (allow it to finish) ----
        tx.send(true).unwrap();
        tx.send(true).unwrap();

        // The fifth call (which also triggers a commit) can now complete
        fifth_tick_future
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call_count.load(Ordering::SeqCst), 2, "first commit should be counted");

        // A second commit task should be running now async, still blocked
        assert!(commit_task_is_running(&extractor).await);

        // ---- Unblock second commit and wait for its task handle ----
        tx.send(true).unwrap();
        tx.send(true).unwrap();

        // Await for the commit task to finish
        let handle = {
            let mut g = extractor
                .gateway
                .commit_handle
                .lock()
                .await;
            g.take()
        }
        .expect("expected a running commit task");
        handle.await.unwrap().unwrap();

        assert_eq!(call_count.load(Ordering::SeqCst), 4, "second commit should be counted");
    }

    /// Syncs blocks 1-3 with batch size 2, so block 3 drains blocks 1 and 2 into a commit task.
    /// The gateway flushes the writes of blocks up to `flush_through` only. Returns the
    /// `db_committed_block_height` that block 4 reports after the commit task finished.
    async fn db_committed_after_drain(flush_through: u64) -> Option<u64> {
        let flushed = Arc::new(AtomicU64::new(0));
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        let flushed_writer = flushed.clone();
        gw.expect_advance()
            .times(2)
            .returning(move |changes, _, _, _| {
                if changes.block.number <= flush_through {
                    flushed_writer.fetch_max(changes.block.number, Ordering::SeqCst);
                }
                Ok(())
            });
        let flushed_reader = flushed.clone();
        gw.expect_flushed_block_height()
            .returning(move || {
                let height = flushed_reader.load(Ordering::SeqCst);
                (height > 0).then_some(height)
            });
        let extractor = create_extractor_with_batch_size(gw, 2).await;
        let scoped = |n: u64| {
            pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(n)),
                    ..Default::default()
                },
                Some(&format!("cursor@{n}")),
                Some(n),
            )
        };

        for n in 1..=3 {
            extractor
                .handle_tick_scoped_data(scoped(n))
                .await
                .unwrap()
                .unwrap();
        }
        let commit_task = extractor
            .gateway
            .commit_handle
            .lock()
            .await
            .take()
            .expect("block 3 must start a commit task");
        commit_task.await.unwrap().unwrap();

        extractor
            .handle_tick_scoped_data(scoped(4))
            .await
            .unwrap()
            .unwrap()
            .db_committed_block_height
    }

    #[tokio::test]
    async fn test_unflushed_drained_blocks_are_not_reported_as_committed() {
        assert_eq!(
            db_committed_after_drain(0).await,
            Some(0),
            "before the first flush, the stored cursor block is the committed height"
        );
    }

    #[tokio::test]
    async fn test_flushed_height_is_reported_as_committed() {
        assert_eq!(db_committed_after_drain(1).await, Some(1));
    }

    #[tokio::test]
    async fn test_handle_tick_scoped_data_unknown_message_type() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));

        let extractor = create_extractor(gw).await;

        // Construct a BlockScopedData with an unknown type_url
        let data = {
            use crate::pb::sf::substreams::{rpc::v2::*, v1::Clock};
            BlockScopedData {
                output: Some(MapModuleOutput {
                    name: "map_changes".to_owned(),
                    map_output: Some(prost_types::Any {
                        type_url: "tycho.evm.v1.UnknownType".to_owned(),
                        value: vec![],
                    }),
                    debug_info: None,
                }),
                clock: Some(Clock {
                    id: "0x0000000000000000000000000000000000000000000000000000000000000000"
                        .to_owned(),
                    number: 1,
                    timestamp: Some(prost_types::Timestamp { seconds: 1000, nanos: 0 }),
                }),
                cursor: "cursor@1".to_owned(),
                final_block_height: 1,
                debug_map_outputs: vec![],
                debug_store_outputs: vec![],
                attestation: "test".to_owned(),
                is_partial: false,
                partial_index: None,
                is_last_partial: None,
            }
        };

        let result = extractor
            .handle_tick_scoped_data(data)
            .await;
        assert!(
            matches!(result, Err(ExtractionError::DecodeError(msg)) if msg.contains("Unknown message type"))
        );
    }

    #[tokio::test]
    async fn test_handle_tick_scoped_data_skip() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_advance()
            .times(0)
            .returning(|_, _, _, _| Ok(()));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));

        let extractor = create_extractor(gw).await;

        let inp = pb_fixtures::pb_block_scoped_data(&(), None, None);
        let res = extractor
            .handle_tick_scoped_data(inp)
            .await;

        match res {
            Ok(Some(_)) => panic!("Expected Ok(None) but got Ok(Some(..))"),
            Ok(None) => (), // This is the expected case
            Err(e) => panic!("Expected Ok(None) but got Err({e:?})"),
        }
        assert_eq!(extractor.get_cursor().await, "cursor@420");
    }

    #[tokio::test]
    async fn test_handle_tick_scoped_data_same_ts() {
        // This test is to ensure that the extractor can handle multiple blocks with the same
        // timestamp
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_advance()
            .times(1)
            .returning(|_, _, _, _| Ok(()));
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));

        let extractor = create_extractor(gw).await;

        let block_1 = pb_fixtures::pb_blocks(1);
        let mut block_2 = pb_fixtures::pb_blocks(2);
        let mut block_3 = pb_fixtures::pb_blocks(3);
        let block_1_ts = block_1.ts;

        block_2.ts = block_1_ts;
        block_3.ts = block_1_ts;

        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges { block: Some(block_1), ..Default::default() },
                Some(format!("cursor@{}", 1).as_str()),
                Some(1),
            ))
            .await
            .map(|o| o.map(|_| ()))
            .unwrap()
            .unwrap();

        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges { block: Some(block_2), ..Default::default() },
                Some(format!("cursor@{}", 2).as_str()),
                Some(2),
            ))
            .await
            .map(|o| o.map(|_| ()))
            .unwrap()
            .unwrap();

        assert_eq!(extractor.get_cursor().await, "cursor@2");
        assert_eq!(
            extractor
                .get_last_processed_block()
                .await
                .unwrap()
                .ts
                .and_utc()
                .timestamp_subsec_micros(),
            1
        );

        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges { block: Some(block_3), ..Default::default() },
                Some(format!("cursor@{}", 3).as_str()),
                Some(2),
            ))
            .await
            .map(|o| o.map(|_| ()))
            .unwrap()
            .unwrap();

        assert_eq!(extractor.get_cursor().await, "cursor@3");
        assert_eq!(
            extractor
                .get_last_processed_block()
                .await
                .unwrap()
                .ts
                .and_utc()
                .timestamp_subsec_micros(),
            2
        );
    }

    #[tokio::test]
    async fn arc_same_timestamp_blocks_are_broadcast_and_persisted_in_number_order() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        let persisted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let persisted_by_mock = Arc::clone(&persisted);
        gw.expect_advance()
            .times(2)
            .returning(move |changes, _, _, _| {
                persisted_by_mock
                    .lock()
                    .unwrap()
                    .push(changes.block.number);
                Ok(())
            });
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));

        let extractor = create_extractor_with_chain_and_batch_size(gw, 1, Chain::Arc).await;
        let timestamp = pb_fixtures::pb_blocks(1).ts;
        let mut broadcast = Vec::new();

        for number in 1..=3 {
            let mut block = pb_fixtures::pb_blocks(number);
            block.ts = timestamp;
            let message = extractor
                .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                    &tycho_pb::BlockChanges { block: Some(block), ..Default::default() },
                    Some(format!("cursor@{number}").as_str()),
                    Some(number),
                ))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(message.chain, Chain::Arc);
            broadcast.push(message.block.number);
        }

        let commit_handle = extractor
            .gateway
            .commit_handle
            .lock()
            .await
            .take();
        if let Some(handle) = commit_handle {
            handle.await.unwrap().unwrap();
        }

        assert_eq!(broadcast, vec![1, 2, 3]);
        assert_eq!(*persisted.lock().unwrap(), vec![1, 2]);
        assert_eq!(extractor.get_cursor().await, "cursor@3");
    }

    fn token_prices() -> HashMap<Bytes, f64> {
        HashMap::from([
            (
                Bytes::from("0x0000000000000000000000000000000000000001"),
                344101538937875300000000000.0,
            ),
            (Bytes::from("0x0000000000000000000000000000000000000002"), 2980881444.0),
        ])
    }

    #[test_log::test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
    async fn test_construct_tokens() {
        let msg = BlockChanges::new(
            "ex".to_string(),
            Chain::Ethereum,
            Block::default(),
            0,
            false,
            vec![TxWithChanges {
                protocol_components: HashMap::from([(
                    "TestComponent".to_string(),
                    ProtocolComponent {
                        id: "TestComponent".to_string(),
                        tokens: vec![
                            "0x0000000000000000000000000000000000000001"
                                .parse()
                                .unwrap(),
                            "0x0000000000000000000000000000000000000003"
                                .parse()
                                .unwrap(),
                        ],
                        change: ChangeType::Creation,
                        ..Default::default()
                    },
                )]),
                state_updates: HashMap::from([(
                    "TestComponent".to_string(),
                    ProtocolComponentStateDelta::new(
                        "TestComponent",
                        HashMap::from([(
                            "balance_owner".to_string(),
                            Bytes::from_str("0000000000000000000000000000000000000b0b").unwrap(),
                        )]),
                        HashSet::new(),
                    ),
                )]),
                balance_changes: HashMap::from([(
                    "TestComponent".to_string(),
                    HashMap::from([
                        (
                            Bytes::from_str("0x0000000000000000000000000000000000000001").unwrap(),
                            ComponentBalance {
                                token: Bytes::from_str("0x0000000000000000000000000000000000000001")
                                    .unwrap(),
                                balance: Bytes::from(1000_i32.to_be_bytes()),
                                balance_float: 36522027799.0,
                                modify_tx: Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000011121314").unwrap(),
                                component_id: "TestComponent".to_string(),
                            },
                        ),
                        (
                            Bytes::from_str("0x0000000000000000000000000000000000000003").unwrap(),
                            ComponentBalance {
                                token: Bytes::from_str("0x0000000000000000000000000000000000000003")
                                    .unwrap(),
                                balance: Bytes::from(10000_i32.to_be_bytes()),
                                balance_float: 36522027799.0,
                                modify_tx: Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000011121314").unwrap(),
                                component_id: "TestComponent".to_string(),
                            },
                        ),
                    ]),
                )]),
                ..Default::default()
            }],
            Vec::new(),
        );

        let protocol_gw = MockGateway::new();
        let protocol_cache = ProtocolMemoryCache::new(
            Chain::Ethereum,
            chrono::Duration::seconds(1),
            Arc::new(protocol_gw),
            HashMap::new(),
        );
        let t1 = Token::new(
            &Bytes::from("0x0000000000000000000000000000000000000001"),
            "TOK1",
            18,
            0,
            &[],
            Chain::Ethereum,
            100,
        );
        protocol_cache
            .add_tokens([t1.clone()])
            .await
            .expect("adding tokens failed");

        let mut preprocessor = MockTokenPreProcessor::new();
        let t3 = Token::new(
            &Bytes::from_str("0000000000000000000000000000000000000003").unwrap(),
            "TOK3",
            18,
            0,
            &[],
            Chain::Ethereum,
            100,
        );
        let ret = vec![t3.clone()];
        #[expect(
            clippy::disallowed_methods,
            reason = "the test runs on a multi-thread runtime (`flavor = \"multi_thread\"`)"
        )]
        preprocessor
            .expect_get_tokens()
            .return_once(|_, balance_owner_store, _| {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        assert_eq!(
                            balance_owner_store
                                .find_owner(
                                    Bytes::from_str("0000000000000000000000000000000000000003")
                                        .unwrap(),
                                    Bytes::from(1000_i32.to_be_bytes()),
                                )
                                .await
                                .unwrap()
                                .unwrap(),
                            (
                                Bytes::from_str("0000000000000000000000000000000000000b0b")
                                    .unwrap(),
                                Bytes::from(10000_i32.to_be_bytes())
                            )
                        );
                        assert_eq!(
                            balance_owner_store
                                .find_owner(
                                    Bytes::from_str("0000000000000000000000000000000000000001")
                                        .unwrap(),
                                    Bytes::from(1000_i32.to_be_bytes()),
                                )
                                .await
                                .unwrap()
                                .unwrap(),
                            (
                                Bytes::from_str("0000000000000000000000000000000000000b0b")
                                    .unwrap(),
                                Bytes::from(1000_i32.to_be_bytes())
                            )
                        );
                    });
                });
                ret
            });
        let mut extractor_gw = MockExtractorGateway::new();
        extractor_gw
            .expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        extractor_gw
            .expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));

        extractor_gw
            .expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));

        let extractor = ProtocolExtractor::<
            MockExtractorGateway,
            MockTokenPreProcessor,
            MockExtractorExtension,
        >::new(
            extractor_gw,
            1,
            EXTRACTOR_NAME,
            Chain::Ethereum,
            ChainState::default(),
            TEST_PROTOCOL.to_string(),
            protocol_cache,
            HashMap::from([("pt_1".to_string(), ProtocolType::default())]),
            preprocessor,
            None,
            WriterStatus::leader(),
            ResumeFrom::Database,
        )
        .await
        .expect("Extractor init failed");
        let exp = HashMap::from([(t1.address.clone(), t1), (t3.address.clone(), t3)]);

        let res = extractor
            .construct_currency_tokens(&msg)
            .await
            .expect("construct_currency_tokens failed");

        assert_eq!(res, exp);
    }

    #[test_log::test(tokio::test)]
    async fn test_handle_tvl_changes() {
        let mut msg = BlockAggregatedChanges {
            component_balances: HashMap::from([(
                "comp1".to_string(),
                HashMap::from([(
                    Bytes::from_str("0x0000000000000000000000000000000000000001").unwrap(),
                    ComponentBalance {
                        token: Bytes::from_str("0x0000000000000000000000000000000000000001")
                            .unwrap(),
                        balance: Bytes::from(
                            "0x00000000000000000000000000000000000000000000003635c9adc5dea00000",
                        ),
                        balance_float: 11_304_207_639.4e18,
                        modify_tx: Bytes::zero(32),
                        component_id: "comp1".to_string(),
                    },
                ),
                    (
                        Bytes::from_str("0x0000000000000000000000000000000000000002").unwrap(),
                        ComponentBalance {
                            token: Bytes::from_str("0x0000000000000000000000000000000000000002")
                                .unwrap(),
                            balance: Bytes::from(
                                "0x00000000000000000000000000000000000000000000003635c9adc5dea00000",
                            ),
                            balance_float: 100_000e6,
                            modify_tx: Bytes::zero(32),
                            component_id: "comp1".to_string(),
                        },
                    )
                ]),
            )]),
            ..Default::default()
        };

        let mut protocol_gw = MockGateway::new();
        protocol_gw
            .expect_get_token_prices()
            .return_once(|_| Box::pin(async { Ok(token_prices()) }));
        let protocol_cache = ProtocolMemoryCache::new(
            Chain::Ethereum,
            chrono::Duration::seconds(1),
            Arc::new(protocol_gw),
            HashMap::new(),
        );
        protocol_cache
            .add_components([ProtocolComponent::new(
                "comp1",
                "system1",
                "pt_1",
                Chain::Ethereum,
                vec![
                    Bytes::from("0x0000000000000000000000000000000000000001"),
                    Bytes::from("0x0000000000000000000000000000000000000002"),
                ],
                Vec::new(),
                HashMap::new(),
                ChangeType::Creation,
                Bytes::default(),
                NaiveDateTime::default(),
            )])
            .await
            .expect("adding components failed");
        protocol_cache
            .add_tokens([
                Token::new(
                    &Bytes::from("0x0000000000000000000000000000000000000001"),
                    "PEPE",
                    18,
                    0,
                    &[],
                    Chain::Ethereum,
                    100,
                ),
                Token::new(
                    &Bytes::from("0x0000000000000000000000000000000000000002"),
                    "USDC",
                    6,
                    0,
                    &[],
                    Chain::Ethereum,
                    100,
                ),
            ])
            .await
            .expect("adding tokens failed");

        let preprocessor = MockTokenPreProcessor::new();
        let mut extractor_gw = MockExtractorGateway::new();
        extractor_gw
            .expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        extractor_gw
            .expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        extractor_gw
            .expect_get_components_balances()
            .return_once(|_| Ok(HashMap::new()));
        extractor_gw
            .expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));

        let extractor = ProtocolExtractor::<
            MockExtractorGateway,
            MockTokenPreProcessor,
            MockExtractorExtension,
        >::new(
            extractor_gw,
            1,
            "vm_name",
            Chain::Ethereum,
            ChainState::default(),
            "system1".to_string(),
            protocol_cache,
            HashMap::from([("pt_1".to_string(), ProtocolType::default())]),
            preprocessor,
            None,
            WriterStatus::leader(),
            ResumeFrom::Database,
        )
        .await
        .expect("extractor init failed");

        let exp_tvl = 66.39849612683253;

        extractor
            .handle_tvl_changes(&mut msg)
            .await
            .expect("handle_tvl_call failed");
        let res = msg
            .component_tvl
            .get("comp1")
            .expect("comp1 tvl not present");

        assert_eq!(msg.component_tvl.len(), 1);
        assert_float_eq!(*res, exp_tvl, rmax <= 0.000_001);
    }

    // ── Partial block handling tests ──────────────────────────────────────

    /// Helper: build a partial `BlockScopedData` populated with changes from the
    /// `pb_vm_block_changes(block_num)`. This method strips balance changes and token balances
    /// to avoid triggering TVL code paths, which would require the CachedGateway to be setup.
    fn make_partial_block_with_data(block_num: u64, partial_index: u32) -> BlockScopedData {
        let mut msg = pb_fixtures::pb_vm_block_changes(
            u8::try_from(block_num).unwrap() + u8::try_from(partial_index).unwrap(),
        );
        msg.block = Some(pb_fixtures::pb_blocks(block_num));
        for tx in &mut msg.changes {
            // Rename a protocol type to be consistent with extractor fixtures.
            for comp in &mut tx.component_changes {
                if let Some(pt) = comp.protocol_type.as_mut() {
                    pt.name = "pt_1".to_string();
                }
            }
            // Strip balance changes to avoid triggering TVL code path.
            tx.balance_changes.clear();
            // Strip token balances to avoid triggering TVL code path.
            for cc in &mut tx.contract_changes {
                cc.token_balances.clear();
            }
        }
        let mut bsd = pb_fixtures::pb_block_scoped_data(
            &msg,
            Some(&format!("cursor@{block_num}_p{partial_index}")),
            Some(block_num),
        );
        bsd.partial_index = Some(partial_index);
        bsd.is_partial = true;
        bsd
    }

    #[tokio::test]
    async fn test_follower_partial_block_reports_the_leaders_committed_height() {
        let (channels, writer) = WriterChannels::follower();
        let extractor =
            create_extractor_with_writer(following_gateway(), 1, Chain::Ethereum, writer).await;
        channels.leader_committed(3);

        let msg = extractor
            .handle_tick_scoped_data(make_partial_block_with_data(5, 0))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(msg.db_committed_block_height, Some(3));
    }

    /// Helper: build a full `BlockScopedData` with complete block data from
    /// `pb_vm_block_changes(block_num)`. This method strips balance changes and token balances to
    /// avoid triggering TVL code paths, which would require the CachedGateway to be setup.
    fn make_full_block_with_data(block_num: u64, final_block_height: u64) -> BlockScopedData {
        let mut msg = pb_fixtures::pb_vm_block_changes(u8::try_from(block_num).unwrap());
        msg.block = Some(pb_fixtures::pb_blocks(block_num));
        for tx in &mut msg.changes {
            // Rename a protocol type to be consistent with extractor fixtures.
            for comp in &mut tx.component_changes {
                if let Some(pt) = comp.protocol_type.as_mut() {
                    pt.name = "pt_1".to_string();
                }
            }
            // Strip balance changes to avoid triggering TVL code path.
            tx.balance_changes.clear();
            // Strip token balances to avoid triggering TVL code path.
            for cc in &mut tx.contract_changes {
                cc.token_balances.clear();
            }
        }
        pb_fixtures::pb_block_scoped_data(
            &msg,
            Some(&format!("cursor@{block_num}")),
            Some(final_block_height),
        )
    }

    #[tokio::test]
    async fn test_partial_blocks_buffered_merged_and_drained() {
        // Lifecycle: partial_0 (data v0) → partial_1 (data v1) → drain
        //
        // Both partials carry non-empty but distinct contract data (different fixture
        // versions produce different contract addresses). The test proves merge by
        // checking that the drained result contains account_delta keys from both.
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        // No DB flush: with batch_size=1, a single block at final_block_height == block.number
        // doesn't satisfy count_blocks_before(final_block_height) >= 1.
        gw.expect_advance()
            .times(0)
            .returning(|_, _, _, _| Ok(()));
        gw.expect_flushed_block_height()
            .returning(|| None);

        let extractor = create_extractor(gw).await;

        // ── Partial 1 ──
        let result_1 = extractor
            .handle_tick_scoped_data(make_partial_block_with_data(1, 0))
            .await
            .unwrap()
            .unwrap();

        // After partial 0: buffer populated, reorg buffer untouched.
        assert!(extractor
            .partial_block_buffer
            .lock()
            .await
            .is_some());
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            0
        );

        // ── Partial 2 ──
        let result_2 = extractor
            .handle_tick_scoped_data(make_partial_block_with_data(1, 1))
            .await
            .unwrap()
            .unwrap();

        // After partial 1: still buffered, reorg buffer still empty.
        assert!(extractor
            .partial_block_buffer
            .lock()
            .await
            .is_some());
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            0
        );

        // ── Drain: runner calls collect_and_process_full_block after last partial ──
        let full_result = extractor
            .collect_and_process_full_block("cursor@1".to_string(), 1, None)
            .await
            .unwrap()
            .unwrap();

        // After drain: buffer is empty, block entered the reorg buffer.
        assert!(
            extractor
                .partial_block_buffer
                .lock()
                .await
                .is_none(),
            "Buffer should be empty after drain"
        );
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            1,
            "Drained block should be in the reorg buffer (full-block processing path)"
        );

        // Drained block has the correct block number.
        assert_eq!(full_result.block.number, 1);

        // Drained block contains account deltas from BOTH partials, proving merge occurred.
        // If either partial were silently dropped, its addresses would be missing.
        assert!(!full_result.account_deltas.is_empty());
        for addr in result_1.account_deltas.keys() {
            assert!(
                full_result
                    .account_deltas
                    .contains_key(addr),
                "Drained block missing account delta at {addr:x} from partial_1"
            );
        }
        for addr in result_2.account_deltas.keys() {
            assert!(
                full_result
                    .account_deltas
                    .contains_key(addr),
                "Drained block missing account delta at {addr:x} from partial_2"
            );
        }
    }

    #[tokio::test]
    async fn test_collect_and_process_full_block_with_empty_buffer_errors() {
        // collect_and_process_full_block with no buffered partials (runner called it without
        // sending partials first) is an error.
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        gw.expect_advance()
            .times(0)
            .returning(|_, _, _, _| Ok(()));

        let extractor = create_extractor(gw).await;

        let result = extractor
            .collect_and_process_full_block("cursor@1".to_string(), 1, None)
            .await;

        assert!(matches!(result, Err(ExtractionError::PartialBlockBufferError(_))));
    }

    #[tokio::test]
    async fn test_normal_full_block_does_not_interact_with_buffer() {
        // A normal full block (output present, no partial_index) should process normally
        // and leave the buffer untouched (None). Two blocks are sent so that the second
        // triggers the reorg buffer commit (batch_size=1).
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        gw.expect_advance()
            .times(0)
            .returning(|_, _, _, _| Ok(()));
        gw.expect_flushed_block_height()
            .returning(|| None);

        let extractor = create_extractor(gw).await;

        // Block 1
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();

        // Partial Block Buffer remains unchanged
        assert!(extractor
            .partial_block_buffer
            .lock()
            .await
            .is_none());
        assert_eq!(extractor.get_cursor().await, "cursor@1");
    }

    #[tokio::test]
    async fn test_revert_of_partial_blocks_only() {
        // Gateway needs to handle: initial setup + revert lookups.
        // With batch_size=1 and final_block_height=1, block 1 stays in the reorg buffer
        // (count_blocks_before(1) = 0 < 1) — no advance/commit occurs.
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        gw.expect_advance()
            .times(0)
            .returning(|_, _, _, _| Ok(()));
        // Revert lookups: contracts, protocol states, protocol components, component
        // balances, account balances.
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_get_contracts()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_protocol_states()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_protocol_components()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_components_balances()
            .returning(|_| Ok(HashMap::new()));
        gw.expect_get_account_balances()
            .returning(|_| Ok(HashMap::new()));

        let extractor = create_extractor(gw).await;

        // ── Block 1: empty anchor ──
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            1,
            "Block 1 should be in the reorg buffer"
        );

        // ── Block 2: partial (not yet finalized) ──
        let result = extractor
            .handle_tick_scoped_data(make_partial_block_with_data(2, 0))
            .await
            .unwrap()
            .unwrap();

        // Verify partial block buffer is populated.
        assert!(
            extractor
                .partial_block_buffer
                .lock()
                .await
                .is_some(),
            "Partial block buffer should be populated after partial block 2"
        );

        // ── Revert to block 1 ──
        let revert_msg = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef { id: format!("0x{:0>64x}", 1_u64), number: 1 }),
                last_valid_cursor: "cursor@1".into(),
            })
            .await
            .unwrap()
            .unwrap();

        // Partial block buffer must be purged.
        assert!(
            extractor
                .partial_block_buffer
                .lock()
                .await
                .is_none(),
            "Partial block buffer should be purged after revert"
        );

        // Revert message should be marked as a revert.
        assert!(revert_msg.revert, "Revert message should have revert=true");

        // Revert message should be marked as a partial block revert (no full blocks were reverted)
        assert_eq!(
            revert_msg.partial_block_index, result.partial_block_index,
            "Revert message should indicate the index of the reverted partial block"
        );

        // The revert message should include account deltas from the partial block.
        for addr in result.account_deltas.keys() {
            assert!(
                revert_msg
                    .account_deltas
                    .contains_key(addr),
                "Drained block missing account delta at {addr:x} from partial_1"
            );
        }
    }

    #[tokio::test]
    async fn test_revert_of_full_and_partial_blocks() {
        // Revert spanning a full block in the reorg buffer (block 2) *and* a partial
        // block in the partial buffer (block 3). Verifies that state from both sources
        // is included in the revert message.
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        gw.expect_advance()
            .times(0)
            .returning(|_, _, _, _| Ok(()));
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_get_contracts()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_protocol_states()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_protocol_components()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_components_balances()
            .returning(|_| Ok(HashMap::new()));
        gw.expect_get_account_balances()
            .returning(|_| Ok(HashMap::new()));

        let extractor = create_extractor_with_batch_size(gw, 1).await;

        // ── Block 1: empty anchor ──
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();

        // ── Block 2: full block, not yet finalized ──
        let result_full = extractor
            .handle_tick_scoped_data(make_full_block_with_data(2, 1))
            .await
            .unwrap()
            .unwrap();

        // ── Block 3: partial ──
        let result_partial = extractor
            .handle_tick_scoped_data(make_partial_block_with_data(3, 0))
            .await
            .unwrap()
            .unwrap();

        // Pre-revert state
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            2,
            "Blocks 1 and 2 should be in the reorg buffer"
        );
        assert!(
            extractor
                .partial_block_buffer
                .lock()
                .await
                .is_some(),
            "Partial block 3 should be buffered"
        );

        // ── Revert to block 1 ──
        let revert_msg = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef { id: format!("0x{:0>64x}", 1_u64), number: 1 }),
                last_valid_cursor: "cursor@1".into(),
            })
            .await
            .unwrap()
            .unwrap();

        // Partial buffer must be purged.
        assert!(extractor
            .partial_block_buffer
            .lock()
            .await
            .is_none());

        assert!(revert_msg.revert);
        assert_eq!(revert_msg.block.number, 1);
        // Full blocks were also reverted, so partial_block_index should be None.
        assert_eq!(
            revert_msg.partial_block_index, None,
            "Mixed full+partial revert should not be marked as partial"
        );

        // Account deltas from both blocks should be present.
        for addr in result_full.account_deltas.keys() {
            assert!(
                revert_msg
                    .account_deltas
                    .contains_key(addr),
                "Revert message missing account delta at {addr:x} from full block 2"
            );
        }
        for addr in result_partial.account_deltas.keys() {
            assert!(
                revert_msg
                    .account_deltas
                    .contains_key(addr),
                "Revert message missing account delta at {addr:x} from partial block 3"
            );
        }
    }

    type TestExtractor =
        ProtocolExtractor<MockExtractorGateway, MockTokenPreProcessor, MockExtractorExtension>;

    async fn full_block(
        extractor: &TestExtractor,
        block: u64,
        finality: u64,
        txs: Vec<TransactionChanges>,
    ) -> ExtractorMsg {
        let cursor = format!("cursor@{block}");
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &PbBlockChanges {
                    block: Some(pb_fixtures::pb_blocks(block)),
                    changes: txs,
                    ..Default::default()
                },
                Some(cursor.as_str()),
                Some(finality),
            ))
            .await
            .unwrap()
            .unwrap()
    }

    async fn partial_block(
        extractor: &TestExtractor,
        block: u64,
        partial_index: u32,
        finality: u64,
        txs: Vec<TransactionChanges>,
    ) -> ExtractorMsg {
        let cursor = format!("cursor@{block}_p{partial_index}");
        let mut partial = pb_fixtures::pb_block_scoped_data(
            &PbBlockChanges {
                block: Some(pb_fixtures::pb_blocks(block)),
                changes: txs,
                ..Default::default()
            },
            Some(cursor.as_str()),
            Some(finality),
        );
        partial.partial_index = Some(partial_index);
        partial.is_partial = true;
        extractor
            .handle_tick_scoped_data(partial)
            .await
            .unwrap()
            .unwrap()
    }

    fn component_creation_tx(
        block: u64,
        index: u64,
        component: &str,
        attrs: &[(&str, u64, PbChangeType)],
    ) -> TransactionChanges {
        TransactionChanges {
            tx: Some(pb_fixtures::pb_transactions(block, index)),
            component_changes: vec![PbProtocolComponent {
                id: component.to_string(),
                change: PbChangeType::Creation.into(),
                protocol_type: Some(PbProtocolType {
                    name: "pt_1".to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            entity_changes: vec![EntityChanges {
                component_id: component.to_string(),
                attributes: attrs
                    .iter()
                    .map(|(name, value, change)| Attribute {
                        name: name.to_string(),
                        value: Bytes::from(*value).lpad(32, 0).to_vec(),
                        change: (*change).into(),
                    })
                    .collect(),
            }],
            ..Default::default()
        }
    }

    fn entity_change_tx(
        block: u64,
        index: u64,
        component: &str,
        attr: &str,
        value: u64,
        change: PbChangeType,
    ) -> TransactionChanges {
        TransactionChanges {
            tx: Some(pb_fixtures::pb_transactions(block, index)),
            entity_changes: vec![EntityChanges {
                component_id: component.to_string(),
                attributes: vec![Attribute {
                    name: attr.to_string(),
                    value: Bytes::from(value).lpad(32, 0).to_vec(),
                    change: change.into(),
                }],
            }],
            ..Default::default()
        }
    }

    fn undo_to(n: u64) -> BlockUndoSignal {
        BlockUndoSignal {
            last_valid_block: Some(BlockRef { id: format!("0x{:0>64x}", n), number: n }),
            last_valid_cursor: format!("cursor@{n}"),
        }
    }

    /// Gateway mock for revert tests that reach the previous-value lookups.
    fn revert_test_gateway() -> MockExtractorGateway {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        gw.expect_advance()
            .times(0)
            .returning(|_, _, _, _| Ok(()));
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_get_contracts()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_protocol_states()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_protocol_components()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_components_balances()
            .returning(|_| Ok(HashMap::new()));
        gw.expect_get_account_balances()
            .returning(|_| Ok(HashMap::new()));
        gw
    }

    /// Gateway mock for reverts that must return before any lookup. Lookup expectations
    /// are omitted on purpose: mockall panics if the early return is missed.
    fn no_lookup_gateway() -> MockExtractorGateway {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw
    }

    async fn create_extractor_with_pause_registry(
        gw: MockExtractorGateway,
        pause_registry: Arc<RwLock<PauseRegistry>>,
    ) -> TestExtractor {
        create_extractor(gw)
            .await
            .with_pause_registry(pause_registry)
    }

    fn queue_pause_event(registry: &RwLock<PauseRegistry>, event: PauseEvent) {
        registry
            .write()
            .unwrap()
            .apply_for_test(TEST_PROTOCOL, event);
    }

    fn component_ids(ids: &[&str]) -> HashSet<ComponentId> {
        ids.iter()
            .map(ToString::to_string)
            .collect()
    }

    #[tokio::test]
    async fn test_pause_events_pause_and_unpause() {
        let mut gw = revert_test_gateway();
        gw.expect_get_component_tvls()
            .times(1)
            .returning(|_| Ok(HashMap::new()));
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        let extractor = create_extractor_with_pause_registry(gw, Arc::clone(&registry)).await;

        queue_pause_event(&registry, PauseEvent::Pause("pool".into()));
        let paused = full_block(&extractor, 1, 1, vec![]).await;
        queue_pause_event(&registry, PauseEvent::Unpause("pool".into()));
        let unpaused = full_block(&extractor, 2, 1, vec![]).await;

        assert_eq!(paused.paused_components, component_ids(&["pool"]));
        assert!(paused.unpaused_components.is_empty());
        assert!(unpaused.paused_components.is_empty());
        assert_eq!(unpaused.unpaused_components, component_ids(&["pool"]));
        assert!(unpaused.component_tvl.is_empty());
    }

    #[tokio::test]
    async fn test_pause_events_unpause_tvl() {
        let mut gw = revert_test_gateway();
        gw.expect_get_component_tvls()
            .withf(|ids| ids == ["pool"])
            .times(1)
            .returning(|_| Ok(HashMap::from([("pool".to_string(), 12.5)])));
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        let extractor = create_extractor_with_pause_registry(gw, Arc::clone(&registry)).await;
        queue_pause_event(&registry, PauseEvent::Pause("pool".into()));
        queue_pause_event(&registry, PauseEvent::Unpause("pool".into()));

        let msg = full_block(&extractor, 1, 1, vec![]).await;

        assert_eq!(msg.unpaused_components, component_ids(&["pool"]));
        assert_eq!(msg.component_tvl, HashMap::from([("pool".to_string(), 12.5)]));
    }

    #[tokio::test]
    async fn test_pause_events_new_component_already_paused() {
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        let extractor =
            create_extractor_with_pause_registry(revert_test_gateway(), Arc::clone(&registry))
                .await;
        queue_pause_event(&registry, PauseEvent::Pause("pool".into()));
        let before_creation = full_block(&extractor, 1, 1, vec![]).await;

        let creation =
            full_block(&extractor, 2, 1, vec![component_creation_tx(2, 1, "pool", &[])]).await;

        assert_eq!(before_creation.paused_components, component_ids(&["pool"]));
        assert!(creation
            .new_protocol_components
            .contains_key("pool"));
        assert_eq!(creation.paused_components, component_ids(&["pool"]));
    }

    #[tokio::test]
    async fn test_pause_events_partial_blocks() {
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        let extractor =
            create_extractor_with_pause_registry(revert_test_gateway(), Arc::clone(&registry))
                .await;

        queue_pause_event(&registry, PauseEvent::Pause("a".into()));
        let first = partial_block(&extractor, 1, 0, 1, vec![]).await;
        let second = partial_block(&extractor, 1, 1, 1, vec![]).await;
        queue_pause_event(&registry, PauseEvent::Pause("b".into()));
        let third = partial_block(&extractor, 1, 2, 1, vec![]).await;
        queue_pause_event(&registry, PauseEvent::Pause("c".into()));
        let full = extractor
            .collect_and_process_full_block("cursor@1".to_string(), 1, None)
            .await
            .unwrap()
            .unwrap();
        let next = partial_block(&extractor, 2, 0, 1, vec![]).await;

        assert_eq!(first.paused_components, component_ids(&["a"]));
        assert!(second.paused_components.is_empty());
        assert_eq!(third.paused_components, component_ids(&["b"]));
        assert!(full.paused_components.is_empty());
        assert_eq!(next.paused_components, component_ids(&["c"]));
    }

    #[tokio::test]
    async fn test_pause_events_full_revert() {
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        let extractor =
            create_extractor_with_pause_registry(revert_test_gateway(), Arc::clone(&registry))
                .await;
        full_block(&extractor, 1, 1, vec![]).await;
        full_block(&extractor, 2, 1, vec![]).await;
        queue_pause_event(&registry, PauseEvent::Pause("pool".into()));

        let revert = extractor
            .handle_revert(undo_to(1))
            .await
            .unwrap()
            .unwrap();

        assert!(revert.revert);
        assert_eq!(revert.paused_components, component_ids(&["pool"]));
    }

    #[tokio::test]
    async fn test_pause_events_partial_revert() {
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        let extractor =
            create_extractor_with_pause_registry(revert_test_gateway(), Arc::clone(&registry))
                .await;
        full_block(&extractor, 1, 1, vec![]).await;
        partial_block(&extractor, 2, 0, 1, vec![]).await;
        queue_pause_event(&registry, PauseEvent::Pause("pool".into()));

        let revert = extractor
            .handle_revert(undo_to(1))
            .await
            .unwrap()
            .unwrap();
        let partial = partial_block(&extractor, 2, 0, 1, vec![]).await;
        let full = extractor
            .collect_and_process_full_block("cursor@2".to_string(), 1, None)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(revert.partial_block_index, Some(0));
        assert_eq!(revert.paused_components, component_ids(&["pool"]));
        assert!(partial.paused_components.is_empty());
        assert!(full.paused_components.is_empty());
    }

    #[tokio::test]
    async fn test_pause_events_unpause_with_new_tvl() {
        let mut gw = revert_test_gateway();
        gw.expect_get_component_tvls().times(0);
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        let extractor = create_extractor_with_pause_registry(gw, Arc::clone(&registry)).await;
        queue_pause_event(&registry, PauseEvent::Pause("pool".into()));
        queue_pause_event(&registry, PauseEvent::Unpause("pool".into()));
        let mut msg = BlockAggregatedChanges {
            component_tvl: HashMap::from([("pool".to_string(), 7.0)]),
            ..Default::default()
        };

        extractor
            .add_pause_events(&mut msg)
            .await
            .unwrap();

        assert_eq!(msg.unpaused_components, component_ids(&["pool"]));
        assert_eq!(msg.component_tvl, HashMap::from([("pool".to_string(), 7.0)]));
    }

    #[tokio::test]
    async fn test_pause_events_tvl_read_error() {
        let mut gw = revert_test_gateway();
        gw.expect_get_component_tvls()
            .times(1)
            .returning(|_| Err(StorageError::Unexpected("db down".to_string())));
        gw.expect_get_component_tvls()
            .times(1)
            .returning(|_| Ok(HashMap::new()));
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        let extractor = create_extractor_with_pause_registry(gw, Arc::clone(&registry)).await;
        queue_pause_event(&registry, PauseEvent::Pause("pool".into()));
        queue_pause_event(&registry, PauseEvent::Unpause("pool".into()));
        let mut failed = BlockAggregatedChanges::default();
        let mut next = BlockAggregatedChanges::default();

        let failed_result = extractor
            .add_pause_events(&mut failed)
            .await;
        extractor
            .add_pause_events(&mut next)
            .await
            .unwrap();

        assert!(failed_result.is_err());
        assert_eq!(next.unpaused_components, component_ids(&["pool"]));
    }

    #[tokio::test]
    async fn test_pause_events_nothing_paused() {
        let extractor =
            create_extractor_with_pause_registry(revert_test_gateway(), Arc::default()).await;

        let msg =
            full_block(&extractor, 1, 1, vec![component_creation_tx(1, 1, "pool", &[])]).await;

        assert!(msg.paused_components.is_empty());
        assert!(msg.unpaused_components.is_empty());
        assert!(msg.component_tvl.is_empty());
    }

    #[tokio::test]
    async fn test_revert_hash_miss_purges_from_target_height() {
        // Design rule 2: the undo names height 3 under a hash we never sealed. Our copy
        // of height 3 is stale — purge it inclusively and revert to block 2.
        let extractor = create_extractor_with_batch_size(revert_test_gateway(), 1).await;
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();
        extractor
            .handle_tick_scoped_data(make_full_block_with_data(2, 1))
            .await
            .unwrap()
            .unwrap();
        extractor
            .handle_tick_scoped_data(make_full_block_with_data(3, 1))
            .await
            .unwrap()
            .unwrap();

        let revert_msg = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef {
                    id: format!("0x{:0>64x}", 0xdead_u64),
                    number: 3,
                }),
                last_valid_cursor: "cursor@undo".into(),
            })
            .await
            .unwrap()
            .unwrap();

        assert!(revert_msg.revert);
        assert_eq!(
            revert_msg.block.number, 2,
            "revert must land on the block below the stale height"
        );
        assert_eq!(revert_msg.partial_block_index, None);
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            2,
            "block 3 must be purged inclusively"
        );
        assert_eq!(extractor.get_cursor().await, "cursor@undo");
    }

    #[tokio::test]
    async fn test_revert_target_ahead_keeps_partial_and_continues() {
        // Design rule 3 + partial retention: the undo names the height currently pending
        // in the partial block buffer. Nothing sealed is invalid; the partials are the
        // valid prefix of the last valid block and must survive.
        let extractor = create_extractor(no_lookup_gateway()).await;
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();
        extractor
            .handle_tick_scoped_data(make_partial_block_with_data(2, 0))
            .await
            .unwrap()
            .unwrap();

        let result = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef {
                    id: format!("0x{:0>64x}", 0xdead_u64),
                    number: 2,
                }),
                last_valid_cursor: "cursor@undo".into(),
            })
            .await
            .unwrap();

        assert!(result.is_none(), "nothing was invalidated, no revert message");
        assert_eq!(
            extractor
                .partial_block_buffer
                .lock()
                .await
                .as_ref()
                .and_then(|p| p.partial_block_index),
            Some(0),
            "partials at the target height must be kept"
        );
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            1
        );
        assert_eq!(extractor.get_cursor().await, "cursor@undo");
    }

    #[tokio::test]
    async fn test_revert_burst_second_undo_names_restreamed_block() {
        // Design burst sequence: undo #1 purges sealed block 3 by hash; the new fork's
        // block 3 re-streams as partials; undo #2 names re-streamed block 3 by its sealed
        // hash, which only exists as pending partials.
        let extractor = create_extractor_with_batch_size(revert_test_gateway(), 1).await;
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();
        extractor
            .handle_tick_scoped_data(make_full_block_with_data(2, 1))
            .await
            .unwrap()
            .unwrap();
        extractor
            .handle_tick_scoped_data(make_full_block_with_data(3, 1))
            .await
            .unwrap()
            .unwrap();

        // Undo #1: hash match on block 2, purges sealed block 3.
        extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef { id: format!("0x{:0>64x}", 2_u64), number: 2 }),
                last_valid_cursor: "cursor@2".into(),
            })
            .await
            .unwrap()
            .unwrap();

        // The new fork's block 3 re-streams as partials.
        extractor
            .handle_tick_scoped_data(make_partial_block_with_data(3, 0))
            .await
            .unwrap()
            .unwrap();

        // Undo #2 names re-streamed block 3 by a sealed hash we never saw.
        let result = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef {
                    id: format!("0x{:0>64x}", 0xbeef_u64),
                    number: 3,
                }),
                last_valid_cursor: "cursor@undo2".into(),
            })
            .await
            .unwrap();

        assert!(result.is_none());
        assert!(
            extractor
                .partial_block_buffer
                .lock()
                .await
                .is_some(),
            "re-streamed partials must survive the second undo"
        );
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            2
        );
        assert_eq!(extractor.get_cursor().await, "cursor@undo2");
    }

    #[tokio::test]
    async fn test_revert_below_buffer_stays_fatal() {
        // Design rule 4: a target below the oldest buffered block is a reorg past
        // finality and must keep crashing the extractor.
        let extractor = create_extractor(no_lookup_gateway()).await;
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();

        let result = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef {
                    id: format!("0x{:0>64x}", 0xdead_u64),
                    number: 0,
                }),
                last_valid_cursor: "cursor@undo".into(),
            })
            .await;

        assert!(matches!(result, Err(ExtractionError::ReorgBufferError(_))));
    }

    #[tokio::test]
    async fn test_revert_target_ahead_without_partial_is_fatal() {
        // A target above the sealed buffer is only legitimate when that exact height is
        // pending in the partial block buffer. With no partial at all it violates the
        // stream's history invariant and must stay fatal.
        let extractor = create_extractor(no_lookup_gateway()).await;
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();

        let result = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef {
                    id: format!("0x{:0>64x}", 0xdead_u64),
                    number: 3,
                }),
                last_valid_cursor: "cursor@undo".into(),
            })
            .await;

        assert!(matches!(result, Err(ExtractionError::ReorgBufferError(_))));
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            1
        );
        assert_eq!(
            extractor.get_cursor().await,
            "cursor@1",
            "cursor must not advance on a fatal revert"
        );
    }

    #[tokio::test]
    async fn test_revert_target_ahead_with_wrong_height_partial_is_fatal() {
        // A pending partial only legitimizes a target above the sealed buffer when its
        // height matches the target exactly.
        let extractor = create_extractor(no_lookup_gateway()).await;
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();
        extractor
            .handle_tick_scoped_data(make_partial_block_with_data(2, 0))
            .await
            .unwrap()
            .unwrap();

        let result = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef {
                    id: format!("0x{:0>64x}", 0xdead_u64),
                    number: 3,
                }),
                last_valid_cursor: "cursor@undo".into(),
            })
            .await;

        assert!(matches!(result, Err(ExtractionError::ReorgBufferError(_))));
        assert!(
            extractor
                .partial_block_buffer
                .lock()
                .await
                .is_some(),
            "a fatal revert must not consume the pending partial"
        );
    }

    #[tokio::test]
    async fn test_revert_hash_miss_at_oldest_height_is_fatal() {
        // A hash miss at the oldest buffered height has no in-buffer predecessor left to
        // anchor the revert message. It must fail before mutating the buffer instead of
        // dying on "Reorg buffer is empty after purge" with the buffer already emptied.
        let extractor = create_extractor_with_batch_size(revert_test_gateway(), 1).await;
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();
        extractor
            .handle_tick_scoped_data(make_full_block_with_data(2, 1))
            .await
            .unwrap()
            .unwrap();
        extractor
            .handle_tick_scoped_data(make_full_block_with_data(3, 1))
            .await
            .unwrap()
            .unwrap();

        let result = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef {
                    id: format!("0x{:0>64x}", 0xdead_u64),
                    number: 1,
                }),
                last_valid_cursor: "cursor@undo".into(),
            })
            .await;

        assert!(matches!(result, Err(ExtractionError::ReorgBufferError(_))));
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            3,
            "a fatal miss must not mutate the buffer"
        );
        assert_eq!(
            extractor.get_cursor().await,
            "cursor@3",
            "cursor must not advance on a fatal revert"
        );
    }

    #[tokio::test]
    async fn test_revert_to_buffer_head_without_partial_is_noop() {
        // Hash match on the buffer head with nothing after it and no pending partial.
        // Today this dies with "Reorg buffer is empty after purge"; it must be a no-op.
        let extractor = create_extractor(no_lookup_gateway()).await;
        extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &tycho_pb::BlockChanges {
                    block: Some(pb_fixtures::pb_blocks(1)),
                    ..Default::default()
                },
                Some("cursor@1"),
                Some(1),
            ))
            .await
            .unwrap()
            .unwrap();

        let result = extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef { id: format!("0x{:0>64x}", 1_u64), number: 1 }),
                last_valid_cursor: "cursor@undo".into(),
            })
            .await
            .unwrap();

        assert!(result.is_none());
        assert_eq!(
            extractor
                .reorg_buffer
                .lock()
                .await
                .count_blocks_before(u64::MAX),
            1
        );
        assert_eq!(extractor.get_cursor().await, "cursor@undo");
    }

    // Tests that reverting a partial block containing a brand-new attribute on a non-finalized
    // component does not crash. Prior to the fix, the code errored with "Could not find Component"
    // because the component was non-finalized (absent from DB) and the attribute had no prior
    // value in the remaining buffer. The expected behavior is to emit a deletion for the attribute.
    #[tokio::test]
    async fn test_revert_new_attribute_on_non_finalized_component() {
        let extractor = create_extractor(revert_test_gateway()).await;

        // Block 1: empty anchor.
        full_block(&extractor, 1, 1, vec![]).await;

        // Block 2: create `pool_x` with initial attributes. Non-finalized (stays in buffer).
        full_block(
            &extractor,
            2,
            1,
            vec![component_creation_tx(
                2,
                0,
                "pool_x",
                &[
                    ("sqrt_price_x96", 1000, PbChangeType::Creation),
                    ("tick", 100, PbChangeType::Creation),
                ],
            )],
        )
        .await;

        // Partial block 3: first-ever tick attribute on `pool_x` (ChangeType::Creation).
        partial_block(
            &extractor,
            3,
            0,
            1,
            vec![entity_change_tx(
                3,
                0,
                "pool_x",
                "ticks/100/net-liquidity",
                5000,
                PbChangeType::Creation,
            )],
        )
        .await;

        // Revert to block 2 — partial block 3 is reverted.
        let revert_msg = extractor
            .handle_revert(undo_to(2))
            .await
            .expect("handle_revert should not error for non-finalized component with new attr")
            .expect("handle_revert should return a revert message");

        assert!(revert_msg.revert);

        // The revert delta for pool_x must tell consumers to delete the new tick attribute.
        let pool_x_delta = revert_msg
            .state_deltas
            .get("pool_x")
            .expect("state_deltas should contain pool_x");
        assert!(
            pool_x_delta
                .deleted_attributes
                .contains("ticks/100/net-liquidity"),
            "Expected ticks/100/net-liquidity in deleted_attributes, got: {:?}",
            pool_x_delta.deleted_attributes
        );
        assert!(
            pool_x_delta
                .updated_attributes
                .is_empty(),
            "Expected no updated_attributes for pool_x, got: {:?}",
            pool_x_delta.updated_attributes
        );
    }

    #[tokio::test]
    async fn test_revert_attr_created_and_deleted_in_range() {
        let extractor = create_extractor(revert_test_gateway()).await;

        // Block 1: empty anchor.
        full_block(&extractor, 1, 1, vec![]).await;

        // Block 2: create `pool_x`. Non-finalized: in the buffer, absent from the DB.
        full_block(&extractor, 2, 1, vec![component_creation_tx(2, 0, "pool_x", &[])]).await;

        // Partial block 3: tx 0 mints a fresh tick (Creation), tx 1 burns it (Deletion) —
        // the JIT-liquidity pattern from the production crashes. The attr is already absent
        // downstream, so the range reverts to nothing for it.
        partial_block(
            &extractor,
            3,
            0,
            1,
            vec![
                entity_change_tx(
                    3,
                    0,
                    "pool_x",
                    "ticks/100/net-liquidity",
                    5000,
                    PbChangeType::Creation,
                ),
                entity_change_tx(
                    3,
                    1,
                    "pool_x",
                    "ticks/100/net-liquidity",
                    0,
                    PbChangeType::Deletion,
                ),
            ],
        )
        .await;

        // Revert to block 2 — partial block 3 is reverted.
        let revert_msg = extractor
            .handle_revert(undo_to(2))
            .await
            .expect("revert must not error when the attr was created and deleted in range")
            .expect("revert must produce a message");

        assert!(revert_msg.revert);
        // The attr was born and died inside the range: it is already absent downstream,
        // so the revert must not re-announce a deletion for it.
        if let Some(pool_x_delta) = revert_msg.state_deltas.get("pool_x") {
            assert!(
                !pool_x_delta
                    .deleted_attributes
                    .contains("ticks/100/net-liquidity"),
                "attr created and deleted in range must not revert as a deletion, got: {:?}",
                pool_x_delta.deleted_attributes
            );
        }
    }

    #[tokio::test]
    async fn test_revert_same_tx_create_delete_without_history_deletes() {
        let extractor = create_extractor(revert_test_gateway()).await;

        // Block 1: empty anchor.
        full_block(&extractor, 1, 1, vec![]).await;
        // Block 2: create `pool_x`. Non-finalized: in the buffer, absent from the DB.
        full_block(&extractor, 2, 1, vec![component_creation_tx(2, 0, "pool_x", &[])]).await;

        // Partial block 3: ONE delta holds the attr in both created and deleted —
        // malformed module output. It goes through the lookup like a pre-existing attr,
        // misses, and reverts as a deletion.
        partial_block(
            &extractor,
            3,
            0,
            1,
            vec![TransactionChanges {
                tx: Some(pb_fixtures::pb_transactions(3, 0)),
                entity_changes: vec![EntityChanges {
                    component_id: "pool_x".to_string(),
                    attributes: vec![
                        Attribute {
                            name: "ticks/100/net-liquidity".to_string(),
                            value: Bytes::from(5000_u64)
                                .lpad(32, 0)
                                .to_vec(),
                            change: PbChangeType::Creation.into(),
                        },
                        Attribute {
                            name: "ticks/100/net-liquidity".to_string(),
                            value: Bytes::from(0_u64).lpad(32, 0).to_vec(),
                            change: PbChangeType::Deletion.into(),
                        },
                    ],
                }],
                ..Default::default()
            }],
        )
        .await;

        let revert_msg = extractor
            .handle_revert(undo_to(2))
            .await
            .expect("revert must not error")
            .expect("revert must produce a message");

        let delta = revert_msg
            .state_deltas
            .get("pool_x")
            .expect("state_deltas should contain pool_x");
        assert!(
            delta
                .deleted_attributes
                .contains("ticks/100/net-liquidity"),
            "malformed both-sets attr with no prior value must revert as a deletion, got: {:?}",
            delta.deleted_attributes
        );
        assert!(delta.updated_attributes.is_empty());
    }

    #[tokio::test]
    async fn test_revert_attr_born_died_reborn_in_range_deletes() {
        let extractor = create_extractor(revert_test_gateway()).await;

        // Block 1: empty anchor.
        full_block(&extractor, 1, 1, vec![]).await;
        // Block 2: create `pool_x`. Non-finalized: in the buffer, absent from the DB.
        full_block(&extractor, 2, 1, vec![component_creation_tx(2, 0, "pool_x", &[])]).await;

        // Partial block 3: mint a fresh tick, burn it, mint it again. The attr survives
        // the range, so the revert must delete it.
        partial_block(
            &extractor,
            3,
            0,
            1,
            vec![
                entity_change_tx(
                    3,
                    0,
                    "pool_x",
                    "ticks/100/net-liquidity",
                    5000,
                    PbChangeType::Creation,
                ),
                entity_change_tx(
                    3,
                    1,
                    "pool_x",
                    "ticks/100/net-liquidity",
                    0,
                    PbChangeType::Deletion,
                ),
                entity_change_tx(
                    3,
                    2,
                    "pool_x",
                    "ticks/100/net-liquidity",
                    7000,
                    PbChangeType::Creation,
                ),
            ],
        )
        .await;

        let revert_msg = extractor
            .handle_revert(undo_to(2))
            .await
            .unwrap()
            .unwrap();

        let pool_x_delta = revert_msg
            .state_deltas
            .get("pool_x")
            .expect("state_deltas should contain pool_x");
        assert!(
            pool_x_delta
                .deleted_attributes
                .contains("ticks/100/net-liquidity"),
            "attr alive at the end of the range must revert as a deletion, got: {:?}",
            pool_x_delta.deleted_attributes
        );
        assert!(pool_x_delta
            .updated_attributes
            .is_empty());
    }

    #[tokio::test]
    async fn test_revert_recreated_attr_restores_prior_value() {
        let extractor = create_extractor(revert_test_gateway()).await;

        // Block 1: create `pool_r` with `tick` = 100. Finality 1 keeps it in the buffer.
        full_block(
            &extractor,
            1,
            1,
            vec![component_creation_tx(1, 0, "pool_r", &[("tick", 100, PbChangeType::Creation)])],
        )
        .await;
        // Block 2: delete `tick`. Block 3: re-create it with a new value.
        full_block(
            &extractor,
            2,
            1,
            vec![entity_change_tx(2, 0, "pool_r", "tick", 0, PbChangeType::Deletion)],
        )
        .await;
        full_block(
            &extractor,
            3,
            1,
            vec![entity_change_tx(3, 0, "pool_r", "tick", 300, PbChangeType::Creation)],
        )
        .await;

        // `tick` was deleted then re-created inside the reverted range, but it existed
        // before the range, so its original value must come back.
        let revert_msg = extractor
            .handle_revert(undo_to(1))
            .await
            .unwrap()
            .unwrap();

        let delta = revert_msg
            .state_deltas
            .get("pool_r")
            .expect("state_deltas should contain pool_r");
        assert_eq!(
            delta.updated_attributes.get("tick"),
            Some(&Bytes::from(100_u64).lpad(32, 0)),
            "revert must restore the pre-range value, not delete the attribute"
        );
        assert!(
            !delta
                .deleted_attributes
                .contains("tick"),
            "tick must not be reverted as a deletion, got: {:?}",
            delta.deleted_attributes
        );
    }

    #[tokio::test]
    async fn test_revert_same_tx_delete_then_recreate_restores_prior_value() {
        let extractor = create_extractor(revert_test_gateway()).await;

        // Block 1: create `pool_r` with `tick` = 100. Finality 1 keeps it in the buffer.
        full_block(
            &extractor,
            1,
            1,
            vec![component_creation_tx(1, 0, "pool_r", &[("tick", 100, PbChangeType::Creation)])],
        )
        .await;
        // Block 2: ONE tx deletes `tick` and re-creates it. The conversion layer merges
        // the two events into a delta holding the attr in every set at once.
        full_block(
            &extractor,
            2,
            1,
            vec![TransactionChanges {
                tx: Some(pb_fixtures::pb_transactions(2, 0)),
                entity_changes: vec![EntityChanges {
                    component_id: "pool_r".to_string(),
                    attributes: vec![
                        Attribute {
                            name: "tick".to_string(),
                            value: Bytes::from(0_u64).lpad(32, 0).to_vec(),
                            change: PbChangeType::Deletion.into(),
                        },
                        Attribute {
                            name: "tick".to_string(),
                            value: Bytes::from(300_u64)
                                .lpad(32, 0)
                                .to_vec(),
                            change: PbChangeType::Creation.into(),
                        },
                    ],
                }],
                ..Default::default()
            }],
        )
        .await;

        let revert_msg = extractor
            .handle_revert(undo_to(1))
            .await
            .unwrap()
            .unwrap();

        let delta = revert_msg
            .state_deltas
            .get("pool_r")
            .expect("state_deltas should contain pool_r");
        assert_eq!(
            delta.updated_attributes.get("tick"),
            Some(&Bytes::from(100_u64).lpad(32, 0)),
            "revert must restore the pre-range value for a same-tx delete-then-recreate"
        );
        assert!(
            !delta
                .deleted_attributes
                .contains("tick"),
            "tick has a pre-range value and must not revert as a deletion"
        );
    }

    #[tokio::test]
    async fn test_revert_deleted_attr_with_history_restores_value() {
        let extractor = create_extractor(revert_test_gateway()).await;

        // Block 1: empty anchor.
        full_block(&extractor, 1, 1, vec![]).await;

        // Block 2: create `pool_x` with attribute `fee` = 100. Stays in the buffer.
        full_block(
            &extractor,
            2,
            1,
            vec![component_creation_tx(2, 0, "pool_x", &[("fee", 100, PbChangeType::Creation)])],
        )
        .await;

        // Partial block 3: delete `fee`. Its creation is OUTSIDE the reverted range, so the
        // revert must restore the previous value from the buffer.
        partial_block(
            &extractor,
            3,
            0,
            1,
            vec![entity_change_tx(3, 0, "pool_x", "fee", 0, PbChangeType::Deletion)],
        )
        .await;

        let revert_msg = extractor
            .handle_revert(undo_to(2))
            .await
            .expect("revert must not error")
            .expect("revert must produce a message");

        assert!(revert_msg.revert);
        let pool_x_delta = revert_msg
            .state_deltas
            .get("pool_x")
            .expect("state_deltas should contain pool_x");
        assert_eq!(
            pool_x_delta
                .updated_attributes
                .get("fee"),
            Some(&Bytes::from(100_u64).lpad(32, 0)),
            "Expected fee restored to its pre-revert value from the buffer"
        );
        assert!(
            !pool_x_delta
                .deleted_attributes
                .contains("fee"),
            "fee has history and must not be deleted, got: {:?}",
            pool_x_delta.deleted_attributes
        );
    }

    #[tokio::test]
    async fn test_revert_update_attr_without_history_deletes() {
        let extractor = create_extractor(revert_test_gateway()).await;

        // Block 1: empty anchor.
        full_block(&extractor, 1, 1, vec![]).await;

        // Block 2: create `pool_x` without attributes. Non-finalized.
        full_block(&extractor, 2, 1, vec![component_creation_tx(2, 0, "pool_x", &[])]).await;

        // Partial block 3: first touch of the attribute, mis-marked as Update instead of
        // Creation. No history in buffer or DB.
        partial_block(
            &extractor,
            3,
            0,
            1,
            vec![entity_change_tx(3, 0, "pool_x", "mis_marked", 7, PbChangeType::Update)],
        )
        .await;

        let revert_msg = extractor
            .handle_revert(undo_to(2))
            .await
            .expect("revert must not error when the component has no rows in the DB")
            .expect("revert must produce a message");

        assert!(revert_msg.revert);
        let pool_x_delta = revert_msg
            .state_deltas
            .get("pool_x")
            .expect("state_deltas should contain pool_x");
        assert!(
            pool_x_delta
                .deleted_attributes
                .contains("mis_marked"),
            "Expected mis_marked in deleted_attributes, got: {:?}",
            pool_x_delta.deleted_attributes
        );
        assert!(
            pool_x_delta
                .updated_attributes
                .is_empty(),
            "Expected no updated_attributes for pool_x, got: {:?}",
            pool_x_delta.updated_attributes
        );
    }

    #[tokio::test]
    async fn test_revert_attr_on_component_absent_everywhere_deletes() {
        let extractor = create_extractor(revert_test_gateway()).await;

        // Block 1: empty anchor.
        full_block(&extractor, 1, 1, vec![]).await;

        // Block 2 (full block): attribute update on `pool_ghost`, a component that was never
        // created in the buffer and has no DB rows.
        full_block(
            &extractor,
            2,
            1,
            vec![entity_change_tx(2, 0, "pool_ghost", "reserve", 42, PbChangeType::Update)],
        )
        .await;

        // Revert to block 1 — sealed block 2 is reverted.
        let revert_msg = extractor
            .handle_revert(undo_to(1))
            .await
            .expect("revert must not error when the component is absent everywhere")
            .expect("revert must produce a message");

        assert!(revert_msg.revert);
        let ghost_delta = revert_msg
            .state_deltas
            .get("pool_ghost")
            .expect("state_deltas should contain pool_ghost");
        assert!(
            ghost_delta
                .deleted_attributes
                .contains("reserve"),
            "Expected reserve in deleted_attributes, got: {:?}",
            ghost_delta.deleted_attributes
        );
        assert!(
            ghost_delta
                .updated_attributes
                .is_empty(),
            "a value must not be both restored and deleted"
        );
    }

    #[tokio::test]
    async fn test_revert_attr_miss_component_lookup_error_fails_revert() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        gw.expect_advance()
            .times(0)
            .returning(|_, _, _, _| Ok(()));
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_get_contracts()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_protocol_states()
            .returning(|_| Ok(Vec::new()));
        // The component table lookup is the only call that fails.
        gw.expect_get_protocol_components()
            .returning(|_| Err(StorageError::Unexpected("connection reset".to_string())));
        let extractor = create_extractor(gw).await;

        full_block(&extractor, 1, 1, vec![]).await;
        // `pool_ghost` has no creation anywhere, so the revert reaches the component table.
        full_block(
            &extractor,
            2,
            1,
            vec![entity_change_tx(2, 0, "pool_ghost", "reserve", 42, PbChangeType::Update)],
        )
        .await;

        let err = extractor
            .handle_revert(undo_to(1))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ExtractionError::Storage(StorageError::Unexpected(_))),
            "a component table failure must abort the revert, got {err:?}"
        );
    }

    #[tokio::test]
    async fn test_revert_resolves_prior_value_from_retained_blocks() {
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        gw.expect_advance()
            .returning(|_, _, _, _| Ok(()));
        // The write never lands: retention must keep the drained block reachable.
        gw.expect_flushed_block_height()
            .returning(|| None);
        gw.expect_get_contracts()
            .returning(|_| Ok(Vec::new()));
        // The prior value must come from memory: a non-empty DB lookup means the
        // retained block was not searched.
        gw.expect_get_protocol_states()
            .returning(|component_ids| {
                assert!(
                    component_ids.is_empty(),
                    "buffer lookup must not miss, got DB lookup for: {component_ids:?}"
                );
                Ok(Vec::new())
            });
        gw.expect_get_protocol_components()
            .returning(|_| Ok(Vec::new()));
        gw.expect_get_components_balances()
            .returning(|_| Ok(HashMap::new()));
        gw.expect_get_account_balances()
            .returning(|_| Ok(HashMap::new()));

        let extractor = create_extractor(gw).await;

        // Block 1: create `pool_x` with `tick` = 100.
        full_block(
            &extractor,
            1,
            1,
            vec![component_creation_tx(1, 0, "pool_x", &[("tick", 100, PbChangeType::Creation)])],
        )
        .await;
        // Block 2: finality 2 drains block 1 into the committing section.
        full_block(&extractor, 2, 2, vec![]).await;
        // Block 3: update `tick`. Finality stays 2, so block 2 stays buffered.
        full_block(
            &extractor,
            3,
            2,
            vec![entity_change_tx(3, 0, "pool_x", "tick", 200, PbChangeType::Update)],
        )
        .await;

        // Revert to block 2. `tick`'s prior value only exists in the retained block 1.
        let revert_msg = extractor
            .handle_revert(undo_to(2))
            .await
            .unwrap()
            .unwrap();

        let pool_x_delta = revert_msg
            .state_deltas
            .get("pool_x")
            .expect("state_deltas should contain pool_x");
        assert_eq!(
            pool_x_delta
                .updated_attributes
                .get("tick"),
            Some(&Bytes::from(100_u64).lpad(32, 0)),
            "revert must restore the prior value from the retained block"
        );
        assert!(pool_x_delta
            .deleted_attributes
            .is_empty());
    }

    #[tokio::test]
    async fn test_tick_path_releases_flushed_blocks() {
        let flushed = Arc::new(AtomicU64::new(0));
        let mut gw = MockExtractorGateway::new();
        gw.expect_ensure_protocol_types()
            .times(1)
            .returning(|_| Ok(()));
        gw.expect_get_cursor()
            .times(1)
            .returning(|| Ok(("cursor".into(), Bytes::default())));
        gw.expect_get_block()
            .times(1)
            .returning(|_| Ok(Block::default()));
        let flushed_writer = flushed.clone();
        gw.expect_advance()
            .returning(move |changes, _, _, _| {
                flushed_writer.fetch_max(changes.block.number, Ordering::SeqCst);
                Ok(())
            });
        let flushed_reader = flushed.clone();
        gw.expect_flushed_block_height()
            .returning(move || {
                let height = flushed_reader.load(Ordering::SeqCst);
                (height > 0).then_some(height)
            });
        gw.expect_get_contracts()
            .returning(|_| Ok(Vec::new()));
        // The released block must no longer serve the lookup: the prior value comes
        // from the DB, which reports a different value than the buffer held.
        gw.expect_get_protocol_states()
            .times(1)
            .returning(|component_ids| {
                assert_eq!(
                    component_ids.to_vec(),
                    vec!["pool_x"],
                    "lookup must fall through to the DB"
                );
                Ok(vec![ProtocolComponentState::new(
                    "pool_x",
                    HashMap::from([("tick".to_string(), Bytes::from(999_u64).lpad(32, 0))]),
                    HashMap::new(),
                )])
            });
        gw.expect_get_components_balances()
            .returning(|_| Ok(HashMap::new()));
        gw.expect_get_account_balances()
            .returning(|_| Ok(HashMap::new()));

        let extractor = create_extractor(gw).await;

        // Block 1: create `pool_x` with `tick` = 100.
        full_block(
            &extractor,
            1,
            1,
            vec![component_creation_tx(1, 0, "pool_x", &[("tick", 100, PbChangeType::Creation)])],
        )
        .await;
        // Block 2: finality 2 drains block 1 into the committing section and spawns
        // its commit task.
        full_block(&extractor, 2, 2, vec![]).await;
        // Block 3: finality 3 drains block 2; that drain awaits block 1's commit task
        // first, so block 1's write has provably landed after this call.
        full_block(&extractor, 3, 3, vec![]).await;
        // Block 4: the tick path reads the flushed height (≥ 1) and releases block 1.
        full_block(
            &extractor,
            4,
            3,
            vec![entity_change_tx(4, 0, "pool_x", "tick", 200, PbChangeType::Update)],
        )
        .await;

        // Revert to block 3: `tick`'s prior value lived only in released block 1, so
        // the lookup must miss the buffer and restore the DB value.
        let revert_msg = extractor
            .handle_revert(undo_to(3))
            .await
            .unwrap()
            .unwrap();

        let delta = revert_msg
            .state_deltas
            .get("pool_x")
            .expect("state_deltas should contain pool_x");
        assert_eq!(
            delta.updated_attributes.get("tick"),
            Some(&Bytes::from(999_u64).lpad(32, 0)),
            "the released block must not serve the lookup"
        );
    }

    fn snapshot_to_map(
        snapshot: metrics_util::debugging::Snapshot,
    ) -> HashMap<
        (metrics_util::MetricKind, String, std::collections::BTreeMap<String, String>),
        metrics_util::debugging::DebugValue,
    > {
        snapshot
            .into_vec()
            .into_iter()
            .map(|(ck, _unit, _desc, value)| {
                let name = ck.key().name().to_string();
                let labels = ck
                    .key()
                    .labels()
                    .map(|l| (l.key().to_string(), l.value().to_string()))
                    .collect::<std::collections::BTreeMap<_, _>>();

                ((ck.kind(), name, labels), value)
            })
            .collect()
    }

    fn counter_value(
        map: &HashMap<
            (metrics_util::MetricKind, String, std::collections::BTreeMap<String, String>),
            metrics_util::debugging::DebugValue,
        >,
        name: &str,
        labels: &[(&str, &str)],
    ) -> u64 {
        let labels_map = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<std::collections::BTreeMap<_, _>>();

        match map.get(&(metrics_util::MetricKind::Counter, name.to_owned(), labels_map)) {
            Some(metrics_util::debugging::DebugValue::Counter(value)) => *value,
            _ => 0,
        }
    }

    // `metrics::with_local_recorder` takes a sync closure, so this test cannot use
    // #[tokio::test]; it drives its own current-thread runtime instead.
    #[test]
    fn test_revert_attr_miss_counter() {
        use metrics_util::debugging::DebuggingRecorder;

        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        metrics::with_local_recorder(&recorder, || {
            rt.block_on(async {
                let mut gw = MockExtractorGateway::new();
                gw.expect_ensure_protocol_types()
                    .times(1)
                    .returning(|_| Ok(()));
                gw.expect_get_cursor()
                    .times(1)
                    .returning(|| Ok(("cursor".into(), Bytes::default())));
                gw.expect_get_block()
                    .times(1)
                    .returning(|_| Ok(Block::default()));
                gw.expect_advance()
                    .times(0)
                    .returning(|_, _, _, _| Ok(()));
                gw.expect_flushed_block_height()
                    .returning(|| None);
                gw.expect_get_contracts()
                    .returning(|_| Ok(Vec::new()));
                gw.expect_get_protocol_states()
                    .returning(|_| {
                        Ok(vec![ProtocolComponentState::new(
                            "pool_w",
                            HashMap::from([("other".to_string(), Bytes::from(1_u64).lpad(32, 0))]),
                            HashMap::new(),
                        )])
                    });
                // pool_y is answered by the buffer; the rest reach the component table, where
                // pool_w and pool_z exist and pool_ghost does not.
                gw.expect_get_protocol_components()
                    .returning(|component_ids| {
                        let mut ids = component_ids.to_vec();
                        ids.sort();
                        assert_eq!(ids, vec!["pool_ghost", "pool_w", "pool_z"]);
                        Ok(["pool_w", "pool_z"]
                            .into_iter()
                            .map(|id| ProtocolComponent {
                                id: id.to_string(),
                                ..Default::default()
                            })
                            .collect())
                    });
                gw.expect_get_components_balances()
                    .returning(|_| Ok(HashMap::new()));
                gw.expect_get_account_balances()
                    .returning(|_| Ok(HashMap::new()));

                let extractor = create_extractor(gw).await;

                // Empty anchor, then a zero-attribute creation that stays buffered.
                full_block(&extractor, 1, 1, vec![]).await;
                full_block(&extractor, 2, 1, vec![component_creation_tx(2, 0, "pool_y", &[])])
                    .await;
                // fee: pool_y has a buffered creation but no attrs and no DB rows → "true".
                // gone: pool_w has DB state rows, but not this attribute → "true".
                // depth: pool_z has a component row but no state rows → "true".
                // rate: pool_ghost was never created anywhere → "false".
                full_block(
                    &extractor,
                    3,
                    1,
                    vec![
                        entity_change_tx(3, 0, "pool_y", "fee", 30, PbChangeType::Update),
                        entity_change_tx(3, 1, "pool_ghost", "rate", 7, PbChangeType::Update),
                        entity_change_tx(3, 2, "pool_w", "gone", 9, PbChangeType::Update),
                        entity_change_tx(3, 3, "pool_z", "depth", 5, PbChangeType::Update),
                    ],
                )
                .await;

                extractor
                    .handle_revert(undo_to(2))
                    .await
                    .unwrap()
                    .unwrap();
            })
        });

        let map = snapshot_to_map(snapshotter.snapshot());
        assert_eq!(
            counter_value(
                &map,
                "extractor_revert_attr_miss",
                &[
                    ("extractor", EXTRACTOR_NAME),
                    ("chain", "ethereum"),
                    ("component_known", "false")
                ],
            ),
            1,
            "only pool_ghost exists neither in the buffer nor in the DB"
        );
        assert_eq!(
            counter_value(
                &map,
                "extractor_revert_attr_miss",
                &[
                    ("extractor", EXTRACTOR_NAME),
                    ("chain", "ethereum"),
                    ("component_known", "true")
                ],
            ),
            3,
            "pool_y (buffered creation), pool_w (state rows) and pool_z (component row) are known"
        );
    }

    // `metrics::with_local_recorder` takes a sync closure, so this test cannot use
    // #[tokio::test]; it drives its own current-thread runtime instead.
    #[test]
    fn test_revert_attr_miss_on_retained_creation_is_component_known() {
        use metrics_util::debugging::DebuggingRecorder;

        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        metrics::with_local_recorder(&recorder, || {
            rt.block_on(async {
                let mut gw = MockExtractorGateway::new();
                gw.expect_ensure_protocol_types()
                    .times(1)
                    .returning(|_| Ok(()));
                gw.expect_get_cursor()
                    .times(1)
                    .returning(|| Ok(("cursor".into(), Bytes::default())));
                gw.expect_get_block()
                    .times(1)
                    .returning(|_| Ok(Block::default()));
                gw.expect_advance()
                    .returning(|_, _, _, _| Ok(()));
                // The write never lands: the creation stays reachable in the committing
                // section.
                gw.expect_flushed_block_height()
                    .returning(|| None);
                gw.expect_get_contracts()
                    .returning(|_| Ok(Vec::new()));
                gw.expect_get_protocol_states()
                    .returning(|_| Ok(Vec::new()));
                // The buffer answers the only candidate, so the DB is never asked.
                gw.expect_get_protocol_components()
                    .times(0)
                    .returning(|_| Ok(Vec::new()));
                gw.expect_get_components_balances()
                    .returning(|_| Ok(HashMap::new()));
                gw.expect_get_account_balances()
                    .returning(|_| Ok(HashMap::new()));

                let extractor = create_extractor(gw).await;

                // Block 1: create `pool_x` without attributes.
                full_block(&extractor, 1, 1, vec![component_creation_tx(1, 0, "pool_x", &[])])
                    .await;
                // Block 2: finality 2 drains block 1 into the committing section.
                full_block(&extractor, 2, 2, vec![]).await;
                // Block 3: the attribute gets its first-ever value, mis-marked as an
                // Update. Finality stays 2, so block 2 stays buffered.
                full_block(
                    &extractor,
                    3,
                    2,
                    vec![entity_change_tx(
                        3,
                        0,
                        "pool_x",
                        "protocol_fees",
                        500,
                        PbChangeType::Update,
                    )],
                )
                .await;

                extractor
                    .handle_revert(undo_to(2))
                    .await
                    .unwrap()
                    .unwrap();
            })
        });

        let map = snapshot_to_map(snapshotter.snapshot());
        assert_eq!(
            counter_value(
                &map,
                "extractor_revert_attr_miss",
                &[
                    ("extractor", EXTRACTOR_NAME),
                    ("chain", "ethereum"),
                    ("component_known", "true")
                ],
            ),
            1,
            "a creation drained but not yet flushed must count as a known component"
        );
        assert_eq!(
            counter_value(
                &map,
                "extractor_revert_attr_miss",
                &[
                    ("extractor", EXTRACTOR_NAME),
                    ("chain", "ethereum"),
                    ("component_known", "false")
                ],
            ),
            0,
            "a creation in the committing section is not a component miss"
        );
    }

    // `metrics::with_local_recorder` takes a sync closure, so this test cannot use
    // #[tokio::test]; it drives its own current-thread runtime instead.
    #[test]
    fn test_revert_attr_miss_counter_registered_at_start() {
        use metrics_util::debugging::DebuggingRecorder;

        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        metrics::with_local_recorder(&recorder, || {
            rt.block_on(async {
                let mut gw = MockExtractorGateway::new();
                gw.expect_ensure_protocol_types()
                    .times(1)
                    .returning(|_| Ok(()));
                gw.expect_get_cursor()
                    .times(1)
                    .returning(|| Ok(("cursor".into(), Bytes::default())));
                gw.expect_get_block()
                    .times(1)
                    .returning(|_| Ok(Block::default()));

                let _extractor = create_extractor(gw).await;
            })
        });

        let map = snapshot_to_map(snapshotter.snapshot());
        for component_known in ["true", "false"] {
            let labels = std::collections::BTreeMap::from([
                ("extractor".to_string(), EXTRACTOR_NAME.to_string()),
                ("chain".to_string(), "ethereum".to_string()),
                ("component_known".to_string(), component_known.to_string()),
            ]);
            assert!(
                map.contains_key(&(
                    metrics_util::MetricKind::Counter,
                    "extractor_revert_attr_miss".to_string(),
                    labels,
                )),
                "series with component_known={component_known} must exist at startup; \
                 a series born on the first miss looks flat to increase() and no alert fires"
            );
        }
    }
}

/// It is notoriously hard to mock postgres here, we would need to have traits and abstractions
/// for the connection pooling as well as for transaction handling so the easiest way
/// forward is to just run these tests against a real postgres instance.
///
/// The challenge here is to leave the database empty. So we need to initiate a test transaction
/// and should avoid calling the trait methods which start a transaction of their own. So we do
/// that by moving the main logic of each trait method into a private method and test this
/// method instead.
///
/// Note that it is ok to use higher level db methods here as there is a layer of abstraction
/// between this component and the actual db interactions
// Runs extractors on the storage gateway of the old tables, which is off on this branch.
#[cfg(all(test, old_gateway))]
mod test_serial_db {
    use diesel_async::{pooled_connection::deadpool::Pool, AsyncPgConnection};
    use mockall::mock;
    use tycho_common::{
        models::{
            blockchain::TxWithChanges, protocol::QualityRange, ContractId, FinancialType,
            ImplementationType,
        },
        storage::BlockOrTimestamp,
        traits::TokenOwnerFinding,
    };
    use tycho_storage::postgres::{builder::GatewayBuilder, db_fixtures, testing::run_against_db};

    use super::*;
    use crate::{
        extractor::{models::fixtures, MockExtractorExtension},
        pb::sf::substreams::v1::BlockRef,
        testing::fixtures as pb_fixtures,
    };

    mock! {
        pub TokenPreProcessor {}

        #[async_trait::async_trait]
        impl TokenPreProcessor for TokenPreProcessor {
            async fn get_tokens(
                &self,
                addresses: Vec<Bytes>,
                token_finder: Arc<dyn TokenOwnerFinding>,
                block: BlockTag,
            ) -> Vec<Token>;
        }
    }

    const WETH_ADDRESS: &str = "C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2";
    const USDC_ADDRESS: &str = "A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48";

    // Native contract creation fixtures
    const NATIVE_BLOCK_HASH_0: &str =
        "0xc520bd7f8d7b964b1a6017a3d747375fcefea0f85994e3cc1810c2523b139da8";
    const NATIVE_CREATED_CONTRACT: &str = "0xB4e16d0168e52d35CaCD2c6185b44281Ec28C9Dc";

    // VM contract creation fixtures
    const VM_TX_HASH_0: &str = "0x2f6350a292c0fc918afe67cb893744a080dacb507b0cea4cc07437b8aff23cdb";
    const VM_TX_HASH_1: &str = "0x0d9e0da36cf9f305a189965b248fc79c923619801e8ab5ef158d4fd528a291ad";

    // Ambient Contract
    const VM_CONTRACT: [u8; 20] = [
        0xaa, 0xaa, 0xaa, 0xaa, 0xa2, 0x4e, 0xee, 0xb8, 0xd5, 0x7d, 0x43, 0x12, 0x24, 0xf7, 0x38,
        0x32, 0xbc, 0x34, 0xf6, 0x88,
    ]; // 0xaaaaaaaaa24eeeb8d57d431224f73832bc34f688

    const DATABASE_INSERT_BATCH_SIZE: usize = 2;

    // SETUP
    fn get_mocked_token_pre_processor() -> MockTokenPreProcessor {
        let mut mock_processor = MockTokenPreProcessor::new();
        let new_tokens = vec![
            Token::new(
                &Bytes::from_str(WETH_ADDRESS).expect("Invalid address"),
                "WETH",
                18,
                0,
                &[],
                Default::default(),
                100,
            ),
            Token::new(
                &Bytes::from_str(USDC_ADDRESS).expect("Invalid address"),
                "USDC",
                6,
                0,
                &[],
                Default::default(),
                100,
            ),
            Token::new(
                &Bytes::from_str("6b175474e89094c44da98b954eedeac495271d0f")
                    .expect("Invalid address"),
                "DAI",
                18,
                0,
                &[],
                Default::default(),
                100,
            ),
            Token::new(
                &Bytes::from_str("dAC17F958D2ee523a2206206994597C13D831ec7")
                    .expect("Invalid address"),
                "USDT",
                6,
                0,
                &[],
                Default::default(),
                100,
            ),
        ];
        mock_processor
            .expect_get_tokens()
            .returning(move |_, _, _| new_tokens.clone());

        mock_processor
    }

    async fn setup_gw(
        pool: Pool<AsyncPgConnection>,
        implementation_type: ImplementationType,
    ) -> (ExtractorPgGateway, i64) {
        let mut conn = pool
            .get()
            .await
            .expect("pool should get a connection");
        let chain_id = db_fixtures::insert_chain(&mut conn, "ethereum").await;
        db_fixtures::insert_token(
            &mut conn,
            chain_id,
            "0000000000000000000000000000000000000000",
            "ETH",
            18,
            Some(100),
        )
        .await;

        match implementation_type {
            ImplementationType::Custom => {
                db_fixtures::insert_protocol_type(
                    &mut conn,
                    "pool",
                    Some(FinancialType::Swap),
                    None,
                    Some(ImplementationType::Custom),
                )
                .await;
            }
            ImplementationType::Vm => {
                db_fixtures::insert_protocol_type(&mut conn, "vm:pool", None, None, None).await;
            }
        }

        db_fixtures::insert_token(&mut conn, chain_id, WETH_ADDRESS, "WETH", 18, None).await;
        db_fixtures::insert_token(&mut conn, chain_id, USDC_ADDRESS, "USDC", 6, None).await;

        let db_url = std::env::var("DATABASE_URL").expect("Database URL must be set for testing");
        let (cached_gw, _jh) = GatewayBuilder::new(db_url.as_str())
            .set_chains(&[Chain::Ethereum])
            .set_protocol_systems(&["test".to_string()])
            .build()
            .await
            .expect("failed to build postgres gateway");
        cached_gw
            .increment_writer_epoch()
            .await
            .expect("the epoch increment should succeed");

        let gw = ExtractorPgGateway::new("test", "test", Chain::Ethereum, 1000, cached_gw);
        (gw, chain_id)
    }

    #[tokio::test]
    async fn test_get_cursor() {
        run_against_db(|pool| async move {
            let (gw, _) = setup_gw(pool, ImplementationType::Vm).await;
            let evm_gw = gw.state_gateway.clone();
            let state = ExtractionState::new(
                "test".to_string(),
                Chain::Ethereum,
                None,
                "cursor@420".as_bytes(),
                Bytes::from_str("88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6")
                    .unwrap(),
            );
            evm_gw
                .start_transaction(&Block::default(), None)
                .await;
            evm_gw
                .upsert_block(&[Block {
                    number: 1,
                    chain: Chain::Ethereum,
                    hash: Bytes::from_str(
                        "88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6",
                    )
                    .unwrap(),
                    parent_hash: Bytes::default(),
                    ts: db_fixtures::yesterday_half_past_midnight(),
                }])
                .await
                .expect("block insertion succeeded");
            evm_gw
                .save_state(&state)
                .await
                .expect("extaction state insertion succeeded");
            evm_gw
                .commit_transaction(0)
                .await
                .expect("gw transaction failed");

            let extraction_state = gw
                .get_last_extraction_state()
                .await
                .expect("get cursor should succeed");

            assert_eq!(extraction_state.cursor, "cursor@420".as_bytes());
        })
        .await;
    }

    fn native_pool_creation() -> BlockChanges {
        BlockChanges {
            extractor: "native:test".to_owned(),
            chain: Chain::Ethereum,
            block: Block::new(
                0,
                Chain::Ethereum,
                NATIVE_BLOCK_HASH_0.parse().unwrap(),
                NATIVE_BLOCK_HASH_0.parse().unwrap(),
                "2020-01-01T01:00:00".parse().unwrap(),
            ),
            finalized_block_height: 0,
            revert: false,
            new_tokens: HashMap::from([
                (
                    Bytes::from_str(USDC_ADDRESS).unwrap(),
                    Token::new(
                        &Bytes::from_str(USDC_ADDRESS).unwrap(),
                        "USDC",
                        6,
                        0,
                        &[],
                        Default::default(),
                        100,
                    ),
                ),
                (
                    Bytes::from(WETH_ADDRESS),
                    Token::new(
                        &Bytes::from(WETH_ADDRESS),
                        "WETH",
                        18,
                        0,
                        &[],
                        Default::default(),
                        100,
                    ),
                ),
            ]),
            txs_with_update: vec![TxWithChanges {
                tx: fixtures::create_transaction(fixtures::HASH_256_0, NATIVE_BLOCK_HASH_0, 10),
                protocol_components: HashMap::from([(
                    "pool".to_string(),
                    ProtocolComponent {
                        id: NATIVE_CREATED_CONTRACT.to_string(),
                        protocol_system: "test".to_string(),
                        protocol_type_name: "pool".to_string(),
                        chain: Chain::Ethereum,
                        tokens: vec![
                            Bytes::from_str(USDC_ADDRESS).unwrap(),
                            Bytes::from_str(WETH_ADDRESS).unwrap(),
                        ],
                        contract_addresses: vec![],
                        creation_tx: Default::default(),
                        static_attributes: Default::default(),
                        created_at: Default::default(),
                        change: Default::default(),
                    },
                )]),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn vm_account(at_version: u64) -> Account {
        match at_version {
            0 => Account::new(
                Chain::Ethereum,
                "0xaaaaaaaaa24eeeb8d57d431224f73832bc34f688"
                    .parse()
                    .unwrap(),
                "0xaaaaaaaaa24eeeb8d57d431224f73832bc34f688".to_owned(),
                fixtures::slots([(1, 200)]),
                Bytes::from(1000_u64).lpad(32, 0),
                HashMap::from([(
                    Bytes::from_str(WETH_ADDRESS).unwrap(),
                    AccountBalance {
                        token: Bytes::from_str(WETH_ADDRESS).unwrap(),
                        balance: Bytes::from(&[0u8]),
                        modify_tx: Bytes::zero(32),
                        account: "0xaaaaaaaaa24eeeb8d57d431224f73832bc34f688"
                            .parse()
                            .unwrap(),
                    },
                )]),
                vec![0, 0, 0, 0].into(),
                "0xe8e77626586f73b955364c7b4bbf0bb7f7685ebd40e852b164633a4acbd3244c"
                    .parse()
                    .unwrap(),
                Bytes::zero(32),
                VM_TX_HASH_0.parse().unwrap(),
                None,
            ),
            _ => panic!("Unknown version"),
        }
    }

    // Creates a BlockChanges object with a VM contract creation and an account update. Based on an
    // Ambient pool creation
    fn vm_creation_and_update() -> BlockChanges {
        let base_token = Bytes::from_str(WETH_ADDRESS).unwrap();
        let quote_token = Bytes::from_str(USDC_ADDRESS).unwrap();
        let component_id = "ambient_USDC_ETH".to_string();
        BlockChanges::new(
            "vm:ambient".to_owned(),
            Chain::Ethereum,
            Block { hash: Bytes::zero(32), ..Default::default() },
            0,
            false,
            vec![
                TxWithChanges {
                    tx: fixtures::create_transaction(VM_TX_HASH_0, fixtures::HASH_256_0, 1),
                    protocol_components: HashMap::from([(
                        component_id.clone(),
                        ProtocolComponent {
                            id: component_id.clone(),
                            protocol_system: "test".to_string(),
                            protocol_type_name: "vm:pool".to_string(),
                            chain: Chain::Ethereum,
                            tokens: vec![base_token.clone(), quote_token],
                            contract_addresses: vec![Bytes::from(VM_CONTRACT)],
                            static_attributes: Default::default(),
                            change: Default::default(),
                            creation_tx: VM_TX_HASH_0.parse().unwrap(),
                            created_at: Default::default(),
                        },
                    )]),
                    account_deltas: HashMap::from([(
                        VM_CONTRACT.into(),
                        AccountDelta::new(
                            Chain::Ethereum,
                            VM_CONTRACT.into(),
                            HashMap::new(),
                            None,
                            Some(vec![0, 0, 0, 0].into()),
                            ChangeType::Creation,
                        ),
                    )]),
                    balance_changes: HashMap::from([(
                        component_id.clone(),
                        HashMap::from([(
                            base_token.clone(),
                            ComponentBalance {
                                token: base_token.clone(),
                                balance: Bytes::from(&[0u8]),
                                balance_float: 10.0,
                                modify_tx: VM_TX_HASH_0.parse().unwrap(),
                                component_id: component_id.clone(),
                            },
                        )]),
                    )]),
                    account_balance_changes: HashMap::from([(
                        VM_CONTRACT.into(),
                        HashMap::from([(
                            base_token.clone(),
                            AccountBalance {
                                token: base_token.clone(),
                                balance: Bytes::from(&[0u8]),
                                modify_tx: VM_TX_HASH_0.parse().unwrap(),
                                account: VM_CONTRACT.into(),
                            },
                        )]),
                    )]),
                    ..Default::default()
                },
                TxWithChanges {
                    tx: fixtures::create_transaction(VM_TX_HASH_1, fixtures::HASH_256_0, 2),
                    account_deltas: HashMap::from([(
                        VM_CONTRACT.into(),
                        AccountDelta::new(
                            Chain::Ethereum,
                            VM_CONTRACT.into(),
                            fixtures::optional_slots([(1, 200)]),
                            Some(Bytes::from(1000_u64).lpad(32, 0)),
                            None,
                            ChangeType::Update,
                        ),
                    )]),
                    balance_changes: HashMap::from([(
                        component_id.clone(),
                        HashMap::from([(
                            base_token.clone(),
                            ComponentBalance {
                                token: base_token.clone(),
                                balance: Bytes::from(&[0u8]),
                                balance_float: 10.0,
                                modify_tx: VM_TX_HASH_1.parse().unwrap(),
                                component_id,
                            },
                        )]),
                    )]),
                    account_balance_changes: HashMap::from([(
                        VM_CONTRACT.into(),
                        HashMap::from([(
                            base_token.clone(),
                            AccountBalance {
                                token: base_token,
                                balance: Bytes::from(&[0u8]),
                                modify_tx: VM_TX_HASH_1.parse().unwrap(),
                                account: VM_CONTRACT.into(),
                            },
                        )]),
                    )]),
                    ..Default::default()
                },
            ],
            Vec::new(),
        )
    }

    // Tests a forward call with a native contract creation and an account update
    #[ignore = "requires a running Postgres"]
    #[tokio::test]
    async fn test_forward_native_protocol() {
        run_against_db(|pool| async move {
            let (gw, _) = setup_gw(pool, ImplementationType::Custom).await;
            let msg = native_pool_creation();

            let exp = [ProtocolComponent {
                id: NATIVE_CREATED_CONTRACT.to_string(),
                protocol_system: "test".to_string(),
                protocol_type_name: "pool".to_string(),
                chain: Chain::Ethereum,
                tokens: vec![
                    Bytes::from_str(USDC_ADDRESS).unwrap(),
                    Bytes::from_str(WETH_ADDRESS).unwrap(),
                ],
                creation_tx: Bytes::from_str(
                    "0x88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6",
                )
                .unwrap(),
                ..Default::default()
            }];

            gw.advance(&msg, "cursor@500", false, WritePriority::Head)
                .await
                .expect("upsert should succeed");

            let cached_gw: CachedGateway = gw.state_gateway;
            let res = cached_gw
                .get_protocol_components(
                    &Chain::Ethereum,
                    None,
                    Some([NATIVE_CREATED_CONTRACT].as_slice()),
                    None,
                    None,
                )
                .await
                .expect("test successfully inserted native contract")
                .entity;

            assert_eq!(res, exp);
        })
        .await;
    }

    // Tests processing a new block where a new pool is created and its balances get updated
    #[tokio::test]
    async fn test_forward_vm_protocol() {
        run_against_db(|pool| async move {
            let (gw, _) = setup_gw(pool, ImplementationType::Vm).await;
            let msg = vm_creation_and_update();
            let exp = vm_account(0);

            gw.advance(&msg, "cursor@500", true, WritePriority::Head)
                .await
                .expect("upsert should succeed");

            let cached_gw: CachedGateway = gw.state_gateway;

            let res = cached_gw
                .get_contract(
                    &ContractId::new(Chain::Ethereum, VM_CONTRACT.into()),
                    "test",
                    None,
                    true,
                )
                .await
                .expect("test successfully inserted ambient contract");
            assert_eq!(res, exp);

            let tokens = cached_gw
                .get_tokens(Chain::Ethereum, None, QualityRange::None(), None, None)
                .await
                .unwrap()
                .entity;
            assert_eq!(tokens.len(), 3);

            let protocol_components = cached_gw
                .get_protocol_components(&Chain::Ethereum, None, None, None, None)
                .await
                .unwrap()
                .entity;
            assert_eq!(protocol_components.len(), 1);
            assert_eq!(protocol_components[0].creation_tx, Bytes::from(VM_TX_HASH_0));

            let component_balances = cached_gw
                .get_balance_deltas(
                    &Chain::Ethereum,
                    None,
                    &BlockOrTimestamp::Block(BlockIdentifier::Number((
                        Chain::Ethereum,
                        i64::try_from(msg.block.number).unwrap(),
                    ))),
                )
                .await
                .unwrap();

            // TODO: improve asserts
            dbg!(&component_balances);
            assert_eq!(component_balances.len(), 1);
            assert_eq!(component_balances[0].component_id, "ambient_USDC_ETH");
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_handle_native_revert() {
        run_against_db(|pool| async move {
            let mut conn = pool
                .get()
                .await
                .expect("pool should get a connection");

            let database_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");

            db_fixtures::insert_protocol_type(
                &mut conn,
                "pt_1",
                Some(FinancialType::Swap),
                None,
                Some(ImplementationType::Custom),
            )
                .await;

            db_fixtures::insert_protocol_type(
                &mut conn,
                "pt_2",
                Some(FinancialType::Swap),
                None,
                Some(ImplementationType::Custom),
            )
                .await;

            let (cached_gw, _gw_writer_thread) = GatewayBuilder::new(database_url.as_str())
                .set_chains(&[Chain::Ethereum])
                .set_protocol_systems(&["native_protocol_system".to_string()])
                .build()
                .await
                .unwrap();

            cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");

            let gw = ExtractorPgGateway::new(
                "native_name",
                "native_protocol_system",
                Chain::Ethereum,
                0,
                cached_gw.clone(),
            );

            let protocol_types = HashMap::from([
                ("pt_1".to_string(), ProtocolType::default()),
                ("pt_2".to_string(), ProtocolType::default()),
            ]);
            let protocol_cache = ProtocolMemoryCache::new(
                Chain::Ethereum,
                chrono::Duration::seconds(900),
                Arc::new(cached_gw),
                HashMap::new(),
            );
            let extractor = ProtocolExtractor::<
                ExtractorPgGateway,
                MockTokenPreProcessor,
                MockExtractorExtension,
            >::new(
                gw,
                DATABASE_INSERT_BATCH_SIZE,
                "native_name",
                Chain::Ethereum,
                ChainState::default(),
                "native_protocol_system".to_string(),
                protocol_cache,
                protocol_types,
                get_mocked_token_pre_processor(),
                None,
                WriterStatus::leader(),
                ResumeFrom::Database,
            )
                .await
                .expect("Failed to create extractor");

            // Process a sequence of block scoped data.
            for inp in get_native_inp_sequence() {
                extractor
                    .handle_tick_scoped_data(inp)
                    .await
                    .unwrap();
            }

            // Wait for the extractor to finish processing
            let commit_handle = extractor
                .gateway
                .commit_handle
                .lock()
                .await
                .take();
            if let Some(handle) = commit_handle {
                handle.await.unwrap().unwrap();
            }

            let stored_balances = extractor
                .gateway
                .inner
                .get_components_balances(&["pc_1"])
                .await
                .unwrap();
            assert!(stored_balances.contains_key("pc_1"), "{stored_balances:?}");

            let client_msg = extractor
                .handle_revert(BlockUndoSignal {
                    last_valid_block: Some(BlockRef {
                        id: "0x0000000000000000000000000000000000000000000000000000000000000003".to_string(),
                        number: 3,
                    }),
                    last_valid_cursor: "cursor@3".into(),
                })
                .await
                .unwrap()
                .unwrap();


            let base_ts = db_fixtures::yesterday_midnight().and_utc().timestamp();
            let block_entity_changes_result = BlockAggregatedChanges {
                extractor: "native_name".to_string(),
                chain: Chain::Ethereum,
                block: Block::new(
                    3,
                    Chain::Ethereum,
                    Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000000003").unwrap(),
                    Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000000002").unwrap(),
                    chrono::DateTime::from_timestamp(base_ts + 3000, 0).unwrap().naive_utc(),
                ),
                db_committed_block_height: None,
                finalized_block_height: 3,
                revert: true,
                state_deltas: HashMap::from([
                    ("pc_1".to_string(), ProtocolComponentStateDelta {
                        component_id: "pc_1".to_string(),
                        updated_attributes: HashMap::from([
                            ("attr_2".to_string(), Bytes::from(2_u64).lpad(32, 0)),
                            ("attr_1".to_string(), Bytes::from(1000_u64).lpad(32, 0)),
                        ]),
                        deleted_attributes: HashSet::new(),
                        ..Default::default()
                    }),
                ]),
                new_protocol_components: HashMap::from([
                    ("pc_2".to_string(), ProtocolComponent {
                        id: "pc_2".to_string(),
                        protocol_system: "native_protocol_system".to_string(),
                        protocol_type_name: "pt_1".to_string(),
                        chain: Chain::Ethereum,
                        tokens: vec![
                            Bytes::from_str("0xdac17f958d2ee523a2206206994597c13d831ec7").unwrap(),
                            Bytes::from_str(USDC_ADDRESS).unwrap(),
                        ],
                        contract_addresses: vec![],
                        static_attributes: HashMap::new(),
                        change: ChangeType::Creation,
                        creation_tx: Bytes::from_str("0x000000000000000000000000000000000000000000000000000000000000c351").unwrap(),
                        created_at: chrono::DateTime::from_timestamp(base_ts + 5000, 0).unwrap().naive_utc(),
                    }),
                ]),
                deleted_protocol_components: HashMap::from([
                    ("pc_3".to_string(), ProtocolComponent {
                        id: "pc_3".to_string(),
                        protocol_system: "native_protocol_system".to_string(),
                        protocol_type_name: "pt_2".to_string(),
                        chain: Chain::Ethereum,
                        tokens: vec![
                            Bytes::from_str("0x6b175474e89094c44da98b954eedeac495271d0f").unwrap(),
                            Bytes::from_str(WETH_ADDRESS).unwrap(),
                        ],
                        contract_addresses: vec![],
                        static_attributes: HashMap::new(),
                        change: ChangeType::Deletion,
                        creation_tx: Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000009c41").unwrap(),
                        created_at: chrono::DateTime::from_timestamp(base_ts + 4000, 0).unwrap().naive_utc(),
                    }),
                ]),
                component_balances: HashMap::from([
                    ("pc_1".to_string(), HashMap::from([
                        (Bytes::from_str(USDC_ADDRESS).unwrap(), ComponentBalance {
                            token: Bytes::from_str(USDC_ADDRESS).unwrap(),
                            balance: Bytes::from("0x00000001"),
                            balance_float: 1.0,
                            modify_tx: Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000002711").unwrap(),
                            component_id: "pc_1".to_string(),
                        }),
                        (Bytes::from_str(WETH_ADDRESS).unwrap(), ComponentBalance {
                            token: Bytes::from_str(WETH_ADDRESS).unwrap(),
                            balance: Bytes::from("0x000003e8"),
                            balance_float: 1000.0,
                            modify_tx: Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000007531").unwrap(),
                            component_id: "pc_1".to_string(),
                        }),
                    ])),
                ]),
                ..Default::default()
            };

            assert_eq!(
                *client_msg,
                block_entity_changes_result
            );
        })
            .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_handle_vm_revert() {
        run_against_db(|pool| async move {
            let mut conn = pool
                .get()
                .await
                .expect("pool should get a connection");

            let database_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");

            db_fixtures::insert_protocol_type(
                &mut conn,
                "pt_1",
                Some(FinancialType::Swap),
                None,
                Some(ImplementationType::Vm),
            )
                .await;

            db_fixtures::insert_protocol_type(
                &mut conn,
                "pt_2",
                Some(FinancialType::Swap),
                None,
                Some(ImplementationType::Vm),
            )
                .await;

            let (cached_gw, _gw_writer_thread) = GatewayBuilder::new(database_url.as_str())
                .set_chains(&[Chain::Ethereum])
                .set_protocol_systems(&["vm_protocol_system".to_string()])
                .build()
                .await
                .unwrap();

            cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");

            let gw = ExtractorPgGateway::new(
                "vm_name",
                "vm_protocol_system",
                Chain::Ethereum,
                0,
                cached_gw.clone(),
            );
            let protocol_types = HashMap::from([
                ("pt_1".to_string(), ProtocolType::default()),
                ("pt_2".to_string(), ProtocolType::default()),
            ]);
            let protocol_cache = ProtocolMemoryCache::new(
                Chain::Ethereum,
                chrono::Duration::seconds(900),
                Arc::new(cached_gw),
                HashMap::new(),
            );
            let preprocessor = get_mocked_token_pre_processor();
            let extractor = ProtocolExtractor::<
                ExtractorPgGateway,
                MockTokenPreProcessor,
                MockExtractorExtension,
            >::new(
                gw,
                DATABASE_INSERT_BATCH_SIZE,
                "vm_name",
                Chain::Ethereum,
                ChainState::default(),
                "vm_protocol_system".to_string(),
                protocol_cache,
                protocol_types,
                preprocessor,
                None,
                WriterStatus::leader(),
                ResumeFrom::Database,
            )
                .await
                .expect("Failed to create extractor");

            // Process a sequence of block scoped data.
            for inp in get_vm_inp_sequence() {
                extractor
                    .handle_tick_scoped_data(inp)
                    .await
                    .unwrap();
            }

            // Wait for the extractor to finish processing
            let commit_handle = extractor
                .gateway
                .commit_handle
                .lock()
                .await
                .take();
            if let Some(handle) = commit_handle {
                handle.await.unwrap().unwrap();
            }

            let client_msg = extractor
                .handle_revert(BlockUndoSignal {
                    last_valid_block: Some(BlockRef {
                        id: "0x0000000000000000000000000000000000000000000000000000000000000003".to_string(),
                        number: 3,
                    }),
                    last_valid_cursor: "cursor@3".into(),
                })
                .await
                .unwrap()
                .unwrap();


            let base_ts = db_fixtures::yesterday_midnight().and_utc().timestamp();
            let account1 = Bytes::from_str("0000000000000000000000000000000000000001").unwrap();
            let account2 = Bytes::from_str("0000000000000000000000000000000000000002").unwrap();
            let block_account_expected = BlockAggregatedChanges {
                extractor: "vm_name".to_string(),
                chain: Chain::Ethereum,
                block: Block::new(
                    3,
                    Chain::Ethereum,
                    Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000000003").unwrap(),
                    Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000000002").unwrap(),
                    chrono::DateTime::from_timestamp(base_ts + 3000, 0).unwrap().naive_utc(),
                ),
                db_committed_block_height: None,
                finalized_block_height: 3,
                revert: true,
                account_deltas: HashMap::from([
                    (account1.clone(), AccountDelta::new(
                        Chain::Ethereum,
                        account1.clone(),
                        HashMap::from([
                            (Bytes::from("0x03"), Some(Bytes::new())),
                            (Bytes::from("0x01"), Some(Bytes::from("0x01"))),
                        ]),
                        None,
                        None,
                        ChangeType::Update,
                    )),
                    (account2.clone(), AccountDelta::new(
                        Chain::Ethereum,
                        account2.clone(),
                        HashMap::from([
                            (Bytes::from("0x01"), Some(Bytes::from("0x02"))),
                        ]),
                        None,
                        None,
                        ChangeType::Update,
                    )),
                ]),
                deleted_protocol_components: HashMap::from([
                    ("pc_3".to_string(), ProtocolComponent {
                        id: "pc_3".to_string(),
                        protocol_system: "vm_protocol_system".to_string(),
                        protocol_type_name: "pt_1".to_string(),
                        chain: Chain::Ethereum,
                        tokens: vec![
                            Bytes::from_str("0x6b175474e89094c44da98b954eedeac495271d0f").unwrap(),
                            Bytes::from_str(USDC_ADDRESS).unwrap(),
                        ],
                        contract_addresses: vec![
                            account1.clone(),
                        ],
                        static_attributes: HashMap::new(),
                        change: ChangeType::Deletion,
                        creation_tx: Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000009c41").unwrap(),
                        created_at: chrono::DateTime::from_timestamp(base_ts + 4000, 0).unwrap().naive_utc(),
                    }),
                ]),
                component_balances: HashMap::from([
                    ("pc_1".to_string(), HashMap::from([
                        (Bytes::from_str(USDC_ADDRESS).unwrap(), ComponentBalance {
                            token: Bytes::from_str(USDC_ADDRESS).unwrap(),
                            balance: Bytes::from("0x00000064"),
                            balance_float: 100.0,
                            modify_tx: Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000007532").unwrap(),
                            component_id: "pc_1".to_string(),
                        }),
                        (Bytes::from_str(WETH_ADDRESS).unwrap(), ComponentBalance {
                            token: Bytes::from_str(WETH_ADDRESS).unwrap(),
                            balance: Bytes::from("0x00000001"),
                            balance_float: 1.0,
                            modify_tx: Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000002711").unwrap(),
                            component_id: "pc_1".to_string(),
                        }),
                    ])),
                ]),
                account_balances: HashMap::from([
                    (account1.clone(), HashMap::from([
                        (Bytes::from_str(WETH_ADDRESS).unwrap(), AccountBalance {
                        token: Bytes::from_str(WETH_ADDRESS).unwrap(),
                        balance: Bytes::from("0x00000001"),
                        modify_tx:Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000002711").unwrap(),
                        account: account1.clone(),
                        }),
                        (Bytes::from_str(USDC_ADDRESS).unwrap(), AccountBalance {
                        token: Bytes::from_str(USDC_ADDRESS).unwrap(),
                        balance: Bytes::from("0x00000064"),
                        modify_tx:Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000007532").unwrap(),
                        account: account1,
                        }),
                    ])),
                    (account2.clone(), HashMap::from([
                        (Bytes::from_str(USDC_ADDRESS).unwrap(), AccountBalance {
                        token: Bytes::from_str(USDC_ADDRESS).unwrap(),
                        balance: Bytes::from("0x00000001"),
                        modify_tx:Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000007531").unwrap(),
                        account: account2,
                        }),
                    ]))
                ]),
                ..Default::default()
            };

            assert_eq!(
                *client_msg,
                block_account_expected
            );
        })
            .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_timestamp_conflict_resolution_with_revert() {
        run_against_db(|pool| async move {
            let mut conn = pool
                .get()
                .await
                .expect("pool should get a connection");

            let database_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");

            db_fixtures::insert_protocol_type(
                &mut conn,
                "pt_1",
                Some(FinancialType::Swap),
                None,
                Some(ImplementationType::Vm),
            )
            .await;

            db_fixtures::insert_protocol_type(
                &mut conn,
                "pt_2",
                Some(FinancialType::Swap),
                None,
                Some(ImplementationType::Vm),
            )
            .await;

            let (cached_gw, _gw_writer_thread) = GatewayBuilder::new(database_url.as_str())
                .set_chains(&[Chain::Ethereum])
                .set_protocol_systems(&["vm_protocol_system".to_string()])
                .build()
                .await
                .unwrap();

            cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");

            let gw = ExtractorPgGateway::new(
                "vm_name",
                "vm_protocol_system",
                Chain::Ethereum,
                0,
                cached_gw.clone(),
            );
            let protocol_types = HashMap::from([
                ("pt_1".to_string(), ProtocolType::default()),
                ("pt_2".to_string(), ProtocolType::default()),
            ]);
            let protocol_cache = ProtocolMemoryCache::new(
                Chain::Ethereum,
                chrono::Duration::seconds(900),
                Arc::new(cached_gw),
                HashMap::new(),
            );
            let preprocessor = get_mocked_token_pre_processor();
            let extractor = ProtocolExtractor::<
                ExtractorPgGateway,
                MockTokenPreProcessor,
                MockExtractorExtension,
            >::new(
                gw,
                DATABASE_INSERT_BATCH_SIZE,
                "vm_name",
                Chain::Ethereum,
                ChainState::default(),
                "vm_protocol_system".to_string(),
                protocol_cache,
                protocol_types,
                preprocessor,
                None,
                WriterStatus::leader(),
                ResumeFrom::Database,
            )
            .await
            .expect("Failed to create extractor");

            // Send a sequence of block scoped data with the same timestamp.
            let base_ts = u64::try_from(
                db_fixtures::yesterday_midnight()
                    .and_utc()
                    .timestamp(),
            )
            .unwrap();
            let versions = [1, 2, 3, 4];

            let inp_sequence = versions
                .into_iter()
                .map(|version| {
                    pb_fixtures::pb_block_scoped_data(
                        &tycho_pb::BlockChanges {
                            block: Some(tycho_pb::Block {
                                number: version,
                                hash: Bytes::from(version)
                                    .lpad(32, 0)
                                    .to_vec(),
                                parent_hash: Bytes::from(version - 1)
                                    .lpad(32, 0)
                                    .to_vec(),
                                ts: {
                                    if version == 4 {
                                        base_ts + 1
                                    } else {
                                        base_ts
                                    }
                                },
                            }),
                            ..Default::default()
                        },
                        Some(format!("cursor@{version}").as_str()),
                        Some(1), // Buffered
                    )
                })
                .collect::<Vec<_>>() // materialize into Vec
                .into_iter();

            for inp in inp_sequence {
                extractor
                    .handle_tick_scoped_data(inp)
                    .await
                    .unwrap();
            }

            // Wait for the extractor to finish processing
            let commit_handle = extractor
                .gateway
                .commit_handle
                .lock()
                .await
                .take();
            if let Some(handle) = commit_handle {
                handle.await.unwrap().unwrap();
            }

            // Revert block #4, which had a timestamp of 1 second after block #3.
            extractor
                .handle_revert(BlockUndoSignal {
                    last_valid_block: Some(BlockRef {
                        id: "0x0000000000000000000000000000000000000000000000000000000000000003"
                            .to_string(),
                        number: 3,
                    }),
                    last_valid_cursor: "cursor@3".into(),
                })
                .await
                .unwrap()
                .unwrap();

            // New block #4 should have the same timestamp as block #3.
            extractor
                .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                    &tycho_pb::BlockChanges {
                        block: Some(tycho_pb::Block {
                            number: 4,
                            hash: Bytes::from(4_u64).lpad(32, 0).to_vec(),
                            parent_hash: Bytes::from(3_u64).lpad(32, 0).to_vec(),
                            ts: base_ts,
                        }),
                        ..Default::default()
                    },
                    Some(format!("cursor@{}", 4).as_str()),
                    Some(1), // Buffered
                ))
                .await
                .unwrap()
                .unwrap();

            assert_eq!(extractor.get_cursor().await, "cursor@4");
            // New block #4 should have the same timestamp as block #3 + 3 microseconds
            assert_eq!(
                extractor
                    .get_last_processed_block()
                    .await
                    .unwrap()
                    .ts
                    .and_utc()
                    .timestamp_subsec_micros(),
                3
            );
        })
        .await;
    }

    fn get_native_inp_sequence(
    ) -> impl Iterator<Item = crate::pb::sf::substreams::rpc::v2::BlockScopedData> {
        vec![
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_native_block_changes(1),
                Some(format!("cursor@{}", 1).as_str()),
                Some(1), // Syncing (buffered)
            ),
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_native_block_changes(2),
                Some(format!("cursor@{}", 2).as_str()),
                Some(1), // Buffered
            ),
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_native_block_changes(3),
                Some(format!("cursor@{}", 3).as_str()),
                Some(1), // Buffered
            ),
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_native_block_changes(4),
                Some(format!("cursor@{}", 4).as_str()),
                Some(1), // Buffered
            ),
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_native_block_changes(5),
                Some(format!("cursor@{}", 5).as_str()),
                Some(3), // Buffered + flush 1 + 2
            ),
        ]
        .into_iter()
    }

    fn get_vm_inp_sequence(
    ) -> impl Iterator<Item = crate::pb::sf::substreams::rpc::v2::BlockScopedData> {
        vec![
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_vm_block_changes(1),
                Some(format!("cursor@{}", 1).as_str()),
                Some(1), // Syncing (buffered)
            ),
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_vm_block_changes(2),
                Some(format!("cursor@{}", 2).as_str()),
                Some(1), // Buffered
            ),
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_vm_block_changes(3),
                Some(format!("cursor@{}", 3).as_str()),
                Some(1), // Buffered
            ),
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_vm_block_changes(4),
                Some(format!("cursor@{}", 4).as_str()),
                Some(1), // Buffered
            ),
            pb_fixtures::pb_block_scoped_data(
                &pb_fixtures::pb_vm_block_changes(5),
                Some(format!("cursor@{}", 5).as_str()),
                Some(3), // Buffered + flush 1 + 2
            ),
        ]
        .into_iter()
    }
}
