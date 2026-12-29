use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use async_trait::async_trait;
use rand::Rng;
use thiserror::Error;
use tokio::{
    select,
    sync::{
        mpsc::{channel, error::SendError, Receiver, Sender},
        oneshot,
    },
    task::JoinHandle,
    time::{sleep, timeout, Instant},
};
use tracing::{debug, error, info, instrument, warn};
use tycho_common::{
    models::{
        blockchain::{
            BlockAggregatedChanges, DCIUpdate, EntryPointWithTracingParams, TracingResult,
        },
        contract::Account,
        protocol::{ProtocolComponent, ProtocolComponentState},
        Chain, ExtractorIdentity,
    },
    Bytes,
};

use crate::{
    deltas::{DeltasClient, SubscriptionOptions},
    feed::{
        component_tracker::{ComponentFilter, ComponentTracker},
        BlockHeader, HeaderLike,
    },
    rpc::{
        RPCClient, RPCError, SnapshotParameters, TracedEntryPointsPaginatedParams,
        RPC_CLIENT_CONCURRENCY,
    },
    DeltasError,
};

/// Default maximum random delay before a restarted synchronizer requests a snapshot.
pub const DEFAULT_SNAPSHOT_JITTER: Duration = Duration::from_secs(60);
/// Lowest accepted maximum delay before a restarted synchronizer requests a snapshot.
pub const MIN_SNAPSHOT_JITTER: Duration = Duration::from_secs(5);
/// Background snapshot backoff after the first transient failure.
const SNAPSHOT_BACKOFF_BASE: Duration = Duration::from_secs(1);
/// Longest background snapshot backoff.
const SNAPSHOT_BACKOFF_MAX: Duration = Duration::from_secs(300);
/// Messages a synchronizer can queue for the block synchronizer before its send waits.
pub(crate) const SYNC_CHANNEL_CAPACITY: usize = 15;

/// Returns the background snapshot backoff after `failures` consecutive transient failures.
/// One failure gives [`SNAPSHOT_BACKOFF_BASE`]; each further failure doubles it, up to
/// [`SNAPSHOT_BACKOFF_MAX`].
fn snapshot_backoff_duration(failures: u32) -> Duration {
    SNAPSHOT_BACKOFF_BASE
        .saturating_mul(2u32.saturating_pow(failures.saturating_sub(1)))
        .min(SNAPSHOT_BACKOFF_MAX)
}

#[derive(Error, Debug)]
pub enum SynchronizerError {
    /// RPC client failures.
    #[error("RPC error: {0}")]
    RPCError(#[from] RPCError),

    /// Issues with the main channel
    #[error("{0}")]
    ChannelError(String),

    /// Timeout elapsed errors.
    #[error("Timeout error: {0}")]
    Timeout(String),

    /// Failed to close the synchronizer.
    #[error("Failed to close synchronizer: {0}")]
    CloseError(String),

    /// Server connection failures or interruptions.
    #[error("Connection error: {0}")]
    ConnectionError(String),

    /// Connection closed
    #[error("Connection closed")]
    ConnectionClosed,

    /// The extractor switched to the named instance, so the state must be synchronized again.
    #[error("Extractor switched to instance {0}")]
    InstanceChanged(String),

    /// Internal error that should not happen under normal operation.
    #[error("Internal error: {0}")]
    Internal(String),
}

pub type SyncResult<T> = Result<T, SynchronizerError>;
pub type SyncError = (SynchronizerError, Option<oneshot::Receiver<()>>);

impl SynchronizerError {
    /// Returns true if the error is transient and the failing operation can be retried.
    ///
    /// Transient: network/HTTP failures, rate limiting, server unavailability. These are
    /// infrastructure problems that may resolve without any change to the request. A stale
    /// snapshot block is transient too, because a retry asks for the snapshot at a later block.
    ///
    /// Permanent: malformed data, fatal server errors, invalid requests. Retrying would produce
    /// the same failure.
    pub fn is_transient(&self) -> bool {
        match self {
            SynchronizerError::RPCError(e) => matches!(
                e,
                RPCError::HttpClient(_, _) |
                    RPCError::RateLimited(_) |
                    RPCError::ServerUnreachable(_) |
                    RPCError::NotReady { .. } |
                    RPCError::StaleBlock(_)
            ),
            SynchronizerError::Timeout(_) |
            SynchronizerError::ConnectionError(_) |
            SynchronizerError::ConnectionClosed |
            SynchronizerError::InstanceChanged(_) => true,
            SynchronizerError::ChannelError(_) |
            SynchronizerError::CloseError(_) |
            SynchronizerError::Internal(_) => false,
        }
    }
}

impl<T> From<SendError<T>> for SynchronizerError {
    fn from(err: SendError<T>) -> Self {
        SynchronizerError::ChannelError(format!("Failed to send message: {err}"))
    }
}

impl From<DeltasError> for SynchronizerError {
    fn from(err: DeltasError) -> Self {
        match err {
            DeltasError::NotConnected => SynchronizerError::ConnectionClosed,
            DeltasError::UriParsing(..) |
            DeltasError::SubscriptionAlreadyPending |
            DeltasError::ServerError(_) |
            DeltasError::TransportError(_) |
            DeltasError::BufferFull |
            DeltasError::AlreadyConnected |
            DeltasError::ConnectionClosed |
            DeltasError::ConnectionError(_) |
            DeltasError::Fatal(_) => SynchronizerError::ConnectionError(err.to_string()),
        }
    }
}

#[expect(clippy::struct_excessive_bools, reason = "each bool is an independent feature toggle")]
pub struct ProtocolStateSynchronizer<R: RPCClient, D: DeltasClient> {
    extractor_id: ExtractorIdentity,
    retrieve_balances: bool,
    rpc_client: R,
    deltas_client: D,
    max_retries: u64,
    retry_cooldown: Duration,
    include_snapshots: bool,
    component_tracker: ComponentTracker<R>,
    last_synced_block: Option<BlockHeader>,
    /// The extractor changed instance since the last message was sent, so the tracked components
    /// and the consumer's state belong to another instance. Stays set until a message that starts
    /// from a snapshot of the new instance is sent. Also set when the server could not list the
    /// components at the start, because the first message must load them then, too.
    instance_changed: bool,
    timeout: u64,
    include_tvl: bool,
    compression: bool,
    partial_blocks: bool,
    uses_dci: bool,
    snapshot_jitter: Duration,
    /// Background snapshot tasks spawned for new components. Each task may be in-flight or
    /// finished; completed ones are harvested at the start of each delta iteration and their
    /// results included in that block's message. Running them in the background keeps a slow
    /// snapshot request from delaying the deltas of the tracked components.
    snapshot_tasks: Vec<SnapshotTask>,
    /// Unfiltered deltas buffered while any snapshot task is in-flight, starting from the block
    /// at which the oldest task was spawned. Applied to each snapshot at drain time to reconstruct
    /// the component's current state.
    buffered_deltas: Vec<BlockAggregatedChanges>,
    /// State machine tracking components awaiting their initial snapshot. A component lives here
    /// from the moment it's queued until its snapshot is successfully applied (at which point it
    /// moves into `component_tracker.components`).
    snapshot_queue: HashMap<String, SnapshotStatus>,
    /// Backoff started by a transient background snapshot failure and reset by the next
    /// successful one. It covers the whole extractor because a stale snapshot block or a rate
    /// limit fails every component's request, not only the one that failed.
    snapshot_backoff: Option<SnapshotBackoff>,
    /// Components unpaused while starting, by a consumed message or during the gap before a
    /// restart, that the synchronizer has not acted on yet. It keeps them until it sends the first
    /// message, so a failed start attempt does not lose them. The tracker skips the ones a later
    /// message paused again.
    unpaused_while_starting: HashSet<String>,
    /// Components the consumer may have to drop at the next first message: the ones a restart
    /// stopped tracking because they are paused, and everything the consumer held when the
    /// extractor changed instance. That message reports the ones not tracked again as removed.
    removed_while_starting: HashMap<String, ProtocolComponent>,
}

/// An extractor's background snapshot backoff.
#[derive(Debug, Clone, Copy)]
struct SnapshotBackoff {
    /// When the failure that started this backoff was drained. Results of tasks spawned before
    /// it neither reset nor lengthen the backoff.
    started_at: Instant,
    /// No background snapshot is fetched before this instant.
    retry_at: Instant,
    /// Consecutive transient failures; sets the length of the next backoff.
    failures: u32,
}

#[derive(Clone, PartialEq, Debug)]
pub struct ComponentWithState {
    pub state: ProtocolComponentState,
    pub component: ProtocolComponent,
    pub component_tvl: Option<f64>,
    pub entrypoints: Vec<(EntryPointWithTracingParams, TracingResult)>,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Snapshot {
    pub states: HashMap<String, ComponentWithState>,
    pub vm_storage: HashMap<Bytes, Account>,
}

impl Snapshot {
    fn extend(&mut self, other: Snapshot) {
        self.states.extend(other.states);
        self.vm_storage.extend(other.vm_storage);
    }

    pub fn get_states(&self) -> &HashMap<String, ComponentWithState> {
        &self.states
    }

    pub fn get_vm_storage(&self) -> &HashMap<Bytes, Account> {
        &self.vm_storage
    }
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct StateSyncMessage<H>
where
    H: HeaderLike,
{
    /// The block information for this update.
    pub header: H,
    /// Snapshot for new components.
    pub snapshots: Snapshot,
    /// A single delta contains state updates for all tracked components, as well as additional
    /// information about the system components e.g. newly added components (even below tvl), tvl
    /// updates, balance updates.
    pub deltas: Option<BlockAggregatedChanges>,
    /// Components that stopped being tracked.
    pub removed_components: HashMap<String, ProtocolComponent>,
}

impl<H> StateSyncMessage<H>
where
    H: HeaderLike,
{
    /// Merges `other`, the next message, into this one.
    ///
    /// Only for messages that name the same instance. Consumers apply deltas on top of snapshots,
    /// so the deltas of a former instance would change the snapshot of the next one.
    pub fn merge(mut self, other: Self) -> Self {
        // be careful with removed and snapshots attributes here, these can be ambiguous.
        self.removed_components
            .retain(|k, _| !other.snapshots.states.contains_key(k));
        self.snapshots
            .states
            .retain(|k, _| !other.removed_components.contains_key(k));

        self.snapshots.extend(other.snapshots);
        let deltas = match (self.deltas, other.deltas) {
            (Some(l), Some(r)) => Some(l.merge(r)),
            (None, Some(r)) => Some(r),
            (Some(l), None) => Some(l),
            (None, None) => None,
        };
        self.removed_components
            .extend(other.removed_components);
        Self {
            header: other.header,
            snapshots: self.snapshots,
            deltas,
            removed_components: self.removed_components,
        }
    }
}

/// Tracks the lifecycle of a component's initial snapshot request.
#[derive(Debug, Clone, PartialEq)]
enum SnapshotStatus {
    /// Waiting for the next block boundary before fetching. Only used with partial blocks.
    Deferred,
    /// A background snapshot task has been spawned and is in-flight.
    InFlight,
    /// Waiting for the extractor's snapshot backoff to end; the component is re-queued on the
    /// first delta after it.
    Backoff,
    /// The fetch failed permanently; component is excluded until the synchronizer restarts.
    Blacklisted,
}

struct SnapshotFetchResult {
    components: HashMap<String, ProtocolComponent>,
    /// Ids of the requested components the server reported as paused. `components` leaves
    /// them out.
    paused_component_ids: HashSet<String>,
    contract_ids: HashSet<Bytes>,
    dci_update: DCIUpdate,
    snapshot: Snapshot,
    snapshot_block: u64,
}

struct SnapshotTask {
    component_ids: Vec<String>,
    snapshot_block: u64,
    spawned_at: Instant,
    receiver: oneshot::Receiver<Result<SnapshotFetchResult, SynchronizerError>>,
}

/// Handle for controlling a running synchronizer task.
///
/// This handle provides methods to gracefully shut down the synchronizer
/// and await its completion with a timeout.
pub struct SynchronizerTaskHandle {
    join_handle: JoinHandle<()>,
    close_tx: oneshot::Sender<()>,
}

/// StateSynchronizer
///
/// Used to synchronize the state of a single protocol. The synchronizer is responsible for
/// delivering messages to the client that let him reconstruct subsets of the protocol state.
///
/// This involves deciding which components to track according to the clients preferences,
/// retrieving & emitting snapshots of components which the client has not seen yet and subsequently
/// delivering delta messages for the components that have changed.
impl SynchronizerTaskHandle {
    pub fn new(join_handle: JoinHandle<()>, close_tx: oneshot::Sender<()>) -> Self {
        Self { join_handle, close_tx }
    }

    /// Splits the handle into its join handle and close sender.
    ///
    /// This allows monitoring the task completion separately from controlling shutdown.
    /// The join handle can be used with FuturesUnordered for monitoring, while the
    /// close sender can be used to signal graceful shutdown.
    pub fn split(self) -> (JoinHandle<()>, oneshot::Sender<()>) {
        (self.join_handle, self.close_tx)
    }
}

#[async_trait]
pub trait StateSynchronizer: Send + Sync + 'static {
    async fn initialize(&mut self) -> SyncResult<()>;
    /// Starts the state synchronization, consuming the synchronizer.
    /// Returns a handle for controlling the running task and a receiver for messages.
    async fn start(
        mut self,
    ) -> (SynchronizerTaskHandle, Receiver<SyncResult<StateSyncMessage<BlockHeader>>>);
}

struct FetchSnapshotParams {
    chain: Chain,
    protocol_system: String,
    block_number: u64,
    uses_dci: bool,
    retrieve_balances: bool,
    include_tvl: bool,
    /// The instance every answer must come from, `None` for any.
    instance: Option<String>,
}

/// Fetches a snapshot for given components. If DCI is enabled, also traces entry
/// points and extends `contract_ids` with any contracts they access.
///
/// Returns the snapshot, the DCI update, and the complete set of contract IDs (original +
/// DCI-discovered).
async fn fetch_snapshot<R: RPCClient>(
    rpc_client: &R,
    components: HashMap<String, ProtocolComponent>,
    mut contract_ids: HashSet<Bytes>,
    params: &FetchSnapshotParams,
) -> Result<(Snapshot, DCIUpdate, HashSet<Bytes>), SynchronizerError> {
    if components.is_empty() {
        return Ok((Snapshot::default(), DCIUpdate::default(), contract_ids));
    }

    let component_ids: Vec<String> = components.keys().cloned().collect();

    let (dci_update, entrypoints_result) = if params.uses_dci {
        let result = rpc_client
            .get_traced_entry_points_paginated(
                TracedEntryPointsPaginatedParams::new(
                    params.chain,
                    &params.protocol_system,
                    component_ids.clone(),
                    RPC_CLIENT_CONCURRENCY,
                )
                .with_instance(params.instance.clone()),
            )
            .await?;
        let dci_contracts: HashSet<Bytes> = result
            .values()
            .flat_map(|traces| {
                traces
                    .iter()
                    .flat_map(|(_, tr)| tr.accessed_slots.keys().cloned())
            })
            .collect();
        contract_ids.extend(dci_contracts);
        let eps = result.clone();
        let dci: DCIUpdate = result.into();
        (dci, eps)
    } else {
        (DCIUpdate::default(), HashMap::new())
    };

    let contract_ids_vec: Vec<Bytes> = contract_ids.iter().cloned().collect();
    let request = SnapshotParameters::new(
        params.chain,
        &params.protocol_system,
        &components,
        &contract_ids_vec,
        params.block_number,
    )
    .entrypoints(&entrypoints_result)
    .include_balances(params.retrieve_balances)
    .include_tvl(params.include_tvl)
    .instance(params.instance.as_deref());

    let snapshot = rpc_client
        .get_snapshots(&request, None, RPC_CLIENT_CONCURRENCY)
        .await?;

    Ok((snapshot, dci_update, contract_ids))
}

/// Fetches a snapshot for new components not yet in the tracker. Calls `get_protocol_components`
/// to resolve the components, then delegates to `fetch_snapshot`.
///
/// Leaves out the components the server reports as paused, except those in `unpaused_by_event`:
/// an unpause event is at least as new as the server's answer.
async fn fetch_snapshot_background<R: RPCClient>(
    rpc_client: R,
    component_ids: Vec<String>,
    unpaused_by_event: HashSet<String>,
    params: FetchSnapshotParams,
) -> Result<SnapshotFetchResult, SynchronizerError> {
    if component_ids.is_empty() {
        return Ok(SnapshotFetchResult {
            components: HashMap::new(),
            paused_component_ids: HashSet::new(),
            contract_ids: HashSet::new(),
            dci_update: DCIUpdate::default(),
            snapshot: Snapshot::default(),
            snapshot_block: params.block_number,
        });
    }

    let request = crate::rpc::ProtocolComponentsParams::new(params.chain, &params.protocol_system)
        .with_instance(params.instance.clone())
        .with_component_ids(component_ids);
    let response = rpc_client
        .get_protocol_components(request)
        .await?
        .into_data();
    let paused_component_ids: HashSet<String> = response
        .paused_component_ids()
        .iter()
        .filter(|id| !unpaused_by_event.contains(*id))
        .cloned()
        .collect();
    let components: HashMap<String, ProtocolComponent> = response
        .into_components()
        .into_iter()
        .filter(|pc| !paused_component_ids.contains(&pc.id))
        .map(|pc| (pc.id.clone(), pc))
        .collect();

    let contract_ids: HashSet<Bytes> = components
        .values()
        .flat_map(|c| c.contract_addresses.iter().cloned())
        .collect();

    let snapshot_block = params.block_number;
    let (snapshot, dci_update, contract_ids) =
        fetch_snapshot(&rpc_client, components.clone(), contract_ids, &params).await?;

    Ok(SnapshotFetchResult {
        components,
        paused_component_ids,
        contract_ids,
        dci_update,
        snapshot,
        snapshot_block,
    })
}

impl<R, D> ProtocolStateSynchronizer<R, D>
where
    // TODO: Consider moving these constraints directly to the
    // client...
    R: RPCClient + Clone + Send + Sync + 'static,
    D: DeltasClient + Clone + Send + Sync + 'static,
{
    /// Creates a new state synchronizer.
    #[expect(
        clippy::too_many_arguments,
        reason = "public API; grouping the arguments into a params struct or builder is a breaking change"
    )]
    #[expect(
        clippy::needless_pass_by_value,
        clippy::fn_params_excessive_bools,
        reason = "public API; taking `&ExtractorIdentity` and replacing the bool flags with an options type are breaking changes"
    )]
    pub fn new(
        extractor_id: ExtractorIdentity,
        retrieve_balances: bool,
        component_filter: ComponentFilter,
        max_retries: u64,
        retry_cooldown: Duration,
        include_snapshots: bool,
        include_tvl: bool,
        compression: bool,
        rpc_client: R,
        deltas_client: D,
        timeout: u64,
    ) -> Self {
        Self {
            extractor_id: extractor_id.clone(),
            retrieve_balances,
            rpc_client: rpc_client.clone(),
            include_snapshots,
            deltas_client,
            component_tracker: ComponentTracker::new(
                extractor_id.chain,
                extractor_id.name.as_str(),
                component_filter,
                rpc_client,
            ),
            max_retries,
            retry_cooldown,
            last_synced_block: None,
            instance_changed: false,
            timeout,
            include_tvl,
            compression,
            partial_blocks: false,
            uses_dci: false,
            snapshot_jitter: DEFAULT_SNAPSHOT_JITTER,
            snapshot_tasks: Vec::new(),
            buffered_deltas: Vec::new(),
            snapshot_queue: HashMap::new(),
            snapshot_backoff: None,
            unpaused_while_starting: HashSet::new(),
            removed_while_starting: HashMap::new(),
        }
    }

    /// Sets whether this protocol uses Dynamic Contract Indexing (DCI).
    /// When true, entrypoints will be fetched during snapshot retrieval.
    pub fn with_dci(mut self, uses_dci: bool) -> Self {
        self.uses_dci = uses_dci;
        self
    }

    /// Enables receiving partial block updates.
    pub fn with_partial_blocks(mut self, partial_blocks: bool) -> Self {
        self.partial_blocks = partial_blocks;
        self
    }

    /// Sets the maximum random delay before a restarted synchronizer requests a snapshot.
    ///
    /// After a restart that needs a snapshot, the synchronizer waits a random time in
    /// `[0, jitter]` before it requests the snapshot. The first start has no delay.
    /// A `jitter` below [`MIN_SNAPSHOT_JITTER`] is raised to it.
    pub fn with_snapshot_jitter(mut self, jitter: Duration) -> Self {
        if jitter < MIN_SNAPSHOT_JITTER {
            warn!(
                extractor_id=%self.extractor_id,
                requested_ms=jitter.as_millis(),
                min_ms=MIN_SNAPSHOT_JITTER.as_millis(),
                "Snapshot jitter is below the minimum; using the minimum"
            );
        }
        self.snapshot_jitter = jitter.max(MIN_SNAPSHOT_JITTER);
        self
    }

    /// Main method that does all the work.
    ///
    /// ## Return Value
    ///
    /// Returns a `Result` where:
    /// - `Ok(())` - Synchronization completed successfully (usually due to close signal)
    /// - `Err((error, None))` - Error occurred AND close signal was received (don't retry)
    /// - `Err((error, Some(end_rx)))` - Error occurred but close signal was NOT received (can
    ///   retry)
    ///
    /// The returned `end_rx` (if any) should be reused for retry attempts since the close
    /// signal may still arrive and we want to remain cancellable across retries.
    ///
    /// If the first block needs a snapshot, the synchronizer discards deltas for
    /// `snapshot_delay` and requests the snapshot at the first block after the delay.
    #[instrument(skip(self, block_tx, end_rx), fields(extractor_id = %self.extractor_id))]
    async fn state_sync(
        &mut self,
        block_tx: &Sender<SyncResult<StateSyncMessage<BlockHeader>>>,
        mut end_rx: oneshot::Receiver<()>,
        snapshot_delay: Duration,
    ) -> Result<(), Box<SyncError>> {
        // initialisation
        let subscription_options = SubscriptionOptions::new()
            .with_state(self.include_snapshots)
            .with_compression(self.compression)
            .with_partial_blocks(self.partial_blocks);
        let (subscription_id, mut msg_rx) = match self
            .deltas_client
            .subscribe(self.extractor_id.clone(), subscription_options)
            .await
        {
            Ok(result) => result,
            Err(e) => return Err(Box::new((e.into(), Some(end_rx)))),
        };
        self.component_tracker
            .forget_pause_events();

        let result = async {
            info!("Waiting for deltas...");
            // Track the last seen block number such that we know when we get the first partial
            let mut last_block_number: Option<u64> = None;

            // Outer loop: find a suitable first block and fetch its snapshot. Retries within the
            // same subscription when the snapshot endpoint rejects the block as too old — this
            // happens after a server restart whose persisted state is outside the plan retention
            // window. Consuming the stale delta and waiting for the next one lets the server catch
            // up without tearing down the WS subscription and rebuilding state from scratch.
            const MAX_STALE_RETRIES: u32 = 5;
            let mut stale_retries: u32 = 0;
            // Messages keep arriving during the delay, so we discard them instead of sleeping:
            // a sleep would overflow the subscription buffer on fast chains.
            let mut snapshot_not_before: Option<Instant> = None;
            let (mut msg, header) = 'init: loop {
                let mut warned_waiting_for_new_block = false;
                let mut warned_skipping_synced = false;
                let mut first_msg = loop {
                    let mut msg = select! {
                        deltas_result = timeout(Duration::from_secs(self.timeout), msg_rx.recv()) => {
                            deltas_result
                                .map_err(|_elapsed| {
                                    SynchronizerError::Timeout(format!(
                                        "First deltas took longer than {t}s to arrive",
                                        t = self.timeout
                                    ))
                                })?
                                .ok_or_else(|| {
                                    SynchronizerError::ConnectionError(
                                        "Deltas channel closed before first message".to_string(),
                                    )
                                })?
                        },
                        _ = &mut end_rx => {
                            info!("Received close signal while waiting for first deltas");
                            return Ok(());
                        }
                    };

                    self.observe_instance(&mut msg);
                    // The server sends each pause once, so record it even from a skipped message.
                    self.component_tracker.record_pause_events(&msg);
                    self.unpaused_while_starting
                        .extend(msg.unpaused_components.iter().cloned());

                    let incoming: BlockHeader = (&msg).into();

                    // Determine if this message is a candidate for starting synchronization.
                    // In partial mode, we wait for a new block to start (block number increases).
                    // In non-partial mode, all messages are candidates.
                    let is_new_block_candidate = if self.partial_blocks {
                        match msg.partial_block_index {
                            None => {
                                // If we get a full block, it is a candidate
                                last_block_number = Some(incoming.number);
                                true
                            }
                            Some(current_partial_idx) => {
                                let is_new_block = last_block_number
                                    .map(|prev_block| incoming.number > prev_block)
                                    .unwrap_or(false);

                                if !warned_waiting_for_new_block {
                                    info!(
                                        extractor=%self.extractor_id,
                                        block=incoming.number,
                                        partial_idx=current_partial_idx,
                                        "Syncing. Waiting for new block to start"
                                    );
                                    warned_waiting_for_new_block = true;
                                }
                                last_block_number = Some(incoming.number);
                                is_new_block
                            }
                        }
                    } else {
                        true // Non-partial mode: all messages are candidates
                    };

                    if !is_new_block_candidate {
                        continue;
                    }

                    // Check if we've already synced this block (applies to both modes)
                    if let Some(current) = &self.last_synced_block {
                        if current.number >= incoming.number && !self.is_next_expected(&incoming) {
                            if !warned_skipping_synced {
                                info!(extractor=%self.extractor_id, from=incoming.number, to=current.number, "Syncing. Skipping already synced block");
                                warned_skipping_synced = true;
                            }
                            continue;
                        }
                    }
                    match snapshot_not_before {
                        Some(not_before) if Instant::now() < not_before => continue,
                        None if !snapshot_delay.is_zero() && !self.is_next_expected(&incoming) => {
                            info!(
                                extractor=%self.extractor_id,
                                delay_ms=snapshot_delay.as_millis(),
                                "Syncing. Delaying snapshot request"
                            );
                            snapshot_not_before = Some(Instant::now() + snapshot_delay);
                            continue;
                        }
                        _ => {}
                    }
                    break msg;
                };

                let header: BlockHeader = (&first_msg).into();
                if self.instance_changed {
                    self.reload_components().await?;
                    // The list can name an instance that the message does not.
                    first_msg
                        .instance
                        .clone_from(&self.component_tracker.instance);
                }
                self.apply_missed_pauses(&header).await?;
                self.filter_deltas(&mut first_msg);

                // initial snapshot
                info!(height = first_msg.get_block().number, "First deltas received");
                let deltas_msg = StateSyncMessage {
                    header: header.clone(),
                    snapshots: Default::default(),
                    deltas: Some(first_msg),
                    removed_components: HashMap::new(),
                };

                // If possible skip retrieving snapshots
                if !self.is_next_expected(&header) {
                    info!("Retrieving snapshot");
                    // With partial blocks, the server only has full blocks in its buffer; pass the
                    // previous block's header so we request state at N-1, then merge with deltas.
                    let snapshot_header = if self.partial_blocks && header.number > 0 {
                        BlockHeader {
                            number: header.number - 1,
                            hash: header.parent_hash.clone(),
                            ..Default::default()
                        }
                    } else {
                        BlockHeader { revert: false, ..header.clone() }
                    };
                    let component_ids =
                        self.component_tracker.get_tracked_component_ids();
                    let init_snapshot = if !self.include_snapshots ||
                        component_ids.is_empty()
                    {
                        Snapshot::default()
                    } else {
                        // Fetch initial snapshots
                        let components: HashMap<_, _> = self
                            .component_tracker
                            .components
                            .iter()
                            .filter(|(id, _)| component_ids.contains(id))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        let contract_ids: HashSet<Bytes> = self
                            .component_tracker
                            .get_contracts_by_component(&component_ids)
                            .into_iter()
                            .collect();
                        let fetch_params = FetchSnapshotParams {
                            chain: self.extractor_id.chain,
                            protocol_system: self.extractor_id.name.clone(),
                            block_number: snapshot_header.number,
                            uses_dci: self.uses_dci,
                            retrieve_balances: self.retrieve_balances,
                            include_tvl: self.include_tvl,
                            instance: self.component_tracker.instance.clone(),
                        };
                        match fetch_snapshot(
                            &self.rpc_client,
                            components,
                            contract_ids,
                            &fetch_params,
                        )
                        .await
                        {
                            Ok((snap, dci_update, _)) => {
                                self.component_tracker
                                    .process_entrypoints(&dci_update);
                                snap
                            }
                            Err(SynchronizerError::RPCError(
                                crate::rpc::RPCError::StaleBlock(reason),
                            )) => {
                                stale_retries += 1;
                                if stale_retries > MAX_STALE_RETRIES {
                                    return Err(SynchronizerError::RPCError(
                                        crate::rpc::RPCError::StaleBlock(reason),
                                    ));
                                }
                                // The server's persisted state for this block is outside
                                // the plan retention window. Discard this delta and wait
                                // for a fresher block from the same subscription rather
                                // than restarting from scratch.
                                warn!(
                                    block = header.number,
                                    stale_retries,
                                    %reason,
                                    "Snapshot block is outside server retention \
                                     window; waiting for a more recent block"
                                );
                                continue 'init;
                            }
                            Err(e) => return Err(e),
                        }
                    };
                    let n_components = self.component_tracker.components.len();
                    let n_snapshots = init_snapshot.states.len();
                    info!(
                        n_components,
                        n_snapshots,
                        "Initial snapshot retrieved, starting delta message feed"
                    );
                    let snapshot_msg = StateSyncMessage {
                        header: snapshot_header,
                        snapshots: init_snapshot,
                        deltas: None,
                        removed_components: HashMap::new(),
                    };
                    break 'init (snapshot_msg.merge(deltas_msg), header);
                }
                break 'init (deltas_msg, header);
            };

            if self.instance_changed {
                self.complete_instance_change(&mut msg);
            }
            // The attempt that is sent may track a component again that an earlier one stopped.
            let tracked = &self.component_tracker.components;
            self.removed_while_starting
                .retain(|id, _| !tracked.contains_key(id));
            msg.removed_components
                .extend(std::mem::take(&mut self.removed_while_starting));
            self.unpaused_while_starting.clear();
            block_tx.send(Ok(msg)).await?;
            self.last_synced_block = Some(header);
            self.instance_changed = false;
            loop {
                select! {
                    deltas_opt = msg_rx.recv() => {
                        if let Some(mut deltas) = deltas_opt {
                            // The restart takes the snapshot, spread over the clients like after
                            // a server restart.
                            if let Some(instance) = self.observe_instance(&mut deltas) {
                                return Err(SynchronizerError::InstanceChanged(instance));
                            }
                            let header: BlockHeader = (&deltas).into();
                            debug!(block_number=?header.number, "Received delta message");

                            // Filter before draining: it records the block's pauses, so the drain
                            // drops a snapshot whose component this block pauses.
                            let (to_add, to_remove) =
                                self.component_tracker.filter_updated_components(&deltas);

                            // Buffer unfiltered delta while any snapshot task is in-flight.
                            if !self.snapshot_tasks.is_empty() {
                                self.buffered_deltas.push(deltas.clone());
                            }

                            let background_snapshots = self.drain_completed_snapshots();

                            // Trim buffered_deltas: discard blocks no longer needed by any pending task.
                            if self.snapshot_tasks.is_empty() {
                                self.buffered_deltas.clear();
                            } else {
                                let oldest_pending_block = self
                                    .snapshot_tasks
                                    .iter()
                                    .map(|p| p.snapshot_block)
                                    .min()
                                    .unwrap_or(u64::MAX);
                                self.buffered_deltas
                                    .retain(|d| d.block.number > oldest_pending_block);
                            }

                            let (snapshots, removed_components) = {
                                self.remove_from_backoff(&to_remove);

                                // Once the backoff has ended, take the waiting components out of
                                // `snapshot_queue`, so the `truly_new` filter below treats them
                                // like brand-new components. TVL changes are not re-emitted, so
                                // without this a component that failed transiently would never be
                                // retried.
                                let retry_ids: Vec<String> = if self.in_snapshot_backoff() {
                                    Vec::new()
                                } else {
                                    self.snapshot_queue
                                        .extract_if(|_, s| matches!(s, SnapshotStatus::Backoff))
                                        .map(|(id, _)| id)
                                        .collect()
                                };

                                // Components not yet tracked and not in the staged state machine
                                // (not in-flight, not deferred, not blacklisted). Merges
                                // delta-triggered new components with transient retries; `seen`
                                // deduplicates the two sources.
                                let truly_new: Vec<String> = {
                                    let mut seen = HashSet::new();
                                    to_add
                                        .iter()
                                        .chain(retry_ids.iter())
                                        .filter(|id| {
                                            !self.component_tracker
                                                .components
                                                .contains_key(id.as_str())
                                                && !self
                                                    .snapshot_queue
                                                    .contains_key(id.as_str())
                                                && seen.insert(id.as_str())
                                        })
                                        .cloned()
                                        .collect()
                                };

                                if self.partial_blocks {
                                    let is_new_block = self
                                        .last_synced_block
                                        .as_ref()
                                        .map(|b| header.number > b.number)
                                        .unwrap_or(true);

                                    let has_deferred = self
                                        .snapshot_queue
                                        .values()
                                        .any(|s| matches!(s, SnapshotStatus::Deferred));
                                    if is_new_block && has_deferred && header.number > 0 {
                                        // Block number incremented: the previous block is
                                        // complete. Fire deferred components at that block's
                                        // height.
                                        let to_fire: Vec<String> = self
                                            .snapshot_queue
                                            .iter()
                                            .filter(|(_, s)| matches!(s, SnapshotStatus::Deferred))
                                            .map(|(id, _)| id.clone())
                                            .collect();
                                        for id in &to_fire {
                                            self.snapshot_queue.remove(id);
                                        }
                                        let snapshot_header = BlockHeader {
                                            number: header.number - 1,
                                            hash: header.parent_hash.clone(),
                                            ..Default::default()
                                        };
                                        debug!(
                                            components = ?to_fire,
                                            extractor = %self.extractor_id.name,
                                            snapshot_block = header.number - 1,
                                            "snapshot_deferred_to_background"
                                        );
                                        self.spawn_snapshot_task(
                                            to_fire,
                                            &snapshot_header,
                                            &deltas,
                                        );
                                    }

                                    // Accumulate truly_new into the deferred set for the current
                                    // block; they will be fired when the next block arrives,
                                    // unless a snapshot backoff is running, in which case they
                                    // move to `Backoff`.
                                    for id in truly_new {
                                        self.snapshot_queue
                                            .insert(id, SnapshotStatus::Deferred);
                                    }
                                } else if !truly_new.is_empty() {
                                    debug!(
                                        components = ?truly_new,
                                        extractor = %self.extractor_id.name,
                                        block_number = ?header.number,
                                        "snapshot_deferred_to_background"
                                    );
                                    let snapshot_header =
                                        BlockHeader { revert: false, ..header.clone() };
                                    self.spawn_snapshot_task(truly_new, &snapshot_header, &deltas);
                                }

                                let snapshots = background_snapshots;

                                let removed_components = if !to_remove.is_empty() {
                                    self.component_tracker.stop_tracking(&to_remove)
                                } else {
                                    Default::default()
                                };

                                (snapshots, removed_components)
                            };

                            // Update entrypoints on the tracker (affects which contracts are tracked for DCI).
                            self.component_tracker.process_entrypoints(&deltas.dci_update);

                            // Filter deltas by currently tracked components / contracts.
                            self.filter_deltas(&mut deltas);
                            let n_changes = deltas.n_changes();

                            let next = StateSyncMessage {
                                header: header.clone(),
                                snapshots,
                                deltas: Some(deltas),
                                removed_components,
                            };
                            block_tx.send(Ok(next)).await?;
                            self.last_synced_block = Some(header.clone());

                            debug!(block_number=?header.number, n_changes, "Finished processing delta message");
                        } else {
                            return Err(SynchronizerError::ConnectionError("Deltas channel closed".to_string()));
                        }
                    },
                    _ = &mut end_rx => {
                        info!("Received close signal during state_sync");
                        return Ok(());
                    }
                }
            }
        }.await;

        // This cleanup code now runs regardless of how the function exits (error or channel close)
        warn!(last_synced_block = ?&self.last_synced_block, "Deltas processing ended.");
        if let Err(err) = self
            .deltas_client
            .unsubscribe(subscription_id)
            .await
        {
            warn!(err=?err, "Unsubscribing from deltas on cleanup failed!");
        }

        // Handle the result: if it succeeded, we're done. If it errored, we need to determine
        // whether the end_rx was consumed (close signal received) or not
        match result {
            Ok(()) => Ok(()), // Success, likely due to close signal
            Err(e) => {
                // The error came from the inner async block. Since the async block
                // can receive close signals (which would return Ok), any error means
                // the close signal was NOT received, so we can return the end_rx for retry
                Err(Box::new((e, Some(end_rx))))
            }
        }
    }

    /// Applies `self.buffered_deltas` to `snapshot`, updating attributes, balances, and contract
    /// storage for deltas strictly after `snapshot_block`.
    fn apply_deltas_to_snapshot(
        &self,
        snapshot: &mut Snapshot,
        snapshot_block: u64,
        contract_ids: &HashSet<Bytes>,
    ) {
        for delta in &self.buffered_deltas {
            if delta.block.number <= snapshot_block {
                continue;
            }
            for (component_id, state_delta) in &delta.state_deltas {
                if let Some(cws) = snapshot.states.get_mut(component_id) {
                    cws.state.attributes.extend(
                        state_delta
                            .updated_attributes
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone())),
                    );
                    for key in &state_delta.deleted_attributes {
                        cws.state.attributes.remove(key);
                    }
                }
            }
            for (component_id, token_balances) in &delta.component_balances {
                if let Some(cws) = snapshot.states.get_mut(component_id) {
                    for (token, bal) in token_balances {
                        cws.state
                            .balances
                            .insert(token.clone(), bal.balance.clone());
                    }
                }
            }
            for (address, account_delta) in &delta.account_deltas {
                if contract_ids.contains(address) {
                    if let Some(account) = snapshot.vm_storage.get_mut(address) {
                        account.slots.extend(
                            account_delta
                                .slots
                                .iter()
                                .filter_map(|(k, v)| {
                                    v.as_ref()
                                        .map(|v| (k.clone(), v.clone()))
                                }),
                        );
                        if let Some(balance) = &account_delta.balance {
                            account.native_balance = balance.clone();
                        }
                        if let Some(code) = account_delta.code() {
                            account.code = code.clone();
                        }
                    }
                }
            }
        }
    }

    /// Returns true while the extractor's snapshot backoff runs.
    fn in_snapshot_backoff(&self) -> bool {
        self.snapshot_backoff
            .is_some_and(|backoff| Instant::now() < backoff.retry_at)
    }

    /// Marks `component_ids` as `SnapshotStatus::Backoff` in `snapshot_queue`, to be fetched when
    /// the backoff ends.
    fn queue_in_backoff(&mut self, component_ids: Vec<String>) {
        debug!(
            components = ?component_ids,
            extractor = %self.extractor_id.name,
            "snapshot_queued_in_backoff"
        );
        for id in component_ids {
            self.snapshot_queue
                .insert(id, SnapshotStatus::Backoff);
        }
    }

    /// Removes the components of `component_ids` that wait for the snapshot backoff from the
    /// queue, so they are not fetched when it ends.
    fn remove_from_backoff(&mut self, component_ids: &[String]) {
        for id in component_ids {
            if self.snapshot_queue.get(id) == Some(&SnapshotStatus::Backoff) {
                self.snapshot_queue.remove(id);
            }
        }
    }

    /// Spawns a background snapshot task for `component_ids` at `snapshot_header`. If no other
    /// task is already in-flight, starts buffering deltas from `current_delta` so the snapshot
    /// can be brought up to date when the task drains. While a snapshot backoff runs, queues the
    /// components to wait for it instead.
    fn spawn_snapshot_task(
        &mut self,
        component_ids: Vec<String>,
        snapshot_header: &BlockHeader,
        current_delta: &BlockAggregatedChanges,
    ) {
        if self.in_snapshot_backoff() {
            return self.queue_in_backoff(component_ids);
        }
        let snapshot_block = snapshot_header.number;

        if self.snapshot_tasks.is_empty() {
            self.buffered_deltas
                .push(current_delta.clone());
        }

        let (mut tx, rx) = oneshot::channel();
        let rpc = self.rpc_client.clone();
        let bg_params = FetchSnapshotParams {
            chain: self.extractor_id.chain,
            protocol_system: self.extractor_id.name.clone(),
            block_number: snapshot_block,
            uses_dci: self.uses_dci,
            retrieve_balances: self.retrieve_balances,
            include_tvl: self.include_tvl,
            instance: self.component_tracker.instance.clone(),
        };
        let ids = component_ids.clone();
        let unpaused_by_event: HashSet<String> = component_ids
            .iter()
            .filter(|id| {
                self.component_tracker
                    .unpaused_by_event(id)
            })
            .cloned()
            .collect();
        tokio::spawn(async move {
            // An instance change drops the receiver: stop asking for the former instance.
            let result = select! {
                result = fetch_snapshot_background(rpc, ids, unpaused_by_event, bg_params) => result,
                () = tx.closed() => return,
            };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "without a receiver nobody needs the result"
            )]
            let _ = tx.send(result);
        });
        for id in &component_ids {
            self.snapshot_queue
                .insert(id.clone(), SnapshotStatus::InFlight);
        }
        self.snapshot_tasks.push(SnapshotTask {
            component_ids,
            snapshot_block,
            spawned_at: Instant::now(),
            receiver: rx,
        });
    }

    /// Drains any background snapshot tasks that have completed. Returns a `Snapshot` containing
    /// all ready results, with buffered deltas applied to bring each snapshot up to date.
    fn drain_completed_snapshots(&mut self) -> Snapshot {
        let mut result = Snapshot::default();
        let pending = std::mem::take(&mut self.snapshot_tasks);

        for mut p in pending {
            match p.receiver.try_recv() {
                Ok(Ok(mut fetch_result)) => {
                    debug!(
                        components = ?p.component_ids,
                        extractor = %self.extractor_id.name,
                        "snapshot_background_ready"
                    );
                    for id in &p.component_ids {
                        self.snapshot_queue.remove(id);
                    }
                    // A task spawned before the backoff started says nothing about whether the
                    // failure that started it has cleared.
                    if self
                        .snapshot_backoff
                        .is_none_or(|backoff| p.spawned_at >= backoff.started_at)
                    {
                        self.snapshot_backoff = None;
                    }
                    self.apply_fetch_pauses(&mut fetch_result);
                    let new_component_ids: Vec<String> = fetch_result
                        .components
                        .keys()
                        .cloned()
                        .collect();
                    self.component_tracker
                        .components
                        .extend(fetch_result.components);
                    self.component_tracker
                        .process_entrypoints(&fetch_result.dci_update);
                    self.component_tracker
                        .update_contracts(new_component_ids);
                    let mut snapshot = fetch_result.snapshot;
                    self.apply_deltas_to_snapshot(
                        &mut snapshot,
                        fetch_result.snapshot_block,
                        &fetch_result.contract_ids,
                    );
                    result.extend(snapshot);
                }
                Ok(Err(e)) => {
                    if e.is_transient() {
                        let now = Instant::now();
                        // A task spawned before the backoff started failed for the same reason,
                        // so it does not lengthen the backoff.
                        let backoff = match self.snapshot_backoff {
                            Some(current) if p.spawned_at < current.started_at => current,
                            previous => {
                                let failures = previous.map_or(0, |b| b.failures) + 1;
                                SnapshotBackoff {
                                    started_at: now,
                                    retry_at: now + snapshot_backoff_duration(failures),
                                    failures,
                                }
                            }
                        };
                        self.snapshot_backoff = Some(backoff);
                        warn!(
                            components = ?p.component_ids,
                            extractor = %self.extractor_id.name,
                            err = %e,
                            failures = backoff.failures,
                            retry_in = ?backoff.retry_at.saturating_duration_since(now),
                            "Background snapshot fetch failed transiently; backing off"
                        );
                        self.queue_in_backoff(p.component_ids);
                    } else {
                        warn!(
                            components = ?p.component_ids,
                            extractor = %self.extractor_id.name,
                            err = %e,
                            "Background snapshot fetch failed permanently; \
                             components blacklisted until restart"
                        );
                        for id in &p.component_ids {
                            self.snapshot_queue
                                .insert(id.clone(), SnapshotStatus::Blacklisted);
                        }
                    }
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    self.snapshot_tasks.push(p);
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    warn!(
                        components = ?p.component_ids,
                        extractor = %self.extractor_id.name,
                        "Background snapshot task dropped before sending result"
                    );
                    for id in &p.component_ids {
                        self.snapshot_queue.remove(id);
                    }
                }
            }
        }

        result
    }

    /// Applies the pauses and unpauses the synchronizer has not acted on before its first message.
    /// They come from the messages consumed while looking for the first block, whose unpauses are
    /// in `unpaused_while_starting`. On a restart after a gap, it also asks the server, because the
    /// pauses of the missed blocks never reached the client. After an instance change it does not:
    /// `reload_components` has just asked.
    ///
    /// Starts tracking the unpaused components that pass the filter, and stops tracking the paused
    /// ones. When no snapshot follows the first message, it queues the unpaused components instead,
    /// so the next block fetches their snapshot in the background. On a restart, it adds the
    /// stopped components to `removed_while_starting`, so the first message reports them as
    /// removed. On the first start it does not, because the consumer never received them.
    async fn apply_missed_pauses(
        &mut self,
        first_header: &BlockHeader,
    ) -> Result<(), SynchronizerError> {
        if self.last_synced_block.is_some() &&
            !self.instance_changed &&
            !self.is_next_expected(first_header)
        {
            let unpaused = self
                .component_tracker
                .refresh_paused()
                .await?;
            self.unpaused_while_starting
                .extend(unpaused);
        }

        let to_add = self
            .component_tracker
            .unpaused_to_track(&self.unpaused_while_starting)
            .await?;
        if self.is_next_expected(first_header) {
            // No snapshot follows, so queue them like components whose backoff has ended: the
            // next block fetches their snapshot in the background.
            for id in to_add {
                self.snapshot_queue
                    .insert(id, SnapshotStatus::Backoff);
            }
        } else if !to_add.is_empty() {
            self.component_tracker
                .start_tracking(&to_add.iter().collect::<Vec<_>>())
                .await?;
        }

        let removed = self
            .component_tracker
            .stop_tracking_paused();
        if self.last_synced_block.is_some() {
            self.removed_while_starting
                .extend(removed);
        }
        Ok(())
    }

    /// Records the components a finished background fetch found paused, and removes every paused
    /// component from the result's components and states. Their contract storage stays in the
    /// result.
    ///
    /// While the fetch ran, a block may have paused a component it returned, or unpaused one it
    /// found paused. It queues the components unpaused that way, so the next block fetches them
    /// again.
    fn apply_fetch_pauses(&mut self, fetch_result: &mut SnapshotFetchResult) {
        let (refetch, paused): (HashSet<String>, HashSet<String>) =
            std::mem::take(&mut fetch_result.paused_component_ids)
                .into_iter()
                .partition(|id| {
                    self.component_tracker
                        .unpaused_by_event(id)
                });
        self.component_tracker
            .record_paused(paused);
        // The fetch left these out and the event that unpaused them found them in flight, so
        // queue them like components whose backoff has ended: the next block fetches them again.
        for id in refetch {
            self.snapshot_queue
                .insert(id, SnapshotStatus::Backoff);
        }

        let dropped = self
            .component_tracker
            .drop_paused_from(&mut fetch_result.components);
        for id in &dropped {
            fetch_result.snapshot.states.remove(id);
        }
    }

    /// Records the instance `msg` names, and returns it if the state held so far may belong to
    /// another one.
    ///
    /// A message without an instance comes from a server that does not send it. It says nothing
    /// about a change, so the instance of the earlier messages stays the one to compare with.
    /// `msg` gets that instance, so that the feed sees the same changes when it merges messages.
    ///
    /// The first instance named is a change when a message was sent before: that message may come
    /// from any instance.
    fn observe_instance(&mut self, msg: &mut BlockAggregatedChanges) -> Option<String> {
        let Some(incoming) = &msg.instance else {
            msg.instance
                .clone_from(&self.component_tracker.instance);
            return None;
        };
        if self.component_tracker.instance.as_ref() == Some(incoming) {
            return None;
        }
        let former = self
            .component_tracker
            .instance
            .replace(incoming.clone());
        if former.is_none() && self.last_synced_block.is_none() {
            return None;
        }
        // Until a message is sent, a later change finds components the consumer never received.
        if !self.instance_changed && self.last_synced_block.is_some() {
            self.removed_while_starting.extend(
                self.component_tracker
                    .components
                    .clone(),
            );
        }
        self.instance_changed = true;
        // The former instance's pauses and unpauses do not apply to this one.
        self.component_tracker
            .forget_pause_events();
        self.unpaused_while_starting.clear();
        Some(incoming.clone())
    }

    /// Replaces the components and the queued snapshots of the former instance with the components
    /// of the current one.
    async fn reload_components(&mut self) -> Result<(), SynchronizerError> {
        self.snapshot_tasks.clear();
        self.buffered_deltas.clear();
        self.snapshot_queue.clear();
        self.component_tracker
            .initialise_components()
            .await?;
        Ok(())
    }

    /// Makes `msg`, the first message built from the new instance, replace every component of the
    /// former one.
    ///
    /// The server can leave the state of a tracked component out of a snapshot. The consumer would
    /// apply the new instance's deltas to the state it holds, so such a component is not tracked
    /// until a background snapshot adds it. Without snapshots, `new_protocol_components` names the
    /// components of the new instance instead, unless the consumer has received nothing yet.
    fn complete_instance_change(&mut self, msg: &mut StateSyncMessage<BlockHeader>) {
        let components = &self.component_tracker.components;
        if !self.include_snapshots {
            if self.last_synced_block.is_some() {
                if let Some(deltas) = &mut msg.deltas {
                    deltas
                        .new_protocol_components
                        .extend(components.clone());
                }
            }
            return;
        }
        let without_state: Vec<String> = components
            .keys()
            .filter(|id| !msg.snapshots.states.contains_key(*id))
            .cloned()
            .collect();
        self.component_tracker
            .stop_tracking(&without_state);
        if let Some(deltas) = &mut msg.deltas {
            self.filter_deltas(deltas);
        }
        self.queue_in_backoff(without_state);
    }

    /// Whether `incoming` continues the state the consumer holds, so no snapshot is needed.
    fn is_next_expected(&self, incoming: &BlockHeader) -> bool {
        if self.instance_changed {
            return false;
        }
        if let Some(block) = self.last_synced_block.as_ref() {
            return incoming.parent_hash == block.hash;
        }
        false
    }
    fn filter_deltas(&self, deltas: &mut BlockAggregatedChanges) {
        deltas.filter_by_component(|id| {
            self.component_tracker
                .components
                .contains_key(id)
        });
        deltas.filter_by_contract(|id| {
            self.component_tracker
                .contracts
                .contains(id)
        });
    }
}

#[async_trait]
impl<R, D> StateSynchronizer for ProtocolStateSynchronizer<R, D>
where
    R: RPCClient + Clone + Send + Sync + 'static,
    D: DeltasClient + Clone + Send + Sync + 'static,
{
    async fn initialize(&mut self) -> SyncResult<()> {
        info!("Retrieving relevant protocol components");
        match self
            .component_tracker
            .initialise_components()
            .await
        {
            Ok(()) => {}
            // An error here would stop every other extractor of the client from starting.
            Err(err @ RPCError::NotReady { .. }) => {
                warn!(
                    extractor = %self.extractor_id,
                    %err,
                    "Server cannot list the components yet; loading them with the first message"
                );
                self.instance_changed = true;
                return Ok(());
            }
            Err(err) => return Err(err.into()),
        }
        info!(
            n_components = self.component_tracker.components.len(),
            n_contracts = self.component_tracker.contracts.len(),
            extractor = %self.extractor_id,
            "Finished retrieving components",
        );

        Ok(())
    }

    async fn start(
        mut self,
    ) -> (SynchronizerTaskHandle, Receiver<SyncResult<StateSyncMessage<BlockHeader>>>) {
        let (tx, rx) = channel(SYNC_CHANNEL_CAPACITY);
        let (end_tx, end_rx) = oneshot::channel::<()>();

        let jh = tokio::spawn(async move {
            let mut retry_count = 0;
            let mut current_end_rx = end_rx;
            let mut final_error = None;

            while retry_count < self.max_retries {
                info!(extractor_id=%&self.extractor_id, retry_count, "(Re)starting synchronization loop");

                let prev_block = self
                    .last_synced_block
                    .as_ref()
                    .map(|h| h.number);
                // Restarts of many clients happen at once after a server or extractor restart;
                // a random delay spreads their snapshot requests. A stream that requests no
                // snapshot puts no load to spread and would only lose deltas.
                let requests_snapshot = self.include_snapshots &&
                    !self
                        .component_tracker
                        .components
                        .is_empty();
                let snapshot_delay = if prev_block.is_some() && requests_snapshot {
                    rand::thread_rng().gen_range(Duration::ZERO..=self.snapshot_jitter)
                } else {
                    Duration::ZERO
                };
                let res = self
                    .state_sync(&tx, current_end_rx, snapshot_delay)
                    .await;
                let made_progress = self
                    .last_synced_block
                    .as_ref()
                    .map(|h| h.number) >
                    prev_block;
                match res {
                    Ok(()) => {
                        info!(
                            extractor_id=%&self.extractor_id,
                            retry_count,
                            "State synchronization exited cleanly"
                        );
                        return;
                    }
                    Err(e) => {
                        let (e, maybe_end_rx) = *e;
                        warn!(
                            extractor_id=%&self.extractor_id,
                            retry_count,
                            error=%e,
                            "State synchronization errored!"
                        );

                        // If we have the end_rx back, we can retry
                        if let Some(recovered_end_rx) = maybe_end_rx {
                            current_end_rx = recovered_end_rx;

                            if let SynchronizerError::ConnectionClosed = e {
                                // break synchronization loop if websocket client is dead
                                error!(
                                    "Websocket connection closed. State synchronization exiting."
                                );
                                if let Err(SendError(Err(e))) = tx.send(Err(e)).await {
                                    warn!(error = ?e, "consumer is gone; dropping the error that ends the task");
                                }
                                return;
                            }
                            // Store error in case this is our last retry
                            final_error = Some(e);
                        } else {
                            // Close signal was received, exit cleanly
                            info!(extractor_id=%&self.extractor_id, "Received close signal, exiting.");
                            return;
                        }
                    }
                }
                // A run that processed blocks is a healthy run — reset the counter so
                // transient failures after a long successful period get a fresh retry budget,
                // and restart at once: the resubscribe waits for the websocket anyway.
                if made_progress {
                    retry_count = 0;
                } else {
                    retry_count += 1;
                    sleep(self.retry_cooldown).await;
                }
            }
            if let Some(e) = final_error {
                warn!(extractor_id=%&self.extractor_id, retry_count, error=%e, "Max retries exceeded");
                if let Err(SendError(Err(e))) = tx.send(Err(e)).await {
                    warn!(error = ?e, "consumer is gone; dropping the error that ends the task");
                }
            }
        });

        let handle = SynchronizerTaskHandle::new(jh, end_tx);
        (handle, rx)
    }
}

#[cfg(test)]
mod test {
    //! Test suite for ProtocolStateSynchronizer shutdown and cleanup behavior.
    //!
    //! ## Test Coverage Strategy:
    //!
    //! ### Shutdown & Close Signal Tests:
    //! - `test_public_close_api_functionality` - Tests public API (start/close lifecycle)
    //! - `test_close_signal_while_waiting_for_first_deltas` - Close during initial wait
    //! - `test_close_signal_during_main_processing_loop` - Close during main processing
    //!
    //! ### Cleanup & Error Handling Tests:
    //! - `test_cleanup_runs_when_state_sync_processing_errors` - Cleanup on processing errors
    //!
    //! ### Coverage Summary:
    //! These tests ensure cleanup code (shared state reset + unsubscribe) runs on ALL exit paths:
    //! ✓ Close signal before first deltas   ✓ Close signal during processing
    //! ✓ Processing errors                  ✓ Channel closure
    //! ✓ Public API close operations        ✓ Normal completion

    use std::{collections::HashSet, sync::Arc};

    use tycho_common::models::{
        blockchain::{
            AddressStorageLocation, Block, BlockAggregatedChanges, DCIUpdate, EntryPoint,
            EntryPointWithTracingParams, RPCTracerParams, TracingParams, TracingResult,
        },
        protocol::{ProtocolComponent, ProtocolComponentState, ProtocolComponentStateDelta},
        token::Token,
        Chain,
    };
    use uuid::Uuid;

    use super::*;
    use crate::{
        deltas::MockDeltasClient,
        rpc::{
            none_paused, ComponentsWithPauses, HttpRPCClient, HttpRPCClientOptions, MockRPCClient,
            Page,
        },
        DeltasError, RPCError,
    };

    // Required for mock client to implement clone
    struct ArcRPCClient<T>(Arc<T>);

    // Default derive(Clone) does require T to be Clone as well.
    impl<T> Clone for ArcRPCClient<T> {
        fn clone(&self) -> Self {
            ArcRPCClient(self.0.clone())
        }
    }

    #[async_trait]
    impl<T> RPCClient for ArcRPCClient<T>
    where
        T: RPCClient + Sync + Send + 'static,
    {
        async fn get_tokens(
            &self,
            params: crate::rpc::TokensParams,
        ) -> Result<crate::rpc::Page<Vec<Token>>, RPCError> {
            self.0.get_tokens(params).await
        }

        async fn get_contract_state(
            &self,
            params: crate::rpc::ContractStateParams,
        ) -> Result<crate::rpc::Page<Vec<Account>>, RPCError> {
            self.0.get_contract_state(params).await
        }

        async fn get_protocol_components(
            &self,
            params: crate::rpc::ProtocolComponentsParams,
        ) -> Result<Page<ComponentsWithPauses>, RPCError> {
            self.0
                .get_protocol_components(params)
                .await
        }

        async fn get_protocol_states(
            &self,
            params: crate::rpc::ProtocolStatesParams,
        ) -> Result<crate::rpc::Page<Vec<ProtocolComponentState>>, RPCError> {
            self.0.get_protocol_states(params).await
        }

        async fn get_protocol_systems(
            &self,
            params: crate::rpc::ProtocolSystemsParams,
        ) -> Result<crate::rpc::Page<crate::rpc::ProtocolSystems>, RPCError> {
            self.0
                .get_protocol_systems(params)
                .await
        }

        async fn get_component_tvl(
            &self,
            params: crate::rpc::ComponentTvlParams,
        ) -> Result<crate::rpc::Page<HashMap<String, f64>>, RPCError> {
            self.0.get_component_tvl(params).await
        }

        async fn get_traced_entry_points(
            &self,
            params: crate::rpc::TracedEntryPointsParams,
        ) -> Result<
            crate::rpc::Page<HashMap<String, Vec<(EntryPointWithTracingParams, TracingResult)>>>,
            RPCError,
        > {
            self.0
                .get_traced_entry_points(params)
                .await
        }

        async fn get_snapshots<'a>(
            &self,
            request: &SnapshotParameters<'a>,
            chunk_size: Option<usize>,
            concurrency: usize,
        ) -> Result<Snapshot, RPCError> {
            self.0
                .get_snapshots(request, chunk_size, concurrency)
                .await
        }

        fn compression(&self) -> bool {
            self.0.compression()
        }
    }

    // Required for mock client to implement clone
    struct ArcDeltasClient<T>(Arc<T>);

    // Default derive(Clone) does require T to be Clone as well.
    impl<T> Clone for ArcDeltasClient<T> {
        fn clone(&self) -> Self {
            ArcDeltasClient(self.0.clone())
        }
    }

    #[async_trait]
    impl<T> DeltasClient for ArcDeltasClient<T>
    where
        T: DeltasClient + Sync + Send + 'static,
    {
        async fn subscribe(
            &self,
            extractor_id: tycho_common::models::ExtractorIdentity,
            options: SubscriptionOptions,
        ) -> Result<(Uuid, Receiver<BlockAggregatedChanges>), DeltasError> {
            self.0
                .subscribe(extractor_id, options)
                .await
        }

        async fn unsubscribe(&self, subscription_id: Uuid) -> Result<(), DeltasError> {
            self.0
                .unsubscribe(subscription_id)
                .await
        }

        async fn connect(&self) -> Result<JoinHandle<Result<(), DeltasError>>, DeltasError> {
            self.0.connect().await
        }

        async fn close(&self) -> Result<(), DeltasError> {
            self.0.close().await
        }
    }

    fn with_mocked_clients(
        native: bool,
        include_tvl: bool,
        rpc_client: Option<MockRPCClient>,
        deltas_client: Option<MockDeltasClient>,
    ) -> ProtocolStateSynchronizer<ArcRPCClient<MockRPCClient>, ArcDeltasClient<MockDeltasClient>>
    {
        let rpc_client = ArcRPCClient(Arc::new(rpc_client.unwrap_or_default()));
        let deltas_client = ArcDeltasClient(Arc::new(deltas_client.unwrap_or_default()));

        ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "uniswap-v2"),
            native,
            ComponentFilter::with_tvl_range(50.0, 50.0),
            1,
            Duration::from_secs(0),
            true,
            include_tvl,
            true, // Does not matter as we mock the client that never compresses
            rpc_client,
            deltas_client,
            10_u64,
        )
    }

    fn with_http_client(
        rpc_client: HttpRPCClient,
        deltas_client: MockDeltasClient,
    ) -> ProtocolStateSynchronizer<HttpRPCClient, ArcDeltasClient<MockDeltasClient>> {
        ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "uniswap-v2"),
            true,
            ComponentFilter::with_tvl_range(50.0, 50.0),
            1,
            Duration::ZERO,
            true,
            false,
            true,
            rpc_client,
            ArcDeltasClient(Arc::new(deltas_client)),
            10_u64,
        )
    }

    fn state_snapshot_native() -> Vec<ProtocolComponentState> {
        vec![ProtocolComponentState {
            component_id: "Component1".to_string(),
            attributes: HashMap::new(),
            balances: HashMap::new(),
        }]
    }

    fn make_mock_client() -> MockRPCClient {
        let mut m = MockRPCClient::new();
        m.expect_compression()
            .return_const(false);
        m
    }

    #[test_log::test(tokio::test)]
    async fn test_get_snapshots_native() {
        let header = BlockHeader::default();
        let mut rpc = make_mock_client();
        let component = ProtocolComponent { id: "Component1".to_string(), ..Default::default() };

        let component_clone = component.clone();
        rpc.expect_get_snapshots()
            .returning(move |_request, _chunk_size, _concurrency| {
                Ok(Snapshot {
                    states: state_snapshot_native()
                        .into_iter()
                        .map(|state| {
                            (
                                state.component_id.clone(),
                                ComponentWithState {
                                    state,
                                    component: component_clone.clone(),
                                    entrypoints: vec![],
                                    component_tvl: None,
                                },
                            )
                        })
                        .collect(),
                    vm_storage: HashMap::new(),
                })
            });

        let mut state_sync = with_mocked_clients(true, false, Some(rpc), None);
        state_sync
            .component_tracker
            .components
            .insert("Component1".to_string(), component.clone());
        let components_arg = ["Component1".to_string()];
        let exp = StateSyncMessage {
            header: header.clone(),
            snapshots: Snapshot {
                states: state_snapshot_native()
                    .into_iter()
                    .map(|state| {
                        (
                            state.component_id.clone(),
                            ComponentWithState {
                                state,
                                component: component.clone(),
                                entrypoints: vec![],
                                component_tvl: None,
                            },
                        )
                    })
                    .collect(),
                vm_storage: HashMap::new(),
            },
            deltas: None,
            removed_components: Default::default(),
        };

        let req_ids: Vec<String> = components_arg.to_vec();
        let components: HashMap<_, _> = state_sync
            .component_tracker
            .components
            .iter()
            .filter(|(id, _)| req_ids.contains(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let contract_ids: HashSet<Bytes> = state_sync
            .component_tracker
            .get_contracts_by_component(&req_ids)
            .into_iter()
            .collect();
        let params = FetchSnapshotParams {
            chain: Chain::Ethereum,
            protocol_system: "uniswap-v2".to_string(),
            block_number: header.number,
            uses_dci: false,
            retrieve_balances: true,
            include_tvl: false,
            instance: None,
        };
        let (snapshot, _, _) =
            fetch_snapshot(&state_sync.rpc_client, components, contract_ids, &params)
                .await
                .expect("Retrieving snapshot failed");
        let snap = StateSyncMessage {
            header: header.clone(),
            snapshots: snapshot,
            deltas: None,
            removed_components: Default::default(),
        };

        assert_eq!(snap, exp);
    }

    #[test_log::test(tokio::test)]
    async fn test_get_snapshots_native_with_tvl() {
        let header = BlockHeader::default();
        let mut rpc = make_mock_client();
        let component = ProtocolComponent { id: "Component1".to_string(), ..Default::default() };

        let component_clone = component.clone();
        rpc.expect_get_snapshots()
            .returning(move |_request, _chunk_size, _concurrency| {
                Ok(Snapshot {
                    states: state_snapshot_native()
                        .into_iter()
                        .map(|state| {
                            (
                                state.component_id.clone(),
                                ComponentWithState {
                                    state,
                                    component: component_clone.clone(),
                                    component_tvl: Some(100.0),
                                    entrypoints: vec![],
                                },
                            )
                        })
                        .collect(),
                    vm_storage: HashMap::new(),
                })
            });

        let mut state_sync = with_mocked_clients(true, true, Some(rpc), None);
        state_sync
            .component_tracker
            .components
            .insert("Component1".to_string(), component.clone());
        let components_arg = ["Component1".to_string()];
        let exp = StateSyncMessage {
            header: header.clone(),
            snapshots: Snapshot {
                states: state_snapshot_native()
                    .into_iter()
                    .map(|state| {
                        (
                            state.component_id.clone(),
                            ComponentWithState {
                                state,
                                component: component.clone(),
                                component_tvl: Some(100.0),
                                entrypoints: vec![],
                            },
                        )
                    })
                    .collect(),
                vm_storage: HashMap::new(),
            },
            deltas: None,
            removed_components: Default::default(),
        };

        let req_ids: Vec<String> = components_arg.to_vec();
        let components: HashMap<_, _> = state_sync
            .component_tracker
            .components
            .iter()
            .filter(|(id, _)| req_ids.contains(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let contract_ids: HashSet<Bytes> = state_sync
            .component_tracker
            .get_contracts_by_component(&req_ids)
            .into_iter()
            .collect();
        let params = FetchSnapshotParams {
            chain: Chain::Ethereum,
            protocol_system: "uniswap-v2".to_string(),
            block_number: header.number,
            uses_dci: false,
            retrieve_balances: true,
            include_tvl: true,
            instance: None,
        };
        let (snapshot, _, _) =
            fetch_snapshot(&state_sync.rpc_client, components, contract_ids, &params)
                .await
                .expect("Retrieving snapshot failed");
        let snap = StateSyncMessage {
            header: header.clone(),
            snapshots: snapshot,
            deltas: None,
            removed_components: Default::default(),
        };

        assert_eq!(snap, exp);
    }

    fn state_snapshot_vm() -> Vec<Account> {
        vec![
            Account::new(
                Chain::default(),
                Bytes::from("0x0badc0ffee"),
                String::new(),
                HashMap::new(),
                Bytes::default(),
                HashMap::new(),
                Bytes::default(),
                Bytes::default(),
                Bytes::default(),
                Bytes::default(),
                None,
            ),
            Account::new(
                Chain::default(),
                Bytes::from("0xbabe42"),
                String::new(),
                HashMap::new(),
                Bytes::default(),
                HashMap::new(),
                Bytes::default(),
                Bytes::default(),
                Bytes::default(),
                Bytes::default(),
                None,
            ),
        ]
    }

    fn traced_entry_point_response(
    ) -> HashMap<String, Vec<(EntryPointWithTracingParams, TracingResult)>> {
        HashMap::from([(
            "Component1".to_string(),
            vec![(
                EntryPointWithTracingParams {
                    entry_point: EntryPoint {
                        external_id: "entrypoint_a".to_string(),
                        target: Bytes::from("0x0badc0ffee"),
                        signature: "sig()".to_string(),
                    },
                    params: TracingParams::RPCTracer(RPCTracerParams {
                        caller: Some(Bytes::from("0x0badc0ffee")),
                        calldata: Bytes::from("0x0badc0ffee"),
                        state_overrides: None,
                        prune_addresses: None,
                    }),
                },
                TracingResult {
                    retriggers: HashSet::from([(
                        Bytes::from("0x0badc0ffee"),
                        AddressStorageLocation::new(Bytes::from("0x0badc0ffee"), 12),
                    )]),
                    accessed_slots: HashMap::from([(
                        Bytes::from("0x0badc0ffee"),
                        HashSet::from([Bytes::from("0xbadbeef0")]),
                    )]),
                },
            )],
        )])
    }

    #[test_log::test(tokio::test)]
    async fn test_get_snapshots_vm() {
        let header = BlockHeader::default();
        let mut rpc = make_mock_client();

        let traced_ep_response = traced_entry_point_response();
        rpc.expect_get_snapshots()
            .returning(move |_request, _chunk_size, _concurrency| {
                let vm_storage_accounts = state_snapshot_vm();
                Ok(Snapshot {
                    states: [(
                        "Component1".to_string(),
                        ComponentWithState {
                            state: ProtocolComponentState {
                                component_id: "Component1".to_string(),
                                attributes: HashMap::new(),
                                balances: HashMap::new(),
                            },
                            component: ProtocolComponent {
                                id: "Component1".to_string(),
                                contract_addresses: vec![
                                    Bytes::from("0x0badc0ffee"),
                                    Bytes::from("0xbabe42"),
                                ],
                                ..Default::default()
                            },
                            component_tvl: None,
                            entrypoints: traced_ep_response
                                .get("Component1")
                                .cloned()
                                .unwrap_or_default(),
                        },
                    )]
                    .into_iter()
                    .collect(),
                    vm_storage: vm_storage_accounts
                        .into_iter()
                        .map(|account| (account.address.clone(), account))
                        .collect(),
                })
            });

        let mut state_sync = with_mocked_clients(false, false, Some(rpc), None);
        let component = ProtocolComponent {
            id: "Component1".to_string(),
            contract_addresses: vec![Bytes::from("0x0badc0ffee"), Bytes::from("0xbabe42")],
            ..Default::default()
        };
        state_sync
            .component_tracker
            .components
            .insert("Component1".to_string(), component.clone());
        let components_arg = ["Component1".to_string()];
        let exp = StateSyncMessage {
            header: header.clone(),
            snapshots: Snapshot {
                states: [(
                    component.id.clone(),
                    ComponentWithState {
                        state: ProtocolComponentState {
                            component_id: "Component1".to_string(),
                            attributes: HashMap::new(),
                            balances: HashMap::new(),
                        },
                        component: component.clone(),
                        component_tvl: None,
                        entrypoints: traced_entry_point_response()
                            .remove("Component1")
                            .unwrap_or_default(),
                    },
                )]
                .into_iter()
                .collect(),
                vm_storage: state_snapshot_vm()
                    .into_iter()
                    .map(|account| (account.address.clone(), account))
                    .collect(),
            },
            deltas: None,
            removed_components: Default::default(),
        };

        let req_ids: Vec<String> = components_arg.to_vec();
        let components: HashMap<_, _> = state_sync
            .component_tracker
            .components
            .iter()
            .filter(|(id, _)| req_ids.contains(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let contract_ids: HashSet<Bytes> = state_sync
            .component_tracker
            .get_contracts_by_component(&req_ids)
            .into_iter()
            .collect();
        let params = FetchSnapshotParams {
            chain: Chain::Ethereum,
            protocol_system: "uniswap-v2".to_string(),
            block_number: header.number,
            uses_dci: false,
            retrieve_balances: false,
            include_tvl: false,
            instance: None,
        };
        let (snapshot, _, _) =
            fetch_snapshot(&state_sync.rpc_client, components, contract_ids, &params)
                .await
                .expect("Retrieving snapshot failed");
        let snap = StateSyncMessage {
            header: header.clone(),
            snapshots: snapshot,
            deltas: None,
            removed_components: Default::default(),
        };

        assert_eq!(snap, exp);
    }

    #[test_log::test(tokio::test)]
    async fn test_get_snapshots_vm_with_tvl() {
        let header = BlockHeader::default();
        let mut rpc = make_mock_client();
        let component = ProtocolComponent {
            id: "Component1".to_string(),
            contract_addresses: vec![Bytes::from("0x0badc0ffee"), Bytes::from("0xbabe42")],
            ..Default::default()
        };

        let component_clone = component.clone();
        rpc.expect_get_snapshots()
            .returning(move |_request, _chunk_size, _concurrency| {
                let vm_storage_accounts = state_snapshot_vm();
                Ok(Snapshot {
                    states: [(
                        "Component1".to_string(),
                        ComponentWithState {
                            state: ProtocolComponentState {
                                component_id: "Component1".to_string(),
                                attributes: HashMap::new(),
                                balances: HashMap::new(),
                            },
                            component: component_clone.clone(),
                            component_tvl: Some(100.0),
                            entrypoints: vec![],
                        },
                    )]
                    .into_iter()
                    .collect(),
                    vm_storage: vm_storage_accounts
                        .into_iter()
                        .map(|account| (account.address.clone(), account))
                        .collect(),
                })
            });

        let mut state_sync = with_mocked_clients(false, true, Some(rpc), None);
        state_sync
            .component_tracker
            .components
            .insert("Component1".to_string(), component.clone());
        let components_arg = ["Component1".to_string()];
        let exp = StateSyncMessage {
            header: header.clone(),
            snapshots: Snapshot {
                states: [(
                    component.id.clone(),
                    ComponentWithState {
                        state: ProtocolComponentState {
                            component_id: "Component1".to_string(),
                            attributes: HashMap::new(),
                            balances: HashMap::new(),
                        },
                        component: component.clone(),
                        component_tvl: Some(100.0),
                        entrypoints: vec![],
                    },
                )]
                .into_iter()
                .collect(),
                vm_storage: state_snapshot_vm()
                    .into_iter()
                    .map(|account| (account.address.clone(), account))
                    .collect(),
            },
            deltas: None,
            removed_components: Default::default(),
        };

        let req_ids: Vec<String> = components_arg.to_vec();
        let components: HashMap<_, _> = state_sync
            .component_tracker
            .components
            .iter()
            .filter(|(id, _)| req_ids.contains(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let contract_ids: HashSet<Bytes> = state_sync
            .component_tracker
            .get_contracts_by_component(&req_ids)
            .into_iter()
            .collect();
        let params = FetchSnapshotParams {
            chain: Chain::Ethereum,
            protocol_system: "uniswap-v2".to_string(),
            block_number: header.number,
            uses_dci: false,
            retrieve_balances: false,
            include_tvl: true,
            instance: None,
        };
        let (snapshot, _, _) =
            fetch_snapshot(&state_sync.rpc_client, components, contract_ids, &params)
                .await
                .expect("Retrieving snapshot failed");
        let snap = StateSyncMessage {
            header: header.clone(),
            snapshots: snapshot,
            deltas: None,
            removed_components: Default::default(),
        };

        assert_eq!(snap, exp);
    }

    /// Test that get_snapshots only fetches snapshots for requested components,
    /// not all tracked components. This prevents returning full snapshots repeatedly
    /// when only a subset of components need updates.
    #[test_log::test(tokio::test)]
    async fn test_get_snapshots_filters_to_requested_components_only() {
        let header = BlockHeader::default();
        let mut rpc = make_mock_client();

        // Create three components
        let component1 = ProtocolComponent { id: "Component1".to_string(), ..Default::default() };
        let component2 = ProtocolComponent { id: "Component2".to_string(), ..Default::default() };
        let component3 = ProtocolComponent { id: "Component3".to_string(), ..Default::default() };

        let component2_clone = component2.clone();

        // Mock the RPC call and verify it only receives Component2
        rpc.expect_get_snapshots()
            .withf(
                |request: &SnapshotParameters,
                 _chunk_size: &Option<usize>,
                 _concurrency: &usize| {
                    // Verify that the request contains ONLY Component2, not all tracked components
                    request.components.len() == 1 &&
                        request
                            .components
                            .contains_key("Component2")
                },
            )
            .times(1)
            .returning(move |_request, _chunk_size, _concurrency| {
                Ok(Snapshot {
                    states: [(
                        "Component2".to_string(),
                        ComponentWithState {
                            state: ProtocolComponentState {
                                component_id: "Component2".to_string(),
                                attributes: HashMap::new(),
                                balances: HashMap::new(),
                            },
                            component: component2_clone.clone(),
                            entrypoints: vec![],
                            component_tvl: None,
                        },
                    )]
                    .into_iter()
                    .collect(),
                    vm_storage: HashMap::new(),
                })
            });

        let mut state_sync = with_mocked_clients(true, false, Some(rpc), None);

        // Track all three components
        state_sync
            .component_tracker
            .components
            .insert("Component1".to_string(), component1.clone());
        state_sync
            .component_tracker
            .components
            .insert("Component2".to_string(), component2.clone());
        state_sync
            .component_tracker
            .components
            .insert("Component3".to_string(), component3.clone());

        // Request snapshot for ONLY Component2
        let components_arg = ["Component2".to_string()];
        let req_ids: Vec<String> = components_arg.to_vec();
        let components: HashMap<_, _> = state_sync
            .component_tracker
            .components
            .iter()
            .filter(|(id, _)| req_ids.contains(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let contract_ids: HashSet<Bytes> = state_sync
            .component_tracker
            .get_contracts_by_component(&req_ids)
            .into_iter()
            .collect();
        let params = FetchSnapshotParams {
            chain: Chain::Ethereum,
            protocol_system: "uniswap-v2".to_string(),
            block_number: header.number,
            uses_dci: false,
            retrieve_balances: true,
            include_tvl: false,
            instance: None,
        };
        let (snapshot, _, _) =
            fetch_snapshot(&state_sync.rpc_client, components, contract_ids, &params)
                .await
                .expect("Retrieving snapshot failed");

        // Verify we only got Component2 back
        assert_eq!(snapshot.states.len(), 1);
        assert!(snapshot
            .states
            .contains_key("Component2"));
        assert!(!snapshot
            .states
            .contains_key("Component1"));
        assert!(!snapshot
            .states
            .contains_key("Component3"));
    }

    fn mock_clients_for_state_sync(
        bg_done: Option<Arc<tokio::sync::Notify>>,
    ) -> (MockRPCClient, MockDeltasClient, Sender<BlockAggregatedChanges>) {
        let mut rpc_client = make_mock_client();
        // Mocks for the start_tracking call, these need to come first because they are more
        // specific, see: https://docs.rs/mockall/latest/mockall/#matching-multiple-calls
        rpc_client
            .expect_get_protocol_components()
            .withf(|params: &crate::rpc::ProtocolComponentsParams| {
                params
                    .component_ids()
                    .is_some_and(|ids| ids.contains(&"Component3".to_string()))
            })
            .returning(|_| {
                // return Component3
                Ok(Page::new(
                    none_paused(vec![
                        // this component shall have a tvl update above threshold
                        ProtocolComponent { id: "Component3".to_string(), ..Default::default() },
                    ]),
                    1,
                    0,
                    100,
                ))
            });
        // Mock get_snapshots for Component3
        rpc_client
            .expect_get_snapshots()
            .withf(
                |request: &SnapshotParameters,
                 _chunk_size: &Option<usize>,
                 _concurrency: &usize| {
                    request
                        .components
                        .contains_key("Component3")
                },
            )
            .returning(move |_request, _chunk_size, _concurrency| {
                let snap = Ok(Snapshot {
                    states: [(
                        "Component3".to_string(),
                        ComponentWithState {
                            state: ProtocolComponentState::new(
                                "Component3",
                                Default::default(),
                                Default::default(),
                            ),
                            component: ProtocolComponent {
                                id: "Component3".to_string(),
                                ..Default::default()
                            },
                            component_tvl: Some(1000.0),
                            entrypoints: vec![],
                        },
                    )]
                    .into_iter()
                    .collect(),
                    vm_storage: HashMap::new(),
                });
                if let Some(n) = &bg_done {
                    n.notify_one();
                }
                snap
            });

        // mock calls for the initial state snapshots
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                // Initial sync of components
                Ok(Page::new(
                    none_paused(vec![
                        // this component shall have a tvl update above threshold
                        ProtocolComponent { id: "Component1".to_string(), ..Default::default() },
                        // this component shall have a tvl update below threshold.
                        ProtocolComponent { id: "Component2".to_string(), ..Default::default() },
                        // a third component will have a tvl update above threshold
                    ]),
                    2,
                    0,
                    100,
                ))
            });

        rpc_client
            .expect_get_snapshots()
            .returning(|_request, _chunk_size, _concurrency| {
                Ok(Snapshot {
                    states: [
                        (
                            "Component1".to_string(),
                            ComponentWithState {
                                state: ProtocolComponentState::new(
                                    "Component1",
                                    Default::default(),
                                    Default::default(),
                                ),
                                component: ProtocolComponent {
                                    id: "Component1".to_string(),
                                    ..Default::default()
                                },
                                component_tvl: Some(100.0),
                                entrypoints: vec![],
                            },
                        ),
                        (
                            "Component2".to_string(),
                            ComponentWithState {
                                state: ProtocolComponentState::new(
                                    "Component2",
                                    Default::default(),
                                    Default::default(),
                                ),
                                component: ProtocolComponent {
                                    id: "Component2".to_string(),
                                    ..Default::default()
                                },
                                component_tvl: Some(0.0),
                                entrypoints: vec![],
                            },
                        ),
                    ]
                    .into_iter()
                    .collect(),
                    vm_storage: HashMap::new(),
                })
            });

        // Mock get_traced_entry_points for Ethereum chain
        rpc_client
            .expect_get_traced_entry_points()
            .returning(|_| Ok(Page::new(HashMap::new(), 0, 0, 0)));

        // Mock deltas client and messages
        let mut deltas_client = MockDeltasClient::new();
        let (tx, rx) = channel(1);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| {
                // Return subscriber id and a channel
                Ok((Uuid::default(), rx))
            });

        // Expect unsubscribe call during cleanup
        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));

        (rpc_client, deltas_client, tx)
    }

    /// Test strategy
    ///
    /// - initial snapshot retrieval returns component1 and component2 as snapshots
    /// - block 1: DCI update for Component1; no new components
    /// - block 2: Component3 TVL crosses threshold → background snapshot task spawned; snapshot
    ///   appears in block 3 after the background task drains
    /// - block 3: empty block; drain produces Component3 snapshot
    #[test_log::test(tokio::test)]
    async fn test_state_sync() {
        let bg_done = Arc::new(tokio::sync::Notify::new());
        let (rpc_client, deltas_client, tx) = mock_clients_for_state_sync(Some(bg_done.clone()));
        let deltas = [
            BlockAggregatedChanges {
                extractor: "uniswap-v2".to_string(),
                chain: Chain::Ethereum,
                block: Block {
                    number: 1,
                    hash: Bytes::from("0x01"),
                    parent_hash: Bytes::from("0x00"),
                    chain: Chain::Ethereum,
                    ts: Default::default(),
                },
                revert: false,
                dci_update: DCIUpdate {
                    new_entrypoints: HashMap::from([(
                        "Component1".to_string(),
                        HashSet::from([EntryPoint {
                            external_id: "entrypoint_a".to_string(),
                            target: Bytes::from("0x0badc0ffee"),
                            signature: "sig()".to_string(),
                        }]),
                    )]),
                    new_entrypoint_params: HashMap::from([(
                        "entrypoint_a".to_string(),
                        HashSet::from([(
                            TracingParams::RPCTracer(RPCTracerParams {
                                caller: Some(Bytes::from("0x0badc0ffee")),
                                calldata: Bytes::from("0x0badc0ffee"),
                                state_overrides: None,
                                prune_addresses: None,
                            }),
                            "Component1".to_string(),
                        )]),
                    )]),
                    trace_results: HashMap::from([(
                        "entrypoint_a".to_string(),
                        TracingResult {
                            retriggers: HashSet::from([(
                                Bytes::from("0x0badc0ffee"),
                                AddressStorageLocation::new(Bytes::from("0x0badc0ffee"), 12),
                            )]),
                            accessed_slots: HashMap::from([(
                                Bytes::from("0x0badc0ffee"),
                                HashSet::from([Bytes::from("0xbadbeef0")]),
                            )]),
                        },
                    )]),
                },
                ..Default::default()
            },
            BlockAggregatedChanges {
                extractor: "uniswap-v2".to_string(),
                chain: Chain::Ethereum,
                block: Block {
                    number: 2,
                    hash: Bytes::from("0x02"),
                    parent_hash: Bytes::from("0x01"),
                    chain: Chain::Ethereum,
                    ts: Default::default(),
                },
                revert: false,
                component_tvl: [
                    ("Component1".to_string(), 100.0),
                    ("Component2".to_string(), 0.0),
                    ("Component3".to_string(), 1000.0),
                ]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            // Block 3: empty block; the background task for Component3 should have completed,
            // so drain_completed_snapshots returns the Component3 snapshot.
            BlockAggregatedChanges {
                extractor: "uniswap-v2".to_string(),
                chain: Chain::Ethereum,
                block: Block {
                    number: 3,
                    hash: Bytes::from("0x03"),
                    parent_hash: Bytes::from("0x02"),
                    chain: Chain::Ethereum,
                    ts: Default::default(),
                },
                revert: false,
                ..Default::default()
            },
        ];
        let mut state_sync = with_mocked_clients(true, true, Some(rpc_client), Some(deltas_client));
        state_sync
            .initialize()
            .await
            .expect("Init failed");

        // Test starts here
        let (handle, mut rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();
        tx.send(deltas[0].clone())
            .await
            .expect("deltas channel msg 0 closed!");
        let first_msg = timeout(Duration::from_millis(200), rx.recv())
            .await
            .expect("waiting for first state msg timed out!")
            .expect("state sync block sender closed!");
        tx.send(deltas[1].clone())
            .await
            .expect("deltas channel msg 1 closed!");
        let second_msg = timeout(Duration::from_millis(200), rx.recv())
            .await
            .expect("waiting for second state msg timed out!")
            .expect("state sync block sender closed!");
        // Wait for the background snapshot task to complete before sending block 3.
        bg_done.notified().await;
        tx.send(deltas[2].clone())
            .await
            .expect("deltas channel msg 2 closed!");
        let third_msg = timeout(Duration::from_millis(200), rx.recv())
            .await
            .expect("waiting for third state msg timed out!")
            .expect("state sync block sender closed!");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());
        jh.await
            .expect("state sync task panicked!");

        // assertions
        let exp1 = StateSyncMessage {
            header: BlockHeader {
                number: 1,
                hash: Bytes::from("0x01"),
                parent_hash: Bytes::from("0x00"),
                revert: false,
                ..Default::default()
            },
            snapshots: Snapshot {
                states: [
                    (
                        "Component1".to_string(),
                        ComponentWithState {
                            state: ProtocolComponentState::new(
                                "Component1",
                                Default::default(),
                                Default::default(),
                            ),
                            component: ProtocolComponent {
                                id: "Component1".to_string(),
                                ..Default::default()
                            },
                            component_tvl: Some(100.0),
                            entrypoints: vec![],
                        },
                    ),
                    (
                        "Component2".to_string(),
                        ComponentWithState {
                            state: ProtocolComponentState::new(
                                "Component2",
                                Default::default(),
                                Default::default(),
                            ),
                            component: ProtocolComponent {
                                id: "Component2".to_string(),
                                ..Default::default()
                            },
                            component_tvl: Some(0.0),
                            entrypoints: vec![],
                        },
                    ),
                ]
                .into_iter()
                .collect(),
                vm_storage: HashMap::new(),
            },
            deltas: Some(deltas[0].clone()),
            removed_components: Default::default(),
        };

        // Block 2: Component3 snapshot task is spawned in the background. Component3 is not
        // yet tracked, so it is filtered from component_tvl. Snapshot is empty.
        let exp2 = StateSyncMessage {
            header: BlockHeader {
                number: 2,
                hash: Bytes::from("0x02"),
                parent_hash: Bytes::from("0x01"),
                revert: false,
                ..Default::default()
            },
            snapshots: Snapshot::default(),
            deltas: Some(BlockAggregatedChanges {
                extractor: "uniswap-v2".to_string(),
                chain: Chain::Ethereum,
                block: Block {
                    number: 2,
                    hash: Bytes::from("0x02"),
                    parent_hash: Bytes::from("0x01"),
                    chain: Chain::Ethereum,
                    ts: Default::default(),
                },
                revert: false,
                component_tvl: [
                    // Component2 removed (tvl=0), Component3 not yet tracked → filtered out.
                    ("Component1".to_string(), 100.0),
                ]
                .into_iter()
                .collect(),
                ..Default::default()
            }),
            // "Component2" was removed, because its tvl changed to 0.
            removed_components: [(
                "Component2".to_string(),
                ProtocolComponent { id: "Component2".to_string(), ..Default::default() },
            )]
            .into_iter()
            .collect(),
        };

        // Block 3: background task has completed; Component3 snapshot is drained and included.
        let exp3 = StateSyncMessage {
            header: BlockHeader {
                number: 3,
                hash: Bytes::from("0x03"),
                parent_hash: Bytes::from("0x02"),
                revert: false,
                ..Default::default()
            },
            snapshots: Snapshot {
                states: [(
                    "Component3".to_string(),
                    ComponentWithState {
                        state: ProtocolComponentState::new(
                            "Component3",
                            Default::default(),
                            Default::default(),
                        ),
                        component: ProtocolComponent {
                            id: "Component3".to_string(),
                            ..Default::default()
                        },
                        component_tvl: Some(1000.0),
                        entrypoints: vec![],
                    },
                )]
                .into_iter()
                .collect(),
                vm_storage: HashMap::new(),
            },
            deltas: Some(deltas[2].clone()),
            removed_components: Default::default(),
        };
        assert_eq!(first_msg.unwrap(), exp1);
        assert_eq!(second_msg.unwrap(), exp2);
        assert_eq!(third_msg.unwrap(), exp3);
    }

    #[test_log::test(tokio::test)]
    async fn test_state_sync_with_tvl_range() {
        let remove_tvl_threshold = 5.0;
        let add_tvl_threshold = 7.0;
        let bg_done = Arc::new(tokio::sync::Notify::new());

        let mut rpc_client = make_mock_client();
        let mut deltas_client = MockDeltasClient::new();

        rpc_client
            .expect_get_protocol_components()
            .withf(|params: &crate::rpc::ProtocolComponentsParams| {
                params
                    .component_ids()
                    .is_some_and(|ids| ids.contains(&"Component3".to_string()))
            })
            .returning(|_| {
                Ok(Page::new(
                    none_paused(vec![ProtocolComponent {
                        id: "Component3".to_string(),
                        ..Default::default()
                    }]),
                    1,
                    0,
                    100,
                ))
            });
        // Mock get_snapshots for Component3
        let bg_done_clone = bg_done.clone();
        rpc_client
            .expect_get_snapshots()
            .withf(
                |request: &SnapshotParameters,
                 _chunk_size: &Option<usize>,
                 _concurrency: &usize| {
                    request
                        .components
                        .contains_key("Component3")
                },
            )
            .returning(move |_request, _chunk_size, _concurrency| {
                let snap = Ok(Snapshot {
                    states: [(
                        "Component3".to_string(),
                        ComponentWithState {
                            state: ProtocolComponentState::new(
                                "Component3",
                                Default::default(),
                                Default::default(),
                            ),
                            component: ProtocolComponent {
                                id: "Component3".to_string(),
                                ..Default::default()
                            },
                            component_tvl: Some(10.0),
                            entrypoints: vec![],
                        },
                    )]
                    .into_iter()
                    .collect(),
                    vm_storage: HashMap::new(),
                });
                bg_done_clone.notify_one();
                snap
            });

        // Mock for the initial snapshot retrieval
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(Page::new(
                    none_paused(vec![
                        ProtocolComponent { id: "Component1".to_string(), ..Default::default() },
                        ProtocolComponent { id: "Component2".to_string(), ..Default::default() },
                    ]),
                    2,
                    0,
                    100,
                ))
            });

        // Mock get_snapshots for initial snapshot
        rpc_client
            .expect_get_snapshots()
            .returning(|_request, _chunk_size, _concurrency| {
                Ok(Snapshot {
                    states: [
                        (
                            "Component1".to_string(),
                            ComponentWithState {
                                state: ProtocolComponentState::new(
                                    "Component1",
                                    Default::default(),
                                    Default::default(),
                                ),
                                component: ProtocolComponent {
                                    id: "Component1".to_string(),
                                    ..Default::default()
                                },
                                component_tvl: Some(6.0),
                                entrypoints: vec![],
                            },
                        ),
                        (
                            "Component2".to_string(),
                            ComponentWithState {
                                state: ProtocolComponentState::new(
                                    "Component2",
                                    Default::default(),
                                    Default::default(),
                                ),
                                component: ProtocolComponent {
                                    id: "Component2".to_string(),
                                    ..Default::default()
                                },
                                component_tvl: Some(2.0),
                                entrypoints: vec![],
                            },
                        ),
                    ]
                    .into_iter()
                    .collect(),
                    vm_storage: HashMap::new(),
                })
            });

        // Mock get_traced_entry_points for Ethereum chain
        rpc_client
            .expect_get_traced_entry_points()
            .returning(|_| Ok(Page::new(HashMap::new(), 0, 0, 0)));

        let (tx, rx) = channel(1);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| Ok((Uuid::default(), rx)));

        // Expect unsubscribe call during cleanup
        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));

        let mut state_sync = ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "uniswap-v2"),
            true,
            ComponentFilter::with_tvl_range(remove_tvl_threshold, add_tvl_threshold),
            1,
            Duration::from_secs(0),
            true,
            true,
            true,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            10_u64,
        );
        state_sync
            .initialize()
            .await
            .expect("Init failed");

        // Simulate the incoming BlockAggregatedChanges
        let deltas = [
            BlockAggregatedChanges {
                extractor: "uniswap-v2".to_string(),
                chain: Chain::Ethereum,
                block: Block {
                    number: 1,
                    hash: Bytes::from("0x01"),
                    parent_hash: Bytes::from("0x00"),
                    chain: Chain::Ethereum,
                    ts: Default::default(),
                },
                revert: false,
                ..Default::default()
            },
            BlockAggregatedChanges {
                extractor: "uniswap-v2".to_string(),
                chain: Chain::Ethereum,
                block: Block {
                    number: 2,
                    hash: Bytes::from("0x02"),
                    parent_hash: Bytes::from("0x01"),
                    chain: Chain::Ethereum,
                    ts: Default::default(),
                },
                revert: false,
                component_tvl: [
                    ("Component1".to_string(), 6.0), // Within range, should not trigger changes
                    ("Component2".to_string(), 2.0), // Below lower threshold, should be removed
                    ("Component3".to_string(), 10.0), // Above upper threshold, should be added
                ]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            // Block 3: empty; background task for Component3 should have completed.
            BlockAggregatedChanges {
                extractor: "uniswap-v2".to_string(),
                chain: Chain::Ethereum,
                block: Block {
                    number: 3,
                    hash: Bytes::from("0x03"),
                    parent_hash: Bytes::from("0x02"),
                    chain: Chain::Ethereum,
                    ts: Default::default(),
                },
                revert: false,
                ..Default::default()
            },
        ];

        let (handle, mut rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();

        // Simulate sending delta messages
        tx.send(deltas[0].clone())
            .await
            .expect("deltas channel msg 0 closed!");

        // Expecting to receive the initial state message
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the first message only shows that the synchronizer started; its content is not under test"
        )]
        let _ = timeout(Duration::from_millis(200), rx.recv())
            .await
            .expect("waiting for first state msg timed out!")
            .expect("state sync block sender closed!");

        // Send the second message, which should trigger TVL-based changes.
        // Component3 snapshot is deferred to background; not in this block's message.
        tx.send(deltas[1].clone())
            .await
            .expect("deltas channel msg 1 closed!");
        let second_msg = timeout(Duration::from_millis(200), rx.recv())
            .await
            .expect("waiting for second state msg timed out!")
            .expect("state sync block sender closed!")
            .expect("no error");

        // Wait for the background snapshot task to complete before sending block 3.
        bg_done.notified().await;

        tx.send(deltas[2].clone())
            .await
            .expect("deltas channel msg 2 closed!");
        let third_msg = timeout(Duration::from_millis(200), rx.recv())
            .await
            .expect("waiting for third state msg timed out!")
            .expect("state sync block sender closed!")
            .expect("no error");

        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());
        jh.await
            .expect("state sync task panicked!");

        // Block 2: Component3 task spawned; snapshot is empty, Component3 filtered from deltas.
        let expected_second_msg = StateSyncMessage {
            header: BlockHeader {
                number: 2,
                hash: Bytes::from("0x02"),
                parent_hash: Bytes::from("0x01"),
                revert: false,
                ..Default::default()
            },
            snapshots: Snapshot::default(),
            deltas: Some(BlockAggregatedChanges {
                extractor: "uniswap-v2".to_string(),
                chain: Chain::Ethereum,
                block: Block {
                    number: 2,
                    hash: Bytes::from("0x02"),
                    parent_hash: Bytes::from("0x01"),
                    chain: Chain::Ethereum,
                    ts: Default::default(),
                },
                revert: false,
                component_tvl: [
                    ("Component1".to_string(), 6.0), /* Within range, should not trigger changes
                                                      * Component3 not yet tracked → filtered
                                                      * out */
                ]
                .into_iter()
                .collect(),
                ..Default::default()
            }),
            removed_components: [(
                "Component2".to_string(),
                ProtocolComponent { id: "Component2".to_string(), ..Default::default() },
            )]
            .into_iter()
            .collect(),
        };

        // Block 3: background task drained; Component3 snapshot present.
        let expected_third_msg = StateSyncMessage {
            header: BlockHeader {
                number: 3,
                hash: Bytes::from("0x03"),
                parent_hash: Bytes::from("0x02"),
                revert: false,
                ..Default::default()
            },
            snapshots: Snapshot {
                states: [(
                    "Component3".to_string(),
                    ComponentWithState {
                        state: ProtocolComponentState::new(
                            "Component3",
                            Default::default(),
                            Default::default(),
                        ),
                        component: ProtocolComponent {
                            id: "Component3".to_string(),
                            ..Default::default()
                        },
                        component_tvl: Some(10.0),
                        entrypoints: vec![],
                    },
                )]
                .into_iter()
                .collect(),
                vm_storage: HashMap::new(),
            },
            deltas: Some(deltas[2].clone()),
            removed_components: Default::default(),
        };

        assert_eq!(second_msg, expected_second_msg);
        assert_eq!(third_msg, expected_third_msg);
    }

    #[test_log::test(tokio::test)]
    async fn test_public_close_api_functionality() {
        // Tests the public close() API through the StateSynchronizer trait:
        // - close() fails before start() is called
        // - close() succeeds while synchronizer is running
        // - close() fails after already closed
        // This tests the full start/close lifecycle via the public API

        let mut rpc_client = make_mock_client();
        let mut deltas_client = MockDeltasClient::new();

        // Mock the initial components call
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| Ok(Page::new(none_paused(vec![]), 0, 0, 0)));

        // Set up deltas client that will wait for messages (blocking in state_sync)
        let (_tx, rx) = channel(1);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| Ok((Uuid::default(), rx)));

        // Expect unsubscribe call during cleanup
        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));

        let mut state_sync = ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "test-protocol"),
            true,
            ComponentFilter::with_tvl_range(0.0, 0.0),
            5, // Enough retries
            Duration::from_secs(0),
            true,
            false,
            true,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            10000_u64, // Long timeout so task doesn't exit on its own
        );

        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        // Start the synchronizer and test the new split-based close mechanism
        let (handle, _rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();

        // Give it time to start up and enter state_sync
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Send close signal should succeed
        close_tx
            .send(())
            .expect("Should be able to send close signal");
        // Task should stop cleanly
        jh.await.expect("Task should not panic");
    }

    #[test_log::test(tokio::test)]
    async fn test_cleanup_runs_when_state_sync_processing_errors() {
        // Tests that cleanup code runs when state_sync() errors during delta processing.
        // Specifically tests: RPC errors during snapshot retrieval cause proper cleanup.
        // Verifies: shared.last_synced_block reset + subscription unsubscribe on errors

        let mut rpc_client = make_mock_client();
        let mut deltas_client = MockDeltasClient::new();

        // Mock the initial components call
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| Ok(Page::new(none_paused(vec![]), 0, 0, 0)));

        // Mock to fail during snapshot retrieval (this will cause an error during processing)
        rpc_client
            .expect_get_protocol_states()
            .returning(|_| {
                Err(RPCError::ParseResponse("Test error during snapshot retrieval".to_string()))
            });

        // Set up deltas client to send one message that will trigger snapshot retrieval
        let (tx, rx) = channel(10);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| {
                // Send a delta message that will require a snapshot
                let delta = BlockAggregatedChanges {
                    extractor: "test".to_string(),
                    chain: Chain::Ethereum,
                    block: Block {
                        hash: Bytes::from("0x0123"),
                        number: 1,
                        parent_hash: Bytes::from("0x0000"),
                        chain: Chain::Ethereum,
                        ts: chrono::DateTime::from_timestamp(1234567890, 0)
                            .unwrap()
                            .naive_utc(),
                    },
                    revert: false,
                    // Add a new component to trigger snapshot request
                    new_protocol_components: [(
                        "new_component".to_string(),
                        ProtocolComponent { id: "new_component".to_string(), ..Default::default() },
                    )]
                    .into_iter()
                    .collect(),
                    component_tvl: [("new_component".to_string(), 100.0)]
                        .into_iter()
                        .collect(),
                    ..Default::default()
                };

                tokio::spawn(async move {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the receiver may have been dropped when the test no longer reads"
                    )]
                    let _ = tx.send(delta).await;
                    // Close the channel after sending one message
                });

                Ok((Uuid::default(), rx))
            });

        // Expect unsubscribe call during cleanup
        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));

        let mut state_sync = ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "test-protocol"),
            true,
            ComponentFilter::with_tvl_range(0.0, 1000.0), // Include the component
            1,
            Duration::from_secs(0),
            true,
            false,
            true,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            5000_u64,
        );

        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        // Before calling state_sync, set a value in last_synced_block
        state_sync.last_synced_block = Some(BlockHeader {
            hash: Bytes::from("0x0badc0ffee"),
            number: 42,
            parent_hash: Bytes::from("0xbadbeef0"),
            revert: false,
            timestamp: 123456789,
            partial_block_index: None,
        });

        // Create a channel for state_sync to send messages to
        let (block_tx, _block_rx) = channel(10);

        // Call state_sync directly - this should error during processing
        let (_end_tx, end_rx) = oneshot::channel::<()>();
        let result = state_sync
            .state_sync(&block_tx, end_rx, Duration::ZERO)
            .await;
        // Verify that state_sync returned an error
        assert!(result.is_err(), "state_sync should have errored during processing");

        // Note: We can't verify internal state cleanup since state_sync consumes self,
        // but the cleanup logic is still tested by the fact that the method returns properly.
    }

    #[test_log::test(tokio::test)]
    async fn test_close_signal_while_waiting_for_first_deltas() {
        // Tests close signal handling during the initial "waiting for deltas" phase.
        // This is the earliest possible close scenario - before any deltas are received.
        // Verifies: close signal received while waiting for first message triggers cleanup
        let mut rpc_client = make_mock_client();
        let mut deltas_client = MockDeltasClient::new();

        rpc_client
            .expect_get_protocol_components()
            .returning(|_| Ok(Page::new(none_paused(vec![]), 0, 0, 0)));

        let (_tx, rx) = channel(1);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| Ok((Uuid::default(), rx)));

        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));

        let mut state_sync = ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "test-protocol"),
            true,
            ComponentFilter::with_tvl_range(0.0, 0.0),
            1,
            Duration::from_secs(0),
            true,
            true,
            false,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            10000_u64,
        );

        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        let (block_tx, _block_rx) = channel(10);
        let (end_tx, end_rx) = oneshot::channel::<()>();

        // Start state_sync in a task
        let state_sync_handle = tokio::spawn(async move {
            state_sync
                .state_sync(&block_tx, end_rx, Duration::ZERO)
                .await
        });

        // Give it a moment to start
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Send close signal
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = end_tx.send(());

        // state_sync should exit cleanly
        let result = state_sync_handle
            .await
            .expect("Task should not panic");
        assert!(result.is_ok(), "state_sync should exit cleanly when closed: {result:?}");

        println!("SUCCESS: Close signal handled correctly while waiting for first deltas");
    }

    #[test_log::test(tokio::test)]
    async fn test_close_signal_during_main_processing_loop() {
        // Tests close signal handling during the main delta processing loop.
        // This tests the scenario where first message is processed successfully,
        // then close signal is received while waiting for subsequent deltas.
        // Verifies: close signal in main loop (after initialization) triggers cleanup

        let mut rpc_client = make_mock_client();
        let mut deltas_client = MockDeltasClient::new();

        // Mock the initial components call
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| Ok(Page::new(none_paused(vec![]), 0, 0, 0)));

        // Mock the snapshot retrieval that happens after first message
        rpc_client
            .expect_get_protocol_states()
            .returning(|_| Ok(Page::new(vec![], 0, 0, 0)));

        rpc_client
            .expect_get_component_tvl()
            .returning(|_| Ok(Page::new(HashMap::new(), 0, 0, 0)));

        rpc_client
            .expect_get_traced_entry_points()
            .returning(|_| Ok(Page::new(HashMap::new(), 0, 0, 0)));

        // Set up deltas client to send one message, then keep channel open
        let (tx, rx) = channel(10);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| {
                // Send first message immediately
                let first_delta = BlockAggregatedChanges {
                    extractor: "test".to_string(),
                    chain: Chain::Ethereum,
                    block: Block {
                        hash: Bytes::from("0x0123"),
                        number: 1,
                        parent_hash: Bytes::from("0x0000"),
                        chain: Chain::Ethereum,
                        ts: chrono::DateTime::from_timestamp(1234567890, 0)
                            .unwrap()
                            .naive_utc(),
                    },
                    revert: false,
                    ..Default::default()
                };

                tokio::spawn(async move {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the receiver may have been dropped when the test no longer reads"
                    )]
                    let _ = tx.send(first_delta).await;
                    // Keep the sender alive but don't send more messages
                    // This will make the recv() block waiting for the next message
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });

                Ok((Uuid::default(), rx))
            });

        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));

        let mut state_sync = ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "test-protocol"),
            true,
            ComponentFilter::with_tvl_range(0.0, 1000.0),
            1,
            Duration::from_secs(0),
            true,
            false,
            true,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            10000_u64,
        );

        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        let (block_tx, mut block_rx) = channel(10);
        let (end_tx, end_rx) = oneshot::channel::<()>();

        // Start state_sync in a task
        let state_sync_handle = tokio::spawn(async move {
            state_sync
                .state_sync(&block_tx, end_rx, Duration::ZERO)
                .await
        });

        // Wait for the first message to be processed (snapshot sent)
        let first_snapshot = block_rx
            .recv()
            .await
            .expect("Should receive first snapshot")
            .expect("Synchronizer error");
        assert!(
            !first_snapshot
                .snapshots
                .states
                .is_empty() ||
                first_snapshot.deltas.is_some()
        );
        // Now send close signal - this should be handled in the main processing loop
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = end_tx.send(());

        // state_sync should exit cleanly after receiving close signal in main loop
        let result = state_sync_handle
            .await
            .expect("Task should not panic");
        assert!(
            result.is_ok(),
            "state_sync should exit cleanly when closed after first message: {result:?}"
        );
    }

    #[test_log::test(tokio::test)]
    async fn test_max_retries_exceeded_error_propagation() {
        // Test that when max_retries is exceeded, the final error is sent through the channel
        // to the receiver and the synchronizer task exits cleanly

        let mut rpc_client = make_mock_client();
        let mut deltas_client = MockDeltasClient::new();

        // Mock the initial components call to succeed
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| Ok(Page::new(none_paused(vec![]), 0, 0, 0)));

        // Set up deltas client to consistently fail after subscription
        // This will cause connection errors and trigger retries
        deltas_client
            .expect_subscribe()
            .returning(|_, _| {
                // Return a connection error to trigger retries
                Err(DeltasError::NotConnected)
            });

        // Expect multiple unsubscribe calls during retries
        deltas_client
            .expect_unsubscribe()
            .returning(|_| Ok(()))
            .times(0..=5);

        // Create synchronizer with only 2 retries and short cooldown
        let mut state_sync = ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "test-protocol"),
            true,
            ComponentFilter::with_tvl_range(0.0, 1000.0),
            2,                         // max_retries = 2
            Duration::from_millis(10), // short retry cooldown
            true,
            false,
            true,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            1000_u64,
        );

        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        // Start the synchronizer - it should fail to subscribe and retry
        let (handle, mut rx) = state_sync.start().await;
        let (jh, _close_tx) = handle.split();

        let res = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("responsds in time")
            .expect("channel open");

        // Verify the error is a ConnectionClosed error (converted from DeltasError::NotConnected)
        if let Err(err) = res {
            assert!(
                matches!(err, SynchronizerError::ConnectionClosed),
                "Expected ConnectionClosed error, got: {:?}",
                err
            );
        } else {
            panic!("Expected an error")
        }

        // The task should complete (not hang) after max retries
        let task_result = tokio::time::timeout(Duration::from_secs(2), jh).await;
        assert!(task_result.is_ok(), "Synchronizer task should complete after max retries");
    }

    #[test_log::test(tokio::test)]
    async fn test_restart_after_healthy_run_skips_cooldown() {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| Ok(Page::new(none_paused(vec![]), 0, 0, 0)));

        let mut deltas_client = MockDeltasClient::new();
        let (resubscribed_tx, resubscribed_rx) = oneshot::channel();
        let mut resubscribed_tx = Some(resubscribed_tx);
        #[expect(
            clippy::collection_is_never_read,
            reason = "holds the senders so the subscription channels stay open"
        )]
        let mut open_senders = Vec::new();
        let mut calls = 0;
        deltas_client
            .expect_subscribe()
            .returning(move |_, _| {
                calls += 1;
                let (tx, rx) = channel(10);
                if calls == 1 {
                    // Deliver one block, then close the channel like a websocket reset does.
                    let block = Block { number: 1, ..Default::default() };
                    tx.try_send(BlockAggregatedChanges { block, ..Default::default() })
                        .unwrap();
                } else {
                    if let Some(notify) = resubscribed_tx.take() {
                        #[expect(clippy::let_underscore_must_use, reason = "the receiver may have been dropped when the test no longer reads")]
                        let _ = notify.send(std::time::Instant::now());
                    }
                    open_senders.push(tx);
                }
                Ok((Uuid::default(), rx))
            });
        deltas_client
            .expect_unsubscribe()
            .returning(|_| Ok(()));

        let cooldown = Duration::from_secs(5);
        let mut state_sync = ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "test-protocol"),
            true,
            ComponentFilter::with_tvl_range(0.0, 1000.0),
            3,
            cooldown,
            false,
            false,
            true,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            10_u64,
        );
        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        let started = std::time::Instant::now();
        let (handle, _rx) = state_sync.start().await;
        let resubscribed_at = timeout(cooldown * 2, resubscribed_rx)
            .await
            .expect("synchronizer should resubscribe")
            .unwrap();
        let (_jh, close_tx) = handle.split();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());

        assert!(resubscribed_at - started < Duration::from_secs(1));
    }

    #[test_log::test(tokio::test)]
    async fn test_is_next_expected() {
        // Test the is_next_expected function to ensure it correctly identifies
        // when an incoming block is the expected next block in the chain

        let mut state_sync = with_mocked_clients(true, false, None, None);

        // Test 1: No previous block - should return false
        let incoming_header = BlockHeader {
            number: 100,
            hash: Bytes::from("0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
            parent_hash: Bytes::from(
                "0x0000000000000000000000000000000000000000000000000000000000000000",
            ),
            revert: false,
            timestamp: 123456789,
            partial_block_index: None,
        };
        assert!(
            !state_sync.is_next_expected(&incoming_header),
            "Should return false when no previous block is set"
        );

        // Test 2: Set a previous block and test with matching parent hash
        let previous_header = BlockHeader {
            number: 99,
            hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000000"),
            parent_hash: Bytes::from(
                "0xabcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
            ),
            revert: false,
            timestamp: 123456788,
            partial_block_index: None,
        };
        state_sync.last_synced_block = Some(previous_header);

        assert!(
            state_sync.is_next_expected(&incoming_header),
            "Should return true when incoming parent_hash matches previous hash"
        );

        // Test 3: Test with non-matching parent hash
        let non_matching_header = BlockHeader {
            number: 100,
            hash: Bytes::from("0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
            parent_hash: Bytes::from(
                "0x1111111111111111111111111111111111111111111111111111111111111111",
            ), // Wrong parent hash
            revert: false,
            timestamp: 123456789,
            partial_block_index: None,
        };
        assert!(
            !state_sync.is_next_expected(&non_matching_header),
            "Should return false when incoming parent_hash doesn't match previous hash"
        );
    }

    #[test_log::test(tokio::test)]
    async fn test_synchronizer_restart_skip_snapshot_on_expected_block() {
        // Test that on synchronizer restart with the next expected block,
        // get_snapshot is not called and only deltas are sent

        let mut rpc_client = make_mock_client();
        let mut deltas_client = MockDeltasClient::new();

        // Mock the initial components call
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(Page::new(
                    none_paused(vec![ProtocolComponent {
                        id: "Component1".to_string(),
                        ..Default::default()
                    }]),
                    1,
                    0,
                    100,
                ))
            });

        // Set up deltas client to send a message that is the next expected block
        let (tx, rx) = channel(10);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| {
                let expected_next_delta = BlockAggregatedChanges {
                    extractor: "uniswap-v2".to_string(),
                    chain: Chain::Ethereum,
                    block: Block {
                        hash: Bytes::from(
                            "0x0000000000000000000000000000000000000000000000000000000000000002",
                        ), // This will be the next expected block
                        number: 2,
                        parent_hash: Bytes::from(
                            "0x0000000000000000000000000000000000000000000000000000000000000001",
                        ), // This matches our last synced block hash
                        chain: Chain::Ethereum,
                        ts: chrono::DateTime::from_timestamp(1234567890, 0)
                            .unwrap()
                            .naive_utc(),
                    },
                    revert: false,
                    ..Default::default()
                };

                tokio::spawn(async move {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the receiver may have been dropped when the test no longer reads"
                    )]
                    let _ = tx.send(expected_next_delta).await;
                });

                Ok((Uuid::default(), rx))
            });

        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));

        let mut state_sync = ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "uniswap-v2"),
            true,
            ComponentFilter::with_tvl_range(0.0, 1000.0),
            1,
            Duration::from_secs(0),
            true, // include_snapshots = true
            false,
            true,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            10000_u64,
        );

        // Initialize and set up the last synced block to simulate a restart scenario
        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        // Set last_synced_block to simulate that we've previously synced block 1
        state_sync.last_synced_block = Some(BlockHeader {
            number: 1,
            hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000001"), /* This matches the parent_hash in our delta */
            parent_hash: Bytes::from(
                "0x0000000000000000000000000000000000000000000000000000000000000000",
            ),
            revert: false,
            timestamp: 123456789,
            partial_block_index: None,
        });

        let (block_tx, mut block_rx) = channel(10);
        let (end_tx, end_rx) = oneshot::channel::<()>();

        // Start state_sync
        let state_sync_handle = tokio::spawn(async move {
            state_sync
                .state_sync(&block_tx, end_rx, Duration::ZERO)
                .await
        });

        // Wait for the message - it should be a delta-only message (no snapshots)
        let result_msg = timeout(Duration::from_millis(200), block_rx.recv())
            .await
            .expect("Should receive message within timeout")
            .expect("Channel should be open")
            .expect("Should not be an error");

        // Send close signal
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = end_tx.send(());

        // Wait for state_sync to finish
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the mock deltas channel closes, so state sync ends with a connection error"
        )]
        let _ = state_sync_handle
            .await
            .expect("Task should not panic");

        // Verify the message contains deltas but no snapshots
        // (because we skipped snapshot retrieval)
        assert!(result_msg.deltas.is_some(), "Should contain deltas");
        assert!(
            result_msg.snapshots.states.is_empty(),
            "Should not contain snapshots when next expected block is received"
        );

        // Verify the block details match our expected next block
        if let Some(deltas) = &result_msg.deltas {
            assert_eq!(deltas.block.number, 2);
            assert_eq!(
                deltas.block.hash,
                Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000002")
            );
            assert_eq!(
                deltas.block.parent_hash,
                Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000001")
            );
        }
    }

    #[test_log::test(tokio::test)]
    async fn test_skip_previously_processed_messages() {
        // Test that the synchronizer skips messages for blocks that have already been processed
        // This simulates a service restart scenario where old messages are re-emitted

        let mut rpc_client = make_mock_client();
        let mut deltas_client = MockDeltasClient::new();

        // Mock the initial components call
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(Page::new(
                    none_paused(vec![ProtocolComponent {
                        id: "Component1".to_string(),
                        ..Default::default()
                    }]),
                    1,
                    0,
                    100,
                ))
            });

        // Mock snapshot calls for when we process the expected next block (block 6)
        rpc_client
            .expect_get_protocol_states()
            .returning(|_| {
                Ok(Page::new(
                    vec![ProtocolComponentState::new(
                        "Component1",
                        Default::default(),
                        Default::default(),
                    )],
                    1,
                    0,
                    100,
                ))
            });

        rpc_client
            .expect_get_component_tvl()
            .returning(|_| {
                Ok(Page::new(
                    [("Component1".to_string(), 100.0)]
                        .into_iter()
                        .collect(),
                    1,
                    0,
                    100,
                ))
            });

        rpc_client
            .expect_get_traced_entry_points()
            .returning(|_| Ok(Page::new(HashMap::new(), 0, 0, 0)));

        // Set up deltas client to send old messages first, then the expected next block
        let (tx, rx) = channel(10);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| {
                // Send messages for blocks 3, 4, 5 (already processed), then block 6 (expected)
                let old_messages = vec![
                    BlockAggregatedChanges {
                        extractor: "uniswap-v2".to_string(),
                        chain: Chain::Ethereum,
                        block: Block {
                            hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000003"),
                            number: 3,
                            parent_hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000002"),
                            chain: Chain::Ethereum,
                            ts: chrono::DateTime::from_timestamp(1234567890, 0).unwrap().naive_utc(),
                        },
                        revert: false,
                        ..Default::default()
                    },
                    BlockAggregatedChanges {
                        extractor: "uniswap-v2".to_string(),
                        chain: Chain::Ethereum,
                        block: Block {
                            hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000004"),
                            number: 4,
                            parent_hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000003"),
                            chain: Chain::Ethereum,
                            ts: chrono::DateTime::from_timestamp(1234567891, 0).unwrap().naive_utc(),
                        },
                        revert: false,
                        ..Default::default()
                    },
                    BlockAggregatedChanges {
                        extractor: "uniswap-v2".to_string(),
                        chain: Chain::Ethereum,
                        block: Block {
                            hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000005"),
                            number: 5,
                            parent_hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000004"),
                            chain: Chain::Ethereum,
                            ts: chrono::DateTime::from_timestamp(1234567892, 0).unwrap().naive_utc(),
                        },
                        revert: false,
                        ..Default::default()
                    },
                    // This is the expected next block (block 6)
                    BlockAggregatedChanges {
                        extractor: "uniswap-v2".to_string(),
                        chain: Chain::Ethereum,
                        block: Block {
                            hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000006"),
                            number: 6,
                            parent_hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000005"),
                            chain: Chain::Ethereum,
                            ts: chrono::DateTime::from_timestamp(1234567893, 0).unwrap().naive_utc(),
                        },
                        revert: false,
                        ..Default::default()
                    },
                ];

                tokio::spawn(async move {
                    for message in old_messages {
                        #[expect(clippy::let_underscore_must_use, reason = "the receiver may have been dropped when the test no longer reads")]
                        let _ = tx.send(message).await;
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                });

                Ok((Uuid::default(), rx))
            });

        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));

        let mut state_sync = ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "uniswap-v2"),
            true,
            ComponentFilter::with_tvl_range(0.0, 1000.0),
            1,
            Duration::from_secs(0),
            true,
            true,
            true,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            10000_u64,
        );

        // Initialize and set last_synced_block to simulate we've already processed block 5
        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        state_sync.last_synced_block = Some(BlockHeader {
            number: 5,
            hash: Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000005"),
            parent_hash: Bytes::from(
                "0x0000000000000000000000000000000000000000000000000000000000000004",
            ),
            revert: false,
            timestamp: 1234567892,
            partial_block_index: None,
        });

        let (block_tx, mut block_rx) = channel(10);
        let (end_tx, end_rx) = oneshot::channel::<()>();

        // Start state_sync
        let state_sync_handle = tokio::spawn(async move {
            state_sync
                .state_sync(&block_tx, end_rx, Duration::ZERO)
                .await
        });

        // Wait for the message - it should only be for block 6 (skipping blocks 3, 4, 5)
        let result_msg = timeout(Duration::from_millis(500), block_rx.recv())
            .await
            .expect("Should receive message within timeout")
            .expect("Channel should be open")
            .expect("Should not be an error");

        // Send close signal
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = end_tx.send(());

        // Wait for state_sync to finish
        state_sync_handle
            .await
            .expect("Task should not panic")
            .expect("state sync should end without an error");

        // Verify we only got the message for block 6 (the expected next block)
        assert!(result_msg.deltas.is_some(), "Should contain deltas");
        if let Some(deltas) = &result_msg.deltas {
            assert_eq!(
                deltas.block.number, 6,
                "Should only process block 6, skipping earlier blocks"
            );
            assert_eq!(
                deltas.block.hash,
                Bytes::from("0x0000000000000000000000000000000000000000000000000000000000000006")
            );
        }

        // Verify that no additional messages are received immediately
        // (since the old blocks 3, 4, 5 were skipped and only block 6 was processed)
        match timeout(Duration::from_millis(50), block_rx.recv()).await {
            Err(_) => {
                // Timeout is expected - no more messages should come
            }
            Ok(Some(Err(_))) => {
                // Error received is also acceptable (connection closed)
            }
            Ok(Some(Ok(_))) => {
                panic!("Should not receive additional messages - old blocks should be skipped");
            }
            Ok(None) => {
                // Channel closed is also acceptable
            }
        }
    }

    fn header_of(changes: &BlockAggregatedChanges) -> BlockHeader {
        changes.into()
    }

    /// Mocks one tracked component and records the block of every snapshot request.
    fn mock_rpc_recording_snapshot_blocks() -> (MockRPCClient, Arc<std::sync::Mutex<Vec<u64>>>) {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(Page::new(
                    none_paused(vec![ProtocolComponent {
                        id: "Component1".to_string(),
                        ..Default::default()
                    }]),
                    1,
                    0,
                    100,
                ))
            });
        let snapshot_blocks = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = snapshot_blocks.clone();
        rpc_client
            .expect_get_snapshots()
            .returning(move |request, _chunk_size, _concurrency| {
                recorded
                    .lock()
                    .unwrap()
                    .push(request.block_number);
                Ok(Snapshot::default())
            });
        (rpc_client, snapshot_blocks)
    }

    /// Returns a deltas client whose subscription emits `blocks` 50 ms apart.
    fn mock_deltas_emitting(blocks: Vec<u64>) -> MockDeltasClient {
        mock_deltas_emitting_messages(
            blocks
                .into_iter()
                .map(|block| make_block_changes(block, None))
                .collect(),
        )
    }

    /// Returns a deltas client whose subscription emits `messages` 50 ms apart.
    fn mock_deltas_emitting_messages(messages: Vec<BlockAggregatedChanges>) -> MockDeltasClient {
        let mut deltas_client = MockDeltasClient::new();
        let (tx, rx) = channel(128);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| {
                tokio::spawn(async move {
                    for message in messages {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "the outcome is not under test"
                        )]
                        let _ = tx.send(message).await;
                        sleep(Duration::from_millis(50)).await;
                    }
                });
                Ok((Uuid::default(), rx))
            });
        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));
        deltas_client
    }

    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_snapshot_delay_discards_deltas_until_it_ends() {
        let (rpc_client, snapshot_blocks) = mock_rpc_recording_snapshot_blocks();
        let deltas_client = mock_deltas_emitting((10..=20).collect());
        let mut state_sync =
            with_mocked_clients(true, false, Some(rpc_client), Some(deltas_client));
        state_sync
            .initialize()
            .await
            .expect("Init should succeed");
        state_sync.last_synced_block = Some(header_of(&make_block_changes(5, None)));

        let (block_tx, mut block_rx) = channel(10);
        let (end_tx, end_rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            state_sync
                .state_sync(&block_tx, end_rx, Duration::from_millis(300))
                .await
        });

        let first = timeout(Duration::from_secs(1), block_rx.recv())
            .await
            .expect("Should receive first message")
            .expect("Channel should be open")
            .expect("Should not be an error");
        let second = timeout(Duration::from_secs(1), block_rx.recv())
            .await
            .expect("Should receive second message")
            .expect("Channel should be open")
            .expect("Should not be an error");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = end_tx.send(());
        handle
            .await
            .expect("Task should not panic")
            .expect("state sync should end without an error");

        // Blocks 10-15 arrive within the 300 ms delay, 50 ms apart.
        let snapshot_blocks = snapshot_blocks.lock().unwrap().clone();
        assert_eq!(snapshot_blocks.len(), 1, "Should request one snapshot");
        assert!(
            snapshot_blocks[0] >= 16,
            "Snapshot at block {} is inside the delay",
            snapshot_blocks[0]
        );
        assert_eq!(first.header.number, snapshot_blocks[0]);
        assert_eq!(second.header.number, snapshot_blocks[0] + 1);
    }

    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_snapshot_delay_skipped_when_next_block_expected() {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(Page::new(
                    none_paused(vec![ProtocolComponent {
                        id: "Component1".to_string(),
                        ..Default::default()
                    }]),
                    1,
                    0,
                    100,
                ))
            });
        rpc_client
            .expect_get_snapshots()
            .never();
        let deltas_client = mock_deltas_emitting(vec![10, 11]);
        let mut state_sync =
            with_mocked_clients(true, false, Some(rpc_client), Some(deltas_client));
        state_sync
            .initialize()
            .await
            .expect("Init should succeed");
        state_sync.last_synced_block = Some(header_of(&make_block_changes(9, None)));

        let (block_tx, mut block_rx) = channel(10);
        let (end_tx, end_rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            state_sync
                .state_sync(&block_tx, end_rx, Duration::from_millis(300))
                .await
        });

        let msg = timeout(Duration::from_millis(10), block_rx.recv())
            .await
            .expect("Should receive the next expected block at once")
            .expect("Channel should be open")
            .expect("Should not be an error");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = end_tx.send(());
        handle
            .await
            .expect("Task should not panic")
            .expect("state sync should end without an error");

        assert_eq!(msg.header.number, 10);
        assert!(msg.snapshots.states.is_empty());
    }

    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_first_start_has_no_snapshot_delay() {
        let (rpc_client, snapshot_blocks) = mock_rpc_recording_snapshot_blocks();
        let deltas_client = mock_deltas_emitting(vec![1]);
        let mut state_sync =
            with_mocked_clients(true, false, Some(rpc_client), Some(deltas_client));
        assert_eq!(state_sync.snapshot_jitter, DEFAULT_SNAPSHOT_JITTER);
        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        let (handle, mut block_rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();

        let msg = timeout(Duration::from_millis(10), block_rx.recv())
            .await
            .expect("Should receive the first block at once")
            .expect("Channel should be open")
            .expect("Should not be an error");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());
        jh.await.expect("Task should not panic");

        assert_eq!(msg.header.number, 1);
        assert_eq!(*snapshot_blocks.lock().unwrap(), vec![1]);
    }

    #[test]
    fn test_snapshot_jitter_has_a_minimum() {
        let state_sync = with_mocked_clients(true, false, None, None);
        let state_sync = state_sync.with_snapshot_jitter(Duration::ZERO);
        assert_eq!(state_sync.snapshot_jitter, MIN_SNAPSHOT_JITTER);

        let state_sync = state_sync.with_snapshot_jitter(Duration::from_secs(10));
        assert_eq!(state_sync.snapshot_jitter, Duration::from_secs(10));
    }

    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_retry_before_first_block_has_no_snapshot_delay() {
        let (rpc_client, snapshot_blocks) = mock_rpc_recording_snapshot_blocks();
        let mut deltas_client = MockDeltasClient::new();
        deltas_client
            .expect_subscribe()
            .times(1)
            .returning(|_, _| Err(DeltasError::ServerError("unavailable".to_string())));
        let (tx, rx) = channel(128);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| {
                tokio::spawn(async move {
                    for block in 1..=5 {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "the outcome is not under test"
                        )]
                        let _ = tx
                            .send(make_block_changes(block, None))
                            .await;
                        sleep(Duration::from_millis(50)).await;
                    }
                });
                Ok((Uuid::default(), rx))
            });
        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));
        let mut state_sync =
            with_mocked_clients(true, false, Some(rpc_client), Some(deltas_client));
        state_sync.max_retries = 2;
        state_sync
            .initialize()
            .await
            .expect("Init should succeed");

        let (handle, mut block_rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();

        let msg = timeout(Duration::from_secs(1), block_rx.recv())
            .await
            .expect("Should receive the first block")
            .expect("Channel should be open")
            .expect("Should not be an error");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());
        jh.await.expect("Task should not panic");

        assert_eq!(msg.header.number, 1);
        assert_eq!(*snapshot_blocks.lock().unwrap(), vec![1]);
    }

    /// Starts `state_sync` as a restart after block 5 and returns the first block it emits.
    async fn first_block_after_restart(
        mut state_sync: ProtocolStateSynchronizer<
            ArcRPCClient<MockRPCClient>,
            ArcDeltasClient<MockDeltasClient>,
        >,
    ) -> u64 {
        state_sync
            .initialize()
            .await
            .expect("Init should succeed");
        state_sync.last_synced_block = Some(header_of(&make_block_changes(5, None)));

        let (handle, mut block_rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();
        let msg = timeout(Duration::from_millis(10), block_rx.recv())
            .await
            .expect("Should receive the first block at once")
            .expect("Channel should be open")
            .expect("Should not be an error");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());
        jh.await.expect("Task should not panic");
        msg.header.number
    }

    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_no_state_restart_has_no_snapshot_delay() {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(Page::new(
                    none_paused(vec![ProtocolComponent {
                        id: "Component1".to_string(),
                        ..Default::default()
                    }]),
                    1,
                    0,
                    100,
                ))
            });
        rpc_client
            .expect_get_snapshots()
            .never();
        let deltas_client = mock_deltas_emitting((10..=14).collect());
        let mut state_sync =
            with_mocked_clients(true, false, Some(rpc_client), Some(deltas_client));
        state_sync.include_snapshots = false;

        assert_eq!(first_block_after_restart(state_sync).await, 10);
    }

    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_restart_without_components_has_no_snapshot_delay() {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| Ok(Page::new(none_paused(vec![]), 0, 0, 100)));
        rpc_client
            .expect_get_snapshots()
            .never();
        let deltas_client = mock_deltas_emitting((10..=14).collect());
        let state_sync = with_mocked_clients(true, false, Some(rpc_client), Some(deltas_client));

        assert_eq!(first_block_after_restart(state_sync).await, 10);
    }

    fn make_block_changes(block_num: u64, partial_idx: Option<u32>) -> BlockAggregatedChanges {
        // A 32-byte hash whose last 8 bytes are the block number, so every block has its own hash.
        let hash_of = |number: u64| {
            let mut hash = [0u8; 32];
            hash[24..].copy_from_slice(&number.to_be_bytes());
            Bytes::from(hash.to_vec())
        };
        let hash = hash_of(block_num);
        let parent_hash = hash_of(block_num.saturating_sub(1));
        BlockAggregatedChanges {
            extractor: "uniswap-v2".to_string(),
            chain: Chain::Ethereum,
            block: Block {
                number: block_num,
                hash,
                parent_hash,
                chain: Chain::Ethereum,
                ts: Default::default(),
            },
            revert: false,
            partial_block_index: partial_idx,
            ..Default::default()
        }
    }

    /// Test that full block as first message in partial mode is accepted
    #[test_log::test(tokio::test)]
    async fn test_partial_mode_accepts_full_block_as_first_message() {
        let (rpc_client, deltas_client, tx) = mock_clients_for_state_sync(None);
        let mut state_sync = with_mocked_clients(true, true, Some(rpc_client), Some(deltas_client))
            .with_partial_blocks(true);
        state_sync
            .initialize()
            .await
            .expect("Init failed");

        let (handle, mut block_rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();

        // Send full block as first message - should be accepted
        tx.send(make_block_changes(1, None))
            .await
            .unwrap();

        // Should receive the full block immediately
        let msg = timeout(Duration::from_millis(100), block_rx.recv())
            .await
            .expect("Should receive message")
            .expect("Channel open")
            .expect("No error");

        assert_eq!(msg.header.number, 1, "Should use block 1 (full block)");
        assert_eq!(msg.header.partial_block_index, None, "Should be a full block");

        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());
        jh.await.expect("Task should not panic");
    }

    /// Test that block number increase is detected as new block
    #[test_log::test(tokio::test)]
    async fn test_partial_mode_detects_block_number_increase() {
        let (rpc_client, deltas_client, tx) = mock_clients_for_state_sync(None);
        let mut state_sync = with_mocked_clients(true, true, Some(rpc_client), Some(deltas_client))
            .with_partial_blocks(true);
        state_sync
            .initialize()
            .await
            .expect("Init failed");

        let (handle, mut block_rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();

        // Send partial messages for block 1 (will be skipped - waiting for new block)
        tx.send(make_block_changes(1, Some(0)))
            .await
            .unwrap();
        tx.send(make_block_changes(1, Some(3)))
            .await
            .unwrap();

        // Verify no message received yet
        match timeout(Duration::from_millis(50), block_rx.recv()).await {
            Err(_) => { /* Expected: timeout, no message yet */ }
            Ok(_) => panic!("Should not receive message while waiting for new block"),
        }

        // Send partial for block 2 with HIGHER index (5 > 3) - should still be detected
        // because block number increased
        tx.send(make_block_changes(2, Some(5)))
            .await
            .unwrap();

        // Should receive the message for block 2
        let msg = timeout(Duration::from_millis(100), block_rx.recv())
            .await
            .expect("Should receive message")
            .expect("Channel open")
            .expect("No error");

        assert_eq!(msg.header.number, 2, "Should use block 2 (block number increased)");
        assert_eq!(msg.header.partial_block_index, Some(5));

        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());
        jh.await.expect("Task should not panic");
    }

    /// Test that partial mode skips new blocks that are already synced
    #[test_log::test(tokio::test)]
    async fn test_partial_mode_skips_already_synced_blocks() {
        let (rpc_client, deltas_client, tx) = mock_clients_for_state_sync(None);
        let mut state_sync = with_mocked_clients(true, true, Some(rpc_client), Some(deltas_client))
            .with_partial_blocks(true);
        state_sync
            .initialize()
            .await
            .expect("Init failed");

        // Set last_synced_block to block 5 - we've already synced up to here
        state_sync.last_synced_block = Some(BlockHeader {
            number: 5,
            hash: Bytes::from("0x05"),
            parent_hash: Bytes::from("0x04"),
            revert: false,
            timestamp: 0,
            partial_block_index: None,
        });
        // This test checks block selection, not the restart delay.
        state_sync.snapshot_jitter = Duration::ZERO;

        let (handle, mut block_rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();

        // Send partial for block 3 to establish baseline
        tx.send(make_block_changes(3, Some(2)))
            .await
            .unwrap();

        // Send "new block" for block 4 (partial index decreased) - but block 4 < last_synced (5)
        tx.send(make_block_changes(4, Some(0)))
            .await
            .unwrap();

        // Should be skipped because block 4 is already synced
        match timeout(Duration::from_millis(50), block_rx.recv()).await {
            Err(_) => { /* Expected: skipped because already synced */ }
            Ok(_) => panic!("Should skip block 4 because it's already synced"),
        }

        // Now send new block for block 6 (after last_synced)
        // First establish new partial index
        tx.send(make_block_changes(5, Some(3)))
            .await
            .unwrap();
        // Then trigger new block detection
        tx.send(make_block_changes(6, Some(0)))
            .await
            .unwrap();

        let msg = timeout(Duration::from_millis(100), block_rx.recv())
            .await
            .expect("Should receive message")
            .expect("Channel open")
            .expect("No error");

        assert_eq!(msg.header.number, 6, "Should use block 6 (after last synced)");

        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());
        jh.await.expect("Task should not panic");
    }

    #[test_log::test(tokio::test)]
    async fn test_get_snapshots_skips_entrypoints_when_not_dci() {
        let header = BlockHeader::default();
        let mut rpc = make_mock_client();
        let component = ProtocolComponent { id: "Component1".to_string(), ..Default::default() };

        let component_clone = component.clone();
        rpc.expect_get_snapshots()
            .returning(move |_request, _chunk_size, _concurrency| {
                Ok(Snapshot {
                    states: [(
                        "Component1".to_string(),
                        ComponentWithState {
                            state: ProtocolComponentState::new(
                                "Component1",
                                Default::default(),
                                Default::default(),
                            ),
                            component: component_clone.clone(),
                            entrypoints: vec![],
                            component_tvl: None,
                        },
                    )]
                    .into_iter()
                    .collect(),
                    vm_storage: HashMap::new(),
                })
            });

        // get_traced_entry_points should NOT be called for a non-DCI protocol
        rpc.expect_get_traced_entry_points()
            .never();

        let mut state_sync = with_mocked_clients(true, false, Some(rpc), None);
        // uses_dci defaults to false, no .with_dci() call needed
        state_sync
            .component_tracker
            .components
            .insert("Component1".to_string(), component);

        let components_arg = ["Component1".to_string()];
        let req_ids: Vec<String> = components_arg.to_vec();
        let components: HashMap<_, _> = state_sync
            .component_tracker
            .components
            .iter()
            .filter(|(id, _)| req_ids.contains(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let contract_ids: HashSet<Bytes> = state_sync
            .component_tracker
            .get_contracts_by_component(&req_ids)
            .into_iter()
            .collect();
        let params = FetchSnapshotParams {
            chain: Chain::Ethereum,
            protocol_system: "uniswap-v2".to_string(),
            block_number: header.number,
            uses_dci: false,
            retrieve_balances: true,
            include_tvl: false,
            instance: None,
        };
        let (snapshot, _, _) =
            fetch_snapshot(&state_sync.rpc_client, components, contract_ids, &params)
                .await
                .expect("Retrieving snapshot failed");

        assert!(snapshot
            .states
            .contains_key("Component1"));
    }

    #[test_log::test(tokio::test)]
    async fn test_get_snapshots_fetches_entrypoints_when_dci() {
        let header = BlockHeader::default();
        let mut rpc = make_mock_client();
        let component = ProtocolComponent { id: "Component1".to_string(), ..Default::default() };

        let component_clone = component.clone();
        rpc.expect_get_snapshots()
            .returning(move |_request, _chunk_size, _concurrency| {
                Ok(Snapshot {
                    states: [(
                        "Component1".to_string(),
                        ComponentWithState {
                            state: ProtocolComponentState::new(
                                "Component1",
                                Default::default(),
                                Default::default(),
                            ),
                            component: component_clone.clone(),
                            entrypoints: vec![],
                            component_tvl: None,
                        },
                    )]
                    .into_iter()
                    .collect(),
                    vm_storage: HashMap::new(),
                })
            });

        // get_traced_entry_points SHOULD be called for a DCI protocol
        rpc.expect_get_traced_entry_points()
            .times(1)
            .returning(|_| Ok(Page::new(HashMap::new(), 0, 0, 0)));

        let mut state_sync = with_mocked_clients(true, false, Some(rpc), None).with_dci(true);
        state_sync
            .component_tracker
            .components
            .insert("Component1".to_string(), component);

        let components_arg = ["Component1".to_string()];
        let req_ids: Vec<String> = components_arg.to_vec();
        let components: HashMap<_, _> = state_sync
            .component_tracker
            .components
            .iter()
            .filter(|(id, _)| req_ids.contains(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let contract_ids: HashSet<Bytes> = state_sync
            .component_tracker
            .get_contracts_by_component(&req_ids)
            .into_iter()
            .collect();
        let params = FetchSnapshotParams {
            chain: Chain::Ethereum,
            protocol_system: "uniswap-v2".to_string(),
            block_number: header.number,
            uses_dci: true,
            retrieve_balances: true,
            include_tvl: false,
            instance: None,
        };
        let (snapshot, _, _) =
            fetch_snapshot(&state_sync.rpc_client, components, contract_ids, &params)
                .await
                .expect("Retrieving snapshot failed");

        assert!(snapshot
            .states
            .contains_key("Component1"));
    }

    /// Test that in partial-blocks mode, new components are deferred until the block number
    /// increments (confirming the previous block is complete), then fired as a background task at
    /// the previous block's height. The snapshots appear in the first message of the block AFTER
    /// the one where the task was fired.
    ///
    /// Timeline:
    /// - Block 1 (full): initial sync
    /// - Block 2 partial: BrandNew + Preexisting added to deferred set (no task yet)
    /// - Block 3 partial: block number increments → task fired at snapshot_block=2; msg3 empty
    /// - Block 4 partial: task has completed → drain returns both snapshots in msg4
    #[test_log::test(tokio::test)]
    async fn test_partial_mode_defers_brand_new_component_snapshot_to_next_block() {
        use std::time::Duration;

        use tokio::{sync::mpsc::channel, time::timeout};

        let bg_done = Arc::new(tokio::sync::Notify::new());
        let mut rpc_client = make_mock_client();
        // get_protocol_components for BrandNew + Preexisting (background task fires at block 3)
        rpc_client
            .expect_get_protocol_components()
            .withf(|params: &crate::rpc::ProtocolComponentsParams| {
                params
                    .component_ids()
                    .is_some_and(|ids| ids.contains(&"BrandNew".to_string()))
            })
            .returning(|_| {
                Ok(Page::new(
                    none_paused(vec![
                        ProtocolComponent { id: "BrandNew".to_string(), ..Default::default() },
                        ProtocolComponent { id: "Preexisting".to_string(), ..Default::default() },
                    ]),
                    2,
                    0,
                    100,
                ))
            });
        // get_protocol_components for initial sync
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(Page::new(
                    none_paused(vec![
                        ProtocolComponent { id: "Component1".to_string(), ..Default::default() },
                        ProtocolComponent { id: "Component2".to_string(), ..Default::default() },
                    ]),
                    2,
                    0,
                    100,
                ))
            });
        // Background task fires when block 3 arrives: snapshot at block 2 (3 - 1).
        let bg_done_clone = bg_done.clone();
        rpc_client
            .expect_get_snapshots()
            .withf(
                |request: &SnapshotParameters,
                 _chunk_size: &Option<usize>,
                 _concurrency: &usize| {
                    request.block_number == 2 &&
                        (request
                            .components
                            .contains_key("BrandNew") ||
                            request
                                .components
                                .contains_key("Preexisting"))
                },
            )
            .returning(move |_request, _chunk_size, _concurrency| {
                let snap = Ok(Snapshot {
                    states: [
                        (
                            "BrandNew".to_string(),
                            ComponentWithState {
                                state: ProtocolComponentState::new(
                                    "BrandNew",
                                    Default::default(),
                                    Default::default(),
                                ),
                                component: ProtocolComponent {
                                    id: "BrandNew".to_string(),
                                    ..Default::default()
                                },
                                component_tvl: Some(100.0),
                                entrypoints: vec![],
                            },
                        ),
                        (
                            "Preexisting".to_string(),
                            ComponentWithState {
                                state: ProtocolComponentState::new(
                                    "Preexisting",
                                    Default::default(),
                                    Default::default(),
                                ),
                                component: ProtocolComponent {
                                    id: "Preexisting".to_string(),
                                    ..Default::default()
                                },
                                component_tvl: Some(75.0),
                                entrypoints: vec![],
                            },
                        ),
                    ]
                    .into_iter()
                    .collect(),
                    vm_storage: HashMap::new(),
                });
                bg_done_clone.notify_one();
                snap
            });
        // get_snapshots for initial sync (block 0, Component1+Component2)
        rpc_client
            .expect_get_snapshots()
            .returning(|_request, _chunk_size, _concurrency| {
                Ok(Snapshot {
                    states: [
                        (
                            "Component1".to_string(),
                            ComponentWithState {
                                state: ProtocolComponentState::new(
                                    "Component1",
                                    Default::default(),
                                    Default::default(),
                                ),
                                component: ProtocolComponent {
                                    id: "Component1".to_string(),
                                    ..Default::default()
                                },
                                component_tvl: Some(100.0),
                                entrypoints: vec![],
                            },
                        ),
                        (
                            "Component2".to_string(),
                            ComponentWithState {
                                state: ProtocolComponentState::new(
                                    "Component2",
                                    Default::default(),
                                    Default::default(),
                                ),
                                component: ProtocolComponent {
                                    id: "Component2".to_string(),
                                    ..Default::default()
                                },
                                component_tvl: Some(0.0),
                                entrypoints: vec![],
                            },
                        ),
                    ]
                    .into_iter()
                    .collect(),
                    vm_storage: HashMap::new(),
                })
            });
        rpc_client
            .expect_get_traced_entry_points()
            .returning(|_| Ok(Page::new(HashMap::new(), 0, 0, 0)));

        let mut deltas_client = MockDeltasClient::new();
        let (tx, rx) = channel(4);
        deltas_client
            .expect_subscribe()
            .return_once(move |_, _| Ok((Uuid::default(), rx)));
        deltas_client
            .expect_unsubscribe()
            .return_once(|_| Ok(()));

        let mut state_sync = with_mocked_clients(true, true, Some(rpc_client), Some(deltas_client))
            .with_partial_blocks(true);
        state_sync
            .initialize()
            .await
            .expect("Init failed");

        let (handle, mut block_rx) = state_sync.start().await;
        let (jh, close_tx) = handle.split();

        // Block 1 (full): used for initial sync merge
        tx.send(make_block_changes(1, None))
            .await
            .unwrap();
        let _msg1 = timeout(Duration::from_millis(200), block_rx.recv())
            .await
            .expect("Should receive initial + block 1")
            .expect("Channel open")
            .expect("No error");

        // Block 2 partial: BrandNew and Preexisting both appear. Neither task is fired yet —
        // both are added to deferred_snapshot_components.
        let mut block2 = make_block_changes(2, Some(2));
        block2.new_protocol_components = HashMap::from([(
            "BrandNew".to_string(),
            ProtocolComponent { id: "BrandNew".to_string(), ..Default::default() },
        )]);
        block2.component_tvl =
            HashMap::from([("BrandNew".to_string(), 100.0), ("Preexisting".to_string(), 75.0)]);
        tx.send(block2).await.unwrap();
        let msg2 = timeout(Duration::from_millis(200), block_rx.recv())
            .await
            .expect("Should receive block 2")
            .expect("Channel open")
            .expect("No error");

        assert!(
            !msg2
                .snapshots
                .states
                .contains_key("Preexisting"),
            "Preexisting should still be deferred in block 2, not yet snapshotted; got: {:?}",
            msg2.snapshots
                .states
                .keys()
                .collect::<Vec<_>>()
        );
        assert!(
            !msg2
                .snapshots
                .states
                .contains_key("BrandNew"),
            "BrandNew should still be deferred in block 2, not yet snapshotted"
        );

        // Block 3 partial: block number increments → deferred components fire as background task
        // at snapshot_block=2. msg3 has no snapshots (task just spawned).
        tx.send(make_block_changes(3, Some(1)))
            .await
            .unwrap();
        let msg3 = timeout(Duration::from_millis(200), block_rx.recv())
            .await
            .expect("Should receive block 3")
            .expect("Channel open")
            .expect("No error");

        assert_eq!(msg3.header.number, 3);
        assert_eq!(msg3.header.partial_block_index, Some(1));
        assert!(
            !msg3
                .snapshots
                .states
                .contains_key("BrandNew"),
            "BrandNew task just fired; snapshot not yet available in msg3"
        );
        assert!(
            !msg3
                .snapshots
                .states
                .contains_key("Preexisting"),
            "Preexisting task just fired; snapshot not yet available in msg3"
        );

        // Wait for the background snapshot task to complete before the next block arrives.
        bg_done.notified().await;

        // Block 4 partial: drain finds the completed task → both snapshots present in msg4.
        tx.send(make_block_changes(4, Some(0)))
            .await
            .unwrap();
        let msg4 = timeout(Duration::from_millis(200), block_rx.recv())
            .await
            .expect("Should receive block 4")
            .expect("Channel open")
            .expect("No error");

        assert_eq!(msg4.header.number, 4);
        assert_eq!(msg4.header.partial_block_index, Some(0));
        assert!(
            msg4.snapshots
                .states
                .contains_key("BrandNew"),
            "BrandNew snapshot should be in msg4 after background task drains; got keys: {:?}",
            msg4.snapshots
                .states
                .keys()
                .collect::<Vec<_>>()
        );
        assert!(
            msg4.snapshots
                .states
                .contains_key("Preexisting"),
            "Preexisting snapshot should be in msg4 after background task drains; got keys: {:?}",
            msg4.snapshots
                .states
                .keys()
                .collect::<Vec<_>>()
        );

        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = close_tx.send(());
        jh.await.expect("Task should not panic");
    }

    #[test]
    fn test_snapshot_backoff_duration() {
        assert_eq!(snapshot_backoff_duration(0), Duration::from_secs(1));
        assert_eq!(snapshot_backoff_duration(1), Duration::from_secs(1));
        assert_eq!(snapshot_backoff_duration(2), Duration::from_secs(2));
        assert_eq!(snapshot_backoff_duration(5), Duration::from_secs(16));
        assert_eq!(snapshot_backoff_duration(9), Duration::from_secs(256));
        assert_eq!(snapshot_backoff_duration(10), SNAPSHOT_BACKOFF_MAX);
        assert_eq!(snapshot_backoff_duration(u32::MAX), SNAPSHOT_BACKOFF_MAX);
    }

    /// The sorted component ids of every background snapshot fetch, in fetch order.
    type FetchedBatches = Arc<std::sync::Mutex<Vec<Vec<String>>>>;

    /// A started synchronizer whose RPC client scripts background snapshot fetches.
    struct BackoffHarness {
        deltas_tx: Sender<BlockAggregatedChanges>,
        block_rx: Receiver<SyncResult<StateSyncMessage<BlockHeader>>>,
        fetched_batches: FetchedBatches,
        /// Notified once per background fetch. The mock answers synchronously, so by the time a
        /// waiter wakes, the fetch task has sent its result.
        fetched: Arc<tokio::sync::Notify>,
        close_tx: oneshot::Sender<()>,
        join_handle: JoinHandle<()>,
    }

    impl BackoffHarness {
        /// Starts a synchronizer that tracks `Component1` after its initial sync. The background
        /// fetch with index `n` (from 0) fails with a stale block when `fails(n)` is true and
        /// otherwise returns the requested components.
        async fn start(fails: impl Fn(usize) -> bool + Send + 'static) -> Self {
            let fetched_batches = FetchedBatches::default();
            let fetched = Arc::new(tokio::sync::Notify::new());
            let mut rpc_client = make_mock_client();
            let batches = fetched_batches.clone();
            let notify = fetched.clone();
            rpc_client
                .expect_get_protocol_components()
                .withf(|params: &crate::rpc::ProtocolComponentsParams| {
                    params.component_ids().is_some()
                })
                .returning(move |params| {
                    let mut ids = params
                        .component_ids()
                        .cloned()
                        .unwrap_or_default();
                    ids.sort();
                    let fetch_index = {
                        let mut batches = batches.lock().unwrap();
                        batches.push(ids.clone());
                        batches.len() - 1
                    };
                    notify.notify_one();
                    if fails(fetch_index) {
                        return Err(RPCError::StaleBlock(
                            "version is older than the 10 minute limit".to_string(),
                        ));
                    }
                    let components: Vec<ProtocolComponent> = ids
                        .into_iter()
                        .map(|id| ProtocolComponent { id, ..Default::default() })
                        .collect();
                    let total = i64::try_from(components.len()).unwrap();
                    Ok(Page::new(none_paused(components), total, 0, 100))
                });
            rpc_client
                .expect_get_protocol_components()
                .returning(|_| {
                    Ok(Page::new(
                        none_paused(vec![ProtocolComponent {
                            id: "Component1".to_string(),
                            ..Default::default()
                        }]),
                        1,
                        0,
                        100,
                    ))
                });
            rpc_client
                .expect_get_snapshots()
                .returning(|request, _chunk_size, _concurrency| {
                    let states = request
                        .components
                        .iter()
                        .map(|(id, component)| {
                            let state = ComponentWithState {
                                state: ProtocolComponentState::new(
                                    id,
                                    Default::default(),
                                    Default::default(),
                                ),
                                component: component.clone(),
                                component_tvl: Some(100.0),
                                entrypoints: vec![],
                            };
                            (id.clone(), state)
                        })
                        .collect();
                    Ok(Snapshot { states, vm_storage: HashMap::new() })
                });
            rpc_client
                .expect_get_traced_entry_points()
                .returning(|_| Ok(Page::new(HashMap::new(), 0, 0, 0)));

            let mut deltas_client = MockDeltasClient::new();
            let (deltas_tx, rx) = channel(1);
            deltas_client
                .expect_subscribe()
                .return_once(move |_, _| Ok((Uuid::default(), rx)));
            deltas_client
                .expect_unsubscribe()
                .return_once(|_| Ok(()));

            let mut state_sync =
                with_mocked_clients(true, true, Some(rpc_client), Some(deltas_client));
            state_sync
                .initialize()
                .await
                .expect("Init failed");
            let (handle, block_rx) = state_sync.start().await;
            let (join_handle, close_tx) = handle.split();
            let mut harness =
                Self { deltas_tx, block_rx, fetched_batches, fetched, close_tx, join_handle };
            harness
                .sync_block(make_block_changes(1, None))
                .await;
            harness
        }

        /// Sends `delta` and waits for the synchronizer to emit that block.
        async fn sync_block(&mut self, delta: BlockAggregatedChanges) {
            self.deltas_tx
                .send(delta)
                .await
                .expect("Deltas channel open");
            timeout(Duration::from_millis(200), self.block_rx.recv())
                .await
                .expect("Should receive a block")
                .expect("Channel open")
                .expect("No error");
        }

        /// Sends block `block_number` with the given component TVLs.
        async fn sync_block_with_tvl(&mut self, block_number: u64, tvls: &[(&str, f64)]) {
            let mut delta = make_block_changes(block_number, None);
            delta.component_tvl = tvls
                .iter()
                .map(|(id, tvl)| (id.to_string(), *tvl))
                .collect();
            self.sync_block(delta).await;
        }

        /// Waits until the next background snapshot fetch has run.
        async fn wait_for_fetch(&self) {
            timeout(Duration::from_millis(200), self.fetched.notified())
                .await
                .expect("Expected a background snapshot fetch");
        }

        fn fetched_batches(&self) -> Vec<Vec<String>> {
            self.fetched_batches
                .lock()
                .unwrap()
                .clone()
        }

        async fn close(self) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the synchronizer may already have exited; the test only requests shutdown"
            )]
            let _ = self.close_tx.send(());
            self.join_handle
                .await
                .expect("Task should not panic");
        }
    }

    /// Timeline (clock paused, backoffs 1 s then 2 s):
    /// - Block 2: "Late" crosses the TVL threshold → fetch #1 fails with a stale block
    /// - Block 3: #1 drains into a 1 s backoff; "Fresh" crosses the threshold and waits
    /// - +1 s, block 4: backoff ended → "Late" and "Fresh" fetched together as #2, which fails
    /// - Block 5: #2 drains into a 2 s backoff
    /// - +1 s, block 6: still backing off; no fetch
    /// - +1 s, block 7: backoff ended → fetch #3
    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_background_snapshot_backoff() {
        let mut harness = BackoffHarness::start(|_| true).await;

        harness
            .sync_block_with_tvl(2, &[("Late", 100.0)])
            .await;
        harness.wait_for_fetch().await;
        harness
            .sync_block_with_tvl(3, &[("Fresh", 100.0)])
            .await;
        tokio::time::advance(Duration::from_secs(1)).await;
        harness
            .sync_block(make_block_changes(4, None))
            .await;
        harness.wait_for_fetch().await;
        harness
            .sync_block(make_block_changes(5, None))
            .await;
        tokio::time::advance(Duration::from_secs(1)).await;
        harness
            .sync_block(make_block_changes(6, None))
            .await;
        let batches_before_second_backoff_ends = harness.fetched_batches().len();
        tokio::time::advance(Duration::from_secs(1)).await;
        harness
            .sync_block(make_block_changes(7, None))
            .await;
        harness.wait_for_fetch().await;
        let fetched_batches = harness.fetched_batches();
        harness.close().await;

        let late_and_fresh = vec!["Fresh".to_string(), "Late".to_string()];
        assert_eq!(
            fetched_batches,
            vec![vec!["Late".to_string()], late_and_fresh.clone(), late_and_fresh]
        );
        assert_eq!(
            batches_before_second_backoff_ends, 2,
            "Second backoff must be longer than the first"
        );
    }

    /// Timeline (clock paused):
    /// - Block 2: "Late" crosses the TVL threshold → fetch #1 fails with a stale block
    /// - Block 3: #1 drains into a 1 s backoff; "Gone" crosses the threshold and waits
    /// - Block 4: "Gone" drops below the threshold and leaves the queue
    /// - +1 s, block 5: backoff ended → only "Late" is fetched
    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_background_snapshot_backoff_tvl_drop() {
        let mut harness = BackoffHarness::start(|_| true).await;

        harness
            .sync_block_with_tvl(2, &[("Late", 100.0)])
            .await;
        harness.wait_for_fetch().await;
        harness
            .sync_block_with_tvl(3, &[("Gone", 100.0)])
            .await;
        harness
            .sync_block_with_tvl(4, &[("Gone", 0.0)])
            .await;
        tokio::time::advance(Duration::from_secs(1)).await;
        harness
            .sync_block(make_block_changes(5, None))
            .await;
        harness.wait_for_fetch().await;
        let fetched_batches = harness.fetched_batches();
        harness.close().await;

        assert_eq!(fetched_batches, vec![vec!["Late".to_string()], vec!["Late".to_string()]]);
    }

    /// Timeline (clock paused):
    /// - Block 2: "Late" crosses the TVL threshold → fetch #1 fails, starting a 1 s backoff
    /// - +1 s, block 4: fetch #2 of "Late" succeeds, which resets the backoff on the next drain
    /// - Block 5: "Other" crosses the threshold → fetch #3 fails
    /// - +1 s, block 7: a reset backoff lasts 1 s again, so "Other" is fetched as #4
    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_background_snapshot_backoff_reset() {
        let mut harness = BackoffHarness::start(|fetch_index| fetch_index != 1).await;

        harness
            .sync_block_with_tvl(2, &[("Late", 100.0)])
            .await;
        harness.wait_for_fetch().await;
        harness
            .sync_block(make_block_changes(3, None))
            .await;
        tokio::time::advance(Duration::from_secs(1)).await;
        harness
            .sync_block(make_block_changes(4, None))
            .await;
        harness.wait_for_fetch().await;
        harness
            .sync_block_with_tvl(5, &[("Other", 100.0)])
            .await;
        harness.wait_for_fetch().await;
        harness
            .sync_block(make_block_changes(6, None))
            .await;
        tokio::time::advance(Duration::from_secs(1)).await;
        harness
            .sync_block(make_block_changes(7, None))
            .await;
        harness.wait_for_fetch().await;
        let fetched_batches = harness.fetched_batches();
        harness.close().await;

        assert_eq!(
            fetched_batches,
            vec![
                vec!["Late".to_string()],
                vec!["Late".to_string()],
                vec!["Other".to_string()],
                vec!["Other".to_string()],
            ]
        );
    }

    /// Timeline: block 2 pauses "Pool"; block 3 reports its TVL above the add threshold, which
    /// must not fetch it; block 4 lets a wrongly spawned fetch run before the check.
    #[test_log::test(tokio::test)]
    async fn test_delta_loop_skips_pool_paused_in_earlier_block() {
        let mut harness = BackoffHarness::start(|_| false).await;

        let mut pause = make_block_changes(2, None);
        pause.paused_components = HashSet::from(["Pool".to_string()]);
        harness.sync_block(pause).await;
        harness
            .sync_block_with_tvl(3, &[("Pool", 100.0)])
            .await;
        harness
            .sync_block(make_block_changes(4, None))
            .await;
        let fetched_batches = harness.fetched_batches();
        harness.close().await;

        assert!(fetched_batches.is_empty());
    }

    #[test_log::test(tokio::test)]
    async fn test_partial_mode_applies_pause_from_skipped_message() {
        let (rpc_client, _, _) = mock_clients_for_state_sync(None);
        let mut pause = make_block_changes(1, Some(0));
        pause.paused_components = HashSet::from(["Component1".to_string()]);
        let mut first = make_block_changes(2, Some(0));
        first.component_tvl =
            HashMap::from([("Component1".to_string(), 100.0), ("Component2".to_string(), 100.0)]);
        let deltas_client = mock_deltas_emitting_messages(vec![pause, first]);
        let mut state_sync = with_mocked_clients(true, true, Some(rpc_client), Some(deltas_client))
            .with_partial_blocks(true);
        state_sync
            .initialize()
            .await
            .expect("Init failed");

        let msg = first_message(state_sync).await;

        let tvl = msg
            .deltas
            .expect("First message has deltas")
            .component_tvl;
        assert_eq!(tvl.keys().collect::<Vec<_>>(), vec!["Component2"]);
    }

    fn with_filter(
        filter: ComponentFilter,
        rpc_client: MockRPCClient,
        deltas_client: MockDeltasClient,
    ) -> ProtocolStateSynchronizer<ArcRPCClient<MockRPCClient>, ArcDeltasClient<MockDeltasClient>>
    {
        ProtocolStateSynchronizer::new(
            ExtractorIdentity::new(Chain::Ethereum, "uniswap-v2"),
            true,
            filter,
            1,
            Duration::from_secs(0),
            true,
            false,
            true,
            ArcRPCClient(Arc::new(rpc_client)),
            ArcDeltasClient(Arc::new(deltas_client)),
            10_u64,
        )
    }

    #[tokio::test]
    async fn test_apply_missed_pauses_first_start() {
        let mut state_sync = with_filter(
            ComponentFilter::with_tvl_range(5.0, 10.0),
            MockRPCClient::new(),
            MockDeltasClient::new(),
        );
        let pool = ProtocolComponent { id: "Pool".to_string(), ..Default::default() };
        state_sync
            .component_tracker
            .components
            .insert("Pool".to_string(), pool);
        let mut pause = make_block_changes(1, None);
        pause.paused_components = HashSet::from(["Pool".to_string()]);
        state_sync
            .component_tracker
            .record_pause_events(&pause);

        state_sync
            .apply_missed_pauses(&header_of(&make_block_changes(1, None)))
            .await
            .expect("apply missed pauses");

        assert!(state_sync
            .removed_while_starting
            .is_empty());
        assert!(state_sync
            .component_tracker
            .components
            .is_empty());
    }

    /// A component unpaused during the gap before a restart is tracked again.
    #[rstest::rstest]
    #[case::ids(ComponentFilter::Ids(vec!["pool".to_string()]))]
    #[case::tvl(ComponentFilter::with_tvl_range(5.0, 10.0))]
    #[tokio::test]
    async fn test_apply_missed_pauses_restart_tracks_unpaused(#[case] filter: ComponentFilter) {
        let pool = || ProtocolComponent { id: "pool".to_string(), ..Default::default() };
        // Answers every components request: the restart's pause check, the TVL check and the
        // request to start tracking.
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(move |_| Ok(Page::new(none_paused(vec![pool()]), 1, 0, 100)));
        let mut state_sync = with_filter(filter, rpc_client, MockDeltasClient::new());
        let mut pause = make_block_changes(1, None);
        pause.paused_components = HashSet::from(["pool".to_string()]);
        state_sync
            .component_tracker
            .record_pause_events(&pause);
        // The restart subscribes again, so the pause event belongs to the earlier subscription.
        state_sync
            .component_tracker
            .forget_pause_events();
        state_sync.last_synced_block = Some(header_of(&make_block_changes(1, None)));

        state_sync
            .apply_missed_pauses(&header_of(&make_block_changes(5, None)))
            .await
            .expect("apply missed pauses");

        assert_eq!(
            state_sync
                .component_tracker
                .get_tracked_component_ids(),
            vec!["pool"]
        );
    }

    /// On a restart without a gap no snapshot follows, so an unpaused component waits in the
    /// snapshot queue instead of being tracked without state.
    #[tokio::test]
    async fn test_apply_missed_pauses_restart_without_gap_queues_unpaused() {
        let mut state_sync = with_filter(
            ComponentFilter::Ids(vec!["pool".to_string()]),
            MockRPCClient::new(),
            MockDeltasClient::new(),
        );
        state_sync.last_synced_block = Some(header_of(&make_block_changes(1, None)));
        state_sync.unpaused_while_starting = HashSet::from(["pool".to_string()]);

        state_sync
            .apply_missed_pauses(&header_of(&make_block_changes(2, None)))
            .await
            .expect("apply missed pauses");

        assert!(state_sync
            .component_tracker
            .components
            .is_empty());
        assert_eq!(state_sync.snapshot_queue.get("pool"), Some(&SnapshotStatus::Backoff));
    }

    /// A restart stops tracking "Pool", which the server reports as paused, and its first attempt
    /// fails. The retry finds "Pool" already stopped, yet still reports it as removed.
    #[tokio::test]
    async fn test_apply_missed_pauses_retry_keeps_removed() {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                let pool = ProtocolComponent { id: "Pool".to_string(), ..Default::default() };
                let components =
                    ComponentsWithPauses::new(vec![pool], HashSet::from(["Pool".to_string()]));
                Ok(Page::new(components, 1, 0, 100))
            });
        let mut state_sync = with_filter(
            ComponentFilter::with_tvl_range(5.0, 10.0),
            rpc_client,
            MockDeltasClient::new(),
        );
        let pool = ProtocolComponent { id: "Pool".to_string(), ..Default::default() };
        state_sync
            .component_tracker
            .components
            .insert("Pool".to_string(), pool);
        state_sync.last_synced_block = Some(header_of(&make_block_changes(1, None)));
        state_sync
            .apply_missed_pauses(&header_of(&make_block_changes(5, None)))
            .await
            .expect("first attempt");

        state_sync
            .apply_missed_pauses(&header_of(&make_block_changes(6, None)))
            .await
            .expect("retry");

        assert_eq!(
            state_sync
                .removed_while_starting
                .keys()
                .collect::<Vec<_>>(),
            vec!["Pool"]
        );
    }

    /// "pool" was unpaused while starting, and the first attempt fails to start tracking it. The
    /// retry tracks it.
    #[tokio::test]
    async fn test_apply_missed_pauses_retry_keeps_unpaused() {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .times(1)
            .returning(|_| Err(RPCError::Fatal("server unreachable".to_string())));
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                let pool = ProtocolComponent { id: "pool".to_string(), ..Default::default() };
                Ok(Page::new(none_paused(vec![pool]), 1, 0, 100))
            });
        let mut state_sync = with_filter(
            ComponentFilter::Ids(vec!["pool".to_string()]),
            rpc_client,
            MockDeltasClient::new(),
        );
        state_sync.unpaused_while_starting = HashSet::from(["pool".to_string()]);
        let first_header = header_of(&make_block_changes(1, None));
        state_sync
            .apply_missed_pauses(&first_header)
            .await
            .expect_err("first attempt fails");

        state_sync
            .apply_missed_pauses(&first_header)
            .await
            .expect("retry");

        assert_eq!(
            state_sync
                .component_tracker
                .get_tracked_component_ids(),
            vec!["pool"]
        );
    }

    /// Runs `state_sync` until its first message, then shuts it down.
    async fn first_message(
        state_sync: ProtocolStateSynchronizer<
            ArcRPCClient<MockRPCClient>,
            ArcDeltasClient<MockDeltasClient>,
        >,
    ) -> StateSyncMessage<BlockHeader> {
        first_messages(state_sync, 1)
            .await
            .remove(0)
    }

    /// Runs `state_sync` until its first `count` messages, then shuts it down.
    async fn first_messages(
        mut state_sync: ProtocolStateSynchronizer<
            ArcRPCClient<MockRPCClient>,
            ArcDeltasClient<MockDeltasClient>,
        >,
        count: usize,
    ) -> Vec<StateSyncMessage<BlockHeader>> {
        let (block_tx, mut block_rx) = channel(10);
        let (end_tx, end_rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            state_sync
                .state_sync(&block_tx, end_rx, Duration::ZERO)
                .await
        });
        let mut msgs = Vec::with_capacity(count);
        for _ in 0..count {
            let msg = timeout(Duration::from_millis(500), block_rx.recv())
                .await
                .expect("Should receive a message")
                .expect("Channel should be open")
                .expect("Should not be an error");
            msgs.push(msg);
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the synchronizer may already have exited; the test only requests shutdown"
        )]
        let _ = end_tx.send(());
        handle
            .await
            .expect("Task should not panic")
            .expect("state sync should end without an error");
        msgs
    }

    #[tokio::test]
    async fn test_restart_reports_pool_paused_during_gap() {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                let pool = ProtocolComponent { id: "Pool".to_string(), ..Default::default() };
                let components =
                    ComponentsWithPauses::new(vec![pool], HashSet::from(["Pool".to_string()]));
                Ok(Page::new(components, 1, 0, 100))
            });
        let mut state_sync = with_filter(
            ComponentFilter::with_tvl_range(5.0, 10.0),
            rpc_client,
            mock_deltas_emitting(vec![10]),
        );
        let pool = ProtocolComponent { id: "Pool".to_string(), ..Default::default() };
        state_sync
            .component_tracker
            .components
            .insert("Pool".to_string(), pool);
        state_sync.last_synced_block = Some(header_of(&make_block_changes(5, None)));

        let msg = first_message(state_sync).await;

        assert_eq!(
            msg.removed_components
                .keys()
                .collect::<Vec<_>>(),
            vec!["Pool"]
        );
    }

    fn instance_block(number: u64, instance: Option<&str>) -> BlockAggregatedChanges {
        BlockAggregatedChanges {
            instance: instance.map(str::to_string),
            ..make_block_changes(number, None)
        }
    }

    fn component_of(id: &str, version: &str) -> ProtocolComponent {
        ProtocolComponent {
            id: id.to_string(),
            static_attributes: HashMap::from([(
                "version".to_string(),
                Bytes::from(version.as_bytes().to_vec()),
            )]),
            ..Default::default()
        }
    }

    fn snapshot_of<'a>(components: impl IntoIterator<Item = &'a ProtocolComponent>) -> Snapshot {
        let states = components
            .into_iter()
            .map(|component| {
                let state = ComponentWithState {
                    state: ProtocolComponentState::new(
                        &component.id,
                        Default::default(),
                        Default::default(),
                    ),
                    component: component.clone(),
                    component_tvl: None,
                    entrypoints: vec![],
                };
                (component.id.clone(), state)
            })
            .collect();
        Snapshot { states, vm_storage: HashMap::new() }
    }

    fn components_page(components: Vec<ProtocolComponent>) -> Page<ComponentsWithPauses> {
        let total = i64::try_from(components.len()).expect("few components");
        Page::new(none_paused(components), total, 0, 100)
    }

    /// Mocks a server that holds instance "v2", with the components "kept" and "new". It allows
    /// one request for the components.
    fn mock_rpc_of_v2() -> MockRPCClient {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .times(..=1)
            .returning(|_| {
                Ok(components_page(vec![component_of("kept", "v2"), component_of("new", "v2")]))
            });
        rpc_client
            .expect_get_snapshots()
            .returning(|request, _, _| Ok(snapshot_of(request.components.values())));
        rpc_client
    }

    /// Returns a synchronizer that tracks "kept" and "gone" of an earlier instance.
    fn sync_with_former_components(
        rpc_client: MockRPCClient,
        deltas_client: MockDeltasClient,
    ) -> ProtocolStateSynchronizer<ArcRPCClient<MockRPCClient>, ArcDeltasClient<MockDeltasClient>>
    {
        let mut state_sync =
            with_mocked_clients(true, false, Some(rpc_client), Some(deltas_client));
        for id in ["kept", "gone"] {
            state_sync
                .component_tracker
                .components
                .insert(id.to_string(), component_of(id, "v1"));
        }
        state_sync
    }

    /// Asserts that `msg` replaces "kept" and "gone" with the components of "v2".
    fn assert_switches_to_v2(msg: &StateSyncMessage<BlockHeader>) {
        let snapshot_components: HashMap<_, _> = msg
            .snapshots
            .states
            .iter()
            .map(|(id, state)| (id.as_str(), &state.component))
            .collect();
        assert_eq!(
            snapshot_components,
            HashMap::from([
                ("kept", &component_of("kept", "v2")),
                ("new", &component_of("new", "v2"))
            ])
        );
        assert_eq!(
            msg.removed_components,
            HashMap::from([("gone".to_string(), component_of("gone", "v1"))])
        );
    }

    /// The first block after a restart follows the last synced one.
    #[rstest::rstest]
    #[case::same(Some("v1"), Some("v1"), false)]
    #[case::changed(Some("v1"), Some("v2"), true)]
    #[case::absent_to_present(None, Some("v2"), true)]
    #[case::present_to_absent(Some("v1"), None, false)]
    #[case::absent(None, None, false)]
    #[tokio::test]
    async fn test_restart_on_next_block_with_instance(
        #[case] synced: Option<&str>,
        #[case] incoming: Option<&str>,
        #[case] expect_switch: bool,
    ) {
        let deltas_client = mock_deltas_emitting_messages(vec![instance_block(6, incoming)]);
        let mut state_sync = sync_with_former_components(mock_rpc_of_v2(), deltas_client);
        state_sync.last_synced_block = Some(header_of(&make_block_changes(5, None)));
        state_sync.component_tracker.instance = synced.map(str::to_string);

        let msg = first_message(state_sync).await;

        assert_eq!(msg.header.number, 6);
        let deltas = msg.deltas.as_ref().expect("has deltas");
        assert_eq!(deltas.instance.as_deref(), incoming.or(synced));
        if expect_switch {
            assert_switches_to_v2(&msg);
        } else {
            assert_eq!(msg.snapshots, Snapshot::default());
            assert!(msg.removed_components.is_empty());
        }
    }

    /// An absent instance neither counts as a change nor hides one.
    #[rstest::rstest]
    #[case::never_named(&[None, None], None)]
    #[case::first_named(&[None, Some("v1")], None)]
    #[case::no_longer_named(&[Some("v1"), None, None], None)]
    #[case::same_after_gap(&[Some("v1"), None, Some("v1")], None)]
    #[case::changed_after_gap(&[Some("v1"), None, Some("v2")], Some("v2"))]
    #[case::changed_after_first_named(&[None, Some("v1"), Some("v2")], Some("v2"))]
    fn test_observe_instance(#[case] named: &[Option<&str>], #[case] expected: Option<&str>) {
        let mut state_sync = with_mocked_clients(true, false, None, None);

        let mut observed = None;
        for instance in named {
            observed = state_sync.observe_instance(&mut instance_block(1, *instance));
        }

        assert_eq!(observed.as_deref(), expected);
        assert_eq!(state_sync.instance_changed, expected.is_some());
    }

    /// The instance changes between two consecutive blocks of a running subscription. The client
    /// must not forward a delta of "v2" before the snapshot of "v2". The last subscription
    /// continues from the next block of the same instance, so it needs no snapshot.
    #[test_log::test(tokio::test(start_paused = true))]
    async fn test_instance_change_in_running_subscription() {
        let mut deltas_client = MockDeltasClient::new();
        let v2_blocks = |numbers: std::ops::RangeInclusive<u64>| {
            numbers
                .map(|number| instance_block(number, Some("v2")))
                .collect()
        };
        let subscriptions: [Vec<_>; 3] = [
            vec![
                instance_block(6, Some("v1")),
                instance_block(7, Some("v1")),
                instance_block(8, Some("v2")),
                instance_block(9, Some("v2")),
            ],
            v2_blocks(9..=80),
            v2_blocks(81..=82),
        ];
        for messages in subscriptions {
            let (tx, rx) = channel(1);
            deltas_client
                .expect_subscribe()
                .times(1)
                .return_once(move |_, _| {
                    tokio::spawn(async move {
                        for message in messages {
                            if tx.send(message).await.is_err() {
                                return;
                            }
                            sleep(Duration::from_secs(1)).await;
                        }
                    });
                    Ok((Uuid::default(), rx))
                });
        }
        deltas_client
            .expect_unsubscribe()
            .returning(|_| Ok(()));
        let mut state_sync = sync_with_former_components(mock_rpc_of_v2(), deltas_client);
        state_sync.last_synced_block = Some(header_of(&make_block_changes(5, None)));
        state_sync.component_tracker.instance = Some("v1".to_string());

        let (handle, mut block_rx) = state_sync.start().await;
        let (join_handle, close_tx) = handle.split();
        let mut msgs = Vec::new();
        loop {
            let msg = timeout(Duration::from_secs(100), block_rx.recv())
                .await
                .expect("Should receive a message")
                .expect("Channel should be open")
                .expect("Should not be an error");
            let is_last = msg.header.number == 82;
            msgs.push(msg);
            if is_last {
                break;
            }
        }
        close_tx
            .send(())
            .expect("the synchronizer still runs");
        join_handle
            .await
            .expect("Task should not panic");

        for (index, msg) in msgs.iter().enumerate() {
            let instance = msg
                .deltas
                .as_ref()
                .and_then(|deltas| deltas.instance.as_deref());
            assert_eq!(instance, Some(if index < 2 { "v1" } else { "v2" }));
            if index == 2 {
                assert_switches_to_v2(msg);
            } else {
                assert_eq!(msg.snapshots, Snapshot::default());
                assert!(msg.removed_components.is_empty());
            }
        }
    }

    /// On the first start the consumer holds nothing, but the synchronizer already loaded the
    /// components. The skipped message names "v1" and pauses "kept", which "v2" does not. It
    /// also unpauses "gone", which "v2" does not have: the client must not ask for it.
    #[tokio::test]
    async fn test_instance_change_before_first_message() {
        let mut skipped = instance_block(1, Some("v1"));
        skipped.partial_block_index = Some(0);
        skipped.paused_components = HashSet::from(["kept".to_string()]);
        skipped.unpaused_components = HashSet::from(["gone".to_string()]);
        let mut first = instance_block(2, Some("v2"));
        first.partial_block_index = Some(0);
        let deltas_client = mock_deltas_emitting_messages(vec![skipped, first]);
        let state_sync =
            sync_with_former_components(mock_rpc_of_v2(), deltas_client).with_partial_blocks(true);

        let msg = first_message(state_sync).await;

        let mut ids: Vec<_> = msg.snapshots.states.keys().collect();
        ids.sort();
        assert_eq!(ids, vec!["kept", "new"]);
        assert!(msg.removed_components.is_empty());
    }

    /// The first component list, read before any message, can name an instance. Only a first
    /// message of another one makes the client ask for the components again, and accept no other
    /// answer.
    #[rstest::rstest]
    #[case::same(Some("v1"), Some("v1"), &[None])]
    #[case::changed(Some("v1"), Some("v2"), &[None, Some("v2")])]
    #[case::list_without_instance(None, Some("v2"), &[None])]
    #[case::message_without_instance(Some("v1"), None, &[None])]
    #[tokio::test]
    async fn test_first_message_after_component_list(
        #[case] listed: Option<&str>,
        #[case] incoming: Option<&str>,
        #[case] expected_lists: &[Option<&str>],
    ) {
        let mut rpc_client = make_mock_client();
        let lists = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = lists.clone();
        let first_list = listed.map(str::to_string);
        rpc_client
            .expect_get_protocol_components()
            .returning(move |request| {
                let requested = request.instance().map(str::to_string);
                recorded
                    .lock()
                    .unwrap()
                    .push(requested.clone());
                let list = none_paused(vec![component_of("pool", "any")])
                    .with_instance(requested.or_else(|| first_list.clone()));
                Ok(Page::new(list, 1, 0, 100))
            });
        let expected = incoming.or(listed).map(str::to_string);
        rpc_client
            .expect_get_snapshots()
            .times(1)
            .withf(move |request, _, _| request.instance == expected.as_deref())
            .returning(|request, _, _| Ok(snapshot_of(request.components.values())));
        let deltas_client = mock_deltas_emitting_messages(vec![instance_block(6, incoming)]);
        let mut state_sync =
            with_mocked_clients(true, false, Some(rpc_client), Some(deltas_client));

        state_sync
            .initialize()
            .await
            .expect("the list is available");
        let msg = first_message(state_sync).await;

        assert!(msg
            .snapshots
            .states
            .contains_key("pool"));
        let expected_lists: Vec<_> = expected_lists
            .iter()
            .map(|instance| instance.map(str::to_string))
            .collect();
        assert_eq!(*lists.lock().unwrap(), expected_lists);
    }

    /// The server cannot list the components at the start, nor when the first message arrives. The
    /// next attempt loads them, and its first message looks like the one of a normal start.
    #[rstest::rstest]
    #[tokio::test]
    async fn test_start_while_server_is_not_ready(
        #[values(None, Some("v2"))] incoming: Option<&'static str>,
        #[values(true, false)] include_snapshots: bool,
    ) {
        let mut rpc_client = make_mock_client();
        let lists = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = lists.clone();
        rpc_client
            .expect_get_protocol_components()
            .returning(move |request| {
                let mut recorded = recorded.lock().unwrap();
                recorded.push(request.instance().map(str::to_string));
                if recorded.len() < 3 {
                    return Err(RPCError::NotReady {
                        reason: "catching up".to_string(),
                        retry_after: Duration::ZERO,
                    });
                }
                let list = none_paused(vec![component_of("pool", "v2")])
                    .with_instance(Some("v2".to_string()));
                Ok(Page::new(list, 1, 0, 100))
            });
        rpc_client
            .expect_get_snapshots()
            .times(usize::from(include_snapshots))
            .returning(|request, _, _| Ok(snapshot_of(request.components.values())));
        let mut deltas_client = MockDeltasClient::new();
        deltas_client
            .expect_subscribe()
            .times(2)
            .returning(move |_, _| {
                let (tx, rx) = channel(2);
                for number in [6, 7] {
                    let mut block = instance_block(number, incoming);
                    block
                        .state_deltas
                        .insert("pool".to_string(), ProtocolComponentStateDelta::default());
                    tx.try_send(block)
                        .expect("the channel has room");
                }
                // Keeps the subscription open.
                tokio::spawn(async move { tx.closed().await });
                Ok((Uuid::default(), rx))
            });
        deltas_client
            .expect_unsubscribe()
            .returning(|_| Ok(()));
        let mut state_sync =
            with_mocked_clients(true, false, Some(rpc_client), Some(deltas_client));
        state_sync.include_snapshots = include_snapshots;
        state_sync.max_retries = 2;

        state_sync
            .initialize()
            .await
            .expect("the start does not need the components");
        let (_handle, mut block_rx) = state_sync.start().await;
        let mut msgs = Vec::new();
        for _ in 0..2 {
            let msg = timeout(Duration::from_secs(5), block_rx.recv())
                .await
                .expect("Should receive a message")
                .expect("Channel should be open")
                .expect("Should not be an error");
            let instance = msg
                .deltas
                .as_ref()
                .and_then(|deltas| deltas.instance.as_deref());
            assert_eq!(instance, Some("v2"), "block {}", msg.header.number);
            msgs.push(msg);
        }
        let msg = msgs.remove(0);

        let expected_snapshot = if include_snapshots {
            snapshot_of(&[component_of("pool", "v2")])
        } else {
            Snapshot::default()
        };
        assert_eq!(msg.snapshots, expected_snapshot);
        assert!(msg.removed_components.is_empty());
        let deltas = msg.deltas.expect("has deltas");
        assert!(deltas.state_deltas.contains_key("pool"), "the pool is tracked");
        assert!(deltas
            .new_protocol_components
            .is_empty());
        let incoming = incoming.map(str::to_string);
        assert_eq!(*lists.lock().unwrap(), vec![None, incoming.clone(), incoming]);
    }

    /// Returns a deltas client whose subscriptions emit the current block at once and then one
    /// every second. Block 1 is the one of `started`.
    fn mock_block_every_second(started: Instant) -> MockDeltasClient {
        let mut deltas_client = MockDeltasClient::new();
        deltas_client
            .expect_subscribe()
            .returning(move |_, _| {
                let (tx, rx) = channel(10);
                tokio::spawn(async move {
                    let mut number = started.elapsed().as_secs() + 1;
                    while tx
                        .send(make_block_changes(number, None))
                        .await
                        .is_ok()
                    {
                        number += 1;
                        tokio::time::sleep_until(started + Duration::from_secs(number)).await;
                    }
                });
                Ok((Uuid::default(), rx))
            });
        deltas_client
            .expect_unsubscribe()
            .returning(|_| Ok(()));
        deltas_client
    }

    /// The server of "late" asks for a wait beyond the client's time limit, and its next answer is
    /// an error that would stop the start of both protocols.
    #[tokio::test]
    async fn test_feed_starts_when_a_server_fails_after_the_limit() {
        let mut healthy_server = mockito::Server::new_async().await;
        healthy_server
            .mock("POST", "/v1/protocol_components")
            .with_body(
                r#"{"protocol_components": [],
                    "pagination": {"page": 0, "page_size": 1, "total": 0}}"#,
            )
            .create_async()
            .await;
        let mut late_server = mockito::Server::new_async().await;
        late_server
            .mock("POST", "/v1/protocol_components")
            .with_status(503)
            .with_header("Retry-After", "1")
            .expect(1)
            .create_async()
            .await;
        late_server
            .mock("POST", "/v1/protocol_components")
            .with_status(500)
            .with_body("no database connection")
            .create_async()
            .await;
        let mut block_sync =
            crate::feed::BlockSynchronizer::new(Duration::from_secs(1), Duration::from_secs(1), 20);
        block_sync.startup_timeout(Duration::from_secs(5));
        for (name, server) in [("healthy", &healthy_server), ("late", &late_server)] {
            let rpc_client =
                HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                    .expect("create client")
                    .with_test_backoff_policy();
            block_sync = block_sync.register_synchronizer(
                ExtractorIdentity::new(Chain::Ethereum, name),
                with_http_client(rpc_client, mock_block_every_second(Instant::now())),
            );
        }

        let (_task, mut feed) = block_sync
            .run()
            .await
            .expect("the feed starts without the late protocol");

        let msg = timeout(Duration::from_secs(5), feed.recv())
            .await
            .expect("the feed sends a message")
            .expect("the feed is open")
            .expect("the feed has no error");
        assert!(msg.state_msgs.contains_key("healthy"));
    }

    /// The server lists the components of "late" 20 s after the start, and those of "healthy" at
    /// once. The feed starts with "healthy" after the startup timeout of 5 s, and "late" joins
    /// with a snapshot.
    #[tokio::test(start_paused = true)]
    async fn test_protocol_that_is_not_ready_joins_a_running_feed() {
        let started = Instant::now();
        let mut block_sync =
            crate::feed::BlockSynchronizer::new(Duration::from_secs(1), Duration::from_secs(1), 20);
        block_sync.startup_timeout(Duration::from_secs(5));
        for (name, ready_after) in [("healthy", 0), ("late", 20)] {
            let mut rpc_client = make_mock_client();
            rpc_client
                .expect_get_protocol_components()
                .returning(move |_| {
                    if started.elapsed() < Duration::from_secs(ready_after) {
                        return Err(RPCError::NotReady {
                            reason: "catching up".to_string(),
                            retry_after: Duration::from_secs(1),
                        });
                    }
                    Ok(components_page(vec![component_of(name, "v1")]))
                });
            rpc_client
                .expect_get_snapshots()
                .returning(|request, _, _| Ok(snapshot_of(request.components.values())));
            let mut state_sync = with_mocked_clients(
                true,
                false,
                Some(rpc_client),
                Some(mock_block_every_second(started)),
            );
            state_sync.max_retries = 32;
            state_sync.retry_cooldown = Duration::from_secs(2);
            block_sync = block_sync
                .register_synchronizer(ExtractorIdentity::new(Chain::Ethereum, name), state_sync);
        }

        let (_task, mut feed) = block_sync
            .run()
            .await
            .expect("the feed starts without the late protocol");

        let mut healthy_blocks = Vec::new();
        let joined = timeout(Duration::from_secs(60), async {
            loop {
                let msg = feed
                    .recv()
                    .await
                    .expect("the feed is open")
                    .expect("the feed has no error");
                let late_state = msg.sync_states.get("late");
                assert!(
                    !matches!(late_state, Some(crate::feed::SynchronizerState::Ended(_))),
                    "{late_state:?}"
                );
                if let Some(healthy) = msg.state_msgs.get("healthy") {
                    healthy_blocks.push(healthy.header.number);
                }
                if let Some(late) = msg.state_msgs.get("late") {
                    break late.clone();
                }
            }
        })
        .await
        .expect("the late protocol joins");

        assert!(healthy_blocks.len() > 10, "{healthy_blocks:?}");
        assert!(healthy_blocks.is_sorted(), "{healthy_blocks:?}");
        assert!(joined.header.number >= 20, "{}", joined.header.number);
        assert_eq!(joined.snapshots, snapshot_of(&[component_of("late", "v1")]));
    }

    #[tokio::test]
    async fn test_other_error_of_the_first_list_fails_the_start() {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| Err(RPCError::ServerUnreachable("down".to_string())));
        let mut state_sync = with_mocked_clients(true, false, Some(rpc_client), None);

        let result = state_sync.initialize().await;

        assert!(
            matches!(result, Err(SynchronizerError::RPCError(RPCError::ServerUnreachable(_)))),
            "{result:?}"
        );
    }

    /// "pool" passes the TVL filter at block 2, which its server does not have yet: at first the
    /// server has no blocks at all, then it is still behind. No later block names "pool", so the
    /// client must ask again by itself.
    #[tokio::test]
    async fn test_component_joins_after_its_server_caught_up() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/v1/protocol_components")
            .with_header(tycho_common::dto::INSTANCE_HEADER, "v1")
            .with_body_from_request(|request| {
                let body = request
                    .utf8_lossy_body()
                    .expect("the request has a body");
                let components = if body.contains(r#""pool""#) {
                    r#"{"id": "pool", "protocol_system": "uniswap-v2",
                        "protocol_type_name": "Pool", "chain": "ethereum", "tokens": [],
                        "contract_ids": [], "static_attributes": {}, "change": "Creation",
                        "creation_tx": "0x00", "created_at": "2022-01-01T00:00:00"}"#
                } else {
                    ""
                };
                format!(
                    r#"{{"protocol_components": [{components}],
                        "pagination": {{"page": 0, "page_size": 1, "total": 1}}}}"#
                )
                .into_bytes()
            })
            .create_async()
            .await;
        let mut answers = Vec::new();
        for (status, body) in [
            (503, "Not ready: no blocks yet"),
            (404, "Could not find Version with id `Block(Number((Ethereum, 2)))`!"),
            (
                200,
                r#"{"states": [{"component_id": "pool", "attributes": {}, "balances": {}}],
                    "pagination": {"page": 0, "page_size": 1, "total": 1}}"#,
            ),
        ] {
            let mut answer = server
                .mock("POST", "/v1/protocol_state")
                .with_status(status)
                .with_header(tycho_common::dto::INSTANCE_HEADER, "v1")
                .with_body(body)
                .expect(1);
            if status == 503 {
                answer = answer.with_header("Retry-After", "1");
            }
            answers.push(answer.create_async().await);
        }
        let mut blocks: Vec<_> = (1..=200)
            .map(|number| instance_block(number, Some("v1")))
            .collect();
        blocks[1].component_tvl = HashMap::from([("pool".to_string(), 100.0)]);
        let rpc_client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let mut state_sync = with_http_client(rpc_client, mock_deltas_emitting_messages(blocks));
        state_sync
            .initialize()
            .await
            .expect("the server lists the components");

        let (_handle, mut block_rx) = state_sync.start().await;
        let joined = timeout(Duration::from_secs(8), async {
            loop {
                let msg = block_rx
                    .recv()
                    .await
                    .expect("Channel should be open")
                    .expect("Should not be an error");
                if !msg.snapshots.states.is_empty() {
                    break msg;
                }
            }
        })
        .await
        .expect("the pool joins");

        assert!(joined
            .snapshots
            .states
            .contains_key("pool"));
        for answer in answers {
            answer.assert();
        }
    }

    /// Only "v2" serves requests, so a background fetch for "v1" asks again every second.
    #[tokio::test]
    async fn test_instance_change_stops_background_requests() {
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = requests.clone();
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/v1/protocol_components")
            .with_header(tycho_common::dto::INSTANCE_HEADER, "v2")
            .with_body_from_request(move |_| {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                br#"{"protocol_components": [],
                    "pagination": {"page": 0, "page_size": 1, "total": 0}}"#
                    .to_vec()
            })
            .create_async()
            .await;
        let count = || requests.load(std::sync::atomic::Ordering::SeqCst);
        let rpc_client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let mut state_sync = with_http_client(rpc_client, MockDeltasClient::new());
        state_sync.component_tracker.instance = Some("v1".to_string());
        let block = instance_block(6, Some("v1"));
        state_sync.spawn_snapshot_task(vec!["pool".to_string()], &header_of(&block), &block);
        timeout(Duration::from_secs(5), async {
            while count() == 0 {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the background fetch asks the server");

        state_sync.observe_instance(&mut instance_block(7, Some("v2")));
        state_sync
            .reload_components()
            .await
            .expect("the server has v2");
        let after_reload = count();
        sleep(Duration::from_millis(1500)).await;

        assert_eq!(count(), after_reload);
    }

    #[tokio::test]
    async fn test_background_snapshot_accepts_one_instance() {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .times(1)
            .withf(|request| request.instance() == Some("v1"))
            .returning(|_| Ok(components_page(vec![component_of("pool", "v1")])));
        rpc_client
            .expect_get_traced_entry_points()
            .times(1)
            .withf(|request| request.instance() == Some("v1"))
            .returning(|_| Ok(Page::new(HashMap::new(), 0, 0, 100)));
        rpc_client
            .expect_get_snapshots()
            .times(1)
            .withf(|request, _, _| request.instance == Some("v1"))
            .returning(|request, _, _| Ok(snapshot_of(request.components.values())));
        // The default of the paginated request, which the mock would replace.
        let rpc_client = ArcRPCClient(Arc::new(rpc_client));
        let params = FetchSnapshotParams {
            chain: Chain::Ethereum,
            protocol_system: "uniswap-v2".to_string(),
            block_number: 1,
            uses_dci: true,
            retrieve_balances: true,
            include_tvl: false,
            instance: Some("v1".to_string()),
        };

        let result =
            fetch_snapshot_background(rpc_client, vec!["pool".to_string()], HashSet::new(), params)
                .await
                .expect("fetch snapshot");

        assert!(result
            .snapshot
            .states
            .contains_key("pool"));
    }

    /// The first snapshot request after the change fails, and the server lists other components
    /// when the next block retries. The removed components are the ones the consumer holds, not
    /// the ones of the failed attempt.
    #[rstest::rstest]
    #[case::same_instance("v2")]
    #[case::changed_again("v3")]
    #[tokio::test]
    async fn test_instance_change_with_stale_snapshot_block(#[case] retried: &str) {
        let mut rpc_client = make_mock_client();
        let mut listings = vec![
            vec![component_of("new", "v2")],
            vec![component_of("kept", "v2"), component_of("unsent", "v2")],
        ];
        rpc_client
            .expect_get_protocol_components()
            .times(2)
            .returning(move |_| Ok(components_page(listings.pop().expect("two requests"))));
        rpc_client
            .expect_get_snapshots()
            .times(1)
            .returning(|_, _, _| Err(RPCError::StaleBlock("too old".to_string())));
        rpc_client
            .expect_get_snapshots()
            .returning(|request, _, _| Ok(snapshot_of(request.components.values())));
        let deltas_client = mock_deltas_emitting_messages(vec![
            instance_block(6, Some("v2")),
            instance_block(7, Some(retried)),
        ]);
        let mut state_sync = sync_with_former_components(rpc_client, deltas_client);
        state_sync.last_synced_block = Some(header_of(&make_block_changes(5, None)));
        state_sync.component_tracker.instance = Some("v1".to_string());

        let msg = first_message(state_sync).await;

        assert_eq!(msg.header.number, 7);
        assert_eq!(msg.snapshots, snapshot_of(&[component_of("new", "v2")]));
        assert_eq!(
            msg.removed_components,
            HashMap::from([
                ("kept".to_string(), component_of("kept", "v1")),
                ("gone".to_string(), component_of("gone", "v1"))
            ])
        );
    }

    /// The snapshot after the change leaves out "kept", and every block changes it. The consumer
    /// must drop "kept" and receive no delta of it before its background snapshot. A component
    /// that never gets a state is requested in the background once.
    #[rstest::rstest]
    #[case::state_available_later(true)]
    #[case::never_a_state(false)]
    #[tokio::test]
    async fn test_instance_change_with_incomplete_snapshot(#[case] available_later: bool) {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|request| {
                assert_eq!(request.instance(), Some("v2"));
                let components = [component_of("kept", "v2"), component_of("new", "v2")]
                    .into_iter()
                    .filter(|component| {
                        request
                            .component_ids()
                            .is_none_or(|ids| ids.contains(&component.id))
                    })
                    .collect();
                Ok(components_page(components))
            });
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = requests.clone();
        rpc_client
            .expect_get_snapshots()
            .returning(move |request, _, _| {
                assert_eq!(request.instance, Some("v2"));
                let mut recorded = recorded.lock().unwrap();
                let mut ids: Vec<_> = request
                    .components
                    .keys()
                    .cloned()
                    .collect();
                ids.sort();
                recorded.push(ids);
                let has_kept = available_later && recorded.len() > 1;
                let components = request.components.values();
                Ok(snapshot_of(components.filter(|component| has_kept || component.id != "kept")))
            });
        let blocks = (6..=10)
            .map(|number| {
                let mut block = instance_block(number, Some("v2"));
                for id in ["kept", "new"] {
                    block
                        .state_deltas
                        .insert(id.to_string(), ProtocolComponentStateDelta::default());
                }
                block
            })
            .collect();
        let mut state_sync =
            sync_with_former_components(rpc_client, mock_deltas_emitting_messages(blocks));
        state_sync.last_synced_block = Some(header_of(&make_block_changes(5, None)));
        state_sync.component_tracker.instance = Some("v1".to_string());

        let msgs = first_messages(state_sync, 5).await;

        assert_eq!(msgs[0].snapshots, snapshot_of(&[component_of("new", "v2")]));
        assert_eq!(
            msgs[0].removed_components,
            HashMap::from([
                ("kept".to_string(), component_of("kept", "v1")),
                ("gone".to_string(), component_of("gone", "v1"))
            ])
        );
        let mut added = false;
        for msg in &msgs {
            let deltas = msg.deltas.as_ref().expect("has deltas");
            assert!(deltas.state_deltas.contains_key("new"));
            added |= msg
                .snapshots
                .states
                .contains_key("kept");
            if available_later {
                assert_eq!(deltas.state_deltas.contains_key("kept"), added);
            }
        }
        assert_eq!(added, available_later);
        assert_eq!(
            *requests.lock().unwrap(),
            vec![vec!["kept".to_string(), "new".to_string()], vec!["kept".to_string()]]
        );
    }

    /// Without snapshots, the first message of the new instance names its components.
    #[rstest::rstest]
    #[case::same("v1", false)]
    #[case::changed("v2", true)]
    #[tokio::test]
    async fn test_no_state_restart_with_instance(
        #[case] incoming: &str,
        #[case] expect_switch: bool,
    ) {
        let mut rpc_client = make_mock_client();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(components_page(vec![component_of("kept", "v2"), component_of("new", "v2")]))
            });
        rpc_client
            .expect_get_snapshots()
            .never();
        let deltas_client = mock_deltas_emitting_messages(vec![instance_block(6, Some(incoming))]);
        let mut state_sync = sync_with_former_components(rpc_client, deltas_client);
        state_sync.include_snapshots = false;
        state_sync.last_synced_block = Some(header_of(&make_block_changes(5, None)));
        state_sync.component_tracker.instance = Some("v1".to_string());

        let msg = first_message(state_sync).await;

        let named = msg
            .deltas
            .expect("has deltas")
            .new_protocol_components;
        if expect_switch {
            assert_eq!(
                named,
                HashMap::from([
                    ("kept".to_string(), component_of("kept", "v2")),
                    ("new".to_string(), component_of("new", "v2"))
                ])
            );
            assert_eq!(
                msg.removed_components,
                HashMap::from([("gone".to_string(), component_of("gone", "v1"))])
            );
        } else {
            assert!(named.is_empty());
            assert!(msg.removed_components.is_empty());
        }
    }

    /// A background snapshot of the former instance finishes after the change.
    #[tokio::test]
    async fn test_instance_change_drops_background_snapshots() {
        let deltas_client = mock_deltas_emitting_messages(vec![
            instance_block(6, Some("v2")),
            instance_block(7, Some("v2")),
        ]);
        let mut state_sync = sync_with_former_components(mock_rpc_of_v2(), deltas_client);
        state_sync.last_synced_block = Some(header_of(&make_block_changes(5, None)));
        state_sync.component_tracker.instance = Some("v1".to_string());
        let (task, result_tx) = snapshot_task_in_flight("late");
        state_sync.snapshot_tasks.push(task);
        assert!(
            result_tx
                .send(Ok(fetch_result("late", &[])))
                .is_ok(),
            "the task waits for its result"
        );

        let msgs = first_messages(state_sync, 2).await;

        assert_switches_to_v2(&msgs[0]);
        assert_eq!(msgs[1].snapshots, Snapshot::default());
    }

    /// A skipped message unpauses "pool". With `re_paused`, a later skipped message pauses it
    /// again, so the synchronizer must not request it.
    #[rstest::rstest]
    #[case::unpaused(false, &["pool"])]
    #[case::re_paused(true, &[])]
    #[tokio::test]
    async fn test_partial_mode_applies_unpause_from_skipped_message(
        #[case] re_paused: bool,
        #[case] expected_tvl: &[&str],
    ) {
        let mut rpc_client = make_mock_client();
        if !re_paused {
            rpc_client
                .expect_get_protocol_components()
                .returning(|_| {
                    let pool = ProtocolComponent { id: "pool".to_string(), ..Default::default() };
                    Ok(Page::new(none_paused(vec![pool]), 1, 0, 100))
                });
            rpc_client
                .expect_get_snapshots()
                .returning(|_, _, _| Ok(Snapshot::default()));
        }
        let mut unpause = make_block_changes(1, Some(0));
        unpause.unpaused_components = HashSet::from(["pool".to_string()]);
        let mut messages = vec![unpause];
        if re_paused {
            let mut pause = make_block_changes(1, Some(1));
            pause.paused_components = HashSet::from(["pool".to_string()]);
            messages.push(pause);
        }
        let mut first = make_block_changes(2, Some(0));
        first.component_tvl = HashMap::from([("pool".to_string(), 1.0)]);
        messages.push(first);
        let state_sync = with_filter(
            ComponentFilter::Ids(vec!["pool".to_string()]),
            rpc_client,
            mock_deltas_emitting_messages(messages),
        )
        .with_partial_blocks(true);

        let msg = first_message(state_sync).await;

        let tvl = msg
            .deltas
            .expect("First message has deltas")
            .component_tvl;
        assert_eq!(tvl.keys().collect::<Vec<_>>(), expected_tvl);
    }

    /// A snapshot task in flight for `component_id`, spawned now, and the sender that completes
    /// it.
    fn snapshot_task_in_flight(
        component_id: &str,
    ) -> (SnapshotTask, oneshot::Sender<Result<SnapshotFetchResult, SynchronizerError>>) {
        let (tx, receiver) = oneshot::channel();
        let task = SnapshotTask {
            component_ids: vec![component_id.to_string()],
            snapshot_block: 1,
            spawned_at: Instant::now(),
            receiver,
        };
        (task, tx)
    }

    fn stale_block_error() -> SynchronizerError {
        SynchronizerError::RPCError(RPCError::StaleBlock(
            "version is older than the 10 minute limit".to_string(),
        ))
    }

    /// Timeline (clock paused): "OldOk" and "OldErr" are spawned, then 1 ms later "New". "New"
    /// fails and starts a 1 s backoff. After it ends, "OldOk" succeeds and "OldErr" fails;
    /// neither result touches the backoff, because both tasks were spawned before it started.
    #[tokio::test(start_paused = true)]
    async fn test_drain_snapshot_results_spawned_before_backoff() {
        let mut state_sync = with_mocked_clients(true, false, None, None);
        let (old_ok, old_ok_tx) = snapshot_task_in_flight("OldOk");
        let (old_err, old_err_tx) = snapshot_task_in_flight("OldErr");
        tokio::time::advance(Duration::from_millis(1)).await;
        let (new, new_tx) = snapshot_task_in_flight("New");
        state_sync
            .snapshot_tasks
            .extend([old_ok, old_err, new]);

        #[expect(
            clippy::let_underscore_must_use,
            reason = "the snapshot task result is only consumed if the receiver is still held"
        )]
        let _ = new_tx.send(Err(stale_block_error()));
        state_sync.drain_completed_snapshots();
        let backoff_started = state_sync
            .snapshot_backoff
            .expect("The failure of New starts a backoff");
        tokio::time::advance(Duration::from_secs(2)).await;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the snapshot task result is only consumed if the receiver is still held"
        )]
        let _ = old_ok_tx.send(Ok(SnapshotFetchResult {
            components: HashMap::new(),
            paused_component_ids: HashSet::new(),
            contract_ids: HashSet::new(),
            dci_update: DCIUpdate::default(),
            snapshot: Snapshot::default(),
            snapshot_block: 1,
        }));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the snapshot task result is only consumed if the receiver is still held"
        )]
        let _ = old_err_tx.send(Err(stale_block_error()));
        state_sync.drain_completed_snapshots();

        let backoff = state_sync
            .snapshot_backoff
            .expect("Results of older tasks do not reset the backoff");
        assert_eq!(backoff.failures, 1);
        assert_eq!(backoff.retry_at, backoff_started.retry_at);
    }

    /// A successful fetch at block 1 of `fetched`, with `paused` reported as paused.
    fn fetch_result(fetched: &str, paused: &[&str]) -> SnapshotFetchResult {
        let component = ProtocolComponent { id: fetched.to_string(), ..Default::default() };
        let state = ComponentWithState {
            state: ProtocolComponentState {
                component_id: fetched.to_string(),
                attributes: HashMap::new(),
                balances: HashMap::new(),
            },
            component: component.clone(),
            component_tvl: None,
            entrypoints: vec![],
        };
        SnapshotFetchResult {
            components: HashMap::from([(fetched.to_string(), component)]),
            paused_component_ids: paused
                .iter()
                .map(|id| id.to_string())
                .collect(),
            contract_ids: HashSet::new(),
            dci_update: DCIUpdate::default(),
            snapshot: Snapshot {
                states: HashMap::from([(fetched.to_string(), state)]),
                vm_storage: HashMap::new(),
            },
            snapshot_block: 1,
        }
    }

    #[tokio::test]
    async fn test_drain_snapshot_paused_in_flight() {
        let mut state_sync = with_mocked_clients(true, false, None, None);
        let (task, tx) = snapshot_task_in_flight("Pool");
        state_sync.snapshot_tasks.push(task);
        let mut pause = make_block_changes(2, None);
        pause.paused_components = HashSet::from(["Pool".to_string()]);
        state_sync
            .component_tracker
            .record_pause_events(&pause);

        #[expect(
            clippy::let_underscore_must_use,
            reason = "the snapshot task result is only consumed if the receiver is still held"
        )]
        let _ = tx.send(Ok(fetch_result("Pool", &[])));
        let snapshot = state_sync.drain_completed_snapshots();

        assert!(snapshot.states.is_empty());
        assert!(state_sync
            .component_tracker
            .components
            .is_empty());
    }

    /// The fetch ran at block 1 and reported "Paused" as paused. A block may unpause it, at the
    /// snapshot block or after it.
    #[rstest::rstest]
    #[case::still_paused(None, true)]
    #[case::unpaused_at_snapshot_block(Some(1), false)]
    #[case::unpaused_since(Some(2), false)]
    #[tokio::test]
    async fn test_drain_snapshot_records_paused(
        #[case] unpaused_at: Option<u64>,
        #[case] expect_paused: bool,
    ) {
        let mut state_sync = with_mocked_clients(true, false, None, None);
        let (task, tx) = snapshot_task_in_flight("Pool");
        state_sync.snapshot_tasks.push(task);
        if let Some(block) = unpaused_at {
            let mut unpause = make_block_changes(block, None);
            unpause.unpaused_components = HashSet::from(["Paused".to_string()]);
            state_sync
                .component_tracker
                .record_pause_events(&unpause);
        }

        #[expect(
            clippy::let_underscore_must_use,
            reason = "the snapshot task result is only consumed if the receiver is still held"
        )]
        let _ = tx.send(Ok(fetch_result("Pool", &["Paused"])));
        state_sync.drain_completed_snapshots();

        let paused = ProtocolComponent { id: "Paused".to_string(), ..Default::default() };
        let mut later_fetch = HashMap::from([("Paused".to_string(), paused)]);
        state_sync
            .component_tracker
            .drop_paused_from(&mut later_fetch);
        assert_eq!(later_fetch.is_empty(), expect_paused);
        let queued = state_sync.snapshot_queue.get("Paused");
        assert_eq!(queued == Some(&SnapshotStatus::Backoff), !expect_paused);
    }

    /// Directly exercises all four mutation paths of `apply_deltas_to_snapshot`:
    /// attribute update, attribute deletion, balance merge, and VM slot/balance/code overwrite.
    /// Also verifies that deltas at or before `snapshot_block` are skipped.
    #[test]
    fn test_apply_deltas_to_snapshot() {
        use tycho_common::models::{
            contract::{Account, AccountDelta},
            protocol::{ComponentBalance, ProtocolComponentStateDelta},
            ChangeType,
        };

        let contract_addr = Bytes::from("0xc0ffee");
        let token_addr = Bytes::from("0xdeadbeef");

        // Build the snapshot at block 5: one component with attributes and balances,
        // one VM contract with slots and native balance.
        let mut snapshot = Snapshot {
            states: [(
                "comp1".to_string(),
                ComponentWithState {
                    state: ProtocolComponentState::new(
                        "comp1",
                        [
                            ("keep".to_string(), Bytes::from("0x01")),
                            ("delete_me".to_string(), Bytes::from("0x02")),
                        ]
                        .into_iter()
                        .collect(),
                        [(token_addr.clone(), Bytes::from("0x64"))]
                            .into_iter()
                            .collect(),
                    ),
                    component: ProtocolComponent::default(),
                    component_tvl: None,
                    entrypoints: vec![],
                },
            )]
            .into_iter()
            .collect(),
            vm_storage: [(
                contract_addr.clone(),
                Account {
                    chain: Chain::Ethereum,
                    address: contract_addr.clone(),
                    title: String::new(),
                    slots: [(Bytes::from("0x01"), Bytes::from("0xaa"))]
                        .into_iter()
                        .collect(),
                    native_balance: Bytes::from("0x10"),
                    token_balances: HashMap::new(),
                    code: Bytes::from("0x0a0b"),
                    code_hash: Default::default(),
                    balance_modify_tx: Default::default(),
                    code_modify_tx: Default::default(),
                    creation_tx: None,
                },
            )]
            .into_iter()
            .collect(),
        };

        // Two buffered deltas: block 5 (at snapshot_block, must be skipped) and block 6
        // (after snapshot_block, must be applied).
        let skipped_delta = BlockAggregatedChanges {
            block: Block { number: 5, ..Default::default() },
            state_deltas: [(
                "comp1".to_string(),
                ProtocolComponentStateDelta::new(
                    "comp1",
                    [("keep".to_string(), Bytes::from("0xff"))]
                        .into_iter()
                        .collect(),
                    HashSet::new(),
                ),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let applied_delta = BlockAggregatedChanges {
            block: Block { number: 6, ..Default::default() },
            state_deltas: [(
                "comp1".to_string(),
                ProtocolComponentStateDelta::new(
                    "comp1",
                    [("keep".to_string(), Bytes::from("0x99"))]
                        .into_iter()
                        .collect(),
                    ["delete_me".to_string()]
                        .into_iter()
                        .collect(),
                ),
            )]
            .into_iter()
            .collect(),
            component_balances: [(
                "comp1".to_string(),
                [(
                    token_addr.clone(),
                    ComponentBalance::new(
                        token_addr.clone(),
                        Bytes::from("0xc8"),
                        200.0,
                        Default::default(),
                        "comp1",
                    ),
                )]
                .into_iter()
                .collect(),
            )]
            .into_iter()
            .collect(),
            account_deltas: [(
                contract_addr.clone(),
                AccountDelta::new(
                    Chain::Ethereum,
                    contract_addr.clone(),
                    [
                        (Bytes::from("0x01"), Some(Bytes::from("0xbb"))),
                        (Bytes::from("0x02"), Some(Bytes::from("0xcc"))),
                    ]
                    .into_iter()
                    .collect(),
                    Some(Bytes::from("0x20")),
                    Some(Bytes::from("0x0c0d")),
                    ChangeType::Update,
                ),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };

        let mut sync = with_mocked_clients(true, false, None, None);
        sync.buffered_deltas = vec![skipped_delta, applied_delta];

        let contract_ids: HashSet<Bytes> = [contract_addr.clone()]
            .into_iter()
            .collect();
        sync.apply_deltas_to_snapshot(&mut snapshot, 5, &contract_ids);

        let comp = &snapshot.states["comp1"].state;

        // Attribute update applied
        assert_eq!(comp.attributes["keep"], Bytes::from("0x99"));
        // Attribute deletion applied
        assert!(!comp
            .attributes
            .contains_key("delete_me"));
        // Balance merge applied
        assert_eq!(comp.balances[&token_addr], Bytes::from("0xc8"));

        let account = &snapshot.vm_storage[&contract_addr];
        // Existing slot overwritten, new slot added
        assert_eq!(account.slots[&Bytes::from("0x01")], Bytes::from("0xbb"));
        assert_eq!(account.slots[&Bytes::from("0x02")], Bytes::from("0xcc"));
        // Native balance updated
        assert_eq!(account.native_balance, Bytes::from("0x20"));
        // Code updated
        assert_eq!(account.code, Bytes::from("0x0c0d"));
    }

    /// The server reports "Paused" as paused; an event may have unpaused it.
    #[rstest::rstest]
    #[case::no_event(false)]
    #[case::unpaused_by_event(true)]
    #[tokio::test]
    async fn test_fetch_snapshot_background_skips_paused(#[case] unpaused_by_event: bool) {
        let mut rpc_client = MockRPCClient::new();
        rpc_client
            .expect_get_snapshots()
            .returning(|_, _, _| Ok(Snapshot::default()));
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(Page::new(
                    ComponentsWithPauses::new(
                        vec![ProtocolComponent { id: "Paused".to_string(), ..Default::default() }],
                        HashSet::from(["Paused".to_string()]),
                    ),
                    1,
                    0,
                    100,
                ))
            });
        let params = FetchSnapshotParams {
            chain: Chain::Ethereum,
            protocol_system: "uniswap-v2".to_string(),
            block_number: 1,
            uses_dci: false,
            retrieve_balances: true,
            include_tvl: false,
            instance: None,
        };

        let unpaused =
            if unpaused_by_event { HashSet::from(["Paused".to_string()]) } else { HashSet::new() };

        let result =
            fetch_snapshot_background(rpc_client, vec!["Paused".to_string()], unpaused, params)
                .await
                .expect("fetch snapshot");

        assert_eq!(result.components.contains_key("Paused"), unpaused_by_event);
        assert_eq!(result.paused_component_ids.is_empty(), unpaused_by_event);
    }

    /// Block 1 may unpause "pool", whose snapshot the synchronizer then fetches at block 1 from a
    /// server that still reports it as paused.
    #[rstest::rstest]
    #[case::no_event(false)]
    #[case::unpaused_at_snapshot_block(true)]
    #[tokio::test]
    async fn test_snapshot_unpaused_by_event(#[case] unpaused_by_event: bool) {
        let mut rpc_client = MockRPCClient::new();
        rpc_client
            .expect_get_protocol_components()
            .returning(|_| {
                Ok(Page::new(
                    ComponentsWithPauses::new(
                        vec![ProtocolComponent { id: "pool".to_string(), ..Default::default() }],
                        HashSet::from(["pool".to_string()]),
                    ),
                    1,
                    0,
                    100,
                ))
            });
        rpc_client
            .expect_get_snapshots()
            .returning(|_, _, _| Ok(Snapshot::default()));
        let mut state_sync = with_mocked_clients(true, false, Some(rpc_client), None);
        let mut block = make_block_changes(1, None);
        if unpaused_by_event {
            block.unpaused_components = HashSet::from(["pool".to_string()]);
        }
        state_sync
            .component_tracker
            .record_pause_events(&block);

        state_sync.spawn_snapshot_task(
            vec!["pool".to_string()],
            &BlockHeader { number: 1, ..Default::default() },
            &block,
        );
        for _ in 0..100 {
            if state_sync.snapshot_tasks.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
            state_sync.drain_completed_snapshots();
        }

        assert!(state_sync.snapshot_tasks.is_empty());
        let tracker = &state_sync.component_tracker;
        assert_eq!(tracker.components.contains_key("pool"), unpaused_by_event);
        assert_eq!(tracker.unpaused_by_event(&"pool".to_string()), unpaused_by_event);
    }
}
