use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use metrics::gauge;
use tokio::{
    runtime::Handle,
    sync::{
        mpsc::{self, error::TrySendError, Receiver, Sender},
        oneshot, watch, Mutex,
    },
    task::JoinHandle,
};
use tokio_stream::StreamExt;
use tracing::{debug, error, info, info_span, instrument, trace, warn, Instrument};
use tycho_common::{
    models::{
        blockchain::{Block, BlockAggregatedChanges},
        ExtractorIdentity,
    },
    traits::AccountExtractor,
};
use tycho_ethereum::services::entrypoint_tracer::tracer::EVMEntrypointService;
use tycho_storage::postgres::cache::CachedGateway;
use uuid::Uuid;

use crate::{
    extractor::{
        dynamic_contract_indexer::{
            dci::DynamicContractIndexer, hooks::hook_dci::UniswapV4HookDCI,
        },
        pause::PartialPauseEvents,
        DeltaCommand, ExtractionError, Extractor, ExtractorExtension, ExtractorMsg,
    },
    pb::sf::substreams::rpc::v2::BlockScopedData,
    substreams::stream::{BlockResponse, SubstreamsStream},
};

/// Enum to handle both standard DCI and UniswapV4 Hook DCI
#[expect(
    clippy::large_enum_variant,
    reason = "one plugin is alive per extractor, so the size difference between variants is irrelevant"
)]
pub(crate) enum DCIPlugin<AE: AccountExtractor + Send + Sync> {
    Standard(DynamicContractIndexer<AE, EVMEntrypointService, CachedGateway>),
    UniswapV4Hooks(Box<UniswapV4HookDCI<AE, EVMEntrypointService, CachedGateway>>),
}

#[async_trait]
impl<AE: AccountExtractor + Send + Sync> ExtractorExtension for DCIPlugin<AE> {
    async fn process_block_update(
        &mut self,
        block_changes: &mut crate::extractor::models::BlockChanges,
    ) -> Result<(), ExtractionError> {
        match self {
            DCIPlugin::Standard(dci) => {
                dci.process_block_update(block_changes)
                    .await
            }
            DCIPlugin::UniswapV4Hooks(hooks_dci) => {
                hooks_dci
                    .process_block_update(block_changes)
                    .await
            }
        }
    }

    async fn process_revert(
        &mut self,
        target_block: &tycho_common::models::BlockHash,
    ) -> Result<(), ExtractionError> {
        match self {
            DCIPlugin::Standard(dci) => dci.process_revert(target_block).await,
            DCIPlugin::UniswapV4Hooks(hooks_dci) => {
                hooks_dci
                    .process_revert(target_block)
                    .await
            }
        }
    }

    fn cache_size(&self) -> usize {
        match self {
            DCIPlugin::Standard(dci) => dci.cache_size(),
            DCIPlugin::UniswapV4Hooks(hooks_dci) => hooks_dci.cache_size(),
        }
    }

    fn emit_cache_metrics(&self, chain: &str, extractor: &str) {
        match self {
            DCIPlugin::Standard(dci) => dci.emit_cache_metrics(chain, extractor),
            DCIPlugin::UniswapV4Hooks(hooks_dci) => hooks_dci.emit_cache_metrics(chain, extractor),
        }
    }
}

/// Buffer size of a client subscription channel. A client is removed once it is full, so the
/// buffer absorbs a short pause: about a minute on BSC (about 2.2 blocks per second), but about
/// 25 seconds on Base with partial blocks, where partials and full blocks share the channel.
const CLIENT_SUBSCRIPTION_CHANNEL_SIZE: usize = 128;

pub enum ControlMessage {
    Stop,
    Subscribe { sender: Sender<DeltaCommand>, subscription_id: Uuid, user_identity: Option<String> },
}

/// Whether the supervisor of an extractor takes new subscribers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamState {
    /// The supervisor takes new subscribers. It registers them as soon as it reads their request,
    /// even while it builds or restarts the extractor.
    Open,
    /// The extractor's stream is not open on this process. The process follows a leader that
    /// syncs the extractor's history, and opens the stream once the leader gets near the chain
    /// head.
    WaitingForLeader,
}

/// Why a subscription to an extractor failed.
#[derive(Debug, thiserror::Error)]
pub enum SubscribeError {
    #[error("The extractor's control channel is closed")]
    ControlChannelClosed,
    #[error("The extractor's control channel stayed full for {0:?}")]
    Timeout(std::time::Duration),
    /// The supervisor waits for the leader to sync the extractor's history. tycho-client's
    /// synchronizer retries a rejected subscription on the same WS connection, so a client that a
    /// load balancer keeps on such a follower spends its retries here.
    #[error(
        "The extractor does not stream on this instance yet: the leader syncs its history. \
         Subscribe again later or on another instance."
    )]
    NotStreaming,
}

/// A trait for a message sender that can be used to subscribe to messages.
///
/// Extracted out of [`ExtractorHandle`] to allow for easier testing.
#[async_trait]
pub trait MessageSender: Send + Sync {
    async fn subscribe(
        &self,
        subscription_id: Uuid,
        user_identity: Option<String>,
    ) -> Result<Receiver<DeltaCommand>, SubscribeError>;

    /// Returns whether the extractor sends partial block messages.
    fn partial_blocks(&self) -> bool;
}

#[derive(Clone)]
pub struct ExtractorHandle {
    id: ExtractorIdentity,
    control_tx: Sender<ControlMessage>,
    stream_state: watch::Receiver<StreamState>,
    partial_blocks: bool,
}

impl ExtractorHandle {
    pub fn new(
        id: ExtractorIdentity,
        control_tx: Sender<ControlMessage>,
        stream_state: watch::Receiver<StreamState>,
        partial_blocks: bool,
    ) -> Self {
        Self { id, control_tx, stream_state, partial_blocks }
    }

    pub fn get_id(&self) -> ExtractorIdentity {
        self.id.clone()
    }

    #[instrument(skip(self))]
    pub async fn stop(&self) -> Result<(), ExtractionError> {
        self.control_tx
            .send(ControlMessage::Stop)
            .await
            .map_err(|err| ExtractionError::Unknown(err.to_string()))
    }

    /// Returns once the extractor's supervisor has ended, or at once if it has ended already.
    pub async fn stopped(&self) {
        self.control_tx.closed().await;
    }
}

#[async_trait]
impl MessageSender for ExtractorHandle {
    /// Queues a subscription to the extractor and returns its receiver.
    ///
    /// Waits for room in the control channel, at most 5 seconds, but not for the supervisor to
    /// read the request. The supervisor can be busy for a long time, for example while it builds
    /// the extractor. A request that the supervisor reads after it starts to wait for the leader
    /// is dropped, which closes the receiver.
    ///
    /// # Errors
    /// Returns [`SubscribeError::NotStreaming`] while the supervisor waits for the leader,
    /// [`SubscribeError::Timeout`] when the control channel stays full, and
    /// [`SubscribeError::ControlChannelClosed`] when the supervisor has ended.
    #[instrument(skip(self))]
    async fn subscribe(
        &self,
        subscription_id: Uuid,
        user_identity: Option<String>,
    ) -> Result<Receiver<DeltaCommand>, SubscribeError> {
        let stream_state = *self.stream_state.borrow();
        match stream_state {
            StreamState::Open => {}
            StreamState::WaitingForLeader => return Err(SubscribeError::NotStreaming),
        }
        let timeout = std::time::Duration::from_secs(5);
        let (sender, rx) = mpsc::channel(CLIENT_SUBSCRIPTION_CHANNEL_SIZE);
        tokio::time::timeout(
            timeout,
            self.control_tx
                .send(ControlMessage::Subscribe { sender, subscription_id, user_identity }),
        )
        .await
        .map_err(|_elapsed| SubscribeError::Timeout(timeout))?
        .map_err(|_send_error| SubscribeError::ControlChannelClosed)?;
        Ok(rx)
    }

    fn partial_blocks(&self) -> bool {
        self.partial_blocks
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubscriberKind {
    /// An in-process consumer that must see every message, such as `PendingDeltas`.
    Internal,
    /// A websocket client, which reads at the speed of its own connection.
    Client { subscription_id: Uuid, user_identity: Option<String> },
}

/// A receiver of an extractor's [`DeltaCommand`]s.
pub struct Subscriber {
    pub(crate) sender: Sender<DeltaCommand>,
    pub(crate) kind: SubscriberKind,
}

/// What happened to a [`DeltaCommand`] sent to a [`Subscriber`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    Sent,
    /// The receiver is gone.
    Closed,
    /// The channel of a client subscriber has no room. Never returned for an internal
    /// subscriber.
    Full,
}

impl Subscriber {
    /// Sends `command`. Waits for room only for an internal subscriber, so a slow client cannot
    /// stall the extractor for the other subscribers.
    pub(crate) async fn deliver(&self, command: DeltaCommand) -> Delivery {
        match self.kind {
            SubscriberKind::Internal => match self.sender.send(command).await {
                Ok(()) => Delivery::Sent,
                Err(_) => Delivery::Closed,
            },
            SubscriberKind::Client { .. } => match self.sender.try_send(command) {
                Ok(()) => Delivery::Sent,
                Err(TrySendError::Full(_)) => Delivery::Full,
                Err(TrySendError::Closed(_)) => Delivery::Closed,
            },
        }
    }
}

/// Returns the counter of client subscribers removed because their channel was full, registered
/// at zero. A series born at one looks flat to `increase()` on Prometheus, so the first removal
/// would go unseen.
pub(crate) fn slow_client_removals(id: &ExtractorIdentity) -> metrics::Counter {
    let removals = metrics::counter!(
        "extractor_slow_clients_removed_total",
        "extractor" => id.name.clone(),
        "chain" => id.chain.to_string()
    );
    removals.increment(0);
    removals
}

/// Drops `value` on the blocking thread pool and logs how long that took.
///
/// Use it for extractor state that takes seconds to free. The freeing then neither delays the
/// task that owned it nor occupies an async worker thread.
pub(crate) fn drop_in_background<T: Send + 'static>(
    extractor: ExtractorIdentity,
    owner: &'static str,
    value: T,
) {
    tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        drop(value);
        info!(%extractor, owner, elapsed = ?started.elapsed(), "ExtractorStateFreed");
    });
}

pub(crate) type SubscriptionsMap = HashMap<u64, Subscriber>;

/// The state a supervisor keeps across the restarts of its runner.
#[derive(Clone, Default)]
pub(crate) struct RunnerState {
    pub(crate) subscriptions: Arc<Mutex<SubscriptionsMap>>,
    pub(crate) partial_pause_events: Arc<Mutex<PartialPauseEvents>>,
}

pub struct ExtractorRunner {
    extractor: Arc<dyn Extractor>,
    substreams: SubstreamsStream,
    /// Subscribers and pause events of partial messages, kept by the supervisor across restarts.
    state: RunnerState,
    /// Oneshot stop signal from the supervisor.
    stop_rx: oneshot::Receiver<()>,
    /// Handle of the tokio runtime on which the extraction tasks will be run.
    /// If `None` the default tokio runtime will be used.
    runtime_handle: Option<Handle>,
    partial_blocks: bool,
    /// The stop block of the stream's request, `None` when the stream follows the chain head.
    stop_block: Option<u64>,
}

impl ExtractorRunner {
    pub(crate) fn new(
        extractor: Arc<dyn Extractor>,
        substreams: SubstreamsStream,
        state: RunnerState,
        stop_rx: oneshot::Receiver<()>,
        runtime_handle: Option<Handle>,
        partial_blocks: bool,
        stop_block: Option<u64>,
    ) -> Self {
        ExtractorRunner {
            extractor,
            substreams,
            state,
            stop_rx,
            runtime_handle,
            partial_blocks,
            stop_block,
        }
    }

    pub fn run(mut self) -> JoinHandle<Result<(), ExtractionError>> {
        info!("Extractor {} started!", self.extractor.get_id());

        #[expect(
            clippy::disallowed_methods,
            reason = "without an explicit handle, `run` is only called from a task on the indexer's multi-thread runtime"
        )]
        let runtime = self
            .runtime_handle
            .clone()
            .unwrap_or_else(|| Handle::current());

        runtime.spawn(async move {
            let mut result = self.process_stream().await;
            if result.is_err() {
                // The next run starts at the stored cursor. A write that is still queued could land
                // after that run's writes and move the cursor back.
                if let Err(err) = self
                    .extractor
                    .join_queued_commit()
                    .await
                {
                    error!(error = %err, "The queued commit of a failed extractor failed too");
                    result = Err(err);
                }
            }
            let ExtractorRunner { extractor, substreams, .. } = self;
            // Close the substreams connection now, so a restart never holds two of them.
            drop(substreams);
            // The supervisor waits for this task to end before it reports the extractor stopped.
            // Freeing a large extractor, such as one with DCI caches, takes seconds and touches
            // no external state, so it does not delay that report.
            drop_in_background(extractor.get_id(), "runner", extractor);
            result
        })
    }

    /// Feeds the stream's blocks to the extractor until a stop signal, the end of the stream or
    /// an error. Shuts the extractor down on a stop signal, and finishes it when the stream ends
    /// at its stop block (see [`Self::finish_at_stop_block`]).
    async fn process_stream(&mut self) -> Result<(), ExtractionError> {
        let id = self.extractor.get_id();
        let slow_client_removals = slow_client_removals(&id);
        // Track the number of partials received for the current block != partial_index.
        let mut partials_in_block: u32 = 0;
        loop {
            // this is the main info span of an extractor
            let loop_span = info_span!(
                parent: None,  // don't attach this to the parent (builder) span to keep spans short
                "extractor",
                extractor_id = %id,
                sf_trace_id = tracing::field::Empty,
                block_number = tracing::field::Empty,
                otel.status_code = tracing::field::Empty,
            );

            let should_continue = async {
                let extractor = &self.extractor;
                let substreams = &mut self.substreams;
                let next_block = async {
                    extractor.wait_for_capacity().await;
                    substreams.next().await
                };
                tokio::select! {
                    _ = &mut self.stop_rx => {
                        warn!("Stop signal received; shutting the extractor down and exiting");
                        if let Err(err) = extractor.shutdown().await {
                            error!(
                                error = %err,
                                "Failed to shut the extractor down; the next writer resumes \
                                 from the stream cursor"
                            );
                        }
                        return Ok(false);
                    }
                    val = next_block.instrument(info_span!("substreams_waiting")) => {
                        match val {
                            None => {
                                error!("stream ended");
                                tracing::Span::current().record("otel.status_code", "error");
                                return Err(ExtractionError::SubstreamsError(format!("{id}: stream ended")));
                            }
                            Some(Ok(BlockResponse::New(data))) => {
                                let block_number = data.clock.as_ref().map(|v| v.number).unwrap_or(0);
                                tracing::Span::current().record("block_number", block_number);
                                gauge!(
                                    "extractor_current_block_number",
                                    "chain" => id.chain.to_string(),
                                    "extractor" => id.name.to_string()
                                ).set(block_number as f64);

                                if data.is_partial {
                                    partials_in_block += 1;
                                }

                                if data.is_last_partial == Some(true) || data.partial_index.is_none() {
                                    gauge!(
                                        "extractor_partials_per_block",
                                        "chain" => id.chain.to_string(),
                                        "extractor" => id.name.to_string()
                                    )
                                    .set(partials_in_block as f64);
                                    partials_in_block = 0;
                                }

                                // Start measuring block processing time
                                let start_time = std::time::Instant::now();

                                let msgs = Self::process_block_data(
                                    self.extractor.as_ref(),
                                    &data,
                                    self.partial_blocks,
                                )
                                .await
                                .map_err(|err| {
                                    error!(error = %err, "Error while processing block data");
                                    tracing::Span::current().record("otel.status_code", "error");
                                    err
                                })?;
                                let mut partial_pause_events = self.state.partial_pause_events.lock().await;
                                for msg in msgs {
                                    trace!("Propagating block data message.");
                                    let msg = Self::route_pause_events(&mut partial_pause_events, msg);
                                    Self::propagate_msg(&self.state.subscriptions, msg, &slow_client_removals).await;
                                }
                                drop(partial_pause_events);

                                let duration_ms = start_time.elapsed().as_millis() as f64;
                                let block_type = match (data.is_partial, data.is_last_partial) {
                                    (false, _) => "full",
                                    (true, Some(true)) => "final_partial",
                                    (true, _) => "partial",
                                };

                                gauge!(
                                    "block_processing_time_ms",
                                    "chain" => id.chain.to_string(),
                                    "extractor" => id.name.to_string(),
                                    "block_type" => block_type
                                ).set(duration_ms);
                            }
                            Some(Ok(BlockResponse::Undo(undo_signal))) => {
                                partials_in_block = 0;
                                info!(block=?&undo_signal.last_valid_block, "Revert requested!");
                                match self.extractor.handle_revert(undo_signal.clone()).await {
                                    Ok(Some(msg)) => {
                                        trace!("Propagating block undo message.");
                                        let msg = Self::route_pause_events(&mut *self.state.partial_pause_events.lock().await, msg);
                                        Self::propagate_msg(&self.state.subscriptions, msg, &slow_client_removals).await;
                                    }
                                    Ok(None) => {
                                        trace!("No message to propagate.");
                                    }
                                    Err(err) => {
                                        error!(error = %err, "Error while processing revert!");
                                        tracing::Span::current().record("otel.status_code", "error");
                                        return Err(err);
                                    }
                                }
                            }
                            Some(Ok(BlockResponse::Ended)) => {
                                let finish =
                                    Self::finish_at_stop_block(extractor.as_ref(), self.stop_block);
                                if let Err(err) = finish.await {
                                    error!(error = %err, "Failed to finish at the stream end");
                                    tracing::Span::current().record("otel.status_code", "error");
                                    return Err(err);
                                }
                                tracing::Span::current().record("otel.status_code", "ok");
                                return Ok(false);
                            }
                            Some(Err(err)) => {
                                error!(error = %err, "Stream terminated with error.");
                                tracing::Span::current().record("otel.status_code", "error");
                                return Err(ExtractionError::SubstreamsError(err.to_string()));
                            }
                        };
                    }
                }

                tracing::Span::current().record("otel.status_code", "ok");
                Ok(true) // Continue the loop
            }
                .instrument(loop_span)
                .await?;

            if !should_continue {
                break Ok(());
            }
        }
    }

    /// Finishes `extractor` after its stream ended, or fails when the stream did not end at
    /// `stop_block`.
    ///
    /// Substreams ends a stream on its own only at the stop block of the request, which is
    /// exclusive: the last block it sends is `stop_block - 1`. The stream reached its stop block
    /// when that is the last block the extractor processed, in this run or in the run whose
    /// cursor it resumed from. Any other end, and every end without a stop block, is an error,
    /// so the supervisor restarts the extractor from its cursor.
    async fn finish_at_stop_block(
        extractor: &dyn Extractor,
        stop_block: Option<u64>,
    ) -> Result<(), ExtractionError> {
        let id = extractor.get_id();
        let Some(last_requested) = stop_block.and_then(|stop_block| stop_block.checked_sub(1))
        else {
            return Err(ExtractionError::SubstreamsError(format!(
                "{id}: stream ended without a stop block"
            )));
        };
        let last_block = extractor
            .get_last_processed_block()
            .await
            .map(|block| block.number);
        if last_block != Some(last_requested) {
            return Err(ExtractionError::SubstreamsError(format!(
                "{id}: stream ended after block {last_block:?}, not after block {last_requested}, \
                 the last one before the stop block"
            )));
        }
        info!(last_block = last_requested, "ExtractorReachedStopBlock");
        extractor.finish_at_stop_block().await
    }

    /// Processes block-scoped data from the stream: always sends the input to the extractor,
    /// then optionally adds a partial copy of the message (for full blocks with partials enabled)
    /// and/or the result of collect_and_process_full_block (for final partials).
    #[instrument(skip_all, fields(partial_blocks_enabled, is_partial = data.is_partial))]
    async fn process_block_data(
        extractor: &dyn Extractor,
        data: &BlockScopedData,
        partial_blocks_enabled: bool,
    ) -> Result<Vec<ExtractorMsg>, ExtractionError> {
        let mut msgs = Vec::new();

        match extractor
            .handle_tick_scoped_data(data.clone())
            .await
        {
            Ok(Some(msg)) => {
                if partial_blocks_enabled && !data.is_partial {
                    // Full block and partial blocks enabled: add a partial copy of the message
                    msgs.push(Self::as_partial_message(&msg));
                }
                msgs.push(msg);
            }
            Ok(None) => {
                trace!("No message to propagate.");
            }
            Err(e) => return Err(e),
        }

        let is_final_partial = data.is_partial && data.is_last_partial == Some(true);
        if partial_blocks_enabled && is_final_partial {
            // Final partial: Create full block message from cached partials
            match extractor
                .collect_and_process_full_block(
                    data.cursor.clone(),
                    data.final_block_height,
                    data.clock.clone(),
                )
                .await
            {
                Ok(Some(msg)) => msgs.push(msg),
                Ok(None) => {
                    trace!("No message to propagate.");
                }
                Err(e) => return Err(e),
            }
        }

        Ok(msgs)
    }

    /// Records the pause events of a partial message, or adds the recorded ones to a full message.
    ///
    /// A full revert also reaches partial-block subscribers, so they receive the recorded events a
    /// second time.
    fn route_pause_events(
        partial_pause_events: &mut PartialPauseEvents,
        mut msg: ExtractorMsg,
    ) -> ExtractorMsg {
        if msg.partial_block_index.is_some() {
            partial_pause_events.record(&msg);
        } else if !partial_pause_events.is_empty() {
            partial_pause_events.add_to(Arc::make_mut(&mut msg));
        }
        msg
    }

    /// Returns a copy of the message with partial_block_index set to Some(0).
    fn as_partial_message(msg: &ExtractorMsg) -> ExtractorMsg {
        let mut copy: BlockAggregatedChanges = (**msg).clone();
        copy.partial_block_index = Some(0);
        Arc::new(copy)
    }

    // TODO: add message tracing_id to the log
    #[instrument(skip_all, fields(subscriber_count))]
    async fn propagate_msg(
        subscribers: &Arc<Mutex<SubscriptionsMap>>,
        message: ExtractorMsg,
        slow_client_removals: &metrics::Counter,
    ) {
        trace!(msg = %message, "Propagating message to subscribers.");

        let command = DeltaCommand::Block(message);

        let mut to_remove = Vec::new();

        // Lock the subscribers HashMap for exclusive access
        let mut subscribers = subscribers.lock().await;
        tracing::Span::current().record("subscriber_count", subscribers.len());

        for (&subscriber_id, subscriber) in subscribers.iter() {
            match subscriber
                .deliver(command.clone())
                .await
            {
                Delivery::Sent => {}
                Delivery::Closed => {
                    debug!(subscriber_id, kind = ?subscriber.kind, "Removed a closed subscriber");
                    to_remove.push(subscriber_id);
                }
                Delivery::Full => {
                    warn!(
                        subscriber_id,
                        kind = ?subscriber.kind,
                        "Removed a client subscriber whose channel is full"
                    );
                    slow_client_removals.increment(1);
                    to_remove.push(subscriber_id);
                }
            }
        }

        for subscriber_id in to_remove {
            subscribers.remove(&subscriber_id);
        }
    }
}

/// Returns the block number to start streaming from.
///
/// If a block has already been committed to the DB, resumes from the next one.
/// Otherwise falls back to `config_start_block`.
pub(crate) fn compute_start_block(
    last_block: Option<&Block>,
    config_start_block: i64,
) -> Result<i64, ExtractionError> {
    match last_block {
        None => Ok(config_start_block),
        Some(block) => {
            let next = block
                .number
                .checked_add(1)
                .ok_or_else(|| ExtractionError::Setup("block number overflow".to_string()))?;
            i64::try_from(next).map_err(|_out_of_range| {
                ExtractionError::Setup("block number exceeds i64".to_string())
            })
        }
    }
}

#[cfg(test)]
mod test {
    use std::{
        collections::{BTreeMap, HashSet},
        time::Duration,
    };

    use metrics_util::{
        debugging::{DebugValue, DebuggingRecorder, Snapshotter},
        MetricKind,
    };
    use tycho_common::models::{blockchain::BlockAggregatedChanges, Chain};

    use super::*;
    use crate::{extractor::MockExtractor, pb::sf::substreams::v1::Clock};

    /// Builds minimal BlockScopedData for runner message-selection tests.
    fn make_block_scoped_data(
        is_partial: bool,
        partial_index: Option<u32>,
        is_last_partial: Option<bool>,
    ) -> BlockScopedData {
        BlockScopedData {
            output: None,
            clock: None,
            cursor: String::new(),
            final_block_height: 0,
            debug_map_outputs: vec![],
            debug_store_outputs: vec![],
            attestation: String::new(),
            is_partial,
            partial_index,
            is_last_partial,
        }
    }

    fn one_msg() -> ExtractorMsg {
        Arc::new(BlockAggregatedChanges::default())
    }

    /// Blocks in `drop` until released, then reports that it was dropped.
    struct SlowDrop {
        release: std::sync::mpsc::Receiver<()>,
        dropped: std::sync::mpsc::Sender<()>,
    }

    impl Drop for SlowDrop {
        fn drop(&mut self) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test fails on its own timeout if the release never arrives"
            )]
            let _ = self.release.recv();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test may have stopped listening already"
            )]
            let _ = self.dropped.send(());
        }
    }

    /// Reports when it is dropped.
    struct DropSignal(std::sync::mpsc::Sender<()>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test may have stopped listening already"
            )]
            let _ = self.0.send(());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_stopped_runner_closes_its_stream_and_ends_before_the_extractor_is_freed() {
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (extractor_dropped_tx, extractor_dropped_rx) = std::sync::mpsc::channel();
        let (stream_dropped_tx, stream_dropped_rx) = std::sync::mpsc::channel();
        let extractor_state = SlowDrop { release: release_rx, dropped: extractor_dropped_tx };
        let stream_state = DropSignal(stream_dropped_tx);
        let stream = SubstreamsStream::from_stream(futures03::stream::poll_fn(move |_| {
            let _keep_until_dropped = &stream_state;
            std::task::Poll::Pending
        }));
        let mut mock = MockExtractor::new();
        mock.expect_get_id().returning(move || {
            let _keep_until_dropped = &extractor_state;
            ExtractorIdentity::new(Chain::Ethereum, "test")
        });
        mock.expect_wait_for_capacity()
            .returning(|| ());
        mock.expect_shutdown()
            .once()
            .returning(|| Ok(()));
        let (stop_tx, stop_rx) = oneshot::channel();
        let runner = ExtractorRunner::new(
            Arc::new(mock),
            stream,
            RunnerState::default(),
            stop_rx,
            None,
            false,
            None,
        );

        let run_handle = runner.run();
        stop_tx.send(()).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), run_handle)
            .await
            .expect("the runner waits for the extractor to be freed");

        assert!(matches!(result, Ok(Ok(()))));
        assert!(stream_dropped_rx.try_recv().is_ok(), "the stream is closed when the runner ends");
        assert!(extractor_dropped_rx.try_recv().is_err(), "the extractor is still being freed");
        release_tx.send(()).unwrap();
        extractor_dropped_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the extractor is freed in the background");
    }

    /// An extractor whose last processed block is `last_block`, and that expects `finishes`
    /// calls to `finish_at_stop_block`, each answered with `finish`.
    fn extractor_at(
        last_block: Option<u64>,
        finishes: usize,
        finish: fn() -> Result<(), ExtractionError>,
    ) -> MockExtractor {
        let mut mock = MockExtractor::new();
        mock.expect_get_id()
            .returning(|| ExtractorIdentity::new(Chain::Ethereum, "test"));
        mock.expect_wait_for_capacity()
            .returning(|| ());
        mock.expect_handle_tick_scoped_data()
            .returning(|_| Ok(None));
        mock.expect_get_last_processed_block()
            .returning(move || last_block.map(crate::testing::block));
        mock.expect_finish_at_stop_block()
            .times(finishes)
            .returning(finish);
        mock
    }

    /// Runs `extractor` over a stream of one block that then ends, as Substreams ends a stream
    /// at its stop block, and returns the runner's result.
    async fn run_until_stream_end(
        extractor: MockExtractor,
        stop_block: Option<u64>,
    ) -> Result<(), ExtractionError> {
        let stream = SubstreamsStream::from_stream(futures03::stream::iter([
            Ok(BlockResponse::New(make_block_scoped_data(false, None, None))),
            Ok(BlockResponse::Ended),
        ]));
        let (_stop_tx, stop_rx) = oneshot::channel();
        let runner = ExtractorRunner::new(
            Arc::new(extractor),
            stream,
            RunnerState::default(),
            stop_rx,
            None,
            false,
            stop_block,
        );
        tokio::time::timeout(Duration::from_secs(5), runner.run())
            .await
            .expect("the runner ends with its stream")
            .expect("the runner does not panic")
    }

    #[tokio::test]
    async fn test_stream_end_at_the_stop_block_finishes_the_extractor() {
        // The stop block is exclusive, so a stream that stops at block 10 ends after block 9.
        let extractor = extractor_at(Some(9), 1, || Ok(()));

        let result = run_until_stream_end(extractor, Some(10)).await;

        assert_eq!(result, Ok(()));
    }

    #[rstest::rstest]
    #[case::before_the_stop_block(Some(8), Some(10))]
    #[case::past_the_stop_block(Some(10), Some(10))]
    #[case::without_a_processed_block(None, Some(10))]
    #[case::without_a_stop_block(Some(9), None)]
    #[case::at_a_stop_block_of_zero(None, Some(0))]
    #[tokio::test]
    async fn test_stream_end_anywhere_else_fails_without_finishing(
        #[case] last_block: Option<u64>,
        #[case] stop_block: Option<u64>,
    ) {
        let mut extractor = extractor_at(last_block, 0, || Ok(()));
        extractor
            .expect_join_queued_commit()
            .returning(|| Ok(()));

        let result = run_until_stream_end(extractor, stop_block).await;

        let Err(ExtractionError::SubstreamsError(message)) = &result else {
            panic!("unexpected result: {result:?}");
        };
        assert!(message.contains("stream ended"), "{message}");
    }

    #[tokio::test]
    async fn test_failed_finish_at_the_stop_block_fails_the_runner() {
        let not_final = || Err(ExtractionError::ReorgBufferError("block 9 is not final".into()));
        let mut extractor = extractor_at(Some(9), 1, not_final);
        extractor
            .expect_join_queued_commit()
            .returning(|| Ok(()));

        let result = run_until_stream_end(extractor, Some(10)).await;

        assert_eq!(
            result,
            Err(ExtractionError::ReorgBufferError("block 9 is not final".into())),
            "the supervisor restarts the extractor"
        );
    }

    #[tokio::test]
    async fn test_failed_runner_reports_its_failed_queued_commit() {
        let fenced = || {
            ExtractionError::Storage(tycho_common::storage::StorageError::Fenced {
                claimed: 1,
                current: 2,
            })
        };
        let mut extractor = extractor_at(Some(8), 0, || Ok(()));
        extractor
            .expect_join_queued_commit()
            .returning(move || Err(fenced()));

        let result = run_until_stream_end(extractor, Some(10)).await;

        assert_eq!(result, Err(fenced()), "the supervisor must see that the writer was fenced");
    }

    #[tokio::test]
    async fn test_process_block_data_partial_blocks_disabled() {
        let data = make_block_scoped_data(false, None, None);
        let mut mock = MockExtractor::new();
        mock.expect_handle_tick_scoped_data()
            .once()
            .returning(|inp: BlockScopedData| {
                assert!(!inp.is_partial, "data must be sent as full block");
                Ok(Some(one_msg()))
            });
        let extractor: Arc<dyn Extractor> = Arc::new(mock);

        let msgs = ExtractorRunner::process_block_data(extractor.as_ref(), &data, false)
            .await
            .unwrap();
        assert_eq!(msgs.len(), 1);
    }

    #[tokio::test]
    async fn test_process_block_data_final_partial() {
        let data = make_block_scoped_data(true, Some(2), Some(true));
        let mut mock = MockExtractor::new();
        mock.expect_handle_tick_scoped_data()
            .once()
            .returning(|inp: BlockScopedData| {
                assert_eq!(inp.partial_index, Some(2));
                assert_eq!(inp.is_last_partial, Some(true));
                Ok(Some(one_msg()))
            });
        mock.expect_collect_and_process_full_block()
            .once()
            .returning(|_cursor: String, _final_block_height: u64, _clock: Option<Clock>| {
                Ok(Some(one_msg()))
            });
        let extractor: Arc<dyn Extractor> = Arc::new(mock);

        let msgs = ExtractorRunner::process_block_data(extractor.as_ref(), &data, true)
            .await
            .unwrap();
        assert_eq!(msgs.len(), 2);
    }

    #[tokio::test]
    async fn test_process_block_data_full_block() {
        let data = make_block_scoped_data(false, None, None);
        let mut mock = MockExtractor::new();
        mock.expect_handle_tick_scoped_data()
            .once()
            .returning(|inp: BlockScopedData| {
                assert!(!inp.is_partial, "data is sent as full block");
                Ok(Some(one_msg()))
            });
        let extractor: Arc<dyn Extractor> = Arc::new(mock);

        let msgs = ExtractorRunner::process_block_data(extractor.as_ref(), &data, true)
            .await
            .unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].partial_block_index, Some(0));
        assert!(msgs[1].partial_block_index.is_none());
    }

    #[tokio::test]
    async fn test_process_block_data_middle_partial() {
        let data = make_block_scoped_data(true, Some(1), Some(false));
        let mut mock = MockExtractor::new();
        mock.expect_handle_tick_scoped_data()
            .once()
            .returning(|inp: BlockScopedData| {
                assert_eq!(inp.partial_index, Some(1));
                assert_eq!(inp.is_last_partial, Some(false));
                Ok(Some(one_msg()))
            });
        let extractor: Arc<dyn Extractor> = Arc::new(mock);

        let msgs = ExtractorRunner::process_block_data(extractor.as_ref(), &data, true)
            .await
            .unwrap();
        assert_eq!(msgs.len(), 1);
    }

    fn pause_msg(
        partial_block_index: Option<u32>,
        paused: &[&str],
        unpaused: &[&str],
        component_tvl: &[(&str, f64)],
    ) -> ExtractorMsg {
        let ids = |ids: &[&str]| {
            ids.iter()
                .map(ToString::to_string)
                .collect()
        };
        Arc::new(BlockAggregatedChanges {
            partial_block_index,
            paused_components: ids(paused),
            unpaused_components: ids(unpaused),
            component_tvl: component_tvl
                .iter()
                .map(|(id, tvl)| (id.to_string(), *tvl))
                .collect(),
            ..Default::default()
        })
    }

    fn route(partial_pause_events: &mut PartialPauseEvents, msg: ExtractorMsg) -> ExtractorMsg {
        ExtractorRunner::route_pause_events(partial_pause_events, msg)
    }

    #[test]
    fn test_route_pause_events_partial_then_full() {
        let mut partial_pause_events = PartialPauseEvents::default();
        let partial = pause_msg(Some(0), &["a"], &["b"], &[("b", 5.0)]);

        let sent_partial = route(&mut partial_pause_events, Arc::clone(&partial));
        let full = route(&mut partial_pause_events, pause_msg(None, &[], &[], &[]));

        assert_eq!(sent_partial, partial);
        assert_eq!(full, pause_msg(None, &["a"], &["b"], &[("b", 5.0)]));
    }

    #[test]
    fn test_route_pause_events_full_message_wins() {
        let mut partial_pause_events = PartialPauseEvents::default();
        route(
            &mut partial_pause_events,
            pause_msg(Some(0), &["a"], &["b", "c"], &[("b", 5.0), ("c", 6.0)]),
        );

        let full = route(
            &mut partial_pause_events,
            pause_msg(None, &["c"], &["a"], &[("a", 1.0), ("b", 9.0)]),
        );

        assert_eq!(full, pause_msg(None, &["c"], &["a", "b"], &[("a", 1.0), ("b", 9.0)]));
    }

    #[test]
    fn test_route_pause_events_full_revert() {
        let mut partial_pause_events = PartialPauseEvents::default();
        route(&mut partial_pause_events, pause_msg(Some(0), &["a"], &[], &[]));
        let mut revert = BlockAggregatedChanges::clone(&pause_msg(None, &[], &[], &[]));
        revert.revert = true;

        let sent = route(&mut partial_pause_events, Arc::new(revert));

        assert!(sent.revert);
        assert_eq!(sent.paused_components, HashSet::from(["a".to_string()]));
    }

    #[test]
    fn test_route_pause_events_second_full_message() {
        let mut partial_pause_events = PartialPauseEvents::default();
        route(&mut partial_pause_events, pause_msg(Some(0), &["a"], &[], &[]));
        route(&mut partial_pause_events, pause_msg(None, &[], &[], &[]));

        let second = route(&mut partial_pause_events, pause_msg(None, &[], &[], &[]));

        assert_eq!(second, pause_msg(None, &[], &[], &[]));
    }

    #[test]
    fn test_compute_start_block_no_db_state() {
        // No committed block: fall back to the config start block.
        assert_eq!(compute_start_block(None, 42), Ok(42));
    }

    #[test]
    fn test_compute_start_block_with_db_state() {
        use chrono::NaiveDateTime;

        let block = Block::new(
            1000,
            Chain::Ethereum,
            vec![0x01].into(),
            vec![0x00].into(),
            NaiveDateTime::default(),
        );
        // Should resume from last_committed + 1, ignoring config start block.
        assert_eq!(compute_start_block(Some(&block), 500), Ok(1001));
    }

    fn client_kind() -> SubscriberKind {
        SubscriberKind::Client { subscription_id: Uuid::new_v4(), user_identity: None }
    }

    /// A subscriber of `kind` with a channel of `capacity`, holding `queued` messages.
    fn subscriber(
        kind: SubscriberKind,
        capacity: usize,
        queued: usize,
    ) -> (Subscriber, Receiver<DeltaCommand>) {
        let (sender, rx) = mpsc::channel(capacity);
        for _ in 0..queued {
            sender
                .try_send(DeltaCommand::Block(one_msg()))
                .expect("channel has room");
        }
        (Subscriber { sender, kind }, rx)
    }

    #[tokio::test]
    async fn test_propagate_msg_removes_full_client_without_waiting() {
        let (full_client, mut full_client_rx) = subscriber(client_kind(), 1, 1);
        let (client, mut client_rx) = subscriber(client_kind(), 4, 0);
        let (internal, mut internal_rx) = subscriber(SubscriberKind::Internal, 4, 0);
        let subscribers =
            Arc::new(Mutex::new(HashMap::from([(0, full_client), (1, client), (2, internal)])));

        tokio::time::timeout(
            Duration::from_secs(1),
            ExtractorRunner::propagate_msg(&subscribers, one_msg(), &metrics::Counter::noop()),
        )
        .await
        .expect("a full client must not make the extractor wait");

        let mut remaining: Vec<u64> = subscribers
            .lock()
            .await
            .keys()
            .copied()
            .collect();
        remaining.sort();
        assert_eq!(remaining, vec![1, 2]);
        assert!(matches!(client_rx.try_recv(), Ok(DeltaCommand::Block(_))));
        assert!(matches!(internal_rx.try_recv(), Ok(DeltaCommand::Block(_))));
        assert!(
            matches!(full_client_rx.recv().await, Some(DeltaCommand::Block(_))),
            "the removed client still gets the messages queued before its removal"
        );
        assert!(full_client_rx.recv().await.is_none(), "the removed client's stream ends");
    }

    #[tokio::test(start_paused = true)]
    async fn test_propagate_msg_waits_for_full_internal_subscriber() {
        let (internal, mut internal_rx) = subscriber(SubscriberKind::Internal, 1, 1);
        let subscribers = Arc::new(Mutex::new(HashMap::from([(0, internal)])));

        let propagate = tokio::spawn({
            let subscribers = subscribers.clone();
            async move {
                ExtractorRunner::propagate_msg(&subscribers, one_msg(), &metrics::Counter::noop())
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!propagate.is_finished(), "the extractor must wait for an internal subscriber");

        assert!(matches!(internal_rx.recv().await, Some(DeltaCommand::Block(_))));
        tokio::time::timeout(Duration::from_secs(1), propagate)
            .await
            .expect("room in the channel unblocks the extractor")
            .expect("propagate_msg must not panic");
        assert!(matches!(internal_rx.recv().await, Some(DeltaCommand::Block(_))));
        assert!(subscribers
            .lock()
            .await
            .contains_key(&0));
    }

    fn slow_client_removals_series(
        snapshotter: &Snapshotter,
    ) -> Vec<(BTreeMap<String, String>, u64)> {
        snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|(key, _, _, _)| {
                key.kind() == MetricKind::Counter &&
                    key.key().name() == "extractor_slow_clients_removed_total"
            })
            .map(|(key, _, _, value)| {
                let labels = key
                    .key()
                    .labels()
                    .map(|l| (l.key().to_string(), l.value().to_string()))
                    .collect();
                let DebugValue::Counter(count) = value else {
                    panic!("extractor_slow_clients_removed_total must be a counter");
                };
                (labels, count)
            })
            .collect()
    }

    fn uniswap_v2_labels() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("extractor".to_string(), "uniswap_v2".to_string()),
            ("chain".to_string(), "ethereum".to_string()),
        ])
    }

    #[test]
    fn test_slow_client_removals_exists_at_zero() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let id = ExtractorIdentity::new(Chain::Ethereum, "uniswap_v2");

        let _removals = metrics::with_local_recorder(&recorder, || slow_client_removals(&id));

        assert_eq!(slow_client_removals_series(&snapshotter), vec![(uniswap_v2_labels(), 0)]);
    }

    #[tokio::test]
    async fn test_propagate_msg_counts_only_full_clients() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let id = ExtractorIdentity::new(Chain::Ethereum, "uniswap_v2");
        let removals = metrics::with_local_recorder(&recorder, || slow_client_removals(&id));
        let (full_client, _full_client_rx) = subscriber(client_kind(), 1, 1);
        let (closed_client, closed_client_rx) = subscriber(client_kind(), 1, 0);
        drop(closed_client_rx);
        let (client, _client_rx) = subscriber(client_kind(), 4, 0);
        let subscribers = Arc::new(Mutex::new(HashMap::from([
            (0, full_client),
            (1, closed_client),
            (2, client),
        ])));

        ExtractorRunner::propagate_msg(&subscribers, one_msg(), &removals).await;

        assert_eq!(slow_client_removals_series(&snapshotter), vec![(uniswap_v2_labels(), 1)]);
        let remaining: Vec<u64> = subscribers
            .lock()
            .await
            .keys()
            .copied()
            .collect();
        assert_eq!(remaining, vec![2]);
    }

    #[tokio::test]
    async fn test_deliver_reports_full_client_without_waiting() {
        let (client, _rx) = subscriber(client_kind(), 1, 1);

        let outcome = tokio::time::timeout(
            Duration::from_secs(1),
            client.deliver(DeltaCommand::Block(one_msg())),
        )
        .await
        .expect("a full client must not make the caller wait");

        assert_eq!(outcome, Delivery::Full);
    }

    #[tokio::test]
    async fn test_deliver_reports_closed_for_both_kinds() {
        for kind in [client_kind(), SubscriberKind::Internal] {
            let (sub, rx) = subscriber(kind, 1, 0);
            drop(rx);

            assert_eq!(
                sub.deliver(DeltaCommand::Block(one_msg()))
                    .await,
                Delivery::Closed,
                "{:?}",
                sub.kind
            );
        }
    }

    #[tokio::test]
    async fn test_deliver_sends_when_there_is_room() {
        for kind in [client_kind(), SubscriberKind::Internal] {
            let (sub, mut rx) = subscriber(kind, 1, 0);

            assert_eq!(
                sub.deliver(DeltaCommand::Block(one_msg()))
                    .await,
                Delivery::Sent,
                "{:?}",
                sub.kind
            );
            assert!(matches!(rx.try_recv(), Ok(DeltaCommand::Block(_))));
        }
    }
}
