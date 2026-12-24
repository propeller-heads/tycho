use std::{
    cmp::max,
    collections::{HashMap, HashSet},
    env,
    time::Duration,
};

use thiserror::Error;
use tokio::{
    sync::{mpsc::Receiver, Semaphore},
    task::JoinHandle,
    time::timeout,
};
use tracing::{info, warn};
use tycho_common::{
    dto::{PaginationLimits, ProtocolSystemsRequestBody},
    models::{
        chain_config::{init_chain_registry, BlockInterval, ChainConfigRegistry},
        Chain, ExtractorIdentity,
    },
};

use crate::{
    client_metadata::serialize_client_metadata,
    deltas::{DeltasClient, DeltasError, DEFAULT_RECONNECTING_SUBSCRIPTION_BUFFER_SIZE},
    feed::{
        component_tracker::ComponentFilter,
        synchronizer::{ProtocolStateSynchronizer, StateSynchronizer, DEFAULT_SNAPSHOT_JITTER},
        BlockHeader, BlockSynchronizer, BlockSynchronizerError, FeedMessage,
    },
    rpc::{HttpRPCClientOptions, ProtocolSystemsParams, RPCClient},
    HttpRPCClient, WsDeltasClient,
};

#[derive(Error, Debug)]
#[expect(clippy::enum_variant_names, reason = "public API; renaming is a breaking change")]
pub enum StreamError {
    #[error("Error during stream set up: {0}")]
    SetUpError(String),

    #[error("WebSocket client connection error: {0}")]
    WebSocketConnectionError(String),

    #[error("BlockSynchronizer error: {0}")]
    BlockSynchronizerError(String),
}

#[non_exhaustive]
#[derive(Clone, Debug)]
pub enum RetryConfiguration {
    Constant(ConstantRetryConfiguration),
}

impl RetryConfiguration {
    pub fn constant(max_attempts: u64, cooldown: Duration) -> Self {
        RetryConfiguration::Constant(ConstantRetryConfiguration { max_attempts, cooldown })
    }
}

#[derive(Clone, Debug)]
pub struct ConstantRetryConfiguration {
    max_attempts: u64,
    cooldown: Duration,
}

/// Loads and validates the custom-chain config once, before the stream starts. A missing or
/// malformed `TYCHO_CHAINS_CONFIG` fails here with an actionable error, rather than degrading to
/// an empty registry and resurfacing later as a confusing unknown-chain error mid-stream. An unset
/// env var yields an empty registry (Ok), so built-in-only consumers are unaffected. The validated
/// registry is best-effort installed as the process-wide one; a prior lazy access may already have
/// initialised it, in which case the install is a no-op.
fn validate_chain_config() -> Result<(), StreamError> {
    let registry = ChainConfigRegistry::load_default()
        .map_err(|e| StreamError::SetUpError(format!("failed to load custom chain config: {e}")))?;
    #[expect(
        clippy::let_underscore_must_use,
        reason = "an already-installed registry is the intended outcome of a prior lazy access"
    )]
    let _ = init_chain_registry(registry);
    Ok(())
}

fn validate_subscription_buffer_size(subscription_buffer_size: usize) -> Result<(), StreamError> {
    if subscription_buffer_size == 0 {
        return Err(StreamError::SetUpError(
            "subscription buffer size must be greater than zero".to_string(),
        ));
    }

    if subscription_buffer_size > Semaphore::MAX_PERMITS {
        return Err(StreamError::SetUpError(format!(
            "subscription buffer size must not exceed {} (Tokio's maximum channel capacity); \
             choose a value between 1 and {}",
            Semaphore::MAX_PERMITS,
            Semaphore::MAX_PERMITS,
        )));
    }

    Ok(())
}

#[expect(clippy::struct_excessive_bools, reason = "each bool is an independent feature toggle")]
pub struct TychoStreamBuilder {
    tycho_url: String,
    chain: Chain,
    exchanges: HashMap<String, ComponentFilter>,
    blocklisted_ids: HashSet<String>,
    block_time: u64,
    timeout: u64,
    startup_timeout: Duration,
    max_missed_blocks: u64,
    state_sync_retry_config: RetryConfiguration,
    websockets_retry_config: RetryConfiguration,
    snapshot_jitter: Duration,
    no_state: bool,
    auth_key: Option<String>,
    no_tls: bool,
    include_tvl: bool,
    compression: bool,
    partial_blocks: bool,
    max_messages: Option<usize>,
    client_metadata: HashMap<String, String>,
    subscription_buffer_size: usize,
}

impl TychoStreamBuilder {
    /// Creates a new `TychoStreamBuilder` with the given Tycho URL and blockchain network.
    /// Initializes the builder with default values for block time and timeout based on the chain.
    pub fn new(tycho_url: &str, chain: Chain) -> Self {
        let (block_time, timeout, max_missed_blocks, startup_timeout) =
            Self::default_timing(&chain);
        Self {
            tycho_url: tycho_url.to_string(),
            chain,
            exchanges: HashMap::new(),
            blocklisted_ids: HashSet::new(),
            block_time,
            timeout,
            startup_timeout: Duration::from_secs(startup_timeout),
            max_missed_blocks,
            state_sync_retry_config: RetryConfiguration::constant(
                32,
                Duration::from_secs(max(block_time / 4, 2)),
            ),
            websockets_retry_config: RetryConfiguration::constant(
                128,
                Duration::from_secs(max(block_time / 6, 1)),
            ),
            snapshot_jitter: DEFAULT_SNAPSHOT_JITTER,
            no_state: false,
            auth_key: None,
            no_tls: true,
            include_tvl: false,
            compression: true,
            partial_blocks: false,
            max_messages: None,
            client_metadata: HashMap::new(),
            subscription_buffer_size: DEFAULT_RECONNECTING_SUBSCRIPTION_BUFFER_SIZE,
        }
    }

    /// Returns the default `(block_time, timeout, max_missed_blocks, startup_timeout)` for the
    /// given blockchain network. Times are in seconds.
    ///
    /// A synchronizer holds every round while it is Delayed, and stays Delayed for at most
    /// `block_time * max_missed_blocks`, whether it is silent or keeps sending blocks that leave it
    /// behind. The consumer falls about that far behind the chain head before the synchronizer
    /// goes stale and stops holding rounds. Chains whose blocks come faster than their one-second
    /// `block_time` therefore use 20 missed blocks, keeping that lag near 20 s. The startup
    /// timeout is set apart, so large first snapshots keep their time.
    fn default_timing(chain: &Chain) -> (u64, u64, u64, u64) {
        match chain {
            Chain::Ethereum => (12, 36, 50, 600),
            Chain::Starknet => (2, 8, 50, 100),
            Chain::ZkSync => (3, 12, 50, 150),
            Chain::Arbitrum => (1, 9, 20, 100), // Typically closer to 0.25s
            Chain::Base => (1, 5, 20, 100),     // Typically closer to 0.2s
            Chain::Bsc => (1, 12, 50, 50),
            Chain::Unichain => (1, 10, 20, 100),
            Chain::Polygon => (2, 12, 50, 100), // Typically closer to 1.5s
            Chain::Plasma => (1, 10, 20, 100),  // ~1s block time
            Chain::Robinhood => (1, 5, 20, 100), // Typically closer to 0.1s
            Chain::Arc => (1, 5, 20, 100),      // Typically closer to 0.5s
            Chain::Custom(_) | _ => {
                Self::timing_for_interval(chain.block_timing().expected_interval())
            }
        }
    }

    /// The default timing of a chain without its own: its block interval rounded up to whole
    /// seconds as `block_time`.
    fn timing_for_interval(interval: BlockInterval) -> (u64, u64, u64, u64) {
        let interval = interval.get();
        let block_time = interval.as_secs() + u64::from(interval.subsec_nanos() > 0);
        (block_time, block_time * 3, 50, block_time * 50)
    }

    /// Adds an exchange and its corresponding filter to the Tycho client.
    pub fn exchange(mut self, name: &str, filter: ComponentFilter) -> Self {
        self.exchanges
            .insert(name.to_string(), filter);
        self
    }

    /// Sets the block time for the Tycho client.
    pub fn block_time(mut self, block_time: u64) -> Self {
        self.block_time = block_time;
        self
    }

    /// Sets the timeout duration for network operations.
    pub fn timeout(mut self, timeout: u64) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    pub fn max_missed_blocks(mut self, max_missed_blocks: u64) -> Self {
        self.max_missed_blocks = max_missed_blocks;
        self
    }

    pub fn websockets_retry_config(mut self, retry_config: &RetryConfiguration) -> Self {
        self.websockets_retry_config = retry_config.clone();
        self.warn_on_potential_timing_issues();
        self
    }

    pub fn state_synchronizer_retry_config(mut self, retry_config: &RetryConfiguration) -> Self {
        self.state_sync_retry_config = retry_config.clone();
        self.warn_on_potential_timing_issues();
        self
    }

    /// Sets the maximum random delay before a restarted synchronizer requests a snapshot.
    ///
    /// After a restart that needs a snapshot, each synchronizer waits a random time in
    /// `[0, jitter]` before it requests the snapshot. The first start has no delay. Defaults to
    /// 60 seconds. A `jitter` below 5 seconds is raised to 5 seconds.
    pub fn snapshot_jitter(mut self, jitter: Duration) -> Self {
        self.snapshot_jitter = jitter;
        self
    }

    fn warn_on_potential_timing_issues(&self) {
        let (RetryConfiguration::Constant(state_config), RetryConfiguration::Constant(ws_config)) =
            (&self.state_sync_retry_config, &self.websockets_retry_config);

        if ws_config.cooldown >= state_config.cooldown {
            warn!(
                "Websocket cooldown should be < than state syncronizer cooldown \
                to avoid spending retries due to disconnected websocket."
            )
        }
    }

    /// Configures the client to exclude state updates from the stream.
    pub fn no_state(mut self, no_state: bool) -> Self {
        self.no_state = no_state;
        self
    }

    /// Sets the API key for authenticating with the Tycho server.
    ///
    /// Optionally you can set the TYCHO_AUTH_TOKEN env var instead. Make sure to set no_tsl
    /// to false if you do this.
    pub fn auth_key(mut self, auth_key: Option<String>) -> Self {
        self.auth_key = auth_key;
        self.no_tls = false;
        self
    }

    /// Adds client-metadata entries sent to the server in the `X-Tycho-Client-Metadata` header.
    ///
    /// The metadata is opaque to tycho-client; consumers supply their own keys. Accepts any
    /// iterator of key/value pairs and inserts each entry, keeping previously set metadata. An
    /// empty map sends no header. Invalid keys/values and oversized metadata are dropped with a
    /// warning at `build()` time, sending no header.
    ///
    /// Values are self-reported and may surface in the server's metrics and logs. Do not include
    /// secrets or personally identifiable information.
    pub fn add_client_metadata<I, K, V>(mut self, metadata: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.client_metadata.extend(
            metadata
                .into_iter()
                .map(|(k, v)| (k.into(), v.into())),
        );
        self
    }

    /// Disables TLS/SSL for the connection, using `http` and `ws` protocols.
    pub fn no_tls(mut self, no_tls: bool) -> Self {
        self.no_tls = no_tls;
        self
    }

    /// Configures the client to include TVL in the stream.
    ///
    /// If set to true, this will increase start-up time due to additional requests.
    pub fn include_tvl(mut self, include_tvl: bool) -> Self {
        self.include_tvl = include_tvl;
        self
    }

    /// Disables compression for RPC and WebSocket communication.
    /// By default, messages are compressed using zstd.
    pub fn disable_compression(mut self) -> Self {
        self.compression = false;
        self
    }

    /// Enables the client to receive partial block updates on chains that have them.
    pub fn enable_partial_blocks(mut self) -> Self {
        self.partial_blocks = true;
        self
    }

    /// Sets the number of deltas buffered for each WebSocket subscription.
    ///
    /// The default is 128. Values outside Tokio's supported channel range are rejected as setup
    /// errors when [`build`](Self::build) is called, before any network I/O begins.
    pub fn subscription_buffer_size(mut self, subscription_buffer_size: usize) -> Self {
        self.subscription_buffer_size = subscription_buffer_size;
        self
    }

    /// Stops the stream after emitting this many messages. Useful for testing or
    /// triggering a periodic restart after a fixed number of blocks.
    pub fn max_messages(mut self, n: usize) -> Self {
        self.max_messages = Some(n);
        self
    }

    /// Overrides the maximum number of retry attempts for state synchronizer startup.
    /// The retry cooldown is derived from the chain's block time and is not affected.
    pub fn max_retries(mut self, max_retries: u64) -> Self {
        let cooldown = match &self.state_sync_retry_config {
            RetryConfiguration::Constant(c) => c.cooldown,
        };
        self.state_sync_retry_config = RetryConfiguration::constant(max_retries, cooldown);
        self
    }

    /// Blocklist specific component IDs across all registered exchanges.
    ///
    /// Blocklisted components are never tracked, regardless of TVL or other
    /// filter criteria.
    pub fn blocklisted_ids(mut self, ids: impl IntoIterator<Item = String>) -> Self {
        self.blocklisted_ids.extend(ids);
        self
    }

    /// Constructs the WebSocket delta client from this builder's retry, buffer, and metadata
    /// configuration.
    pub(crate) fn build_ws_deltas_client(
        &self,
        ws_uri: &str,
        auth_key: Option<&str>,
        client_metadata_header: Option<String>,
    ) -> Result<WsDeltasClient, StreamError> {
        validate_subscription_buffer_size(self.subscription_buffer_size)?;

        let ws_client = match &self.websockets_retry_config {
            RetryConfiguration::Constant(config) => WsDeltasClient::new_with_reconnects(
                ws_uri,
                auth_key,
                config.max_attempts,
                config.cooldown,
            ),
        }
        .map_err(|e| StreamError::SetUpError(e.to_string()))?
        .with_subscription_buffer_size(self.subscription_buffer_size)
        .with_client_metadata_header(client_metadata_header);

        Ok(ws_client)
    }

    /// Builds and starts the Tycho client, connecting to the Tycho server and
    /// setting up the synchronization of exchange components.
    pub async fn build(
        self,
    ) -> Result<
        (JoinHandle<()>, Receiver<Result<FeedMessage<BlockHeader>, BlockSynchronizerError>>),
        StreamError,
    > {
        validate_subscription_buffer_size(self.subscription_buffer_size)?;

        if self.exchanges.is_empty() {
            return Err(StreamError::SetUpError(
                "At least one exchange must be registered.".to_string(),
            ));
        }

        // Serialize client metadata once, before any network I/O. Metadata is best-effort
        // telemetry, so invalid input is dropped with a warning rather than failing the stream.
        let metadata_header =
            serialize_client_metadata(&self.client_metadata).unwrap_or_else(|e| {
                warn!("Ignoring invalid client metadata: {e}");
                None
            });

        // Fail fast on a broken custom-chain config, before any network I/O.
        validate_chain_config()?;

        // Attempt to read the authentication key from the environment variable if not provided
        let auth_key = self
            .auth_key
            .clone()
            .or_else(|| env::var("TYCHO_AUTH_TOKEN").ok());

        info!("Running with version: {}", option_env!("CARGO_PKG_VERSION").unwrap_or("unknown"));

        // Determine the URLs based on the TLS setting
        let (tycho_ws_url, tycho_rpc_url) = if self.no_tls {
            info!("Using non-secure connection: ws:// and http://");
            let tycho_ws_url = format!("ws://{}", self.tycho_url);
            let tycho_rpc_url = format!("http://{}", self.tycho_url);
            (tycho_ws_url, tycho_rpc_url)
        } else {
            info!("Using secure connection: wss:// and https://");
            let tycho_ws_url = format!("wss://{}", self.tycho_url);
            let tycho_rpc_url = format!("https://{}", self.tycho_url);
            (tycho_ws_url, tycho_rpc_url)
        };

        let ws_client = self.build_ws_deltas_client(
            &tycho_ws_url,
            auth_key.as_deref(),
            metadata_header.clone(),
        )?;
        let rpc_client = HttpRPCClient::new(
            &tycho_rpc_url,
            HttpRPCClientOptions::new()
                .with_auth_key(auth_key)
                .with_compression(self.compression)
                .with_client_metadata_header(metadata_header),
        )
        .map_err(|e| StreamError::SetUpError(e.to_string()))?;

        // Create and configure the BlockSynchronizer
        let mut block_sync = BlockSynchronizer::new(
            Duration::from_secs(self.block_time),
            Duration::from_secs(self.timeout),
            self.max_missed_blocks,
        );
        block_sync.startup_timeout(self.startup_timeout);
        if let Some(n) = self.max_messages {
            block_sync.max_messages(n);
        }

        let requested: HashSet<_> = self.exchanges.keys().cloned().collect();
        let info = ProtocolSystemsInfo::fetch(&rpc_client, self.chain, &requested).await;
        info.log_other_available();
        let dci_protocols = info.dci_protocols;

        // Register each exchange with the BlockSynchronizer
        for (name, filter) in self
            .exchanges
            .into_iter()
            .map(|(name, filter)| {
                let filter = if self.blocklisted_ids.is_empty() {
                    filter
                } else {
                    filter.blocklist(self.blocklisted_ids.iter().cloned())
                };
                (name, filter)
            })
        {
            info!("Registering exchange: {}", name);
            let id = ExtractorIdentity { chain: self.chain, name: name.clone() };
            let uses_dci = dci_protocols.contains(&name);
            let sync = match &self.state_sync_retry_config {
                RetryConfiguration::Constant(retry_config) => ProtocolStateSynchronizer::new(
                    id.clone(),
                    true,
                    filter,
                    retry_config.max_attempts,
                    retry_config.cooldown,
                    !self.no_state,
                    self.include_tvl,
                    self.compression,
                    rpc_client.clone(),
                    ws_client.clone(),
                    self.block_time + self.timeout,
                )
                .with_dci(uses_dci)
                .with_partial_blocks(self.partial_blocks)
                .with_snapshot_jitter(self.snapshot_jitter),
            };
            block_sync = block_sync.register_synchronizer(id, sync);
        }

        Self::start_stream(ws_client, block_sync).await
    }

    /// Connects `ws_client`, starts `block_sync` over it, and spawns a task that closes the
    /// websocket once it or the block synchronizer ends.
    ///
    /// Returns the monitor task and the feed receiver. When the block synchronizer fails to
    /// start, the websocket is closed before the error is returned.
    async fn start_stream<S: StateSynchronizer>(
        ws_client: WsDeltasClient,
        block_sync: BlockSynchronizer<S>,
    ) -> Result<
        (JoinHandle<()>, Receiver<Result<FeedMessage<BlockHeader>, BlockSynchronizerError>>),
        StreamError,
    > {
        let mut ws_jh = ws_client
            .connect()
            .await
            .map_err(|e| StreamError::WebSocketConnectionError(e.to_string()))?;

        // Only the `Err` arm closes the websocket. A caller that drops this future while `run`
        // is pending, for example under `tokio::time::timeout`, still leaks the connection.
        let (sync_jh, rx) = match block_sync.run().await {
            Ok(started) => started,
            Err(e) => {
                Self::close_websocket(&ws_client, ws_jh).await;
                return Err(StreamError::BlockSynchronizerError(e.to_string()));
            }
        };

        let handle = tokio::spawn(async move {
            tokio::select! {
                res = &mut ws_jh => {
                    match res {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => warn!(?e, "WebSocket task ended with an error"),
                        Err(e) => warn!(?e, "WebSocket task panicked"),
                    }
                    // The task has ended, so its handle must not be polled again.
                    if let Err(e) = ws_client.close().await {
                        warn!(?e, "Failed to close WebSocket client");
                    }
                }
                res = sync_jh => {
                    Self::close_websocket(&ws_client, ws_jh).await;
                    res.map_err(|e| StreamError::BlockSynchronizerError(e.to_string())).unwrap();
                }
            }
        });

        Ok((handle, rx))
    }

    /// Closes the websocket and waits up to one second for its task to end, then aborts it.
    ///
    /// The close command only reaches the task while it is connected; one between reconnection
    /// attempts is aborted instead, so it cannot open another connection after the caller has
    /// given up on it.
    async fn close_websocket(
        ws_client: &WsDeltasClient,
        mut ws_jh: JoinHandle<Result<(), DeltasError>>,
    ) {
        if let Err(e) = ws_client.close().await {
            warn!(?e, "Failed to close WebSocket client");
        }
        match timeout(Duration::from_secs(1), &mut ws_jh).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => warn!(?e, "WebSocket task ended with an error"),
            Ok(Err(e)) => warn!(?e, "WebSocket task panicked"),
            Err(_) => {
                warn!("WebSocket task did not stop after close; aborting it");
                ws_jh.abort();
            }
        }
    }
}

/// Result of fetching protocol systems: which protocols use DCI, and which
/// available protocols on the server were not requested by the client.
pub struct ProtocolSystemsInfo {
    pub dci_protocols: HashSet<String>,
    pub other_available: HashSet<String>,
}

impl ProtocolSystemsInfo {
    /// Fetches protocol systems from the server and classifies them: which use DCI,
    /// and which are available but not in `requested_exchanges`.
    pub async fn fetch(
        rpc_client: &HttpRPCClient,
        chain: Chain,
        requested_exchanges: &HashSet<String>,
    ) -> Self {
        let page_size =
            ProtocolSystemsRequestBody::effective_max_page_size(rpc_client.compression());
        let params = ProtocolSystemsParams::new(chain).with_pagination(0, page_size);
        let response = rpc_client
            .get_protocol_systems(params)
            .await
            .map_err(|e| {
                warn!(
                    "Failed to fetch protocol systems: {e}. Skipping protocol availability check."
                );
                e
            })
            .ok();

        let Some(response) = response else {
            return Self { dci_protocols: HashSet::new(), other_available: HashSet::new() };
        };

        if response.total() > page_size {
            warn!(
                "Server has {} protocol systems but only {} were fetched (page_size={page_size}). \
                 Availability info may be incomplete.",
                response.total(),
                response.data().protocol_systems().len(),
            );
        }

        let available: HashSet<_> = response
            .data()
            .protocol_systems()
            .iter()
            .cloned()
            .collect();
        let other_available = available
            .difference(requested_exchanges)
            .cloned()
            .collect();
        let mut dci_protocols: HashSet<String> = response
            .data()
            .dci_protocols()
            .iter()
            .cloned()
            .collect();

        // TODO(ENG-5302): Remove this fallback once all environments serve
        // the `dci_protocols` field. Old servers omit the field, which
        // deserialises as empty — causing clients to skip entrypoint
        // fetches for DCI protocols.
        if dci_protocols.is_empty() {
            const LEGACY_DCI: &[&str] = &[
                "uniswap_v4_hooks",
                "vm:curve",
                "vm:balancer_v2",
                "vm:balancer_v3",
                "fluid_v1",
                "erc4626",
            ];
            for name in requested_exchanges {
                if LEGACY_DCI.contains(&name.as_str()) {
                    dci_protocols.insert(name.clone());
                }
            }
        }

        Self { dci_protocols, other_available }
    }

    /// Logs the protocols available on the server that the client didn't subscribe to.
    pub fn log_other_available(&self) {
        if !self.other_available.is_empty() {
            let names: Vec<_> = self
                .other_available
                .iter()
                .cloned()
                .collect();
            info!("Other available protocols: {}", names.join(", "));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use futures03::StreamExt;
    use tokio::{net::TcpListener, sync::oneshot};

    use super::*;

    #[test]
    fn a_sub_second_interval_waits_whole_seconds() {
        let interval = BlockInterval::new(Duration::from_millis(100)).unwrap();
        let (block_time, ..) = TychoStreamBuilder::timing_for_interval(interval);
        assert_eq!(block_time, 1);
    }

    /// Accepts one websocket connection and reports when the client closes it.
    async fn mock_ws_reporting_close() -> (SocketAddr, oneshot::Receiver<()>) {
        let server = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("localhost bind failed");
        let addr = server.local_addr().unwrap();
        let (closed_tx, closed_rx) = oneshot::channel();

        tokio::spawn(async move {
            let (stream, _) = server
                .accept()
                .await
                .expect("accept failed");
            let mut websocket = tokio_tungstenite::accept_async(stream)
                .await
                .expect("websocket handshake failed");
            while let Some(Ok(msg)) = websocket.next().await {
                if msg.is_close() {
                    break;
                }
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test may have dropped the receiver before the connection closes"
            )]
            let _ = closed_tx.send(());
        });
        (addr, closed_rx)
    }

    /// A failed `start_stream` must close the websocket it opened. Nothing else can reach it
    /// once `build` has returned.
    #[tokio::test]
    async fn test_start_stream_run_failure() {
        let (addr, closed_rx) = mock_ws_reporting_close().await;
        let ws_client = WsDeltasClient::new(&format!("ws://{addr}"), None).unwrap();
        // No synchronizers registered, so `run` fails with `NoSynchronizers`.
        let block_sync: BlockSynchronizer<
            ProtocolStateSynchronizer<HttpRPCClient, WsDeltasClient>,
        > = BlockSynchronizer::new(Duration::from_secs(1), Duration::from_secs(1), 1);

        let start = tokio::spawn(TychoStreamBuilder::start_stream(ws_client, block_sync));

        // Timed from the start of `start_stream` and shorter than the one-second abort window, so
        // only a graceful close passes.
        timeout(Duration::from_millis(500), closed_rx)
            .await
            .expect("server should observe the websocket closing")
            .expect("mock server exited without reporting");
        let res = start.await.unwrap();
        assert!(matches!(res, Err(StreamError::BlockSynchronizerError(_))), "got {res:?}");
    }

    /// A websocket task that ignores the close command, as one between reconnection attempts
    /// does, is aborted.
    #[tokio::test(start_paused = true)]
    async fn test_close_websocket_aborts_unresponsive_task() {
        let ws_client = WsDeltasClient::new("ws://127.0.0.1:1", None).unwrap();
        let (alive_tx, alive_rx) = oneshot::channel::<()>();
        let ws_jh = tokio::spawn(async move {
            let _alive_tx = alive_tx;
            std::future::pending::<Result<(), DeltasError>>().await
        });

        TychoStreamBuilder::close_websocket(&ws_client, ws_jh).await;

        let res = timeout(Duration::from_secs(5), alive_rx)
            .await
            .expect("the task should be aborted");
        assert!(res.is_err(), "the aborted task should drop its sender");
    }

    #[test]
    fn test_validate_chain_config_errors_on_broken_file() {
        // Relies on nextest process isolation: this mutates the process-global env var.
        std::env::set_var("TYCHO_CHAINS_CONFIG", "/nonexistent/does-not-exist.yaml");
        let result = validate_chain_config();
        std::env::remove_var("TYCHO_CHAINS_CONFIG");

        let err = result.expect_err("a missing config file must fail validation");
        assert!(matches!(err, StreamError::SetUpError(_)));
        assert!(
            err.to_string()
                .contains("custom chain config"),
            "error should name the custom chain config: {err}"
        );
    }

    #[test]
    fn test_validate_chain_config_ok_when_env_unset() {
        std::env::remove_var("TYCHO_CHAINS_CONFIG");
        assert!(
            validate_chain_config().is_ok(),
            "an unset env var means no custom chains, which is valid"
        );
    }

    #[test]
    fn test_retry_configuration_constant() {
        let config = RetryConfiguration::constant(5, Duration::from_secs(10));
        match config {
            RetryConfiguration::Constant(c) => {
                assert_eq!(c.max_attempts, 5);
                assert_eq!(c.cooldown, Duration::from_secs(10));
            }
        }
    }

    #[test]
    fn test_stream_builder_retry_configs() {
        let mut builder = TychoStreamBuilder::new("localhost:4242", Chain::Ethereum);
        let ws_config = RetryConfiguration::constant(10, Duration::from_secs(2));
        let state_config = RetryConfiguration::constant(20, Duration::from_secs(5));

        builder = builder
            .websockets_retry_config(&ws_config)
            .state_synchronizer_retry_config(&state_config);

        // Verify configs are stored correctly by checking they match expected values
        match (&builder.websockets_retry_config, &builder.state_sync_retry_config) {
            (RetryConfiguration::Constant(ws), RetryConfiguration::Constant(state)) => {
                assert_eq!(ws.max_attempts, 10);
                assert_eq!(ws.cooldown, Duration::from_secs(2));
                assert_eq!(state.max_attempts, 20);
                assert_eq!(state.cooldown, Duration::from_secs(5));
            }
        }
    }

    #[test]
    fn test_stream_builder_snapshot_jitter() {
        let builder = TychoStreamBuilder::new("localhost:4242", Chain::Ethereum);
        assert_eq!(builder.snapshot_jitter, Duration::from_secs(60));

        let builder = builder.snapshot_jitter(Duration::from_secs(10));
        assert_eq!(builder.snapshot_jitter, Duration::from_secs(10));
    }

    #[test]
    fn test_default_stream_builder() {
        let builder = TychoStreamBuilder::new("localhost:4242", Chain::Ethereum);
        assert!(builder.compression, "Compression should be enabled by default.");
        assert!(!builder.partial_blocks, "partial_blocks should be disabled by default.");
    }

    #[test]
    fn arc_uses_fast_chain_default_timing() {
        assert_eq!(TychoStreamBuilder::default_timing(&Chain::Arc), (1, 5, 20, 100));
    }

    #[test]
    fn base_uses_fast_chain_default_timing() {
        assert_eq!(TychoStreamBuilder::default_timing(&Chain::Base), (1, 5, 20, 100));
    }

    #[test]
    fn arbitrum_default_timing_outlasts_substreams_reconnect() {
        assert_eq!(TychoStreamBuilder::default_timing(&Chain::Arbitrum), (1, 9, 20, 100));
    }

    #[tokio::test]
    async fn test_no_exchanges() {
        let receiver = TychoStreamBuilder::new("localhost:4242", Chain::Ethereum)
            .auth_key(Some("my_api_key".into()))
            .build()
            .await;
        assert!(receiver.is_err(), "Client should fail to build when no exchanges are registered.");
    }

    #[tokio::test]
    async fn test_zero_subscription_buffer_size_fails_before_network_io() {
        let error = TychoStreamBuilder::new("not a valid endpoint", Chain::Ethereum)
            .exchange("uniswap_v2", ComponentFilter::with_tvl_range(100.0, 100.0))
            .subscription_buffer_size(0)
            .build()
            .await
            .expect_err("a zero subscription buffer size must be rejected during setup");

        assert!(matches!(error, StreamError::SetUpError(_)));
        assert!(
            error
                .to_string()
                .contains("subscription buffer size must be greater than zero"),
            "error should explain how to correct the configuration: {error}"
        );
    }

    #[tokio::test]
    async fn test_too_large_subscription_buffer_size_fails_before_network_io() {
        let error = TychoStreamBuilder::new("not a valid endpoint", Chain::Ethereum)
            .exchange("uniswap_v2", ComponentFilter::with_tvl_range(100.0, 100.0))
            .subscription_buffer_size(usize::MAX)
            .build()
            .await
            .expect_err("an oversized subscription buffer size must be rejected during setup");

        assert!(matches!(error, StreamError::SetUpError(_)));
        assert!(
            error
                .to_string()
                .contains("subscription buffer size must not exceed"),
            "error should name the maximum supported capacity: {error}"
        );
    }

    #[test]
    fn test_add_client_metadata_accumulates() {
        let builder = TychoStreamBuilder::new("localhost:4242", Chain::Ethereum)
            .add_client_metadata([("fynd_version", "0.57.0")])
            .add_client_metadata([("preset", "best")]);
        assert_eq!(
            builder
                .client_metadata
                .get("fynd_version")
                .map(String::as_str),
            Some("0.57.0")
        );
        assert_eq!(
            builder
                .client_metadata
                .get("preset")
                .map(String::as_str),
            Some("best")
        );
    }

    #[ignore = "require tycho gateway"]
    #[tokio::test]
    async fn test_simple_build() {
        let token = env::var("TYCHO_AUTH_TOKEN").unwrap();
        let receiver = TychoStreamBuilder::new("tycho-beta.propellerheads.xyz", Chain::Ethereum)
            .exchange("uniswap_v2", ComponentFilter::with_tvl_range(100.0, 100.0))
            .auth_key(Some(token))
            .build()
            .await;

        dbg!(&receiver);

        assert!(receiver.is_ok(), "Client should build successfully with exchanges registered.");
    }
}
