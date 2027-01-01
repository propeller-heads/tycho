mod fee_fetcher;
mod limit_probes;
mod metrics;
mod packages;
mod statistics;
mod stream_processor;

use std::{
    collections::{HashMap, HashSet},
    fmt::Debug,
    str::FromStr,
    sync::{Arc, RwLock},
    time::Duration,
};

use alloy::{
    eips::BlockNumberOrTag,
    primitives::{map::AddressHashMap, Address},
    providers::Provider,
    rpc::types::{state::AccountOverride, Block, BlockId},
};
use clap::Parser;
use dotenvy::dotenv;
use itertools::Itertools;
use miette::{miette, IntoDiagnostic, NarratableReportHandler, WrapErr};
use num_bigint::BigUint;
use num_traits::{ToPrimitive, Zero};
use rand::{prelude::IndexedRandom, seq::SliceRandom};
use tokio::{signal, sync::Semaphore};
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;
use tycho_client::feed::SynchronizerState;
use tycho_common::{simulation::protocol_sim::ProtocolSim, Bytes};
use tycho_execution::encoding::evm::{
    get_router_address, swap_encoder::swap_encoder_registry::SwapEncoderRegistry,
    utils::bytes_to_address, PRICE_LEVEL_STREAM_PREFIX,
};
use tycho_simulation::{
    book::{decode_swap_directions, Book, SWAP_DIRECTIONS_ATTRIBUTE},
    pamm::protocols::efficient_prop::{self, EfficientPropState, PricedBlock},
    price_level_stream::state::PriceLevelStreamState,
    protocol::models::ProtocolComponent,
    rfq::protocols::hashflow::state::{HashflowAllPairsState, HashflowState},
    tycho_common::models::{chain_config::TvlThresholdTier, token::Token, Chain},
    utils::load_all_tokens,
};
use tycho_test::{
    execution::{
        encoding::{encode_swap, pamm_account_overwrites},
        models::{
            RouterOverwritesData, TychoExecutionInput, TychoExecutionResult, NODE_ERROR_PREFIX,
        },
        simulate_swap_transaction, simulate_swap_transaction_before_block,
        simulate_swap_transaction_next_block, tenderly,
    },
    is_block_not_found,
    token_prices::{cap_amount_to_eth_value, load_token_prices},
    validation::{batch_validate_components, get_validator, Validator},
};

use crate::{
    fee_fetcher::{fetch_router_fee_on_output, RouterFeeOnOutput},
    limit_probes::{NotRun, Probe, StrictChecks},
    packages::StrictPackages,
    statistics::TestStatistics,
    stream_processor::{
        book_stream_processor::{BookStreamProcessor, PammSelection, PammVenue, RfqSelection},
        price_level_stream_processor::PriceLevelStreamProcessor,
        protocol_stream_processor::{ProtocolStreamProcessor, ProtocolTvlThreshold},
        StreamUpdate, StreamUpdatePayload,
    },
};

#[derive(Parser, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent command-line switches, not mutually exclusive states"
)]
struct Cli {
    /// The TVL threshold in native token units to filter the graph by.
    /// Defaults to a chain-appropriate value targeting ~$200K USD equivalent (Medium tier).
    #[arg(long)]
    tvl_threshold: Option<f64>,

    #[arg(long, default_value = "ethereum")]
    chain: Chain,

    #[arg(
        long,
        env = "TYCHO_API_KEY",
        hide_env_values = true,
        default_value = "sampletoken",
        hide_default_value = true
    )]
    tycho_api_key: String,

    #[arg(long, env = "TYCHO_URL")]
    tycho_url: String,

    #[arg(long, env = "RPC_URL")]
    rpc_url: String,

    /// Connect to Tycho over plain HTTP/WS instead of TLS. Enable this when targeting a local
    /// dev instance (e.g. http://127.0.0.1:4242).
    #[arg(long, env = "TYCHO_NO_TLS", default_value_t = false)]
    no_tls: bool,

    /// Disable on-chain protocols
    #[arg(long, default_value_t = false)]
    disable_onchain: bool,

    /// Disable the RFQ book feeds (Bebop, Hashflow, Liquorice, Native, Euclid)
    #[arg(long, default_value_t = false)]
    disable_rfq: bool,

    /// Disable the pAMM book feeds
    #[arg(long, default_value_t = false)]
    disable_pamm: bool,

    /// pAMM book feeds to run, comma-separated (e.g. metric,baibai,hanji,efficient-prop). Replaces
    /// the default list (metric). BaiBai and Hanji run on Base only; ElFomoFi runs on Base, BSC
    /// and Robinhood; LiquidFi runs on BSC and Base. All four read their books over --rpc-url.
    /// efficient-prop (the Efficient PropAMM listing doors) runs on Ethereum, Base, BSC, Arbitrum
    /// and Robinhood and reads its books over --rpc-url. EFFICIENT_PROP_APPROVED_DESKS names the
    /// makers' desk contracts whose listings it serves, in place of the protocol's list, and on
    /// Ethereum and BSC EFFICIENT_PROP_STATE_URLS the URLs of the next block's state map, in place
    /// of the protocol's.
    /// A listed venue missing its credentials, or whose feed fails to build, fails the run; a
    /// default venue is skipped instead. A feed that builds but fails once it runs, for example on
    /// a chain its venue does not serve, ends with a warning like any other feed.
    #[arg(long, value_delimiter = ',', conflicts_with = "disable_pamm")]
    pamm: Option<Vec<PammVenue>>,

    /// Publish each RFQ venue as one component for every pair it prices, which a route may
    /// take one quote from, rather than one component per pair. The number of directions
    /// simulated per venue and update is --max-simulations.
    #[arg(long, default_value_t = false)]
    rfq_all_pairs: bool,

    /// Disable the Titan pAMM price level stream (only active on Ethereum)
    #[arg(long, default_value_t = false)]
    disable_price_level_stream: bool,

    /// Port for the Prometheus metrics server
    #[arg(long, default_value_t = 9898)]
    metrics_port: u16,

    /// Maximum number of updates to process in parallel.
    /// Set to 1 to process sequentially.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u8).range(1..))]
    parallel_updates: u8,

    /// Maximum number of simulations to run in parallel
    /// Set to 1 to process sequentially.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u8).range(1..))]
    parallel_simulations: u8,

    /// Maximum number of simulations (of updated states) to run per update
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u16).range(1..))]
    max_simulations: u16,

    /// Maximum number of simulations (of stale states) to run per update per protocol
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u16).range(1..))]
    max_simulations_stale: u16,

    /// The book stream will skip messages for this duration (in seconds) after processing a
    /// message
    #[arg(long, default_value_t = 600)]
    skip_messages_duration: u64,

    /// The price level stream emits one sampled update per this many blocks
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
    price_level_stream_block_interval: u64,

    /// Maximum number of attempts to poll the RPC when the update block is ahead of the RPC.
    /// Each attempt is separated by --rpc-poll-interval-ms. Adjust for faster chains (e.g. Base,
    /// Unichain) where blocks arrive more frequently.
    #[arg(long, default_value_t = 10)]
    rpc_poll_attempts: u32,

    /// Interval in milliseconds between RPC polling attempts when waiting for the RPC to reach
    /// the update block number.
    #[arg(long, default_value_t = 500)]
    rpc_poll_interval_ms: u64,

    /// List of component IDs to always include in tests every block if not already selected
    #[arg(long, value_delimiter = ',')]
    always_test_components: Vec<String>,

    /// List of protocols to enable (e.g., uniswap_v2,curve,balancer_v2)
    /// If not provided, defaults to chain-specific protocols
    #[arg(long, value_delimiter = ',')]
    protocols: Option<Vec<String>>,

    /// Maximum number of blocks to process before exiting (0 = run indefinitely)
    #[arg(long, default_value_t = 0)]
    max_blocks: u64,

    /// Ratio used to define the lower bound of the TVL filter for hysteresis.
    /// Components are added when TVL >= tvl_threshold and removed when TVL drops below
    /// tvl_threshold / tvl_buffer_ratio.
    #[arg(long, default_value_t = 1.1)]
    tvl_buffer_ratio: f64,

    /// TVL thresholds for single protocols, as comma-separated `protocol=threshold` pairs in
    /// native token units (e.g. `lunarbase=10,pancakeswap_infinity_cl=3`). Each one replaces
    /// --tvl-threshold for its protocol. Every named protocol must be enabled.
    #[arg(long, value_delimiter = ',')]
    protocol_tvl_thresholds: Vec<ProtocolTvlThreshold>,

    /// Minimum token quality to filter by (defaults to 100 if not provided)
    #[arg(long)]
    min_token_quality: Option<i32>,

    /// Maximum number of days since a token was last traded (chain-specific defaults if not
    /// provided)
    #[arg(long)]
    max_days_since_last_trade: Option<u64>,

    /// Enable partial block updates (flashblocks) on the tycho stream.
    /// Be aware this significantly increases the frequency of simulations. You may need to
    /// consider adjusting the max-simulations and max-simulations-stale values.
    #[arg(long, default_value_t = false)]
    partial_blocks: bool,

    /// Run the protocol-stream test pipeline on every Nth protocol update. 1 tests every update.
    /// Use a higher value on fast chains where the harness cannot keep up with the head, or with
    /// --partial-blocks to cap the RPC rate: one update arrives per flashblock, so the tested
    /// updates spread evenly in time. State from every update is ingested either way.
    #[arg(
        long,
        visible_alias = "test-every-n-blocks",
        default_value_t = 1,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    test_every_n_updates: u64,

    /// Seconds without a protocol update before marking all known protocols as stale in metrics.
    /// 0 disables the watchdog.
    #[arg(long, default_value_t = 30)]
    stale_threshold_secs: u64,

    /// Seconds without a Titan price level message before marking the served pAMMs as stale in
    /// metrics. 0 disables the watchdog.
    #[arg(long, default_value_t = 10)]
    price_level_stream_stale_threshold_secs: u64,

    /// Disable on-chain swap execution validation (RPC simulation only, no swap encoding or
    /// execution). Useful for diagnosing stream latency without execution overhead.
    #[arg(long, default_value_t = false)]
    disable_execution: bool,

    /// Mark all known executors as activated on the router in the execution simulation's state
    /// overrides, so executors that are unapproved or still inside their 1-day activation timelock
    /// can be validated. Read-only: this affects the simulation call only, never a real
    /// transaction. Leave off to keep the test failing when an executor was never activated.
    #[arg(long, default_value_t = false)]
    bypass_executor_timelock: bool,
}

impl Debug for Cli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cli")
            .field("tvl_threshold", &self.tvl_threshold)
            .field("protocol_tvl_thresholds", &self.protocol_tvl_thresholds)
            .field("chain", &self.chain)
            .field("tycho_api_key", &"****")
            .field("tycho_url", &self.tycho_url)
            .field("rpc_url", &self.rpc_url)
            .field("metrics_port", &self.metrics_port)
            .field("bypass_executor_timelock", &self.bypass_executor_timelock)
            .finish()
    }
}

#[derive(Default)]
struct TychoState {
    states: HashMap<String, Box<dyn ProtocolSim>>,
    components: HashMap<String, ProtocolComponent>,
    component_ids_by_protocol: HashMap<String, HashSet<String>>,
    protocol_updates_seen: u64,
}

impl TychoState {
    /// Counts one received protocol update and returns its 1-based sequence number.
    fn next_update_seq(&mut self) -> u64 {
        self.protocol_updates_seen += 1;
        self.protocol_updates_seen
    }
}

/// Shared, periodically-refreshed token-price snapshot (raw token units per ETH).
type SharedTokenPrices = Arc<RwLock<Arc<HashMap<Bytes, f64>>>>;

/// How often to reload the token-price snapshot. The S3 dump is refreshed weekly; reloading every
/// day picks up a new dump without restarting this long-running binary.
const TOKEN_PRICE_REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Swap input value used for simulation, denominated in ETH. Tick-based protocols (Uniswap V3/V4)
/// report near-infinite `get_limits`, so swapping the raw limit produces unrealistic input amounts
/// and gas estimates. Capping the input to a realistic value (~10k USD at recent ETH prices) keeps
/// simulation and the dashboard gas estimates representative.
const MAX_INPUT_VALUE_ETH: f64 = 5.0;

/// The directions a component advertises, as the pairs of tokens it carries.
fn book_swap_directions(
    attribute: &Bytes,
    tokens: &[Token],
) -> Result<Vec<(Token, Token)>, String> {
    let tokens: HashMap<&Bytes, &Token> = tokens
        .iter()
        .map(|token| (&token.address, token))
        .collect();
    let mut directions = Vec::new();
    for (token_in, token_out) in decode_swap_directions(attribute)? {
        let (Some(token_in), Some(token_out)) = (tokens.get(&token_in), tokens.get(&token_out))
        else {
            return Err(format!(
                "Swap direction {token_in} -> {token_out} names a token the component does not carry"
            ));
        };
        directions.push(((*token_in).clone(), (*token_out).clone()));
    }
    Ok(directions)
}

/// A random sample of at most `most` of them. An all-pairs component carries hundreds of
/// directions, and each one simulated is a swap.
fn sample_swap_directions(mut directions: Vec<(Token, Token)>, most: usize) -> Vec<(Token, Token)> {
    directions.shuffle(&mut rand::rng());
    directions.truncate(most);
    directions
}

/// The smallest input a Hashflow market maker on this direction accepts, in atomic units. A
/// maker declines an amount below its first level. `None` for every other state.
fn hashflow_min_amount_in(
    state: &dyn ProtocolSim,
    token_in: &Token,
    token_out: &Token,
) -> Option<BigUint> {
    if let Some(state) = state
        .as_any()
        .downcast_ref::<HashflowState>()
    {
        return Some(state.min_amount_in());
    }
    state
        .as_any()
        .downcast_ref::<HashflowAllPairsState>()?
        .min_amount_in(&token_in.address, &token_out.address)
}

#[tokio::main]
async fn main() -> miette::Result<()> {
    miette::set_hook(Box::new(|_| Box::new(NarratableReportHandler::new())))?;
    match dotenv() {
        Ok(_) => {}
        Err(e) if e.not_found() => {}
        Err(e) => return Err(miette::miette!("Failed to load .env file: {e}")),
    }
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();
    let cli = Cli::parse();

    // Initialize and start Prometheus metrics
    metrics::initialize_metrics();
    let metrics_task = metrics::create_metrics_exporter(cli.metrics_port).await?;

    // Start metrics server in background
    let _metrics_handle = tokio::spawn(async move {
        if let Err(e) = metrics_task
            .await
            .into_diagnostic()
            .wrap_err("Metrics server task failed")
        {
            warn!("Metrics server error: {}", e);
        }
    });

    // Set up signal handling for graceful shutdown
    let shutdown_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let shutdown_flag = shutdown_requested.clone();

    tokio::spawn(async move {
        match signal::ctrl_c().await {
            Ok(()) => {
                info!("Received Ctrl+C, initiating graceful shutdown");
                shutdown_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            Err(err) => {
                error!("Unable to listen for shutdown signal: {}", err);
            }
        }
    });

    // Run main application with signal support
    let result = tokio::select! {
        result = tokio::spawn(run(cli)) => match result {
          Ok(inner) => inner,
          Err(e) => Err(miette!("run() panicked: {:?}", e)),
        },
        _ = async {
            loop {
                if shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } => {
            info!("Application interrupted by signal");
            Ok(())
        }
    };

    // Force exit to prevent hanging on metrics server thread
    match result {
        Ok(_) => std::process::exit(0),
        Err(e) => {
            eprintln!("Error: {e}");
            for cause in e.chain().skip(1) {
                eprintln!("  caused by: {cause}");
            }
            std::process::exit(1);
        }
    }
}

async fn run(cli: Cli) -> miette::Result<()> {
    info!("Starting integration test");

    if cli.bypass_executor_timelock {
        warn!(
            "Executor activation timelock is bypassed in execution simulations - a passing run does \
             not prove that the executors are activated on the router"
        );
    }

    let chain = cli.chain;
    let tvl_threshold = cli
        .tvl_threshold
        .unwrap_or_else(|| chain.default_tvl_threshold(TvlThresholdTier::Medium));
    let cli = Arc::new(cli);

    let rpc_tools = tycho_test::RPCTools::new(&cli.rpc_url, &chain).await?;

    // Everything is simulated against the deployed contracts; the executors are only activated
    // when asked for, so that a missing activation still surfaces as a revert.
    let router_overwrites_data = if cli.bypass_executor_timelock {
        create_router_overwrites_data(chain)?
    } else {
        RouterOverwritesData::default()
    };

    // Read the router fee on output from the on-chain FeeCalculator once at start-up. Slippage is
    // computed after backing this fee out of the simulated amount out, so a stale or wrong fee
    // would skew every slippage result.
    let router_address = get_router_address(&chain)
        .map_err(|e| miette!("No Tycho router address configured for chain {chain:?}: {e}"))?;
    let router_fee = fetch_router_fee_on_output(&rpc_tools.provider, router_address)
        .await
        .wrap_err("Failed to read router fee on output from the on-chain FeeCalculator")?;
    info!(
        numerator = router_fee.numerator(),
        denominator = router_fee.denominator(),
        "Loaded router fee on output from on-chain FeeCalculator"
    );

    // The strict packages' declarations, embedded at build time; their protocols get limit
    // probes on top of the realistic swap.
    let strict = Arc::new(StrictChecks::new(StrictPackages::load(chain)?));
    for (protocol, package) in strict.packages() {
        // The package's own `bps`, which applies to its components that declare none: zero
        // without a declaration, since strict mode is then exact, and none for a declaration of
        // `wei` only, which no bps line describes.
        let bps = match &package.execution_tolerance {
            None => Some(0.0),
            Some(declared) => declared
                .bps
                .map(|bps| f64::from(bps.centi()) / 100.0),
        };
        info!(protocol, ?bps, "Strict package: probing its limits");
        metrics::record_strict_protocol(protocol, bps);
    }

    // Load tokens from Tycho
    info!(%cli.tycho_url, "Loading tokens...");
    let all_tokens = Arc::new(
        load_all_tokens(
            &cli.tycho_url,
            cli.no_tls,
            Some(cli.tycho_api_key.as_str()),
            true,
            chain,
            cli.min_token_quality,
            cli.max_days_since_last_trade,
        )
        .await
        .map_err(|e| miette!("Failed to load tokens: {e:?}"))?,
    );
    info!("Loaded {} tokens", all_tokens.len());

    let initial_prices = load_token_prices(chain)
        .await
        .wrap_err("Failed to load token prices for input capping")?;
    info!("Loaded {} token prices", initial_prices.len());
    let token_prices: SharedTokenPrices = Arc::new(RwLock::new(Arc::new(initial_prices)));
    tokio::spawn(refresh_token_prices(chain, token_prices.clone(), TOKEN_PRICE_REFRESH_INTERVAL));

    // Run streams in background tasks with separate channels so book and price level stream
    // processing cannot block protocol update consumption
    let (protocol_tx, mut protocol_rx) =
        tokio::sync::mpsc::channel::<miette::Result<StreamUpdate>>(64);
    let (book_tx, mut book_rx) = tokio::sync::mpsc::channel::<miette::Result<StreamUpdate>>(64);
    let (price_level_tx, mut price_level_rx) =
        tokio::sync::mpsc::channel::<miette::Result<StreamUpdate>>(64);
    let mut protocol_handle = None;
    let mut price_level_handle = None;

    if !cli.disable_onchain {
        let protocol_stream_processor = ProtocolStreamProcessor::new(
            chain,
            cli.tycho_url.clone(),
            cli.tycho_api_key.clone(),
            tvl_threshold,
            cli.tvl_buffer_ratio,
            cli.protocols.clone(),
            cli.partial_blocks,
            cli.no_tls,
        );
        protocol_handle = Some(
            protocol_stream_processor
                .with_protocol_tvl_thresholds(cli.protocol_tvl_thresholds.clone())
                .run_stream(&all_tokens, protocol_tx)
                .await?,
        );
    }
    let book_stream_processor = BookStreamProcessor::new(
        chain,
        tvl_threshold,
        cli.max_simulations as usize,
        Duration::from_secs(cli.skip_messages_duration),
        RfqSelection::from_cli(cli.disable_rfq, |name| std::env::var(name).ok()),
        PammSelection::from_cli(cli.disable_pamm, cli.pamm.clone()),
        cli.rpc_url.clone(),
        cli.rfq_all_pairs,
    );
    let mut book_handle = book_stream_processor
        .run_stream(Arc::clone(&all_tokens), book_tx)
        .await?;
    if !cli.disable_price_level_stream {
        if let Some(price_level_stream_processor) = PriceLevelStreamProcessor::new(
            chain,
            cli.max_simulations as usize,
            cli.price_level_stream_block_interval,
            Duration::from_secs(cli.price_level_stream_stale_threshold_secs),
        ) {
            price_level_handle = Some(
                price_level_stream_processor
                    .run_stream(&all_tokens, price_level_tx)
                    .await?,
            );
        } else {
            debug!(?chain, "The Titan pAMM price level stream only serves Ethereum; not starting");
        }
    }

    let tycho_state = Arc::new(RwLock::new(TychoState::default()));
    // Only collect statistics when max_blocks is set; avoids unbounded growth for indefinite runs
    let statistics: Option<Arc<RwLock<TestStatistics>>> = if cli.max_blocks > 0 {
        Some(Arc::new(RwLock::new(TestStatistics::default())))
    } else {
        None
    };

    // Process streams updates
    if cli.max_blocks > 0 {
        info!("Running integration test for {} blocks", cli.max_blocks);
    } else {
        info!("Running integration test indefinitely");
    }
    info!("Waiting for first protocol update...");
    let protocol_semaphore = Arc::new(Semaphore::new(cli.parallel_updates as usize));
    let book_semaphore = Arc::new(Semaphore::new(cli.parallel_updates as usize));
    let price_level_semaphore = Arc::new(Semaphore::new(cli.parallel_updates as usize));
    let mut protocol_stream_open = true;
    let mut book_stream_open = book_handle.is_some();
    let mut price_level_stream_open = price_level_handle.is_some();

    // Staleness watchdog: if no protocol update arrives within stale_threshold_secs, mark all
    // known protocols as Stale in metrics. This catches stream disconnections where the
    // SynchronizerState gauge would otherwise remain frozen at its last known value.
    let stale_threshold = Duration::from_secs(cli.stale_threshold_secs);
    let stale_enabled = !cli.disable_onchain && cli.stale_threshold_secs > 0;
    let mut known_protocols: HashSet<String> = HashSet::new();
    let stale_sleep = tokio::time::sleep(stale_threshold);
    tokio::pin!(stale_sleep);

    loop {
        if !protocol_stream_open && !book_stream_open && !price_level_stream_open {
            info!("All streams closed, exiting");
            break;
        }

        tokio::select! {
            // Monitor protocol stream termination. The handles are awaited by reference: the
            // select futures are recreated (and the losers dropped) every iteration, so taking
            // the handle out would detach the task and disable this arm after one poll.
            result = async {
                if let Some(handle) = protocol_handle.as_mut() {
                    handle.await
                } else {
                    std::future::pending().await
                }
            }, if protocol_handle.is_some() => {
                match result {
                    Ok(()) => {
                        error!("Protocol stream terminated unexpectedly");
                        return Err(miette!("Protocol stream terminated, exiting application"));
                    }
                    Err(e) => {
                        error!("Protocol stream panicked: {:?}", e);
                        return Err(miette!("Protocol stream panicked, exiting application"));
                    }
                }
            }

            // Monitor book stream termination
            result = async {
                if let Some(handle) = book_handle.as_mut() {
                    handle.await
                } else {
                    std::future::pending().await
                }
            }, if book_handle.is_some() => {
                book_handle = None;
                match result {
                    Ok(()) => {
                        warn!("Book stream terminated");
                    }
                    Err(e) => {
                        warn!("Book stream panicked: {:?}", e);
                    }
                }
            }

            // Monitor price level stream termination
            result = async {
                if let Some(handle) = price_level_handle.as_mut() {
                    handle.await
                } else {
                    std::future::pending().await
                }
            }, if price_level_handle.is_some() => {
                price_level_handle = None;
                match result {
                    Ok(()) => {
                        warn!("Price level stream terminated");
                    }
                    Err(e) => {
                        warn!("Price level stream panicked: {:?}", e);
                    }
                }
            }

            // Staleness watchdog fires when no protocol update arrives within the threshold
            _ = &mut stale_sleep, if stale_enabled => {
                for protocol in &known_protocols {
                    metrics::mark_protocol_stale(protocol);
                }
                stale_sleep
                    .as_mut()
                    .reset(tokio::time::Instant::now() + stale_threshold);
            }

            // Process protocol updates
            update = protocol_rx.recv(), if protocol_stream_open => {
                match update {
                    Some(update) => {
                        let update = match update {
                            Ok(u) => Arc::new(u),
                            Err(e) => {
                                warn!("{}", format_error_chain(&e));
                                continue;
                            }
                        };

                        // Reset the staleness watchdog and register any newly-seen protocols.
                        match &update.payload {
                            StreamUpdatePayload::Protocol(protocol_update) => {
                                for protocol in protocol_update.sync_states.keys() {
                                    known_protocols.insert(protocol.clone());
                                }
                            }
                            StreamUpdatePayload::Book { protocol_system, .. } => {
                                known_protocols.insert(protocol_system.clone());
                            }
                            // Price level updates never populate sync_states; the served venues
                            // are the components' protocol systems.
                            StreamUpdatePayload::PriceLevelStream(pls_update) => {
                                for component in pls_update.new_pairs.values() {
                                    known_protocols.insert(component.protocol_system.clone());
                                }
                            }
                        }
                        stale_sleep
                            .as_mut()
                            .reset(tokio::time::Instant::now() + stale_threshold);

                        if reached_max_blocks(cli.max_blocks, statistics.as_ref()) {
                            info!("Reached max blocks ({}), stopping...", cli.max_blocks);
                            break;
                        }

                        let cli = cli.clone();
                        let rpc_tools = rpc_tools.clone();
                        let tycho_state = tycho_state.clone();
                        let statistics = statistics.clone();
                        let token_prices = token_prices.clone();
                        let router_overwrites_data = router_overwrites_data.clone();
                        let strict = strict.clone();
                        let permit = protocol_semaphore
                            .clone()
                            .acquire_owned()
                            .await
                            .into_diagnostic()
                            .wrap_err("Failed to acquire protocol permit")?;
                        tokio::spawn(async move {
                            if let Err(e) = process_update(cli, chain, rpc_tools, tycho_state, statistics, token_prices, router_fee, &update, router_overwrites_data, strict).await {
                                warn!("{}", format_error_chain(&e));
                            }
                            drop(permit);
                        });
                    }
                    None => {
                        info!("Protocol stream closed");
                        protocol_stream_open = false;
                    }
                }
            }

            // Process book updates independently
            update = book_rx.recv(), if book_stream_open => {
                match update {
                    Some(update) => {
                        let update = match update {
                            Ok(u) => Arc::new(u),
                            Err(e) => {
                                warn!("{}", format_error_chain(&e));
                                continue;
                            }
                        };

                        let cli = cli.clone();
                        let rpc_tools = rpc_tools.clone();
                        let tycho_state = tycho_state.clone();
                        let statistics = statistics.clone();
                        let token_prices = token_prices.clone();
                        let router_overwrites_data = router_overwrites_data.clone();
                        let strict = strict.clone();
                        let permit = book_semaphore
                            .clone()
                            .acquire_owned()
                            .await
                            .into_diagnostic()
                            .wrap_err("Failed to acquire book permit")?;
                        tokio::spawn(async move {
                            if let Err(e) = process_update(cli, chain, rpc_tools, tycho_state, statistics, token_prices, router_fee, &update, router_overwrites_data, strict).await {
                                warn!("{}", format_error_chain(&e));
                            }
                            drop(permit);
                        });
                    }
                    None => {
                        info!("Book stream closed");
                        book_stream_open = false;
                    }
                }
            }

            // Process price level stream updates independently
            update = price_level_rx.recv(), if price_level_stream_open => {
                match update {
                    Some(update) => {
                        let update = match update {
                            Ok(u) => Arc::new(u),
                            Err(e) => {
                                warn!("{}", format_error_chain(&e));
                                continue;
                            }
                        };

                        if reached_max_blocks(cli.max_blocks, statistics.as_ref()) {
                            info!("Reached max blocks ({}), stopping...", cli.max_blocks);
                            break;
                        }

                        let cli = cli.clone();
                        let rpc_tools = rpc_tools.clone();
                        let tycho_state = tycho_state.clone();
                        let statistics = statistics.clone();
                        let token_prices = token_prices.clone();
                        let router_overwrites_data = router_overwrites_data.clone();
                        let strict = strict.clone();
                        let permit = price_level_semaphore
                            .clone()
                            .acquire_owned()
                            .await
                            .into_diagnostic()
                            .wrap_err("Failed to acquire price level stream permit")?;
                        tokio::spawn(async move {
                            if let Err(e) = process_update(cli, chain, rpc_tools, tycho_state, statistics, token_prices, router_fee, &update, router_overwrites_data, strict).await {
                                warn!("{}", format_error_chain(&e));
                            }
                            drop(permit);
                        });
                    }
                    None => {
                        info!("Price level stream closed");
                        price_level_stream_open = false;
                    }
                }
            }
        }
    }

    // Print summary before exiting (only when stats were collected)
    if let Some(stats) = statistics {
        let stats = stats
            .read()
            .expect("Failed to get read lock for statistics (print summary)");
        stats.print_summary();
        drop(stats);
    }

    Ok(())
}

enum BlockPollResult {
    /// Block numbers match; simulation can proceed.
    Ready(Box<Block>),
    /// Tycho is behind the RPC. Carries the target block's timestamp (if fetchable) so latency
    /// can still be recorded before the update is skipped.
    Stale { target_block_timestamp: Option<u64> },
    /// RPC never reached the target block within the allowed attempts.
    Timeout,
}

/// Periodically reloads the token-price snapshot so a freshly published weekly dump is picked up
/// without restarting the test. On a failed reload the previous snapshot is kept.
async fn refresh_token_prices(chain: Chain, prices: SharedTokenPrices, interval: Duration) {
    loop {
        tokio::time::sleep(interval).await;
        match load_token_prices(chain).await {
            Ok(new_prices) => {
                let count = new_prices.len();
                match prices.write() {
                    Ok(mut guard) => {
                        *guard = Arc::new(new_prices);
                        info!("Refreshed token prices ({count} entries)");
                    }
                    Err(e) => {
                        error!("Failed to acquire write lock to refresh token prices: {e}");
                    }
                }
            }
            Err(e) => {
                warn!(
                    "Failed to refresh token prices, keeping previous snapshot: {}",
                    format_error_chain(&e)
                );
            }
        }
    }
}

/// Waits until the RPC has reached `target_block` and returns exactly that block. `Ok(None)`
/// means the chain did not reach the target within `max_attempts`; `Err` means the polling ended
/// on an RPC failure instead, carrying the failed operation, target block, and attempt.
///
/// Unlike [`poll_rpc_for_block`], an RPC that has already moved past the target is not treated
/// as stale: the target block is fetched by number, since the caller wants to simulate at that
/// exact (recent) block. Transient RPC failures are retried like a lagging chain — an `Err` is
/// only returned once the attempts are exhausted, and a healthy poll clears earlier failures.
async fn await_target_block(
    rpc_tools: &tycho_test::RPCTools,
    target_block: u64,
    max_attempts: u32,
    poll_interval: Duration,
) -> miette::Result<Option<Block>> {
    let mut last_failure: Option<miette::Report> = None;
    for attempt in 1..=max_attempts {
        match rpc_tools
            .provider
            .get_block_by_number(BlockNumberOrTag::Latest)
            .await
        {
            Ok(Some(latest)) if latest.header.number == target_block => {
                return Ok(Some(latest));
            }
            Ok(Some(latest)) if latest.header.number > target_block => {
                // The chain has moved past the target; fetch it by number. A failure here must
                // not drop the update — keep polling with the remaining attempts instead.
                match rpc_tools
                    .provider
                    .get_block_by_number(BlockNumberOrTag::Number(target_block))
                    .await
                {
                    Ok(Some(target)) => return Ok(Some(target)),
                    Ok(None) => {
                        last_failure = Some(miette!(
                            "RPC reports latest block {} but served no block {target_block} \
                             (attempt {attempt}/{max_attempts})",
                            latest.header.number
                        ));
                    }
                    Err(e) => {
                        last_failure = Some(miette!(e).wrap_err(format!(
                            "Failed to fetch target block {target_block} by number (attempt \
                             {attempt}/{max_attempts})"
                        )));
                    }
                }
            }
            // The chain has not reached the target yet and the RPC is healthy: any earlier
            // failure is stale, the block is simply not there.
            Ok(Some(_)) => last_failure = None,
            Ok(None) => {
                last_failure = Some(miette!(
                    "RPC served no latest block while awaiting target block {target_block} \
                     (attempt {attempt}/{max_attempts})"
                ));
            }
            Err(e) => {
                last_failure = Some(miette!(e).wrap_err(format!(
                    "Failed to fetch the latest block while awaiting target block \
                     {target_block} (attempt {attempt}/{max_attempts})"
                )));
            }
        }
        tokio::time::sleep(poll_interval).await;
    }
    match last_failure {
        Some(failure) => Err(failure),
        None => Ok(None),
    }
}

/// Polls the RPC until the queried block (`Latest` or `Pending`) matches `target_block`.
///
/// Returns [`BlockPollResult::Ready`] when the block number matches,
/// [`BlockPollResult::Stale`] if the update is already behind the RPC (includes the target
/// block's timestamp for latency recording), or [`BlockPollResult::Timeout`] if the RPC never
/// caught up within `max_attempts`.
///
/// Pass `BlockNumberOrTag::Latest` for confirmed-block mode and `BlockNumberOrTag::Pending`
/// for flashblock mode (requires a flashblocks-capable RPC endpoint).
async fn poll_rpc_for_block(
    rpc_tools: &tycho_test::RPCTools,
    target_block: u64,
    block_tag: BlockNumberOrTag,
    max_attempts: u32,
    poll_interval: Duration,
) -> miette::Result<BlockPollResult> {
    for attempt in 0..max_attempts {
        let Some(block) = rpc_tools
            .provider
            .get_block_by_number(block_tag)
            .await
            .into_diagnostic()
            .wrap_err("Failed to fetch block")
            .ok()
            .flatten()
        else {
            warn!(
                "Failed to retrieve {block_tag} block (attempt {}/{})",
                attempt + 1,
                max_attempts
            );
            if attempt < max_attempts - 1 {
                tokio::time::sleep(poll_interval).await;
            }
            continue;
        };

        let rpc_block = block.header.number;

        if rpc_block > target_block {
            let delay = rpc_block - target_block;
            warn!(
                "Update block ({target_block}) is behind {block_tag} block ({rpc_block}), \
                 skipping to catch up."
            );
            metrics::record_protocol_update_block_delay(delay);

            // Fetch the target block so we can record accurate latency even though simulation
            // will be skipped — excluding stale blocks would bias the histogram toward
            // fast updates only.
            let target_block_timestamp = rpc_tools
                .provider
                .get_block_by_number(BlockNumberOrTag::Number(target_block))
                .await
                .ok()
                .flatten()
                .map(|b| b.header.timestamp);

            return Ok(BlockPollResult::Stale { target_block_timestamp });
        }

        if rpc_block == target_block {
            if attempt > 0 {
                debug!("{block_tag} block caught up to {target_block} after {} poll(s)", attempt);
            }
            return Ok(BlockPollResult::Ready(Box::new(block)));
        }

        debug!(
            "{block_tag} block ({rpc_block}) behind update block ({target_block}), \
             polling... (attempt {}/{})",
            attempt + 1,
            max_attempts
        );
        tokio::time::sleep(poll_interval).await;
    }

    Ok(BlockPollResult::Timeout)
}

/// Creates the router overwrites for the execution simulation: no bytecode is replaced, since the
/// deployed contracts are what this test validates, but every executor known for `chain` is marked
/// as activated on the router. That lets an executor be validated while it is unapproved or still
/// inside its 1-day activation timelock, which `Dispatcher._validateExecutor` would otherwise
/// reject.
///
/// This cannot help an executor that has no bytecode deployed at its address.
///
/// # Errors
/// Returns an error if the default swap encoders cannot be built for `chain`, or if the chain has
/// no executors configured.
fn create_router_overwrites_data(chain: Chain) -> miette::Result<RouterOverwritesData> {
    let registry = SwapEncoderRegistry::new(chain)
        .add_default_encoders(None)
        .into_diagnostic()
        .wrap_err_with(|| format!("Failed to build the default swap encoders for {chain}"))?;

    let mut executors = HashMap::new();
    for (protocol, executor_address) in registry.executor_addresses() {
        let executor = bytes_to_address(&executor_address)
            .into_diagnostic()
            .wrap_err_with(|| format!("Invalid executor address for protocol {protocol}"))?;
        // Protocol systems share executors, so this deduplicates by address.
        executors.insert(executor, None);
    }
    if executors.is_empty() {
        return Err(miette!("No executors configured for {chain}"));
    }
    debug!("Activating {} executors for the execution simulations", executors.len());

    Ok(RouterOverwritesData { executors, ..Default::default() })
}

#[expect(
    clippy::too_many_arguments,
    reason = "bundles the shared run state and the per-update inputs of one stream update"
)]
async fn process_update(
    cli: Arc<Cli>,
    chain: Chain,
    rpc_tools: tycho_test::RPCTools,
    tycho_state: Arc<RwLock<TychoState>>,
    statistics: Option<Arc<RwLock<TestStatistics>>>,
    token_prices: SharedTokenPrices,
    router_fee: RouterFeeOnOutput,
    update: &StreamUpdate,
    router_overwrites_data: RouterOverwritesData,
    strict: Arc<StrictChecks>,
) -> miette::Result<()> {
    match &update.payload {
        StreamUpdatePayload::Protocol(protocol_update) => info!(
            "Got protocol update with block {}, {} new pairs, and {} states",
            protocol_update.block_number,
            protocol_update.new_pairs.len(),
            protocol_update.states.len()
        ),
        StreamUpdatePayload::Book { protocol_system, received_at, books } => info!(
            "Got {} book update received at {} with {} books",
            protocol_system,
            received_at,
            books.len()
        ),
        StreamUpdatePayload::PriceLevelStream(pls_update) => info!(
            "Got price level update targeting block {} with {} new pairs and {} states",
            pls_update.block_number,
            pls_update.new_pairs.len(),
            pls_update.states.len()
        ),
    }

    let token_prices = token_prices
        .read()
        .map_err(|e| miette!("Failed to acquire read lock on token prices: {e}"))?
        .clone();

    // A book set priced for the block after the node's latest (Efficient PropAMM on Ethereum):
    // its swaps run on the state after the block the feed read, in the priced block's context,
    // under the state override its poll took from the state map (see `priced_block`).
    let priced = match &update.payload {
        StreamUpdatePayload::Book { books, .. } => priced_block(books),
        StreamUpdatePayload::Protocol(_) | StreamUpdatePayload::PriceLevelStream(_) => None,
    };
    let (block, next_block) = match &update.payload {
        StreamUpdatePayload::Protocol(protocol_update) => {
            // Update state cache before block alignment check
            let update_seq = {
                let mut current_state = tycho_state
                    .write()
                    .map_err(|e| miette!("Failed to acquire write lock on Tycho state: {e}"))?;
                for (id, comp) in protocol_update.new_pairs.iter() {
                    current_state
                        .components
                        .insert(id.clone(), comp.clone());
                    current_state
                        .component_ids_by_protocol
                        .entry(comp.protocol_system.clone())
                        .or_insert_with(HashSet::new)
                        .insert(id.clone());
                }
                for (id, state) in protocol_update.states.iter() {
                    current_state
                        .states
                        .insert(id.clone(), state.clone());
                }
                for (removed_id, removed_component) in protocol_update.removed_pairs.iter() {
                    current_state
                        .components
                        .remove(removed_id);
                    current_state.states.remove(removed_id);
                    current_state
                        .component_ids_by_protocol
                        .get_mut(&removed_component.protocol_system)
                        .map(|id_set| id_set.remove(removed_id));
                }

                for (protocol, component_ids) in &current_state.component_ids_by_protocol {
                    metrics::record_protocol_pool_count(protocol, component_ids.len());
                }
                current_state.next_update_seq()
            };

            let update_block_number = protocol_update.block_number;

            if !update_seq.is_multiple_of(cli.test_every_n_updates) {
                metrics::record_protocol_update_sampled_out();
                return Ok(());
            }

            // A full block's states are priced for the block after it. A round that advanced
            // nothing names a lagging block while its states stay priced for an earlier
            // projection, so no block's state matches the next-block protocols' quotes.
            let next_block = match protocol_update.execution_block {
                _ if protocol_update.is_partial => NextBlockPricing::NotFullBlock,
                Some(block) if block.number() == update_block_number + 1 => {
                    NextBlockPricing::At(block.timestamp())
                }
                execution_block => {
                    info!(
                        update_block_number,
                        ?execution_block,
                        "Update is priced for another block than the next, skipping its \
                         next-block swaps."
                    );
                    NextBlockPricing::Unpriced
                }
            };

            let poll_interval = Duration::from_millis(cli.rpc_poll_interval_ms);

            let by_number =
                should_fetch_block_by_number(cli.test_every_n_updates, cli.partial_blocks);

            let block = if by_number {
                // On fast chains the head is expected to be past the update, so fetch the target
                // block by number instead of racing the head.
                match await_target_block(
                    &rpc_tools,
                    update_block_number,
                    cli.rpc_poll_attempts,
                    poll_interval,
                )
                .await
                {
                    Ok(Some(b)) => {
                        let latency_seconds =
                            update.received_at.as_secs_f64() - b.header.timestamp as f64;
                        metrics::record_block_processing_duration(latency_seconds, "full");
                        Arc::new(b)
                    }
                    Ok(None) => {
                        warn!("RPC did not serve sampled block {update_block_number}, skipping.");
                        metrics::record_protocol_update_skipped();
                        for protocol in protocol_update.sync_states.keys() {
                            metrics::record_protocol_sync_state_skipped(protocol);
                        }
                        return Ok(());
                    }
                    Err(e) => {
                        metrics::record_protocol_update_skipped();
                        for protocol in protocol_update.sync_states.keys() {
                            metrics::record_protocol_sync_state_skipped(protocol);
                        }
                        return Err(e);
                    }
                }
            } else {
                // Flashblocks-capable endpoints expose sequencer pre-confirmed state under
                // `pending`; standard endpoints use `latest` (confirmed blocks only).
                let block_tag = if cli.partial_blocks && protocol_update.is_partial {
                    BlockNumberOrTag::Pending
                } else {
                    BlockNumberOrTag::Latest
                };

                let poll_result = poll_rpc_for_block(
                    &rpc_tools,
                    update_block_number,
                    block_tag,
                    cli.rpc_poll_attempts,
                    poll_interval,
                )
                .await?;

                let block_type =
                    if block_tag == BlockNumberOrTag::Pending { "partial" } else { "full" };
                match poll_result {
                    BlockPollResult::Ready(b) => {
                        let latency_seconds =
                            update.received_at.as_secs_f64() - b.header.timestamp as f64;
                        metrics::record_block_processing_duration(latency_seconds, block_type);
                        Arc::new(*b)
                    }
                    BlockPollResult::Stale { target_block_timestamp } => {
                        if let Some(ts) = target_block_timestamp {
                            let latency_seconds = update.received_at.as_secs_f64() - ts as f64;
                            metrics::record_block_processing_duration(latency_seconds, block_type);
                        }
                        metrics::record_protocol_update_skipped();
                        for protocol in protocol_update.sync_states.keys() {
                            metrics::record_protocol_sync_state_skipped(protocol);
                        }
                        return Ok(());
                    }
                    BlockPollResult::Timeout => {
                        warn!(
                            "RPC ({block_tag}) did not reach update block \
                             {update_block_number}, skipping."
                        );
                        metrics::record_protocol_update_skipped();
                        for protocol in protocol_update.sync_states.keys() {
                            metrics::record_protocol_sync_state_skipped(protocol);
                        }
                        return Ok(());
                    }
                }
            };
            if update.is_first_update {
                info!("Skipping simulation on first protocol update...");
                return Ok(());
            }

            // Record block number for statistics
            if let Some(stats) = statistics.as_ref() {
                let mut stats = stats
                    .write()
                    .expect("Failed to get write lock for statistics (record block)");
                stats.record_block_processed(protocol_update.block_number);
            }

            (block, next_block)
        }
        StreamUpdatePayload::Book { .. } => {
            // Book updates: fetch the latest block without alignment checks, or, for a book set
            // priced for the block after the node's latest, the block the feed read (see
            // `fetched_block_id`), whatever the head is now.
            let id = fetched_block_id(priced.as_ref());
            match rpc_tools
                .provider
                .get_block(id)
                .await
                .into_diagnostic()
                .wrap_err_with(|| format!("Failed to fetch block {id}"))
                .ok()
                .flatten()
            {
                Some(b) => (
                    Arc::new(b),
                    match priced.as_ref() {
                        Some(p) => NextBlockPricing::At(p.timestamp),
                        None => NextBlockPricing::NotFullBlock,
                    },
                ),
                None => {
                    warn!("Failed to retrieve block {id}, continuing to next message...");
                    return Ok(());
                }
            }
        }
        StreamUpdatePayload::PriceLevelStream(pls_update) => {
            // The quotes target the block Titan was building. Execution is simulated as of
            // before that block, on its parent with its number and timestamp, so the block is
            // fetched once mined for its parent hash and timestamp.
            let target_block = pls_update.block_number;
            let poll_interval = Duration::from_millis(cli.rpc_poll_interval_ms);
            // RPC failures propagate instead of counting as a miss: the miss metric means "the
            // chain did not reach the quoted block", not "the RPC was down".
            match await_target_block(&rpc_tools, target_block, cli.rpc_poll_attempts, poll_interval)
                .await?
            {
                Some(b) => {
                    if let Some(stats) = statistics.as_ref() {
                        let mut stats = stats
                            .write()
                            .expect("Failed to get write lock for statistics (record block)");
                        stats.record_block_processed(target_block);
                    }
                    (Arc::new(b), NextBlockPricing::NotFullBlock)
                }
                None => {
                    metrics::record_price_level_target_block_miss();
                    debug!(
                        target_block,
                        "RPC did not serve the price level update's target block, skipping."
                    );
                    return Ok(());
                }
            }
        }
    };

    match &update.payload {
        StreamUpdatePayload::Protocol(protocol_update) => {
            for (protocol, sync_state) in protocol_update.sync_states.iter() {
                metrics::record_protocol_sync_state(protocol, sync_state);
            }
        }
        // Book and price level updates carry no sync states.
        StreamUpdatePayload::Book { .. } | StreamUpdatePayload::PriceLevelStream(_) => {}
    }
    let mut components_to_process = select_components_to_process(update, &tycho_state, &cli)?;
    components_to_process.retain(|(.., state)| !is_last_book(state.as_ref(), priced.as_ref()));

    // State validation is tied to the protocol update cycle: a cached state is only guaranteed
    // to match on-chain state at its protocol block, which the poll above aligned the RPC to.
    // Book and price level updates run at a newer block, where an untouched cached state may
    // legitimately diverge — validating there would report false failures.
    if let StreamUpdatePayload::Protocol(protocol_update) = &update.payload {
        // Collect components that implement Validator for batch validation
        let mut validator_components: Vec<(
            &dyn Validator,
            tycho_common::Bytes,
            String, // protocol_system
        )> = Vec::new();

        for (id, component, state) in &components_to_process {
            let component_id = tycho_common::Bytes::from_str(id)
                .unwrap_or_else(|_| tycho_common::Bytes::from(id.as_bytes()));

            if let Some(validator) = get_validator(&component.protocol_system, state.as_ref()) {
                validator_components.push((
                    validator,
                    component_id,
                    component.protocol_system.clone(),
                ));
            }
        }

        // Batch validate all components of this block in a single call
        if !validator_components.is_empty() {
            // Extract just the validator data (without protocol_system) for
            // batch_validate_components
            let validator_data: Vec<_> = validator_components
                .iter()
                .map(|(validator, id, _protocol)| (*validator, id.clone()))
                .collect();

            let validation_block_id = if protocol_update.is_partial {
                BlockId::pending()
            } else {
                BlockId::from(block.header.number)
            };
            let results =
                batch_validate_components(&cli.rpc_url, &validator_data, validation_block_id).await;

            for (i, result) in results.iter().enumerate() {
                let component_id = &validator_components[i].1;
                let protocol = &validator_components[i].2;
                match result {
                    Ok(passed) => {
                        if *passed {
                            debug!(
                                component_id = %component_id,
                                "State validation passed"
                            );
                            if let Some(stats) = statistics.as_ref() {
                                let mut stats = stats
                                .write()
                                .expect("Failed to get write lock for statistics (record validation success)");
                                stats.record_validation_result(protocol, true);
                            }
                        } else {
                            error!(
                                component_id = %component_id,
                                "State validation failed"
                            );
                            metrics::record_validation_failure(protocol);
                            if let Some(stats) = statistics.as_ref() {
                                let mut stats = stats
                                .write()
                                .expect("Failed to get write lock for statistics (record validation failure)");
                                stats.record_validation_result(protocol, false);
                            }
                        }
                    }
                    Err(e) => {
                        if is_block_not_found(&e.to_string()) {
                            // The RPC node still lags behind Tycho after the batch-validation
                            // retries exhausted: the block genuinely
                            // isn't available yet. This is infra
                            // latency, not a state mismatch, so skip it rather than polluting the
                            // validation-failure metric.
                            warn!(
                                component_id = %component_id,
                                "Skipping validation: RPC block not yet available after retries"
                            );
                            continue;
                        }
                        error!(
                            component_id = %component_id,
                            error = %e,
                            "Error validating component"
                        );
                        metrics::record_validation_failure(protocol);
                        if let Some(stats) = statistics.as_ref() {
                            let mut stats = stats.write().expect(
                            "Failed to get write lock for statistics (record validation failure)",
                        );
                            stats.record_validation_result(protocol, false);
                        }
                    }
                }
            }
        }
    }

    // Process all components (updated and stale) in parallel
    let semaphore = Arc::new(Semaphore::new(cli.parallel_simulations as usize));
    let max_swap_directions = cli.max_simulations as usize;
    let mut tasks = Vec::new();

    for (id, component, state) in components_to_process {
        let block = block.clone();
        let statistics = statistics.clone();
        let token_prices = token_prices.clone();
        let strict = strict.clone();
        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .into_diagnostic()
            .wrap_err("Failed to acquire permit")?;

        let task = tokio::spawn(async move {
            let simulation_id = generate_simulation_id(&component.protocol_system, &id);
            let result = process_state(
                &simulation_id,
                chain,
                component,
                &block,
                id,
                state,
                statistics,
                token_prices,
                max_swap_directions,
                &strict,
            )
            .await;
            drop(permit);
            result
        });
        tasks.push(task);
    }

    let mut block_execution_info = HashMap::new();
    let mut probes = HashMap::new();

    for task in tasks {
        match task.await {
            Ok((execution_data, state_probes)) => {
                block_execution_info.extend(execution_data);
                probes.extend(state_probes);
            }
            Err(e) => {
                warn!("Task failed: {:?}", e);
            }
        }
    }

    let gathered = block_execution_info.len();
    block_execution_info
        .retain(|_, info| !needs_prev_randao(priced.as_ref(), &info.protocol_system));
    let left_out = gathered - block_execution_info.len();
    if left_out > 0 {
        warn!(
            left_out,
            "Leaving out Efficient PropAMM swaps of a book priced under a prevRandao: the \
             harness sets none"
        );
    }

    if block_execution_info.is_empty() {
        warn!("No simulations were gathered for block {}", block.number());
        return Ok(());
    }

    if cli.disable_execution {
        limit_probes::abandon(&probes, NotRun::ExecutionDisabled);
        return Ok(());
    }

    // A price level quote prices the block Titan was building, and its swaps carry the account
    // state the quote was priced on (`account_overwrites`) whenever the stream attached one. So
    // they are simulated the way a consumer tests the quote before that block exists: on the
    // quoted block's parent, with the quoted block's number and timestamp. A full block's update
    // of a protocol in `NEXT_BLOCK_PROTOCOLS`, or of a chain and protocol pair in
    // `NEXT_BLOCK_CHAIN_PROTOCOLS`, is priced for the block after it. A swap quoted on it
    // executes there at the earliest. So those swaps are simulated on the block's state in the
    // next block's context. So are an Efficient PropAMM book's on Ethereum, priced for the block
    // after the one fetched under the builder's state map: in that block's context at the time its
    // read set, under the state override its poll took from that map. Every other swap, a
    // pinned component's say, is simulated on the block's own state.
    let (before_block, after_block): (HashMap<_, _>, HashMap<_, _>) = block_execution_info
        .clone()
        .into_iter()
        .partition(|(_, info)| simulates_before_block(&info.protocol_system));
    let full_block_update = match &update.payload {
        StreamUpdatePayload::Protocol(protocol_update) => !protocol_update.is_partial,
        StreamUpdatePayload::Book { .. } | StreamUpdatePayload::PriceLevelStream(_) => false,
    };
    // A book set priced for the block after the one fetched (Efficient PropAMM on Ethereum) runs
    // in that block's context, at the time its block override set, under the state override its
    // poll took from the map (each swap's `account_overwrites`, see `simulation_overwrites`).
    let (next_block_swaps, after_block): (HashMap<_, _>, HashMap<_, _>) = after_block
        .into_iter()
        .partition(|(_, info)| {
            runs_in_next_block(priced.is_some(), full_block_update, chain, &info.protocol_system)
        });
    record_swaps_without_simulation_overrides(&before_block);
    // A batch that fails ends the update: the probes of the batches before it are judged, and
    // the others' checks are recorded as not run.
    let batch_failed = |e: miette::Report, results: &HashMap<String, TychoExecutionResult>| {
        limit_probes::judge_after_failed_batch(&probes, &block_execution_info, results, router_fee);
        e
    };
    let mut results = HashMap::new();
    if !before_block.is_empty() {
        let batch = simulate_swap_transaction_before_block(
            &rpc_tools,
            before_block,
            &block,
            router_overwrites_data.clone(),
        )
        .await
        .map_err(|(e, _, _)| batch_failed(e, &results))?;
        results.extend(batch);
    }
    match next_block {
        NextBlockPricing::At(timestamp) if !next_block_swaps.is_empty() => {
            let batch = simulate_swap_transaction_next_block(
                &rpc_tools,
                next_block_swaps,
                &block,
                router_overwrites_data.clone(),
                timestamp,
            )
            .await
            .map_err(|(e, _, _)| batch_failed(e, &results))?;
            results.extend(batch);
        }
        NextBlockPricing::Unpriced => {
            for info in next_block_swaps.values() {
                metrics::record_next_block_swap_unpriced(&info.protocol_system);
            }
        }
        NextBlockPricing::At(_) | NextBlockPricing::NotFullBlock => {}
    }
    if !after_block.is_empty() {
        let batch =
            simulate_swap_transaction(&rpc_tools, after_block, &block, router_overwrites_data)
                .await
                .map_err(|(e, _, _)| batch_failed(e, &results))?;
        results.extend(batch);
    }

    limit_probes::judge(&probes, &block_execution_info, &results, router_fee);

    let mut n_reverts = 0;
    let mut n_failures = 0;
    let total_simulations = results.len();
    for (simulation_id, result) in &results {
        // A probe is judged on its own, apart from the realistic swaps' metrics.
        if probes.contains_key(simulation_id) {
            continue;
        }
        let execution_info = match block_execution_info.get(simulation_id) {
            Some(info) => info,
            None => {
                error!("Simulation ID {simulation_id} not found in execution_info HashMap");
                continue;
            }
        }
        .clone();

        // A stale quote is an expected outcome, not an integration failure, so it is recorded
        // apart from the revert metrics.
        if let Some(pamm) = pamm_venue(&execution_info.protocol_system) {
            if let TychoExecutionResult::Revert { reason, .. } = result {
                if is_stale_quote(
                    pamm,
                    reason,
                    execution_info
                        .account_overwrites
                        .is_some(),
                ) {
                    debug!(
                        block = block.number(),
                        protocol = %execution_info.protocol_system,
                        "pAMM swap without simulation overrides hit the venue's freshness guard; \
                         skipping execution comparison"
                    );
                    metrics::record_execution_stale_quote(&execution_info.protocol_system);
                    continue;
                }
            }
        }

        let state_str = {
            let current_state = tycho_state
                .read()
                .map_err(|e| miette!("Failed to acquire read lock on Tycho state: {e}"))?;

            match current_state
                .states
                .get(&execution_info.component_id)
            {
                Some(state) => format!("{:?}", state),
                None => "".to_string(),
            }
        };
        // Record unique pool
        if let Some(stats) = statistics.as_ref() {
            let mut stats = stats
                .write()
                .expect("Failed to get write lock for statistics (record pool tested)");
            stats.record_pool_tested(&execution_info.protocol_system, &execution_info.component_id);
        }

        process_execution_result(
            simulation_id,
            result,
            &execution_info,
            &state_str,
            &block,
            chain.id().to_string(),
            &mut n_reverts,
            &mut n_failures,
            statistics.as_ref(),
            router_fee,
        );

        // Record statistics
        if let Some(stats) = statistics.as_ref() {
            let mut stats = stats
                .write()
                .expect("Failed to get write lock for statistics (record simulation result)");
            stats.record_execution_simulation_result(&execution_info.protocol_system, result);
        }
    }
    if n_reverts > 0 || n_failures > 0 {
        warn!(
            "For block {}, simulated {total_simulations} executions, {n_reverts} simulations reverted, {n_failures} executions setup failed",
            block.number()
        )
    }

    Ok(())
}

#[expect(
    clippy::type_complexity,
    reason = "returns (state id, component, state) triples consumed once by the caller"
)]
fn select_components_to_process(
    update: &StreamUpdate,
    tycho_state: &Arc<RwLock<TychoState>>,
    cli: &Arc<Cli>,
) -> miette::Result<Vec<(String, ProtocolComponent, Box<dyn ProtocolSim>)>> {
    // Collect all components to process (both updated and stale) for batch validation
    let mut components_to_process: Vec<(String, ProtocolComponent, Box<dyn ProtocolSim>)> =
        Vec::new();

    // Collect updated components
    // The first N updated states, in the order the update holds them; stale components are added
    // at random below
    match &update.payload {
        StreamUpdatePayload::Protocol(protocol_update) => {
            for (id, state) in protocol_update
                .states
                .iter()
                .take(cli.max_simulations as usize)
            {
                let states = &tycho_state
                    .read()
                    .map_err(|e| miette!("Failed to acquire read lock on Tycho state: {e}"))?
                    .components;
                let component = match states.get(id) {
                    Some(comp) => comp.clone(),
                    None => {
                        warn!(id=%id, "Component not found in cached protocol pairs. Potential causes: \
                        there was an error decoding the component, the component was evicted from the cache, \
                        or the component was never added to the cache. Skipping...");
                        continue;
                    }
                };
                components_to_process.push((id.clone(), component, state.clone_box()));
            }
        }
        // A book carries the component next to the state; the processor already sampled them.
        StreamUpdatePayload::Book { books, .. } => {
            for (id, pair) in books
                .iter()
                .take(cli.max_simulations as usize)
            {
                components_to_process.push((
                    id.clone(),
                    pair.component.clone(),
                    pair.state.clone_box(),
                ));
            }
        }
        StreamUpdatePayload::PriceLevelStream(pls_update) => {
            for (id, state) in pls_update
                .states
                .iter()
                .take(cli.max_simulations as usize)
            {
                let component = match pls_update.new_pairs.get(id) {
                    Some(comp) => comp.clone(),
                    None => {
                        warn!(id=%id, "Component not found in update's new pairs. Potential cause: \
                        the `states` and `new_pairs` lists don't contain the same items. Skipping...");
                        continue;
                    }
                };
                components_to_process.push((id.clone(), component, state.clone_box()));
            }
        }
    }

    // Collect cached components to test on top of the update's own: the pinned
    // always-test components (on every update kind), plus random stale components
    // for protocol updates.
    let selected_ids = {
        let current_state = tycho_state
            .read()
            .map_err(|e| miette!("Failed to acquire write lock on Tycho state: {e}"))?;

        let mut all_selected_ids = Vec::new();

        for component_id in &cli.always_test_components {
            if !components_to_process
                .iter()
                .any(|(id, _, _)| id == component_id) &&
                current_state
                    .components
                    .contains_key(component_id)
            {
                all_selected_ids.push(component_id.clone());
            }
        }

        // Stale components (not updated in this block) only exist relative to a protocol
        // update, which carries the per-protocol sync states.
        if let StreamUpdatePayload::Protocol(protocol_update) = &update.payload {
            for (protocol, component_ids) in &current_state.component_ids_by_protocol {
                if let Some(SynchronizerState::Ready(_)) = protocol_update
                    .sync_states
                    .get(protocol)
                {
                    let available_ids: Vec<_> = component_ids
                        .iter()
                        .filter(|id| {
                            !protocol_update
                                .states
                                .keys()
                                .contains(id) &&
                                !all_selected_ids.contains(id)
                        })
                        .cloned()
                        .collect();

                    let protocol_selected_ids: Vec<_> = available_ids
                        .choose_multiple(
                            &mut rand::rng(),
                            (cli.max_simulations_stale as usize).min(available_ids.len()),
                        )
                        .cloned()
                        .collect();

                    all_selected_ids.extend(protocol_selected_ids);
                }
            }
        }
        all_selected_ids
    };

    for id in &selected_ids {
        let (component, state) = {
            let current_state = tycho_state
                .read()
                .map_err(|e| miette!("Failed to acquire read lock on Tycho state: {e}"))?;

            match (current_state.components.get(id), current_state.states.get(id)) {
                (Some(comp), Some(state)) => (comp.clone(), state.clone()),
                (None, _) => {
                    error!(id=%id, "Component not found in saved protocol components.");
                    continue;
                }
                (_, None) => {
                    error!(id=%id, "State not found in saved protocol states");
                    continue;
                }
            }
        };
        components_to_process.push((id.clone(), component, state.clone_box()));
    }
    Ok(components_to_process)
}

#[tracing::instrument(
    skip_all,
    fields(
        simulation_id = %simulation_id,
        protocol = %component.protocol_system,
        component_id = %state_id,
        block_number = %block.header.number,
    )
)]
/// Simulates a swap in each of the component's directions, at most `max_swap_directions` of
/// them where the component advertises a set of its own.
#[expect(
    clippy::too_many_arguments,
    reason = "bundles the component, its state and the shared run state of one validation"
)]
async fn process_state(
    simulation_id: &str,
    chain: Chain,
    component: ProtocolComponent,
    block: &Block,
    state_id: String,
    state: Box<dyn ProtocolSim>,
    statistics: Option<Arc<RwLock<TestStatistics>>>,
    token_prices: Arc<HashMap<Bytes, f64>>,
    max_swap_directions: usize,
    strict: &StrictChecks,
) -> (HashMap<String, TychoExecutionInput>, HashMap<String, Probe>) {
    let tokens_len = component.tokens.len();
    if tokens_len < 2 {
        error!("Component has less than 2 tokens, skipping...");
        return Default::default();
    }
    // Get all the possible swap directions
    let swap_directions = match component
        .static_attributes
        .get(SWAP_DIRECTIONS_ATTRIBUTE)
    {
        // A component whose token list does not say which way round it trades names its
        // directions: an all-pairs component prices a set of pairs, and a one-way book quotes
        // one of the two orderings of its tokens.
        Some(attribute) => match book_swap_directions(attribute, &component.tokens) {
            Ok(directions) => sample_swap_directions(directions, max_swap_directions),
            Err(e) => {
                error!("Invalid swap directions attribute, skipping: {e}");
                return Default::default();
            }
        },
        None => component
            .tokens
            .iter()
            .permutations(2)
            .map(|perm| (perm[0].clone(), perm[1].clone()))
            .collect(),
    };
    let account_overwrites = simulation_overwrites(state.as_ref(), block.header.number);
    let package = strict.package(&component.protocol_system);
    let mut execution_infos = HashMap::new();
    let mut probes = HashMap::new();
    for (i, (token_in, token_out)) in swap_directions.iter().enumerate() {
        debug!(
            "Processing {} pool {state_id}, from {} to {}",
            component.protocol_system, token_in.symbol, token_out.symbol
        );

        // Get max input/output limits
        let (max_input, max_output) = match state
            .get_limits(token_in.address.clone(), token_out.address.clone())
            .into_diagnostic()
            .wrap_err(format!(
                "Error getting limits for token_in: {}, and token_out: {}",
                token_in.symbol, token_out.symbol
            )) {
            Ok(limits) => {
                metrics::record_get_limits_success(&component.protocol_system);
                if let Some(stats) = statistics.as_ref() {
                    let mut stats = stats.write().expect(
                        "Failed to get write lock for statistics (record get_limits success)",
                    );
                    stats.record_get_limits(&component.protocol_system, true);
                }
                limits
            }
            Err(e) => {
                error!(
                    event_type = "get_limits_failure",
                    token_in = %token_in.address,
                    token_out = %token_out.address,
                    error = %format_error_chain(&e),
                    "Get limits operation failed: {}", format_error_chain(&e)
                );
                debug!(
                    event_type = "get_limits_failure",
                    state = ?state,
                    "Get limits operation failed: {}", format_error_chain(&e)
                );
                metrics::record_get_limits_failure(&component.protocol_system);
                if let Some(stats) = statistics.as_ref() {
                    let mut stats = stats.write().expect(
                        "Failed to get write lock for statistics (record get_limits failure)",
                    );
                    stats.record_get_limits(&component.protocol_system, false);
                }
                continue;
            }
        };
        debug!(
            "Retrieved limits: max input {max_input} {}; max output {max_output} {}",
            token_in.symbol, token_out.symbol
        );

        if let Some(package) = package {
            match unprobeable(chain, &component.protocol_system) {
                Some(reason) => {
                    limit_probes::not_probed(strict, &component, token_in, token_out, reason)
                }
                None => {
                    let target = limit_probes::Target {
                        chain,
                        component: &component,
                        state: state.as_ref(),
                        token_in,
                        token_out,
                        max_input: &max_input,
                        max_output: &max_output,
                        simulation_id: format!("{simulation_id}-{i}"),
                    };
                    for (id, input, probe) in
                        limit_probes::probe_direction(strict, package, &target)
                    {
                        execution_infos.insert(id.clone(), input);
                        probes.insert(id, probe);
                    }
                }
            }
        }

        // Cap the limit to a realistic input value (~10k USD) using the weekly token prices.
        // Tick-based protocols (Uniswap V3/V4) report near-infinite limits; tokens missing
        // from the price snapshot are left to the 96-bit safety bound below.
        let mut amount_in = cap_amount_to_eth_value(
            max_input,
            &token_in.address,
            &token_prices,
            MAX_INPUT_VALUE_ETH,
        );
        if amount_in.is_zero() {
            debug!("Calculated amount_in is zero, skipping...");
            continue;
        }
        // Hashflow rejects quote requests below the first level's quantity.
        if let Some(min_amount_in) = hashflow_min_amount_in(state.as_ref(), token_in, token_out) {
            amount_in = amount_in.max(min_amount_in);
        }

        // Safety bound for tokens missing from the price snapshot, whose limit is left uncapped:
        // avoids the "amount exceeds 96 bits" error seen on Uniswap V3/V4 with very high limits.
        let max_96_bit = BigUint::from(2u128.pow(96) - 1);
        amount_in = amount_in.min(max_96_bit);

        // Get expected amount out using tycho-simulation and measure duration
        let start_time = std::time::Instant::now();
        let amount_out_result = match state
            .get_amount_out(amount_in.clone(), token_in, token_out)
            .into_diagnostic()
            .wrap_err(format!(
                "Error calculating amount out with input of {amount_in} {}.",
                token_in.symbol,
            )) {
            Ok(res) => {
                metrics::record_get_amount_out_success(&component.protocol_system);
                if let Some(stats) = statistics.as_ref() {
                    let mut stats = stats.write().expect(
                        "Failed to get write lock for statistics (record get_amount_out success)",
                    );
                    stats.record_get_amount_out(&component.protocol_system, true);
                }
                res
            }
            Err(e) => {
                error!(
                    event_type = "get_amount_out_failure",
                    token_in = %token_in.address,
                    token_out = %token_out.address,
                    amount_in = %amount_in,
                    error = %format_error_chain(&e),
                    "Get amount out operation failed: {}", format_error_chain(&e)
                );
                debug!(
                    event_type = "get_amount_out_failure",
                    state = ?state,
                    "Get amount out operation failed: {}", format_error_chain(&e)
                );
                metrics::record_get_amount_out_failure(&component.protocol_system);
                if let Some(stats) = statistics.as_ref() {
                    let mut stats = stats.write().expect(
                        "Failed to get write lock for statistics (record get_amount_out failure)",
                    );
                    stats.record_get_amount_out(&component.protocol_system, false);
                }
                continue;
            }
        };
        let duration_seconds = start_time.elapsed().as_secs_f64();
        let expected_amount_out = amount_out_result.amount;
        debug!(
            event_type = "get_amount_out_duration",
            token_in = %token_in.address,
            token_out = %token_out.address,
            amount_in = %amount_in,
            amount_out = %expected_amount_out,
            duration_seconds = duration_seconds,
            "Get amount out operation completed in {:.3}ms", duration_seconds * 1000.0
        );
        metrics::record_get_amount_out_duration(&component.protocol_system, duration_seconds);

        // Sometimes the expected amount out might be zero (e.g. pool is depleted in one direction).
        // Skip: passing expectedAmountOut=0 means minAmountOut=0, which makes the slippage check
        // trivial.
        if expected_amount_out == BigUint::ZERO {
            continue;
        }

        // Simulate execution amount out against the RPC
        let (solution, transaction) = match encode_swap(
            &component,
            Some(Arc::from(state.clone_box())),
            token_in,
            token_out,
            amount_in,
            chain,
            None,
            amount_out_result.gas,
            expected_amount_out.clone(),
        ) {
            Ok(res) => res,
            Err(e) => {
                warn!("{}", format_error_chain(&e));
                continue;
            }
        };
        execution_infos.insert(
            format!("{}-{:?}", simulation_id, i),
            TychoExecutionInput {
                solution,
                transaction: transaction.clone(),
                expected_amount_out,
                protocol_system: component.protocol_system.clone(),
                component_id: component.id.to_string(),
                token_in: token_in.address.to_string(),
                token_out: token_out.address.to_string(),
                estimated_gas: transaction.estimated_gas().clone(),
                account_overwrites: account_overwrites.clone(),
            },
        );
    }
    (execution_infos, probes)
}

/// Why a strict protocol's swaps cannot be probed, if they cannot: a price level venue quotes a
/// block not built yet, and a next-block protocol's quote moves with the block it executes in.
fn unprobeable(chain: Chain, protocol_system: &str) -> Option<NotRun> {
    if simulates_before_block(protocol_system) {
        Some(NotRun::BookVenue)
    } else if executes_in_next_block(chain, protocol_system) {
        Some(NotRun::NextBlock)
    } else {
        None
    }
}

/// Processes the result of a Tycho simulation execution and emits metrics.
///
/// Handles success, revert, and failure cases by logging appropriate events and recording
/// metrics. Calculates slippage for successful executions and updates counters for
/// reverts and failures.
///
/// Returns updated counters for reverts and failures.
#[tracing::instrument(
    skip_all,
    fields(
        simulation_id = %simulation_id,
        protocol = %execution_info.protocol_system,
        block_number = %block.header.number,
        component_id = %execution_info.component_id,
    )
)]
#[expect(
    clippy::too_many_arguments,
    reason = "bundles the execution outcome with the counters and statistics it updates"
)]
fn process_execution_result(
    simulation_id: &String,
    result: &TychoExecutionResult,
    execution_info: &TychoExecutionInput,
    state_str: &str,
    block: &Block,
    chain_id: String,
    n_reverts: &mut i32,
    n_failures: &mut i32,
    statistics: Option<&Arc<RwLock<TestStatistics>>>,
    router_fee: RouterFeeOnOutput,
) {
    match result {
        TychoExecutionResult::Success {
            gas_used,
            amount_out,
            state_overwrites,
            overwrite_metadata,
        } => {
            debug!(
                event_type = "simulation_execution_success",
                amount_out = amount_out.to_string(),
                gas_used = gas_used,
                "Simulation execution succeeded"
            );

            metrics::record_simulation_execution_success(&execution_info.protocol_system);

            // Remove the router fee from the expected simulated amount out. The on-chain router
            // deducts this fee from the swap output, so the simulated amount out (which is
            // fee-free) must be reduced by the same fraction before comparing against the
            // executed amount.
            let simulated_amount_out_without_fee =
                router_fee.deduct(&execution_info.expected_amount_out);

            // Slippage in percent of the fee-deducted quote: positive when the execution paid more
            // than simulated, negative when it paid less
            let slippage = if amount_out >= &simulated_amount_out_without_fee {
                let diff = amount_out - &simulated_amount_out_without_fee;
                ((diff * BigUint::from(10000u32)) / &simulated_amount_out_without_fee)
                    .to_f64()
                    .unwrap_or(0.0) /
                    100.0
            } else {
                let diff = &simulated_amount_out_without_fee - amount_out;
                -((diff * BigUint::from(10000u32)) / &simulated_amount_out_without_fee)
                    .to_f64()
                    .unwrap_or(0.0) /
                    100.0
            };

            // Generate Tenderly URL for debugging with state overrides
            let overrides = tenderly::TenderlySimParams {
                network: Some(chain_id),
                block: tenderly_block(execution_info, block),
                ..Default::default()
            };
            let tenderly_url = tenderly::build_tenderly_url(
                &overrides,
                Some(&execution_info.transaction),
                Some(block),
                Address::from_slice(&execution_info.solution.sender()[..20]),
            );

            let overwrites_string = if let Some(overwrites) = state_overwrites.as_ref() {
                tenderly::get_overwrites_string(overwrites, overwrite_metadata)
            } else {
                String::new()
            };

            if !(-0.2..=0.2).contains(&slippage) {
                error!(
                    event_type = "execution_slippage",
                    token_in = %execution_info.token_in,
                    token_out = %execution_info.token_out,
                    amount_in = %execution_info.solution.amount_in(),
                    executed_amount  = %amount_out,
                    simulated_amount = %simulated_amount_out_without_fee,
                    slippage_ratio = slippage,
                    tenderly = tenderly_url,
                    overwrites = %overwrites_string,
                    "Execution slippage: {:.2}%",
                    slippage
                );
            } else {
                // don't show the state in this case to not overwhelm the logs
                debug!(
                    event_type = "execution_slippage",
                    token_in = %execution_info.token_in,
                    token_out = %execution_info.token_out,
                    executed_amount  = %amount_out,
                    simulated_amount = %simulated_amount_out_without_fee,
                    slippage_ratio = slippage,
                    tenderly = tenderly_url,
                    overwrites = %overwrites_string,
                    "Execution slippage: {:.2}%",
                    slippage
                );
            }

            metrics::record_execution_slippage(&execution_info.protocol_system, slippage);

            let estimated_gas = execution_info.estimated_gas.clone();

            if let Some(estimated) = estimated_gas.to_f64() {
                metrics::record_gas_signed_error_ratio(
                    &execution_info.protocol_system,
                    estimated,
                    *gas_used as f64,
                );
                metrics::record_gas_signed_error_absolute(
                    &execution_info.protocol_system,
                    estimated,
                    *gas_used as f64,
                );
            }

            // Record slippage in statistics
            if let Some(stats) = statistics {
                let mut stats = stats
                    .write()
                    .expect("Failed to get write lock for statistics (record slippage)");
                stats.record_execution_slippage(&execution_info.protocol_system, slippage);
            }
        }
        TychoExecutionResult::Revert { reason, state_overwrites, overwrite_metadata } => {
            *n_reverts += 1;
            let error_msg = reason.to_string();

            // Extract revert reason from error message
            // Error format is typically "Transaction reverted: <reason>"
            let revert_reason =
                if let Some(reason) = error_msg.strip_prefix("Transaction reverted: ") {
                    reason
                } else {
                    &error_msg
                };

            // Extract error name (first word or function signature)
            let error_name = extract_error_name(revert_reason);

            // Generate Tenderly URL for debugging without state overrides
            let overrides = tenderly::TenderlySimParams {
                network: Some(chain_id),
                block: tenderly_block(execution_info, block),
                ..Default::default()
            };
            let tenderly_url = tenderly::build_tenderly_url(
                &overrides,
                Some(&execution_info.transaction),
                Some(block),
                Address::from_slice(&execution_info.solution.sender()[..20]),
            );

            let overwrites_string = if let Some(overwrites) = state_overwrites.as_ref() {
                tenderly::get_overwrites_string(overwrites, overwrite_metadata)
            } else {
                String::new()
            };
            let error_category = categorize_error(revert_reason).label();
            error!(
                event_type = "simulation_execution_revert",
                error_message = %revert_reason,
                error_name = %error_name,
                error_category = %error_category,
                amount_in =%execution_info.solution.amount_in(),
                token_in = %execution_info.token_in,
                token_out = %execution_info.token_out,
                tenderly_url = %tenderly_url,
                overwrites = %overwrites_string,
                "Failed to simulate swap: {error_msg}"
            );
            debug!(event_type = "simulation_execution_revert",
                state = ?state_str,
                "State of failed swap: {error_msg}");
            metrics::record_simulation_execution_revert(
                &execution_info.protocol_system,
                error_category,
            );
        }
        TychoExecutionResult::Failed { error_msg } => {
            *n_failures += 1;

            let error_category = categorize_error(error_msg).label();
            error!(
                event_type = "simulation_execution_failure",
                error_message = %error_msg,
                error_category = %error_category,
                amount_in =%execution_info.solution.amount_in(),
                token_in = %execution_info.token_in,
                token_out = %execution_info.token_out,
                "Failed to simulate swap: {error_msg}"
            );
            metrics::record_simulation_execution_failure(
                &execution_info.protocol_system,
                error_category,
            );
        }
    }
}

/// Whether the run has processed `--max-blocks` blocks. Always false when no cap is set or
/// statistics are disabled.
fn reached_max_blocks(max_blocks: u64, statistics: Option<&Arc<RwLock<TestStatistics>>>) -> bool {
    if max_blocks == 0 {
        return false;
    }
    let Some(stats) = statistics else {
        return false;
    };
    let stats = stats
        .read()
        .expect("Failed to get read lock for statistics (max-block check)");
    stats.blocks_processed >= max_blocks
}

/// True when a sampled update's target block should be fetched by number rather than polled for.
///
/// A flashblock's pending state cannot be fetched by number after the fact, so under
/// `--partial-blocks` sampling only gates which updates are tested.
fn should_fetch_block_by_number(interval: u64, partial_blocks: bool) -> bool {
    interval > 1 && !partial_blocks
}

/// Selector of the priority-update-registry's `StaleUpdate()` error, the freshness guard of the
/// registry-priced pAMMs (FermiSwap, Kipseli, Bebop, TaurusFi).
const STALE_UPDATE_SELECTOR: &str = "666a2814";

/// Selector of `FeedStalled()`, the equivalent freshness guard of the Metric pAMM's own price
/// feed.
const FEED_STALLED_SELECTOR: &str = "9a0423af";

/// Venue-specific freshness errors, by the venue that raises each: its name and its selector.
const VENUE_FRESHNESS_ERRORS: &[(&str, &str, &str)] = &[
    // Stelaxis's oracle reverts `StaleBook()` when the registry reverts `StaleUpdate()`.
    ("stelaxis", "StaleBook", "9c3d724b"),
    // Jolt reverts `Inactive()` when its `isActive` check finds the registry's lane stale.
    ("jolt", "Inactive", "2e8acb0d"),
    // Wilbrr reverts `InactivePair(address,address)` in any block its executor has not posted
    // the pair's levels in: each update records its block number and `isActive` holds for that
    // block only.
    ("wilbrr", "InactivePair", "b830c139"),
];

/// The bare venue name of a pAMM component, or `None` for any other protocol system.
fn pamm_venue(protocol_system: &str) -> Option<&str> {
    protocol_system.strip_prefix(PRICE_LEVEL_STREAM_PREFIX)
}

/// Whether a swap of `protocol_system` is simulated before the block it is tested at, on the
/// block's parent: true for a price level stream venue, whose quote prices a block not built yet.
fn simulates_before_block(protocol_system: &str) -> bool {
    pamm_venue(protocol_system).is_some()
}

/// Protocol systems whose quotes move with the block they execute in and that the decoder prices
/// for the block after the update's, via `ProtocolSim::apply_block`. The v4 families whose pools
/// can carry VM hooks stay out although the `pancakeswap_clalpha` hook implements it: their pools
/// with VM hooks are priced on the update's block. `dollarstore` stays out although its
/// `apply_block` moves the feed staleness clock: a next-block protocol's swaps are not probed
/// (`unprobeable`), and its limits are strict. Out of the list, the simulation can refuse a feed
/// within about one block of `max_staleness` that execution still accepts, which skips a swap but
/// never fails one.
const NEXT_BLOCK_PROTOCOLS: [&str; 6] =
    ["aerodrome_slipstreams", "biconomy", "erc4626", "etherfi", "lido_v4", "lunarbase"];

/// Protocol systems that execute in the next block on one chain only. A protocol whose state
/// implements `apply_block` on every chain, and whose pools carry no VM hooks, belongs in
/// `NEXT_BLOCK_PROTOCOLS`. `uniswap_v4_hooks` on Elysium is in, which holds while two facts of
/// `tycho-simulation` do: Elysium is not in its `GENERIC_VM_HOOK_CHAINS`, and the hooks there are
/// the native handlers registered for Elysium in `hook_handler_creator.rs`, whose quotes depend on
/// the block timestamp. Revisit the entry when either changes.
const NEXT_BLOCK_CHAIN_PROTOCOLS: [(Chain, &str); 1] = [(Chain::Elysium, "uniswap_v4_hooks")];

/// The block a full block's update prices its next-block protocols' states for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextBlockPricing {
    /// A partial block's update, a book update not priced for the next block, or a price level
    /// update: no swap runs in the next block.
    NotFullBlock,
    /// The block after the update's, at this timestamp.
    At(u64),
    /// A block other than the one after the update's: no block's state matches their quotes,
    /// so their swaps are skipped.
    Unpriced,
}

/// Whether a swap of `protocol_system` from a full block's update is simulated in the next block's
/// context, the block its quote priced.
fn executes_in_next_block(chain: Chain, protocol_system: &str) -> bool {
    NEXT_BLOCK_PROTOCOLS.contains(&protocol_system) ||
        NEXT_BLOCK_CHAIN_PROTOCOLS.contains(&(chain, protocol_system))
}

/// The block a Tenderly link replays a swap of `block` in. `None` keeps the link's default, the
/// block after `block`, which matches a simulation on `block`'s own state. A swap simulated before
/// `block` replays in `block` itself, on its parent's state.
fn tenderly_block(info: &TychoExecutionInput, block: &Block) -> Option<String> {
    simulates_before_block(&info.protocol_system).then(|| block.header.number.to_string())
}

/// Counts the pAMM swaps about to be simulated without simulation overrides, per protocol system:
/// the stream attached none to their quote's state, so they run against the venue's mined state,
/// where its freshness guard may reject the quote as stale.
fn record_swaps_without_simulation_overrides(
    execution_info: &HashMap<String, TychoExecutionInput>,
) {
    for info in execution_info.values() {
        if pamm_venue(&info.protocol_system).is_some() && info.account_overwrites.is_none() {
            metrics::record_price_level_simulation_overrides_missing(&info.protocol_system);
        }
    }
}

/// The block an Efficient PropAMM book set was priced for, where its feed prices the block after
/// the node's latest under the builder's state map (Ethereum, BNB Chain): its swaps are simulated
/// in that block's context, on the state after the block before it, under the state override its
/// poll took from that map. The books a poll read share it. A listing's last book, which stands
/// beside them until its maker's next update is in, names an earlier one: the newest is the set's.
/// `None` for any other book set, and for one read at the node's latest block as it stands (Base,
/// Arbitrum, Robinhood).
fn priced_block(books: &HashMap<String, Book>) -> Option<PricedBlock> {
    books
        .values()
        .filter_map(|book| state_priced_block(book.state.as_ref()))
        .max_by_key(|priced| priced.number)
        .cloned()
}

/// The block an Efficient PropAMM state was priced for (see [`priced_block`]).
fn state_priced_block(state: &dyn ProtocolSim) -> Option<&PricedBlock> {
    state
        .as_any()
        .downcast_ref::<EfficientPropState>()?
        .priced_block()
}

/// Whether a state was priced for an earlier block than its book set, `priced`: its swaps would
/// meet no maker's update in the set's.
fn is_last_book(state: &dyn ProtocolSim, priced: Option<&PricedBlock>) -> bool {
    state_priced_block(state)
        .zip(priced)
        .is_some_and(|(own, set)| own.number != set.number)
}

/// The block whose state a book update's swaps are simulated on: the latest, or for a book set
/// priced for the block after the node's latest, the block the feed read, by the hash it named
/// that block by where it did and by its number otherwise, whatever the head is by then.
fn fetched_block_id(priced: Option<&PricedBlock>) -> BlockId {
    match priced {
        Some(priced) => match priced.head_hash {
            Some(hash) => BlockId::hash(hash),
            None => BlockId::number(priced.number.saturating_sub(1)),
        },
        None => BlockId::latest(),
    }
}

/// Whether a swap of `protocol_system` is simulated in the next block's context, on the fetched
/// block's state: one from a full block's update of a protocol that executes there, and one of an
/// Efficient PropAMM book set priced for the block after the fetched one (`priced`). Every other
/// swap runs on the fetched block's own state.
fn runs_in_next_block(
    priced: bool,
    full_block_update: bool,
    chain: Chain,
    protocol_system: &str,
) -> bool {
    (full_block_update && executes_in_next_block(chain, protocol_system)) ||
        (priced && is_efficient_prop(protocol_system))
}

/// Whether `protocol_system` is the Efficient PropAMM listing doors', direct or through the
/// fallback router.
fn is_efficient_prop(protocol_system: &str) -> bool {
    [efficient_prop::PROTOCOL_SYSTEM, efficient_prop::FALLBACK_PROTOCOL_SYSTEM]
        .contains(&protocol_system)
}

/// Whether a swap of `protocol_system` has to run under a `prevRandao`: one of an Efficient
/// PropAMM book set priced under one (`priced`), as on BNB Chain, for the sub-second its quotes
/// were read at. The next-block context the harness simulates in sets a block's number and time
/// alone, so at the start of the block's second such a swap would meet another time than the
/// book's.
fn needs_prev_randao(priced: Option<&PricedBlock>, protocol_system: &str) -> bool {
    is_efficient_prop(protocol_system) && priced.is_some_and(|priced| priced.prev_randao.is_some())
}

/// The account overwrites a state's swaps are simulated with: for a price level stream state, the
/// account state Titan priced its quote on; for an Efficient PropAMM state priced for the block
/// after `block_number`, the state override of every listing its poll took there, of which its
/// doors were asked under a part (see [`priced_block`]). `None` for any other state, for a price
/// level stream state that carries no simulation overrides, and for an Efficient PropAMM state read
/// at the node's latest block.
/// Overrides that name a block other than `block_number` (or, for Efficient PropAMM, the one after
/// it), the block the swaps are simulated at, are logged at debug level.
fn simulation_overwrites(
    state: &dyn ProtocolSim,
    block_number: u64,
) -> Option<AddressHashMap<AccountOverride>> {
    if let Some(state) = state
        .as_any()
        .downcast_ref::<EfficientPropState>()
    {
        let priced = state.priced_block()?;
        if priced.number != block_number.saturating_add(1) {
            debug!(
                priced_block = priced.number,
                block_number, "An Efficient PropAMM state names a block other than the next"
            );
        }
        return Some(priced.state_override.clone());
    }
    let overrides = state
        .as_any()
        .downcast_ref::<PriceLevelStreamState>()?
        .simulation_overrides()?;
    // A freshness-guard revert of such a swap may come from the block mismatch rather than from
    // the overridden values, and `is_stale_quote` counts it as a real revert.
    if let Some(overrides_block) = overrides
        .block_number
        .filter(|overrides_block| *overrides_block != block_number)
    {
        debug!(overrides_block, block_number, "Simulation overrides name a different block");
    }
    Some(pamm_account_overwrites(overrides))
}

/// Whether a pAMM swap's revert is a stale quote: a freshness-guard revert of a swap simulated
/// without its quote's account state, which meets the venue's mined price. With the account
/// state, the same revert means the overrides did not work, so it is a real failure.
fn is_stale_quote(pamm: &str, reason: &str, simulated_with_overrides: bool) -> bool {
    !simulated_with_overrides && is_oracle_stale_revert(pamm, reason)
}

/// Returns whether a revert reason is the freshness guard of `pamm`: `StaleUpdate()` for every
/// pAMM, `FeedStalled()` for Metric, and the venue's own freshness error (see
/// [`VENUE_FRESHNESS_ERRORS`]).
///
/// Selectors are matched without a `0x` prefix, because a wrapped error carries the inner
/// selector as ABI-encoded bytes.
fn is_oracle_stale_revert(pamm: &str, reason: &str) -> bool {
    if reason.contains("StaleUpdate") || reason.contains(STALE_UPDATE_SELECTOR) {
        return true;
    }
    if pamm == "metric" &&
        (reason.contains("FeedStalled") || reason.contains(FEED_STALLED_SELECTOR))
    {
        return true;
    }
    for (venue, name, selector) in VENUE_FRESHNESS_ERRORS {
        if pamm == *venue && (reason.contains(name) || reason.contains(selector)) {
            return true;
        }
    }
    false
}

/// Extract the error name from a revert reason string
/// Examples:
/// - "TychoRouter__NegativeSlippage(1000, 990)" -> "TychoRouter__NegativeSlippage"
/// - "arithmetic underflow or overflow" -> "arithmetic underflow or overflow"
/// - "Error(string): insufficient balance" -> "Error"
fn extract_error_name(revert_reason: &str) -> String {
    // Check if it's a function-style error (e.g., "ErrorName(...)")
    if let Some(paren_pos) = revert_reason.find('(') {
        revert_reason[..paren_pos]
            .trim()
            .to_string()
    } else if let Some(colon_pos) = revert_reason.find(':') {
        // Handle "Error: message" format
        revert_reason[..colon_pos]
            .trim()
            .to_string()
    } else {
        // Return the whole message for simple errors
        revert_reason.trim().to_string()
    }
}

fn categorize_error(error_message: &str) -> ErrorCategory {
    // We can add more categories here when we find new meaningful ones
    match error_message {
        e if e.contains("Couldn't find storage slot") => ErrorCategory::StorageSlot,
        // OpenZeppelin's `Pausable`: the router is paused, and reverts every swap before it
        // reaches an executor.
        e if e.contains("EnforcedPause()") => ErrorCategory::RouterPaused,
        e if e.contains("TychoRouter__NegativeSlippage") => ErrorCategory::NegativeSlippage,
        e if e.contains("0xf7bf5832") => ErrorCategory::FeeToken, /* Decodes to TychoRouter__AmountOutNotFullyReceived */
        e if e.contains("UniswapV2: K") => ErrorCategory::FeeToken,
        e if e.contains("Insufficient balance for amount + tax") => ErrorCategory::FeeToken,
        // A node error on one call of a batch: nothing executed.
        e if e.contains(NODE_ERROR_PREFIX) => ErrorCategory::Node,
        _ => ErrorCategory::Other,
    }
}

/// What an execution error is about, by its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorCategory {
    /// The token's balance slot was not found, so the swap could not be simulated.
    StorageSlot,
    /// The router paid less than the swap's minimum.
    NegativeSlippage,
    /// A fee-on-transfer token.
    FeeToken,
    /// The node failed the call.
    Node,
    /// The router is paused, so the swap never reached the venue.
    RouterPaused,
    Other,
}

impl ErrorCategory {
    /// The metric's and the log's label.
    fn label(self) -> &'static str {
        match self {
            ErrorCategory::StorageSlot => "Storage slot not found",
            ErrorCategory::NegativeSlippage => "TychoRouter__NegativeSlippage",
            ErrorCategory::FeeToken => "Fee token",
            ErrorCategory::Node => "Node error",
            ErrorCategory::RouterPaused => "Router paused",
            ErrorCategory::Other => "other",
        }
    }
}

/// Generate a unique simulation ID based on protocol system and state ID
fn generate_simulation_id(protocol_system: &str, state_id: &str) -> String {
    let random_number: u32 = rand::random_range(10000..=99999);
    let component_prefix = state_id
        .chars()
        .take(8)
        .collect::<String>();
    format!("{}_{}_{}", protocol_system, component_prefix, random_number)
}

/// Format the full error chain into a single string, without newlines
fn format_error_chain(e: &miette::Error) -> String {
    let mut chain = vec![];
    for cause in e.chain() {
        chain.push(format!("{cause}"));
    }
    chain.join(" -> ")
}

#[cfg(test)]
mod tests {
    use std::{str::FromStr, sync::Arc};

    use alloy::{
        primitives::{Address, B256},
        rpc::types::{state::AccountOverride, BlockId},
    };
    use clap::Parser;
    use rstest::rstest;
    use tycho_common::{models::token::Token, Bytes};
    use tycho_simulation::{
        book::Book,
        pamm::protocols::efficient_prop::{EfficientPropState, PricedBlock},
        protocol::models::ProtocolComponent,
        tycho_common::models::Chain,
    };

    use super::{
        book_swap_directions, categorize_error, executes_in_next_block, fetched_block_id,
        is_last_book, is_oracle_stale_revert, is_stale_quote, needs_prev_randao, pamm_venue,
        runs_in_next_block, sample_swap_directions, should_fetch_block_by_number,
        simulation_overwrites, Cli, ErrorCategory, PammVenue, TychoState,
    };

    #[test]
    fn a_node_error_on_one_call_is_its_own_category() {
        assert_eq!(categorize_error("Transaction failed: rate limited"), ErrorCategory::Node);
        assert_eq!(
            categorize_error("Couldn't find storage slot for token"),
            ErrorCategory::StorageSlot
        );
        assert_eq!(categorize_error("EnforcedPause()"), ErrorCategory::RouterPaused);
        assert_eq!(categorize_error("something else"), ErrorCategory::Other);
    }

    #[rstest]
    #[case::direct("pricelevelstream:fermiswap", Some("fermiswap"))]
    #[case::auto_detected(
        "pricelevelstream:0xf6d5b2fefec7b420d9990b95790adfd3d4c4f977",
        Some("0xf6d5b2fefec7b420d9990b95790adfd3d4c4f977")
    )]
    #[case::indexed_pamm("vm:fermiswap", None)]
    #[case::other_protocol("uniswap_v3", None)]
    fn the_venue_is_read_from_price_level_components(
        #[case] protocol_system: &str,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(pamm_venue(protocol_system), expected);
    }

    #[rstest]
    #[case::aerodrome_slipstreams(Chain::Ethereum, "aerodrome_slipstreams", true)]
    #[case::biconomy(Chain::Ethereum, "biconomy", true)]
    #[case::dollarstore(Chain::Ethereum, "dollarstore", false)]
    #[case::erc4626(Chain::Ethereum, "erc4626", true)]
    #[case::etherfi(Chain::Ethereum, "etherfi", true)]
    #[case::lido_v4(Chain::Ethereum, "lido_v4", true)]
    #[case::lunarbase(Chain::Ethereum, "lunarbase", true)]
    #[case::uniswap_v4_hooks_on_elysium(Chain::Elysium, "uniswap_v4_hooks", true)]
    #[case::uniswap_v4_hooks_on_ethereum(Chain::Ethereum, "uniswap_v4_hooks", false)]
    #[case::uniswap_v4_hooks_on_robinhood(Chain::Robinhood, "uniswap_v4_hooks", false)]
    #[case::uniswap_v4_on_elysium(Chain::Elysium, "uniswap_v4", false)]
    #[case::uniswap_v4(Chain::Ethereum, "uniswap_v4", false)]
    #[case::unlisted_native(Chain::Ethereum, "uniswap_v3", false)]
    #[case::vm(Chain::Ethereum, "vm:curve", false)]
    fn only_listed_protocols_execute_in_the_next_block(
        #[case] chain: Chain,
        #[case] protocol_system: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(executes_in_next_block(chain, protocol_system), expected);
    }

    /// A book set priced for the block after the node's latest, as the feed read it.
    fn priced_block(head_hash: Option<B256>) -> PricedBlock {
        PricedBlock {
            number: 101,
            timestamp: 1_212,
            head_hash,
            prev_randao: None,
            state_override: Default::default(),
        }
    }

    /// The newest block an Efficient PropAMM state was priced for is its book set's, and the state
    /// override its doors were asked under is what its swaps run under. A listing's last book,
    /// priced for the block before, stands beside them and isn't simulated.
    #[test]
    fn a_priced_state_names_its_book_sets_block_and_its_swaps_overwrites() {
        let account = AccountOverride { nonce: Some(2), ..Default::default() };
        let priced = PricedBlock {
            state_override: [(Address::repeat_byte(0xab), account)]
                .into_iter()
                .collect(),
            ..priced_block(None)
        };
        let token = Token::new(&Bytes::zero(20), "WETH", 18, 0, &[], Chain::Ethereum, 100);
        let state: EfficientPropState = serde_json::from_value(serde_json::json!({
            "base_token": token,
            "quote_token": token,
            "door": Bytes::zero(20),
            "bid": [],
            "ask": [],
            "direct_gas": 110_000,
            "own_route_gas": 255_000,
            "route_gas": 540_000,
            "bid_until": null,
            "ask_until": null,
            "priced_block": priced,
        }))
        .unwrap();

        let last = PricedBlock { number: priced.number - 1, ..priced_block(None) };
        let mut last_state = serde_json::to_value(&state).unwrap();
        last_state["priced_block"] = serde_json::to_value(&last).unwrap();
        let last_state: EfficientPropState = serde_json::from_value(last_state).unwrap();

        let overwrites = simulation_overwrites(&state, priced.number - 1);
        assert_eq!(overwrites.as_ref(), Some(&priced.state_override));
        for (own, alone) in [(&state, &priced), (&last_state, &last)] {
            assert!(!is_last_book(own, Some(alone)));
            assert!(!is_last_book(own, None));
        }
        assert!(is_last_book(&last_state, Some(&priced)));

        let book = |state: EfficientPropState| Book {
            component: ProtocolComponent::from_with_tokens(Default::default(), vec![]),
            state: Arc::new(state),
            updated_at: None,
        };
        let books = (0..8)
            .map(|i| (format!("last-{i}"), book(last_state.clone())))
            .chain([("door".to_string(), book(state))])
            .collect();
        assert_eq!(super::priced_block(&books), Some(priced));
    }

    /// A swap of a book priced under a `prevRandao` needs one, and no other swap does.
    #[rstest]
    #[case::priced_under_one(true, Some(B256::ZERO), "pamm:efficient_prop", true)]
    #[case::priced_under_none(true, None, "pamm:efficient_prop", false)]
    #[case::not_priced(false, None, "pamm:efficient_prop", false)]
    #[case::of_another_system(true, Some(B256::ZERO), "lido_v4", false)]
    fn a_swap_needs_the_prev_randao_its_book_was_priced_under(
        #[case] priced: bool,
        #[case] prev_randao: Option<B256>,
        #[case] protocol_system: &str,
        #[case] expected: bool,
    ) {
        let priced = priced.then(|| PricedBlock { prev_randao, ..priced_block(None) });

        assert_eq!(needs_prev_randao(priced.as_ref(), protocol_system), expected);
    }

    /// A book update's swaps run on the state after the block the feed read, fetched by the hash
    /// the feed named it by, else by its number (the one before the priced block's); any other
    /// book update on the latest block.
    #[rstest]
    #[case::by_hash(true, Some(B256::repeat_byte(0xb1)), BlockId::hash(B256::repeat_byte(0xb1)))]
    #[case::by_number(true, None, BlockId::number(100))]
    #[case::not_priced(false, None, BlockId::latest())]
    fn a_priced_book_set_is_simulated_on_the_block_the_feed_read(
        #[case] priced: bool,
        #[case] head_hash: Option<B256>,
        #[case] expected: BlockId,
    ) {
        let priced = priced.then(|| priced_block(head_hash));

        assert_eq!(fetched_block_id(priced.as_ref()), expected);
    }

    /// A swap runs in the next block's context where its protocol executes there on a full
    /// block's update, or it is an Efficient PropAMM swap of a priced book set; an Efficient
    /// PropAMM swap of a book set not priced for the next block stays on the fetched block's own
    /// state.
    #[rstest]
    #[case::priced_direct(true, false, "pamm:efficient_prop", true)]
    #[case::priced_through_the_fallback_router(true, false, "fallback:pamm:efficient_prop", true)]
    #[case::not_priced(false, false, "pamm:efficient_prop", false)]
    #[case::full_block_listed(false, true, "lido_v4", true)]
    #[case::full_block_unlisted(false, true, "uniswap_v3", false)]
    #[case::partial_block_listed(false, false, "lido_v4", false)]
    fn a_swap_runs_in_the_next_block_where_it_was_priced_for_it(
        #[case] priced: bool,
        #[case] full_block_update: bool,
        #[case] protocol_system: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(
            runs_in_next_block(priced, full_block_update, Chain::Ethereum, protocol_system),
            expected
        );
    }

    /// Both of the Efficient PropAMM's systems run in their book's priced block, and no other.
    #[rstest]
    #[case::direct("pamm:efficient_prop", true)]
    #[case::through_the_fallback_router("fallback:pamm:efficient_prop", true)]
    fn efficient_prop_systems_are_both_of_its_own(
        #[case] protocol_system: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(super::is_efficient_prop(protocol_system), expected);
    }

    /// The `uniswap_v4_hooks` entries of `NEXT_BLOCK_CHAIN_PROTOCOLS` hold only while their chain
    /// prices hook pools with native handlers alone: a chain the generic VM hook handler serves
    /// prices its VM hook pools on the update's block.
    #[test]
    fn next_block_hook_chains_have_no_generic_vm_hooks() {
        use tycho_simulation::evm::protocol::uniswap_v4::hooks::hook_handler_creator::GENERIC_VM_HOOK_CHAINS;
        for (chain, protocol_system) in super::NEXT_BLOCK_CHAIN_PROTOCOLS {
            assert!(
                protocol_system != "uniswap_v4_hooks" || !GENERIC_VM_HOOK_CHAINS.contains(&chain),
                "{chain} serves generic VM hooks, so its uniswap_v4_hooks pools are not all \
                 priced for the next block"
            );
        }
    }

    #[rstest]
    #[case::stale_update_name("fermiswap", "execution reverted: StaleUpdate()")]
    #[case::stale_update_bare_selector("kipseli", "execution reverted: 0x666a2814")]
    // Metric's FeedStalled() reaches the router wrapped in an outer error whose decoded reason
    // carries the inner selector only as ABI-encoded bytes, without a `0x` prefix (realistic
    // shape captured from a live run log).
    #[case::feed_stalled_inside_wrapped_error(
        "metric",
        "WrappedError(0xc0b06c4adfabb5be10ddb1dcd1c80caa6742f7bc, \
         0xc1701b6700000000000000000000000000000000000000000000000000000000, \
         0x9a0423af00000000000000000000000000000000000000000000000000000000, 0x)"
    )]
    #[case::feed_stalled_name("metric", "execution reverted: FeedStalled()")]
    #[case::stale_book_bare_selector("stelaxis", "execution reverted: 0x9c3d724b")]
    #[case::stale_book_name("stelaxis", "execution reverted: StaleBook()")]
    #[case::inactive_bare_selector("jolt", "execution reverted: 0x2e8acb0d")]
    #[case::inactive_pair_bare_selector("wilbrr", "execution reverted: 0xb830c139")]
    #[case::inactive_pair_name(
        "wilbrr",
        "execution reverted: InactivePair(0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48, \
         0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2)"
    )]
    fn stale_guard_reverts_are_expected(#[case] pamm: &str, #[case] reason: &str) {
        assert!(is_oracle_stale_revert(pamm, reason));
    }

    #[rstest]
    #[case::negative_slippage("metric", "TychoRouter__NegativeSlippage(1000, 990)")]
    #[case::plain_revert("fermiswap", "execution reverted")]
    #[case::arithmetic("fermiswap", "arithmetic underflow or overflow")]
    #[case::feed_stalled_on_non_metric_pamm("fermiswap", "execution reverted: FeedStalled()")]
    #[case::stale_book_on_another_pamm("goliath", "execution reverted: 0x9c3d724b")]
    #[case::inactive_on_another_pamm("stelaxis", "execution reverted: Inactive()")]
    #[case::inactive_pair_on_another_pamm("jolt", "0xb830c139")]
    fn other_reverts_stay_real_failures(#[case] pamm: &str, #[case] reason: &str) {
        assert!(!is_oracle_stale_revert(pamm, reason));
    }

    /// A freshness-guard revert is a stale quote only when the swap ran without its quote's
    /// account state; with it, the overrides did not work.
    #[rstest]
    #[case::without_overrides(false, true)]
    #[case::with_overrides(true, false)]
    fn a_stale_guard_revert_is_a_stale_quote_only_without_overrides(
        #[case] simulated_with_overrides: bool,
        #[case] stale_quote: bool,
    ) {
        let reason = "execution reverted: StaleUpdate()";

        let is_stale = is_stale_quote("fermiswap", reason, simulated_with_overrides);

        assert_eq!(is_stale, stale_quote);
    }

    #[test]
    fn update_sequence_starts_at_one_and_increments() {
        let mut state = TychoState::default();
        assert_eq!(state.next_update_seq(), 1);
        assert_eq!(state.next_update_seq(), 2);
    }

    #[test]
    fn sampled_with_partial_blocks_polls_instead_of_fetching_by_number() {
        assert!(!should_fetch_block_by_number(10, true));
    }

    #[test]
    fn every_n_updates_accepts_partial_blocks() {
        Cli::try_parse_from([
            "tycho-integration-test",
            "--tycho-url",
            "localhost:4242",
            "--rpc-url",
            "http://localhost:8545",
            "--partial-blocks",
            "--test-every-n-updates",
            "10",
        ])
        .expect("--test-every-n-updates must be accepted alongside --partial-blocks");
    }

    #[test]
    fn every_n_blocks_alias_sets_test_every_n_updates() {
        let cli = Cli::try_parse_from([
            "tycho-integration-test",
            "--tycho-url",
            "localhost:4242",
            "--rpc-url",
            "http://localhost:8545",
            "--test-every-n-blocks",
            "10",
        ])
        .expect("--test-every-n-blocks must stay accepted as an alias");
        assert_eq!(cli.test_every_n_updates, 10);
    }

    #[test]
    fn protocol_tvl_thresholds_parses_comma_separated_pairs() {
        let cli = Cli::try_parse_from([
            "tycho-integration-test",
            "--tycho-url",
            "localhost:4242",
            "--rpc-url",
            "http://localhost:8545",
            "--protocol-tvl-thresholds",
            "lunarbase=10,pancakeswap_infinity_cl=3",
        ])
        .expect("comma-separated protocol=threshold pairs must be accepted");

        let parsed: Vec<(&str, f64)> = cli
            .protocol_tvl_thresholds
            .iter()
            .map(|t| (t.protocol.as_str(), t.threshold))
            .collect();
        assert_eq!(parsed, [("lunarbase", 10.0), ("pancakeswap_infinity_cl", 3.0)]);
    }

    fn parse(extra: &[&str]) -> Result<Cli, clap::Error> {
        let mut args = vec![
            "tycho-integration-test",
            "--tycho-url",
            "localhost:4242",
            "--rpc-url",
            "http://localhost:8545",
        ];
        args.extend_from_slice(extra);
        Cli::try_parse_from(args)
    }

    #[test]
    fn pamm_defaults_to_none() {
        assert_eq!(parse(&[]).unwrap().pamm, None);
    }

    #[test]
    fn pamm_parses_comma_separated_venues() {
        let cli = parse(&["--pamm", "metric,metric"]).unwrap();
        assert_eq!(cli.pamm, Some(vec![PammVenue::Metric, PammVenue::Metric]));
    }

    #[test]
    fn pamm_rejects_an_unknown_venue() {
        let error = parse(&["--pamm", "metric,unknown"])
            .err()
            .unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidValue);
    }

    #[test]
    fn pamm_conflicts_with_disable_pamm() {
        let error = parse(&["--pamm", "metric", "--disable-pamm"])
            .err()
            .unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn protocol_tvl_thresholds_defaults_to_none() {
        let cli = Cli::try_parse_from([
            "tycho-integration-test",
            "--tycho-url",
            "localhost:4242",
            "--rpc-url",
            "http://localhost:8545",
        ])
        .unwrap();

        assert!(cli.protocol_tvl_thresholds.is_empty());
    }

    #[test]
    fn protocol_tvl_thresholds_rejects_malformed_pair() {
        let result = Cli::try_parse_from([
            "tycho-integration-test",
            "--tycho-url",
            "localhost:4242",
            "--rpc-url",
            "http://localhost:8545",
            "--protocol-tvl-thresholds",
            "lunarbase=10,pancakeswap_infinity_cl",
        ]);

        assert!(result.is_err());
    }

    /// An all-pairs component says which pairs it prices; the run reads them rather than
    /// pairing up its token list.
    #[test]
    fn the_advertised_directions_name_the_components_tokens() {
        let weth = Bytes::from_str("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").unwrap();
        let usdc = Bytes::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap();
        let token = |address: &Bytes, symbol: &str| {
            Token::new(address, symbol, 18, 0, &[], Chain::Ethereum, 100)
        };
        let tokens = vec![token(&weth, "WETH"), token(&usdc, "USDC")];
        let attribute: Bytes = [weth.to_vec(), usdc.to_vec(), usdc.to_vec(), weth.to_vec()]
            .concat()
            .into();

        let directions = book_swap_directions(&attribute, &tokens).unwrap();

        assert_eq!(
            directions
                .iter()
                .map(|(token_in, token_out)| (token_in.symbol.as_str(), token_out.symbol.as_str()))
                .collect::<Vec<_>>(),
            vec![("WETH", "USDC"), ("USDC", "WETH")]
        );
        assert_eq!(sample_swap_directions(directions, 1).len(), 1);

        let unknown: Bytes = [weth.to_vec(), vec![0x11; 20]]
            .concat()
            .into();
        assert!(book_swap_directions(&unknown, &tokens).is_err());
    }
}
