#![doc = include_str!("../README.md")]

#[cfg(feature = "jemalloc")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

// TODO: We need to use `use pretty_assertions::{assert_eq, assert_ne}` per test module.
#[cfg(test)]
#[macro_use]
extern crate pretty_assertions;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env,
    fs::File,
    io::Read,
    slice,
    str::FromStr,
    sync::{mpsc, Arc, RwLock},
    time::{Duration, Instant},
};

use actix_web::{dev::ServerHandle, web, App, HttpResponse, HttpServer, Responder};
use anyhow::anyhow;
use chrono::{NaiveDateTime, Utc};
use clap::Parser;
use futures03::future::{join_all, select_all};
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use pyroscope::{
    backend::{pprof_backend, BackendConfig, PprofConfig},
    pyroscope::{PyroscopeAgentBuilder, PyroscopeAgentRunning},
    PyroscopeAgent,
};
use serde::Deserialize;
use tokio::{
    runtime::Handle,
    signal::unix::{signal, SignalKind},
    sync::{oneshot, watch},
    task::JoinHandle,
};
use tracing::{debug, error, info, instrument, warn};
use tracing_subscriber::EnvFilter;
use tycho_common::{
    models::{
        blockchain::{Block, Transaction},
        chain_config::{init_chain_registry, ChainConfigRegistry},
        contract::AccountDelta,
        Chain, ImplementationType, ProtocolSystem,
    },
    storage::{
        ChainGateway, ComponentPauseGateway, ContractStateGateway, ExtractorCursor,
        StateSnapshotGateway,
    },
    traits::{AccountExtractor, StorageSnapshotRequest},
    Bytes,
};
use tycho_ethereum::{
    rpc::EthereumRpcClient,
    services::{
        account_extractor::EVMAccountExtractor, token_pre_processor::EthereumTokenPreProcessor,
    },
};
use tycho_indexer::{
    cli::{
        AnalyzeTokenArgs, Cli, Command, GlobalArgs, IndexArgs, RpcServerArgs, RunSpkgArgs,
        SubstreamsArgs,
    },
    extractor::{
        factory::{earlier_blocks_in_second, load_labelled_spkg, ExtractorFactory},
        pause::{PauseRefresher, PauseRegistry, PauseWatch},
        protocol_cache::ProtocolMemoryCache,
        protocol_extractor::ResumeFrom,
        runner::ExtractorHandle,
        supervisor::{
            DCIType, ExtractorConfig, ExtractorSupervisor, InitializedAccount, ProtocolTypeConfig,
        },
        token_analysis_cron::analyze_tokens,
        writer_status::{Role, WriterStatus},
        ExtractionError,
    },
    leadership,
    services::{
        CacheCatchUp, EntityCache, EntityCacheMode, EntityCacheSetup, PlansConfig, ServicesBuilder,
        WindowConfig,
    },
    substreams::SubstreamsAuth,
};
use tycho_storage::postgres::{
    builder::GatewayBuilder, cache::CachedGateway, EnsuredInstance, InstanceId, InstancePlan,
};

mod ot;

/// Buffer size of the per-extractor channel feeding `PendingDeltas`. Sized above the
/// subscriber channels created by `ExtractorHandle::subscribe` since a single consumer
/// drains the channels of all extractors.
const PENDING_DELTAS_CHANNEL_SIZE: usize = 256;

#[derive(Debug, Deserialize)]
struct ExtractorConfigs {
    extractors: std::collections::HashMap<String, ExtractorConfig>,
}

impl ExtractorConfigs {
    /// The protocol system of every extractor. Components carry their extractor's name as protocol
    /// system, so these are the names, not the keys of the config.
    ///
    /// Fails when two extractors have one name: they would run one instance, or compete for which
    /// version of the protocol is active.
    fn protocol_systems(&self) -> Result<Vec<String>, ExtractionError> {
        let mut names = HashSet::with_capacity(self.extractors.len());
        for config in self.extractors.values() {
            if !names.insert(config.name.clone()) {
                return Err(ExtractionError::Setup(format!(
                    "Two extractors are named {}; a protocol runs one extractor",
                    config.name
                )));
            }
        }
        Ok(names.into_iter().collect())
    }

    fn new(extractors: std::collections::HashMap<String, ExtractorConfig>) -> Self {
        Self { extractors }
    }

    fn from_yaml(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let mut file = File::open(path)?;
        let mut contents = String::new();
        file.read_to_string(&mut contents)?;
        let config: ExtractorConfigs = serde_yaml::from_str(&contents)?;
        Ok(config)
    }
}

/// Loads custom chains from `path` (empty registry if the file is absent) and installs it as the
/// process-wide registry, so `Chain::from_str` can resolve custom chains by name.
fn init_chains(path: &str) -> Result<(), ExtractionError> {
    let registry = if std::path::Path::new(path).exists() {
        ChainConfigRegistry::from_yaml_file(path)
            .map_err(|e| ExtractionError::Setup(e.to_string()))?
    } else {
        ChainConfigRegistry::empty()
    };
    // The rejected registry is the `Err` payload; it carries no failure cause beyond "already set".
    if init_chain_registry(registry).is_err() {
        return Err(ExtractionError::Setup("chain config registry already initialised".to_string()));
    }
    Ok(())
}

type ExtractionTasks = Vec<JoinHandle<Result<(), ExtractionError>>>;
// TODO: introduce an error type for it
type ServerTasks = Vec<JoinHandle<Result<(), ExtractionError>>>;

fn main() -> Result<(), anyhow::Error> {
    let cli: Cli = Cli::parse();
    let global_args = cli.args();
    match cli.subcommand() {
        Command::Index(indexer_args) => {
            run_indexer(&global_args, &indexer_args).map_err(|e| anyhow!(e))?;
        }
        Command::Run(run_args) => {
            run_spkg(&global_args, run_args).map_err(|e| anyhow!(e))?;
        }
        Command::AnalyzeTokens(analyze_args) => {
            run_analyze_tokens(&global_args, analyze_args).map_err(|e| anyhow!(e))?;
        }
        Command::Rpc(rpc_args) => {
            run_rpc(&global_args, &rpc_args).map_err(|e| anyhow!(e))?;
        }
    };
    Ok(())
}

fn create_tracing_subscriber() {
    // Set up the subscriber
    let console_flag = std::env::var("ENABLE_CONSOLE").unwrap_or_else(|_| "false".to_string());
    if console_flag == "true" {
        console_subscriber::init();
    } else {
        // OTLP endpoint is set, construct OTLP pipeline
        if let Ok(otlp_exporter_endpoint) = std::env::var("OTLP_EXPORTER_ENDPOINT") {
            let config = ot::TracingConfig { otlp_exporter_endpoint };
            ot::init_tracing(config).unwrap();
        } else {
            warn!("OTLP_EXPORTER_ENDPOINT not set defaulting to stdout subscriber!");
            let format = tracing_subscriber::fmt::format()
                .with_level(true)
                .with_target(false)
                .compact();
            tracing_subscriber::fmt()
                .event_format(format)
                .with_env_filter(EnvFilter::from_default_env())
                .init();
        }
    }
}

/// Creates and runs the Prometheus metrics exporter using Actix Web.
pub fn create_metrics_exporter() -> tokio::task::JoinHandle<()> {
    let exporter_builder = PrometheusBuilder::new();
    let handle = exporter_builder
        .install_recorder()
        .expect("Failed to install Prometheus recorder");

    tokio::spawn(async move {
        if let Err(e) = HttpServer::new(move || {
            App::new().route(
                "/metrics",
                web::get().to({
                    let handle = handle.clone();
                    move || metrics_handler(handle.clone())
                }),
            )
        })
        .bind(("0.0.0.0", 9898))
        .expect("Failed to bind metrics server")
        .run()
        .await
        {
            error!("Metrics server failed: {}", e);
        }
    })
}

/// Handles requests to the /metrics endpoint, rendering Prometheus metrics.
async fn metrics_handler(handle: PrometheusHandle) -> impl Responder {
    let metrics = handle.render();
    HttpResponse::Ok()
        .content_type("text/plain; version=0.0.4; charset=utf-8")
        .body(metrics)
}

/// Spawns a background task that emits jemalloc allocator stats as Prometheus gauges every 60s.
///
/// Emits `jemalloc_allocated_bytes` (live allocations) and `jemalloc_resident_bytes` (RSS as seen
/// by jemalloc).
#[cfg(feature = "jemalloc")]
fn spawn_jemalloc_stats_reporter() {
    use metrics::gauge;
    use tikv_jemalloc_ctl::{epoch, stats};

    tokio::spawn(async {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            // Advance the epoch to refresh stats.
            if epoch::advance().is_err() {
                continue;
            }
            if let Ok(allocated) = stats::allocated::read() {
                gauge!("jemalloc_allocated_bytes").set(allocated as f64);
            }
            if let Ok(resident) = stats::resident::read() {
                gauge!("jemalloc_resident_bytes").set(resident as f64);
            }
        }
    });
}

/// Logs a warning when the extraction runtime starts a task late.
///
/// The task asks to wake every 100 ms. A wake-up more than 250 ms late means that the runtime's
/// threads were busy, for example with long synchronous work inside a task. The warning carries
/// the delay as `stall_ms`. The task runs on one thread at a time, so it can miss a stall that
/// blocks only another thread.
async fn watch_extraction_runtime_stalls() {
    const PERIOD: std::time::Duration = std::time::Duration::from_millis(100);
    const MAX_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

    let mut tick = tokio::time::interval(PERIOD);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    let mut last = tokio::time::Instant::now();
    loop {
        tick.tick().await;
        // `tick` returns the planned instant, so measure the actual wake-up time.
        let now = tokio::time::Instant::now();
        let delay = now
            .duration_since(last)
            .saturating_sub(PERIOD);
        if delay > MAX_DELAY {
            warn!(stall_ms = delay.as_millis(), "Extraction runtime stalled");
        }
        last = now;
    }
}

/// Starts continuous profiling if `PYROSCOPE_SERVER_URL` is set and not empty, and returns no
/// agent otherwise. The CPU agent samples all threads `PYROSCOPE_SAMPLE_RATE` times per
/// CPU-second (default 100). When jemalloc heap profiling is active (`_RJEM_MALLOC_CONF` with
/// `prof:true,prof_active:true`), a second agent sends the jemalloc heap profile. Both push to the
/// server every 10 s, with the pod name as tag. Profiling runs until the process exits. Dropping
/// the agents does not stop it.
///
/// The application name is `PYROSCOPE_APPLICATION_NAME`, else `OTEL_SERVICE_NAME` (the service
/// name of the traces), else `tycho-indexer-<chain>` with the first chain, the one the indexer
/// uses.
///
/// # Errors
///
/// Returns an error if `PYROSCOPE_SAMPLE_RATE` is not a number from 1 to 1_000_000, or if an
/// agent fails to start.
fn start_profilers(
    chains: &[String],
) -> Result<Vec<PyroscopeAgent<PyroscopeAgentRunning>>, pyroscope::PyroscopeError> {
    let Some(url) = env::var("PYROSCOPE_SERVER_URL")
        .ok()
        .filter(|url| !url.is_empty())
    else {
        return Ok(Vec::new());
    };
    let application = env::var("PYROSCOPE_APPLICATION_NAME")
        .or_else(|_| env::var("OTEL_SERVICE_NAME"))
        .unwrap_or_else(|_| match chains.first() {
            Some(chain) => format!("tycho-indexer-{chain}"),
            None => "tycho-indexer".to_string(),
        });
    // The pprof timer fires every 1_000_000 / rate µs: 0 divides by zero, and above 1_000_000 the
    // interval is 0, which disarms the timer.
    let sample_rate = match env::var("PYROSCOPE_SAMPLE_RATE") {
        Ok(rate) => rate
            .parse::<u32>()
            .ok()
            .filter(|rate| (1..=1_000_000).contains(rate))
            .ok_or_else(|| {
                pyroscope::PyroscopeError::new(&format!(
                    "PYROSCOPE_SAMPLE_RATE must be a number from 1 to 1000000, got {rate:?}"
                ))
            })?,
        Err(_) => 100,
    };
    let pod = env::var("HOSTNAME").unwrap_or_default();
    let start = |backend| {
        PyroscopeAgentBuilder::new(
            &url,
            &application,
            sample_rate,
            "pyroscope-rs",
            env!("CARGO_PKG_VERSION"),
            backend,
        )
        .tags(vec![("pod", pod.as_str())])
        .build()?
        .start()
    };
    let cpu = start(pprof_backend(PprofConfig { sample_rate }, BackendConfig::default()))?;
    #[cfg(feature = "jemalloc")]
    if heap_profiling_active() {
        return Ok(vec![cpu, start(pyroscope::backend::jemalloc_backend())?]);
    }
    Ok(vec![cpu])
}

/// Whether jemalloc samples allocations, i.e. it was started with `prof:true,prof_active:true`.
#[cfg(feature = "jemalloc")]
fn heap_profiling_active() -> bool {
    jemalloc_pprof::PROF_CTL
        .as_ref()
        .is_some_and(|ctl| {
            ctl.try_lock()
                .is_ok_and(|ctl| ctl.activated())
        })
}

/// Executes all extractors configured in the extractor configuration file and starts the server.
///
/// Note: This function utilizes two distinct runtimes: one for extraction tasks and another
/// for others operations such as server and gateway.
///
/// By using separate runtimes, extraction processes in Tycho can run independently, ensuring
/// that server-related tasks do not interfere with the extraction workflow, and overall
/// system performance is maintained.
fn run_indexer(global_args: &GlobalArgs, index_args: &IndexArgs) -> Result<(), ExtractionError> {
    let extraction_threads = std::env::var("EXTRACTION_WORKER_THREADS")
        .unwrap_or_else(|_| "2".to_string())
        .parse()
        .map_err(|e| {
            ExtractionError::Setup(format!("EXTRACTION_WORKER_THREADS must be a number: {e}"))
        })?;
    let main_threads = std::env::var("MAIN_WORKER_THREADS")
        .unwrap_or_else(|_| "3".to_string())
        .parse()
        .map_err(|e| {
            ExtractionError::Setup(format!("MAIN_WORKER_THREADS must be a number: {e}"))
        })?;
    let profilers = start_profilers(&index_args.chains);
    // We spawn a dedicated runtime for extraction
    let extraction_runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(extraction_threads)
        .enable_all()
        .build()
        .map_err(|e| {
            ExtractionError::Setup(format!("Failed to build the extraction runtime: {e}"))
        })?;

    let main_runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(main_threads)
        .enable_all()
        .build()
        .map_err(|e| ExtractionError::Setup(format!("Failed to build the main runtime: {e}")))?;

    let (control_tx, control_rx) = mpsc::channel();

    let (extraction_tasks, other_tasks) = main_runtime.block_on(async {
        create_tracing_subscriber();
        let _metrics_task = create_metrics_exporter();
        #[cfg(feature = "jemalloc")]
        spawn_jemalloc_stats_reporter();
        match &profilers {
            Ok(agents) if agents.is_empty() => {}
            Ok(agents) => info!(agents = agents.len(), "Continuous profiling started"),
            Err(err) => warn!(%err, "Continuous profiling failed to start"),
        }

        info!("Starting Tycho");
        debug!("{} CPUs detected", num_cpus::get());
        // Install the custom-chain registry before parsing extractors, so an extractor's
        // `chain` field resolves against it at parse time.
        init_chains(&index_args.chain_config)?;

        let extractors_config = ExtractorConfigs::from_yaml(&index_args.extractors_config)
            .map_err(|e| ExtractionError::Setup(format!("Failed to load extractors.yaml. {e}")))?;

        let retention_horizon: NaiveDateTime = index_args
            .retention_horizon
            .parse()
            .expect("Failed to parse retention horizon");

        let chains = index_args
            .chains
            .iter()
            .map(|name| {
                Chain::from_str(name).map_err(|e| {
                    ExtractionError::Setup(format!(
                        "Unknown chain '{name}': {e}; add it to {}",
                        index_args.chain_config
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        let (extraction_tasks, other_tasks) = create_indexing_tasks(
            global_args,
            &index_args.substreams_args,
            &chains,
            retention_horizon,
            extractors_config,
            Some(extraction_runtime.handle()),
            index_args.settlement_contract,
        )
        .await?;

        Ok::<_, ExtractionError>((extraction_tasks, other_tasks))
    })?;

    extraction_runtime.spawn(watch_extraction_runtime_stalls());

    let extractor_ctrl_tx = control_tx.clone();
    extraction_runtime.spawn(async move {
        // Wait for the supervisors, shutting the whole process down as soon as one of them
        // fails. A supervisor handles ordinary extractor failures itself and only returns an
        // error in exceptional situations it cannot recover from (see
        // `ExtractorSupervisor::run`). Keeping the process up past such an error would leave
        // the extractor permanently dead while its stale pending deltas keep being served
        // over RPC; a process restart rebuilds everything from a clean slate instead. A
        // future improvement could accept a supervisor error and handle it in place.
        let mut supervisors = extraction_tasks;
        let mut res: Result<(), ExtractionError> = Ok(());
        while !supervisors.is_empty() {
            let (result, _, remaining) = select_all(supervisors).await;
            supervisors = remaining;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    error!(error = %err, "Supervisor exited with error, shutting down");
                    res = Err(err);
                    break;
                }
                Err(join_err) => {
                    error!(error = %join_err, "Supervisor task panicked, shutting down");
                    res = Err(ExtractionError::Unknown(format!(
                        "Supervisor task panicked: {join_err}"
                    )));
                    break;
                }
            }
        }

        report_task_end(&extractor_ctrl_tx, IndexerTask::Extraction, res);
    });

    let services_ctrl_tx = control_tx;
    main_runtime.spawn(async move {
        let (res, _, _) = select_all(other_tasks).await;
        let res = res.unwrap_or_else(|join_err| {
            Err(ExtractionError::Unknown(format!("Task panicked: {join_err}")))
        });
        report_task_end(&services_ctrl_tx, IndexerTask::Services, res);
    });

    match wait_for_indexer_end(&control_rx, SERVICES_STOP_TIMEOUT) {
        Ok(()) => Ok(()),
        Err(err) => {
            error!(error = %err, "Fatal error, shutting down");
            Err(err)
        }
    }
}

#[tokio::main]
async fn run_spkg(global_args: &GlobalArgs, run_args: RunSpkgArgs) -> Result<(), ExtractionError> {
    create_tracing_subscriber();
    info!("Starting Tycho");

    let dci_plugin = run_args
        .dci_plugin
        .clone()
        .map_or(Ok(None), |s| match s.as_str() {
            "rpc" => Ok(Some(DCIType::RPC)),
            _ => Err(ExtractionError::Setup(format!("Unknown DCI plugin: {s}"))),
        })?;

    init_chains(&run_args.chain_config)?;

    let chain = Chain::from_str(&run_args.chain)
        .map_err(|e| ExtractionError::Setup(format!("Invalid chain '{}': {e}", run_args.chain)))?;

    let config = ExtractorConfigs::new(HashMap::from([(
        run_args.protocol_system.clone(),
        ExtractorConfig::new(
            run_args.protocol_system.clone(),
            chain,
            ImplementationType::Vm,
            1, /* TODO: if we want to increase this, we need to commit the cache when we
                * reached `end_block` */
            run_args.start_block,
            run_args.stop_block()?,
            run_args
                .protocol_type_names
                .into_iter()
                .map(|name| {
                    ProtocolTypeConfig::new(name, tycho_common::models::FinancialType::Swap)
                })
                .collect::<Vec<_>>(),
            run_args.spkg,
            run_args.module,
            run_args.initialized_accounts,
            run_args.initialization_block,
            None,
            dci_plugin,
            None,
        ),
    )]));

    let (supervisor_tasks, mut other_tasks) = create_indexing_tasks(
        global_args,
        &run_args.substreams_args,
        &[chain],
        Utc::now().naive_utc(),
        config,
        None,
        run_args.settlement_contract,
    )
    .await?;

    let mut all_tasks: Vec<JoinHandle<Result<(), ExtractionError>>> = supervisor_tasks;
    all_tasks.append(&mut other_tasks);

    let (res, _, _) = select_all(all_tasks).await;
    res.map_err(|join_err| ExtractionError::Unknown(format!("Task panicked: {join_err}")))??;
    Ok(())
}

#[tokio::main]
async fn run_rpc(
    global_args: &GlobalArgs,
    rpc_args: &RpcServerArgs,
) -> Result<(), ExtractionError> {
    create_tracing_subscriber();

    init_chains(&rpc_args.chain_config)?;

    let chain = Chain::from_str(&rpc_args.chain)
        .map_err(|e| ExtractionError::Setup(format!("Invalid chain '{}': {e}", rpc_args.chain)))?;

    let direct_gw = GatewayBuilder::new(&global_args.database_url)
        .set_chains(&[chain])
        .enable_token_cache()
        .set_component_index(global_args.component_index)
        .build_direct_gw()
        .await?;

    info!("Starting Tycho RPC");
    let server_url = format!("http://{}:{}", global_args.server_ip, global_args.server_port);
    let api_key = env::var("AUTH_API_KEY").map_err(|e| {
        ExtractionError::Setup(format!("AUTH_API_KEY environment variable is not usable: {e}"))
    })?;

    let plans_config = PlansConfig::from_yaml("./plans.yaml").map_err(ExtractionError::Setup)?;
    let refresher = start_pause_refresher(direct_gw.clone(), chain, HashSet::new()).await?;

    let (server_handle, server_task) =
        ServicesBuilder::new(direct_gw.clone(), api_key, refresher.pauses, chain)
            .prefix(&global_args.server_version_prefix)
            .bind(&global_args.server_ip)
            .port(global_args.server_port)
            .plans_config(plans_config)
            .disabled_rpc_caches(
                global_args
                    .disabled_rpc_caches
                    .0
                    .clone(),
            )
            .run()?;
    info!(server_url, "Http and Ws server started");
    let shutdown_task = tokio::spawn(
        Shutdown {
            server: server_handle,
            extractors: Vec::new(),
            db_write_executor: None,
            close_connections: None,
            release_lead: None,
        }
        .run(),
    );
    let (res, _, _) = select_all([server_task, shutdown_task, refresher.task]).await;
    res.map_err(|join_err| ExtractionError::Unknown(format!("Service task panicked: {join_err}")))?
}

/// The admin pauses of this process and the task that refreshes them.
struct PauseRefresherHandles {
    pauses: PauseWatch,
    task: JoinHandle<Result<(), ExtractionError>>,
}

/// Loads the admin pauses of `chain` and starts refreshing them. Queues pause events for
/// `extracted_systems`.
///
/// A failed load is a setup error: a registry that started empty would treat every component as
/// unpaused.
async fn start_pause_refresher<G>(
    gateway: G,
    chain: Chain,
    extracted_systems: HashSet<ProtocolSystem>,
) -> Result<PauseRefresherHandles, ExtractionError>
where
    G: ComponentPauseGateway + Send + Sync + 'static,
{
    let registry = PauseRegistry::load(&gateway, &chain, extracted_systems)
        .await
        .map_err(|e| ExtractionError::Setup(format!("Failed to load admin pauses: {e}")))?;
    let refresher = PauseRefresher::new(gateway, chain, Arc::new(RwLock::new(registry)));
    let pauses = refresher.watch();
    let task = tokio::spawn(async move {
        refresher.run().await;
        Ok(())
    });
    Ok(PauseRefresherHandles { pauses, task })
}

/// Creates extraction and server tasks.
async fn create_indexing_tasks(
    global_args: &GlobalArgs,
    substreams_args: &SubstreamsArgs,
    chains: &[Chain],
    retention_horizon: NaiveDateTime,
    extractors_config: ExtractorConfigs,
    extraction_runtime: Option<&Handle>,
    settlement_contract: alloy::primitives::Address,
) -> Result<(ExtractionTasks, ServerTasks), ExtractionError> {
    let rpc_client = global_args.rpc.build_client()?;

    let protocol_systems = extractors_config.protocol_systems()?;

    let dci_protocols: Vec<String> = extractors_config
        .extractors
        .values()
        .filter(|cfg| cfg.dci_plugin.is_some())
        .map(|cfg| cfg.name.clone())
        .collect();

    let (cached_gw, rpc_gw, gw_writer_handle) = GatewayBuilder::new(&global_args.database_url)
        .set_chains(chains)
        .set_protocol_systems(&protocol_systems)
        .set_retention_horizon(retention_horizon)
        .enable_token_cache()
        .set_component_index(global_args.component_index)
        .build_with_rpc_gateway()
        .await?;
    let chain = *chains
        .first()
        .expect("No chain provided"); //TODO: handle multichain?

    let refresher = start_pause_refresher(
        rpc_gw.clone(),
        chain,
        protocol_systems
            .iter()
            .cloned()
            .collect(),
    )
    .await?;

    let token_processor = EthereumTokenPreProcessor::new(&rpc_client, chain, settlement_contract);

    let extractors =
        read_extractor_instances(extractors_config, global_args.s3_bucket.as_deref()).await?;
    check_instances(&cached_gw, &extractors).await?;
    let prepare_lead = {
        let gateway = cached_gw.clone();
        let rpc_client = rpc_client.clone();
        let extractors = extractors.clone();
        move || async move { ensure_instances(&gateway, &extractors, &rpc_client, chain).await }
    };
    let (release_lead, lead_release) = oneshot::channel();
    let (writer_status, election_task) = leadership::elect(
        &global_args.database_url,
        cached_gw.clone(),
        chain,
        lead_release,
        prepare_lead,
    )
    .await?;

    let LoadedEntityCache { setup: entity_cache, cursors: snapshot_cursors, catch_up } =
        load_entity_cache(
            global_args.entity_cache_mode,
            Arc::new(rpc_gw.clone()),
            chain,
            &writer_status,
        )
        .await?;

    let (mut supervisors, extractor_handles, pending_deltas_rxs) = build_all_extractors(
        &extractors,
        chains,
        &global_args.endpoint_url,
        global_args.s3_bucket.as_deref(),
        &substreams_args.auth,
        &cached_gw,
        global_args.database_insert_batch_size,
        &token_processor,
        &rpc_client,
        extraction_runtime,
        substreams_args.enable_partial_blocks,
        &writer_status,
        snapshot_cursors.as_ref(),
        refresher.pauses.registry(),
    )
    .await
    .map_err(|e| ExtractionError::Setup(format!("Failed to create extractors: {e}")))?;
    if let Some(catch_up) = &catch_up {
        for supervisor in &mut supervisors {
            supervisor.set_cache_catch_up(Arc::clone(catch_up));
        }
    }

    let server_url = format!("http://{}:{}", global_args.server_ip, global_args.server_port);
    let api_key = env::var("AUTH_API_KEY").map_err(|e| {
        ExtractionError::Setup(format!("AUTH_API_KEY environment variable is not usable: {e}"))
    })?;
    let plans_config = PlansConfig::from_yaml("./plans.yaml").map_err(ExtractionError::Setup)?;

    let (close_connections, connections_closed) = watch::channel(false);

    let (server_handle, server_task) =
        ServicesBuilder::new(rpc_gw, api_key, refresher.pauses, chain)
            .prefix(&global_args.server_version_prefix)
            .bind(&global_args.server_ip)
            .port(global_args.server_port)
            .plans_config(plans_config)
            .dci_protocols(dci_protocols)
            .protocol_systems(protocol_systems)
            .register_extractors(extractor_handles.clone())
            .pending_deltas(pending_deltas_rxs)
            .window_config(WindowConfig {
                depth: global_args.delta_window_depth,
                min_fold_batch: global_args.delta_window_fold_batch,
            })
            .entity_cache(entity_cache)
            .shadow_sample_rate(global_args.entity_cache_shadow_sample_rate)
            .disabled_rpc_caches(
                global_args
                    .disabled_rpc_caches
                    .0
                    .clone(),
            )
            .writer_status(writer_status.clone())
            .ready_head_tolerance(chrono::Duration::seconds(i64::from(
                global_args.ready_head_tolerance_secs,
            )))
            .close_connections_on(connections_closed)
            .admin_endpoints()
            .run()?;
    info!(server_url, "Http and Ws server started");

    let shutdown_task = tokio::spawn(
        Shutdown {
            server: server_handle,
            extractors: extractor_handles,
            db_write_executor: Some(gw_writer_handle),
            close_connections: Some(close_connections),
            release_lead: Some(release_lead),
        }
        .run(),
    );

    #[expect(
        clippy::disallowed_methods,
        reason = "`run_spkg` passes no extraction runtime and runs inside `#[tokio::main]`'s multi-thread runtime"
    )]
    let runtime = extraction_runtime
        .cloned()
        .unwrap_or_else(|| tokio::runtime::Handle::current());

    let supervisor_tasks = supervisors
        .into_iter()
        .map(|supervisor| runtime.spawn(supervisor.run()))
        .collect::<Vec<_>>();

    // The election ends cleanly only when the shutdown releases the leader lock. The shutdown
    // still stops the server after that, so a clean end must not end the services.
    let election_task = tokio::spawn(async move {
        match election_task.await {
            Ok(Ok(())) => std::future::pending().await,
            Ok(Err(err)) => Err(err),
            Err(err) => {
                Err(ExtractionError::Unknown(format!("Leader election task panicked: {err}")))
            }
        }
    });

    Ok((supervisor_tasks, vec![server_task, shutdown_task, election_task, refresher.task]))
}

/// An extractor's config, and the label of the instance it runs.
#[derive(Clone)]
struct ExtractorInstance {
    config: ExtractorConfig,
    /// The version of the extractor's spkg.
    label: String,
}

/// Reads the instance label of every configured extractor from its spkg.
async fn read_extractor_instances(
    config: ExtractorConfigs,
    s3_bucket: Option<&str>,
) -> Result<Vec<ExtractorInstance>, ExtractionError> {
    let mut extractors = Vec::with_capacity(config.extractors.len());
    for config in config.extractors.into_values() {
        let (_, label) = load_labelled_spkg(&config, s3_bucket).await?;
        extractors.push(ExtractorInstance { config, label });
    }
    Ok(extractors)
}

/// Fails when an extractor must not run the instance with its label, so a process that would run
/// the wrong instance stops before it serves. Also fails when another instance of the protocol is
/// active. Reads only: any process may call it.
async fn check_instances(
    gateway: &CachedGateway,
    extractors: &[ExtractorInstance],
) -> Result<(), ExtractionError> {
    for extractor in extractors {
        let plan = gateway
            .plan_instance(&extractor.config.name, &extractor.label)
            .await?;
        info!(extractor = %extractor.config.name, label = %extractor.label, ?plan, "Instance planned");
        if let InstancePlan::Switch(instance) | InstancePlan::CatchUp(instance) = plan {
            return Err(ExtractionError::Setup(format!(
                "{} is served by another instance; switching it to instance {instance} ({}) is \
                 not supported yet",
                extractor.config.name, extractor.label
            )));
        }
    }
    Ok(())
}

/// Makes the instance of every extractor the active instance of its protocol, creating the
/// missing ones, and writes the configured initial accounts into each instance it creates. Fails
/// as [`check_instances`] does. Only the database writer may call this.
async fn ensure_instances(
    gateway: &CachedGateway,
    extractors: &[ExtractorInstance],
    rpc_client: &EthereumRpcClient,
    chain: Chain,
) -> Result<(), ExtractionError> {
    // A follower can wait for days before it leads, and the active instance can change meanwhile.
    // Remove this call together with the refusal in `check_instances`: it also checks the pool ids,
    // and a duplicate one must stop only its own protocol, not the takeover.
    check_instances(gateway, extractors).await?;
    for extractor in extractors {
        let ensured = gateway
            .ensure_instance(&extractor.config.name, &extractor.label)
            .await?;
        info!(extractor = %extractor.config.name, label = %extractor.label, ?ensured, "Instance ensured");
        // shortcut: a crash between creating the instance and writing its accounts leaves it
        // without them. Only tests configure accounts; recreate their database.
        if let EnsuredInstance::Created(instance) = ensured {
            initialize_accounts(
                instance,
                extractor
                    .config
                    .initialized_accounts
                    .clone(),
                extractor
                    .config
                    .initialized_accounts_block,
                rpc_client,
                chain,
                gateway,
            )
            .await;
        }
    }
    Ok(())
}

/// The extractor cursors of the entity cache snapshot, and the writer role read before the
/// snapshot.
struct SnapshotCursors {
    role: Role,
    cursors: HashMap<String, ExtractorCursor>,
}

impl SnapshotCursors {
    /// Where the extractor `name` resumes: right after the newest block the snapshot holds for
    /// it.
    fn resume_from(&self, name: &str) -> ResumeFrom {
        ResumeFrom::Snapshot { role: self.role, cursor: self.cursors.get(name).cloned() }
    }
}

/// What the entity cache load hands to the rest of the startup.
struct LoadedEntityCache {
    setup: EntityCacheSetup<Arc<EntityCache>>,
    /// `None` when the cache is off.
    cursors: Option<SnapshotCursors>,
    /// Catches the cache up from the database, starting at the watermark of the snapshot. `None`
    /// when the cache is off.
    catch_up: Option<Arc<CacheCatchUp>>,
}

/// Builds the entity cache from one state snapshot, unless `mode` is `off`. Later catch-ups of the
/// cache read from `gateway`.
///
/// The snapshot also holds the extractor cursors. Each extractor resumes from its cursor in the
/// snapshot, so it streams every block the cache does not hold, and none twice. The role is read
/// before the snapshot. A leader role then means that no other process commits during the read,
/// so the cursors are final. Call it after the initial accounts are written, so the snapshot
/// holds them, and before the server and the pump start, so no request or fold reaches a
/// half-built cache.
///
/// # Errors
///
/// Returns [`ExtractionError::Setup`] when the snapshot read fails.
async fn load_entity_cache(
    mode: EntityCacheMode,
    gateway: Arc<dyn StateSnapshotGateway + Send + Sync>,
    chain: Chain,
    writer_status: &WriterStatus,
) -> Result<LoadedEntityCache, ExtractionError> {
    if mode == EntityCacheMode::Off {
        return Ok(LoadedEntityCache {
            setup: EntityCacheSetup::Off,
            cursors: None,
            catch_up: None,
        });
    }
    info!(?mode, "Loading the entity cache");
    let started = Instant::now();
    let role = writer_status.role();
    let mut snapshot = gateway
        .state_snapshot(&chain)
        .await
        .map_err(|e| ExtractionError::Setup(format!("Entity cache load failed: {e}")))?;
    let cursors = SnapshotCursors { role, cursors: std::mem::take(&mut snapshot.cursors) };
    let accounts = snapshot.accounts.len();
    let components = snapshot.components.len();
    let watermark = snapshot.watermark.clone();
    let cache = Arc::new(EntityCache::from_snapshot(snapshot));
    let catch_up = Arc::new(CacheCatchUp::new(Arc::clone(&cache), gateway, chain, watermark));
    let elapsed = started.elapsed();
    metrics::gauge!("entity_cache_load_duration_seconds").set(elapsed.as_secs_f64());
    info!(
        accounts,
        components,
        extractors = cursors.cursors.len(),
        ?role,
        ?elapsed,
        "Entity cache loaded"
    );
    let setup = if mode == EntityCacheMode::Shadow {
        EntityCacheSetup::Shadow(cache)
    } else {
        EntityCacheSetup::Serve(cache)
    };
    Ok(LoadedEntityCache { setup, cursors: Some(cursors), catch_up: Some(catch_up) })
}

#[expect(
    clippy::too_many_arguments,
    reason = "forwards the process-wide dependencies of every extractor"
)]
async fn build_all_extractors(
    extractors: &[ExtractorInstance],
    chains: &[Chain],
    endpoint_url: &str,
    s3_bucket: Option<&str>,
    substreams_auth: &SubstreamsAuth,
    cached_gw: &CachedGateway,
    database_insert_batch_size: usize,
    token_pre_processor: &EthereumTokenPreProcessor,
    rpc_client: &EthereumRpcClient,
    runtime: Option<&tokio::runtime::Handle>,
    partial_blocks: bool,
    writer_status: &WriterStatus,
    snapshot_cursors: Option<&SnapshotCursors>,
    pause_registry: &Arc<RwLock<PauseRegistry>>,
) -> Result<
    (
        Vec<ExtractorSupervisor>,
        Vec<ExtractorHandle>,
        Vec<tokio::sync::mpsc::Receiver<tycho_indexer::extractor::DeltaCommand>>,
    ),
    ExtractionError,
> {
    let mut supervisors = Vec::new();
    let mut extractor_handles = Vec::new();
    let mut pending_deltas_rxs = Vec::new();

    let chain = *chains
        .first()
        .expect("No chain provided");

    // One cache for all extractors: it holds the whole chain's token and component universe
    // (several GB on large chains), so populating one per extractor multiplies both memory
    // and the bulk database read by the number of extractors.
    info!("Building protocol cache");
    // Reads the active pointers: activation must run before this line, or the map misses the
    // instances it activates.
    let instances = cached_gw
        .active_protocols()
        .await?
        .into_iter()
        .collect();
    let protocol_cache = ProtocolMemoryCache::new(
        chain,
        chrono::Duration::seconds(900),
        Arc::new(cached_gw.clone()),
        instances,
    );
    protocol_cache.populate().await?;

    for ExtractorInstance { config: extractor_config, label: _ } in extractors {
        #[expect(
            clippy::disallowed_methods,
            reason = "`run_spkg` passes no extraction runtime and runs inside `#[tokio::main]`'s multi-thread runtime"
        )]
        let runtime_handle = runtime
            .cloned()
            .unwrap_or_else(|| tokio::runtime::Handle::current());

        let factory = ExtractorFactory::create(
            extractor_config.clone(),
            endpoint_url.to_owned(),
            s3_bucket.map(ToString::to_string),
            substreams_auth.clone(),
            chain,
            cached_gw.clone(),
            token_pre_processor.clone(),
            rpc_client.clone(),
            database_insert_batch_size,
            partial_blocks,
            Some(runtime_handle),
            protocol_cache.clone(),
            pause_registry.clone(),
        )
        .await?
        .with_writer_status(writer_status.clone());
        if let Some(snapshot_cursors) = snapshot_cursors {
            factory.resume_next_build_from(snapshot_cursors.resume_from(&extractor_config.name));
        }

        // Create dedicated PendingDeltas channel for this extractor
        let (pd_tx, pd_rx) = tokio::sync::mpsc::channel(PENDING_DELTAS_CHANNEL_SIZE);

        let mut supervisor = ExtractorSupervisor::new(factory);
        supervisor.add_subscriber(pd_tx).await;
        let handle = supervisor.handle();

        supervisors.push(supervisor);
        extractor_handles.push(handle);
        pending_deltas_rxs.push(pd_rx);
    }

    Ok((supervisors, extractor_handles, pending_deltas_rxs))
}

/// Writes the accounts at block `block_id`, read from `rpc`, into `instance`: the block, one
/// synthetic transaction that creates every account, and the accounts, in one batch.
///
/// The batch carries no extraction state, so the instance's extractor keeps its own cursor.
#[instrument(skip_all, fields(n_accounts = %accounts.len(), block_id = block_id, %instance))]
async fn initialize_accounts(
    instance: InstanceId,
    accounts: Vec<InitializedAccount>,
    block_id: u64,
    rpc: &EthereumRpcClient,
    chain: Chain,
    cached_gw: &CachedGateway,
) {
    if accounts.is_empty() {
        return;
    }
    let (block, extracted_accounts) = get_accounts_data(accounts, block_id, rpc, chain).await;

    info!(block_number = block.number, "Initializing accounts");

    let tx = Transaction {
        hash: Bytes::random(32), //TODO: remove Bytes length assumption
        block_hash: block.hash.clone(),
        from: Bytes::from([0u8; 20]),
        to: None,
        index: 0,
    };

    // One batch: each change finds the block and index of its transaction only in its own batch.
    let gw = cached_gw.for_instance(instance);
    gw.start_transaction(&block, None).await;
    gw.upsert_block(slice::from_ref(&block))
        .await
        .expect("Failed to insert block");
    gw.upsert_tx(slice::from_ref(&tx))
        .await
        .expect("Failed to insert tx");
    let mut deltas = Vec::with_capacity(extracted_accounts.len());
    for account_update in extracted_accounts.into_values() {
        let new_account = account_update.ref_into_account(&tx);
        info!(block_number = block.number, contract_address = ?new_account.address, "NewContract");
        gw.insert_contract(&new_account)
            .await
            .expect("Failed to insert contract");
        deltas.push((tx.hash.clone(), account_update));
    }
    gw.update_contracts(&deltas)
        .await
        .expect("Failed to update contracts");
    gw.commit_transaction(0)
        .await
        .expect("Failed to commit the initialized accounts");
}

async fn get_accounts_data(
    accounts: Vec<InitializedAccount>,
    block_id: u64,
    rpc: &EthereumRpcClient,
    chain: Chain,
) -> (Block, HashMap<Bytes, AccountDelta>) {
    let block = earlier_blocks_in_second(rpc, chain, block_id)
        .await
        .expect("Failed to get block data")
        .pop()
        .expect("The blocks end with the init block");

    let account_extractor = EVMAccountExtractor::new(rpc, chain);

    let requests = storage_requests(accounts);

    let extracted_accounts: HashMap<Bytes, AccountDelta> = account_extractor
        .get_accounts_at_block(&block, &requests)
        .await
        .expect("Failed to extract accounts");
    (block, extracted_accounts)
}

/// One request per address, so an address listed twice is read once. The request reads the
/// union of the listed slots, or the full storage when any entry asks for it.
fn storage_requests(accounts: Vec<InitializedAccount>) -> Vec<StorageSnapshotRequest> {
    let mut slots_by_address: BTreeMap<Bytes, Option<BTreeSet<Bytes>>> = BTreeMap::new();
    for account in accounts {
        let merged = slots_by_address
            .entry(account.address)
            .or_insert_with(|| Some(BTreeSet::new()));
        match account.slots {
            None => *merged = None,
            Some(slots) => {
                if let Some(merged_slots) = merged {
                    merged_slots.extend(slots);
                }
            }
        }
    }
    let mut requests = Vec::with_capacity(slots_by_address.len());
    for (address, slots) in slots_by_address {
        let slots = slots.map(|slots| slots.into_iter().collect());
        requests.push(StorageSnapshotRequest { address, slots });
    }
    requests
}

/// How long a shutdown waits for the extractors to stop before it releases the leader lock anyway.
///
/// A stopping extractor commits its final blocks first. With a large
/// `--database-insert-batch-size` that is a full batch per extractor. The write executor runs
/// these commits one after the other, and each takes about 16 s for the largest extractors on
/// Base. Set the grace period of the pods above this timeout, so the lock is released before the
/// process is killed. A commit that is still running at the timeout fails on the writer fence of
/// the new leader.
const EXTRACTOR_STOP_TIMEOUT: Duration = Duration::from_secs(120);

/// A task of the indexer that reports its end to the main thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexerTask {
    /// The extractor supervisors. Ends when every supervisor ended, or at the first one that
    /// failed.
    Extraction,
    /// The server, the shutdown sequence, the leader election and the other service tasks. Ends
    /// when the first of them ends.
    Services,
}

type TaskEnd = (IndexerTask, Result<(), ExtractionError>);

/// How long the main thread waits for the services after the extractors ended cleanly.
///
/// In a shutdown, the extractors end first. The shutdown then releases the leader lock and stops
/// the server, which waits up to 30 s (the actix default) for the open requests. The services end
/// with the shutdown task.
const SERVICES_STOP_TIMEOUT: Duration = Duration::from_secs(40);

/// Sends the end of `task` to the main thread.
///
/// The main thread returns after the first end it receives, unless that is a clean end of the
/// extraction. A later end then finds the channel closed while the process exits. It is logged
/// and dropped, as nothing is left to stop.
fn report_task_end(
    control_tx: &mpsc::Sender<TaskEnd>,
    task: IndexerTask,
    result: Result<(), ExtractionError>,
) {
    if let Err(mpsc::SendError((task, result))) = control_tx.send((task, result)) {
        match result {
            Ok(()) => debug!(?task, "The task ended after the main thread; the process exits"),
            Err(err) => error!(
                ?task,
                error = %err,
                "The task failed after the main thread ended; the process exits"
            ),
        }
    }
}

/// Blocks until the indexer should exit, and returns why.
///
/// - The first error of either task returns at once.
/// - A clean end of the services returns at once. In a shutdown they end after the extraction.
/// - A clean end of the extraction waits up to `services_timeout` for the services, so that a
///   shutdown releases the leader lock before the process exits. It returns `Ok` when they do not
///   end in time.
///
/// # Errors
///
/// Returns the error a task ended with, or an error when both tasks dropped their sender
/// without a result.
fn wait_for_indexer_end(
    control_rx: &mpsc::Receiver<TaskEnd>,
    services_timeout: Duration,
) -> Result<(), ExtractionError> {
    let closed = || ExtractionError::Unknown("Control channel unexpectedly closed".to_string());
    let (task, result) = control_rx
        .recv()
        .map_err(|_disconnected| closed())?;
    result?;
    match task {
        IndexerTask::Services => Ok(()),
        IndexerTask::Extraction => match control_rx.recv_timeout(services_timeout) {
            Ok((_, result)) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                warn!(
                    timeout = ?services_timeout,
                    "The services did not end after the extractors; exiting anyway"
                );
                Ok(())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(closed()),
        },
    }
}

/// What a shutdown signal stops, in the order of [`Shutdown::run`].
struct Shutdown {
    server: ServerHandle,
    extractors: Vec<ExtractorHandle>,
    db_write_executor: Option<JoinHandle<()>>,
    /// Closes every websocket connection, and each open HTTP/1 connection after its next
    /// response.
    close_connections: Option<watch::Sender<bool>>,
    /// Releases the leader lock, or stops a follower from retrying it.
    release_lead: Option<oneshot::Sender<()>>,
}

impl Shutdown {
    /// Waits for SIGINT or SIGTERM, then hands the work to another instance and stops.
    ///
    /// The order makes the handover short, because the follower streams and serves already:
    /// 1. Closes the websocket connections, and each HTTP/1 connection after its next response, so
    ///    clients connect to another instance at once. The server stops accepting connections on
    ///    the signal itself.
    /// 2. Stops the extractors, and waits up to [`EXTRACTOR_STOP_TIMEOUT`] until they ended. A
    ///    leader's extractors commit their final blocks before they end, so the next leader starts
    ///    from a newer cursor.
    /// 3. Releases the leader lock, so a follower takes over without waiting for this process to
    ///    exit.
    /// 4. Stops the server and the database write executor.
    async fn run(self) -> Result<(), ExtractionError> {
        let ctrl_c = tokio::signal::ctrl_c();
        let mut sigterm =
            signal(SignalKind::terminate()).map_err(|e| ExtractionError::Unknown(e.to_string()))?;

        tokio::select! {
            _ = ctrl_c => {
                info!("SIGINT (Ctrl+C) received. Cleaning up...");
            },
            _ = sigterm.recv() => {
                info!("SIGTERM received. Cleaning up...");
            },
        }

        let signal_received = tokio::time::Instant::now();
        if let Some(close_connections) = &self.close_connections {
            close_connections.send_replace(true);
        }
        for e in self.extractors.iter() {
            if let Err(err) = e.stop().await {
                warn!(error = %err, "Failed to stop extractor during shutdown");
            }
        }
        let all_stopped = join_all(
            self.extractors
                .iter()
                .map(ExtractorHandle::stopped),
        );
        if tokio::time::timeout(EXTRACTOR_STOP_TIMEOUT, all_stopped)
            .await
            .is_ok()
        {
            info!(elapsed = ?signal_received.elapsed(), "ExtractorsStopped");
        } else {
            warn!(
                timeout = ?EXTRACTOR_STOP_TIMEOUT,
                "Extractors did not stop in time; releasing the leader lock anyway"
            );
        }
        if let Some(release_lead) = self.release_lead {
            if release_lead.send(()).is_err() {
                info!("The election task ended already, and with it the leader lock session");
            }
        }
        self.server.stop(true).await;
        if let Some(handle) = self.db_write_executor {
            handle.abort();
        }
        Ok(())
    }
}

#[tokio::main]
async fn run_analyze_tokens(
    global_args: &GlobalArgs,
    analyzer_args: AnalyzeTokenArgs,
) -> Result<(), anyhow::Error> {
    let rpc_client = global_args.rpc.build_client()?;

    create_tracing_subscriber();
    // Built without a write executor. The analysis writes only through `update_tokens`, which
    // bypasses the executor, so this process never becomes the database writer and never fences
    // the running indexer.
    let cached_gw = GatewayBuilder::new(&global_args.database_url)
        .set_chains(&[analyzer_args.chain])
        .build_gw()
        .await?;
    analyze_tokens(analyzer_args, &rpc_client, Arc::new(cached_gw)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tycho_common::models::chain_config::ChainTokenConfig;

    use super::*;

    fn account(address: u8, slots: Option<Vec<u8>>) -> InitializedAccount {
        InitializedAccount {
            address: Bytes::from([address; 20]),
            slots: slots.map(|slots| {
                slots
                    .into_iter()
                    .map(|slot| Bytes::from([slot]).lpad(32, 0))
                    .collect()
            }),
        }
    }

    fn request(address: u8, slots: Option<Vec<u8>>) -> StorageSnapshotRequest {
        let account = account(address, slots);
        StorageSnapshotRequest { address: account.address, slots: account.slots }
    }

    #[test]
    fn test_storage_requests_merge_entries_per_address() {
        let accounts = vec![
            account(1, Some(vec![5])),
            account(1, None),
            account(2, Some(vec![7, 5])),
            account(2, Some(vec![5])),
            account(3, Some(vec![])),
        ];

        assert_eq!(
            storage_requests(accounts),
            vec![request(1, None), request(2, Some(vec![5, 7])), request(3, Some(vec![]))]
        );
    }

    #[test]
    fn test_chain_token_invalid_hex() {
        assert!(ChainTokenConfig::try_new("0xGGGGGGGG", "ETH", 18).is_err());
    }

    #[test]
    fn test_chain_token_symbol_too_long() {
        assert!(ChainTokenConfig::try_new(
            "0x0000000000000000000000000000000000000000",
            "TOOLONGSYM",
            18
        )
        .is_err());
    }

    #[test]
    fn test_two_extractors_with_one_name_are_refused() {
        let extractor = ExtractorConfig { name: "vm:curve".to_string(), ..Default::default() };
        let config = ExtractorConfigs::new(HashMap::from([
            ("curve".to_string(), extractor.clone()),
            ("curve_new".to_string(), extractor),
        ]));

        let err = config
            .protocol_systems()
            .expect_err("one protocol must not run two extractors");

        assert!(err.to_string().contains("vm:curve"), "{err}");
    }

    mod wait_for_indexer_end {
        use std::{sync::mpsc, time::Duration};

        use tycho_indexer::extractor::ExtractionError;

        use super::super::{wait_for_indexer_end, IndexerTask};

        const SHORT: Duration = Duration::from_millis(50);

        fn failure() -> ExtractionError {
            ExtractionError::Unknown("boom".to_string())
        }

        #[test]
        fn test_returns_after_the_services_end() {
            let (tx, rx) = mpsc::channel();
            tx.send((IndexerTask::Services, Ok(())))
                .unwrap();

            assert!(wait_for_indexer_end(&rx, SHORT).is_ok());
        }

        #[test]
        fn test_waits_for_the_services_after_the_extraction_ends() {
            let (tx, rx) = mpsc::channel();
            tx.send((IndexerTask::Extraction, Ok(())))
                .unwrap();
            tx.send((IndexerTask::Services, Err(failure())))
                .unwrap();

            assert!(
                wait_for_indexer_end(&rx, SHORT).is_err(),
                "the result of the services must be the outcome"
            );
        }

        #[test]
        fn test_returns_the_first_error_at_once() {
            let (tx, rx) = mpsc::channel();
            tx.send((IndexerTask::Extraction, Err(failure())))
                .unwrap();

            assert!(wait_for_indexer_end(&rx, Duration::from_secs(3600)).is_err());
        }

        #[test]
        fn test_returns_ok_when_the_services_do_not_end_in_time() {
            let (tx, rx) = mpsc::channel();
            tx.send((IndexerTask::Extraction, Ok(())))
                .unwrap();

            assert!(wait_for_indexer_end(&rx, SHORT).is_ok());
            drop(tx);
        }

        #[test]
        fn test_fails_when_every_sender_is_gone_without_a_result() {
            let (tx, rx) = mpsc::channel::<super::super::TaskEnd>();
            drop(tx);

            assert!(wait_for_indexer_end(&rx, SHORT).is_err());
        }
    }

    #[test]
    fn test_profilers_reject_invalid_sample_rate() {
        std::env::set_var("PYROSCOPE_SERVER_URL", "http://localhost:4040");
        for rate in ["0", "1000001", "-1", "abc"] {
            std::env::set_var("PYROSCOPE_SAMPLE_RATE", rate);
            assert!(super::start_profilers(&[]).is_err(), "rate {rate:?}");
        }
        std::env::remove_var("PYROSCOPE_SAMPLE_RATE");
        std::env::remove_var("PYROSCOPE_SERVER_URL");
    }
}

#[cfg(test)]
mod test_serial_db {
    use once_cell::sync::Lazy;
    use tycho_common::models::Address;
    use tycho_storage::postgres::{db_fixtures, testing::run_against_db};

    use super::*;

    #[tokio::test]
    async fn test_startup_and_takeover_refuse_to_switch_the_active_instance() {
        run_against_db(|pool| async move {
            let db_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");
            let chain = Chain::Ethereum;
            let (cached_gw, _executor) = GatewayBuilder::new(&db_url)
                .set_chains(&[chain])
                .build()
                .await
                .expect("Failed to create Gateway");
            cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");
            let mut conn = pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let system =
                db_fixtures::insert_protocol_system(&mut conn, "vm:test".to_string()).await;
            let active = db_fixtures::insert_instance(&mut conn, system, "v0.0.1").await;
            db_fixtures::set_active_instance(&mut conn, system, Some(active)).await;
            db_fixtures::insert_instance(&mut conn, system, "v0.0.2").await;
            let extractors = [ExtractorInstance {
                config: ExtractorConfig { name: "vm:test".to_string(), ..Default::default() },
                label: "v0.0.2".to_string(),
            }];
            let rpc = EthereumRpcClient::new("http://localhost:1").expect("a valid URL");

            let startup = check_instances(&cached_gw, &extractors).await;
            let takeover = ensure_instances(&cached_gw, &extractors, &rpc, chain).await;
            let planned = cached_gw
                .plan_instance("vm:test", "v0.0.2")
                .await;

            for result in [startup, takeover] {
                assert!(
                    matches!(&result, Err(ExtractionError::Setup(msg))
                        if msg.contains("not supported yet")),
                    "{result:?}"
                );
            }
            // `CatchUp` would mean that the takeover recorded the switch.
            assert!(matches!(planned, Ok(InstancePlan::Switch(_))), "{planned:?}");
            assert_eq!(
                cached_gw.active_protocols().await,
                Ok(vec![("vm:test".to_string(), active)])
            );
            // Also refused when the switch is recorded already.
            cached_gw
                .ensure_instance("vm:test", "v0.0.2")
                .await
                .expect("recording the switch failed");
            let recorded = check_instances(&cached_gw, &extractors).await;
            assert!(matches!(recorded, Err(ExtractionError::Setup(_))), "{recorded:?}");
        })
        .await;
    }

    static RPC: Lazy<EthereumRpcClient> = Lazy::new(|| {
        let rpc_url = std::env::var("RPC_URL").expect("RPC URL must be set for testing");
        EthereumRpcClient::new(&rpc_url).expect("Failed to create RPC client")
    });

    #[tokio::test]
    #[ignore = "require archive node (RPC)"]
    async fn initialize_account_saves_correct_state() {
        run_against_db(|_| async move {
            let accounts = vec![Address::from_str("0xba12222222228d8ba445958a75a0704d566bf2c8")
                .unwrap()
                .into()];
            let block_id = 20378314;
            let db_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");

            let chain = Chain::Ethereum;

            let (cached_gw, _) = GatewayBuilder::new(&db_url.to_string())
                .set_chains(&[chain])
                .set_protocol_systems(&["vm:test".to_string()])
                .build()
                .await
                .expect("Failed to create Gateway");
            cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");
            let instance = cached_gw
                .ensure_instance("vm:test", "v0.0.1")
                .await
                .expect("Failed to create the instance")
                .id();
            initialize_accounts(instance, accounts, block_id, &RPC, chain, &cached_gw).await;

            let contracts = cached_gw
                .get_contracts(&chain, "", None, None, true, None)
                .await
                .unwrap()
                .entity;

            assert_eq!(contracts.len(), 1);
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "require archive node (RPC)"]
    async fn test_initialize_accounts_reads_only_the_listed_slots() {
        run_against_db(|_| async move {
            let vault = Address::from_str("0xba12222222228d8ba445958a75a0704d566bf2c8").unwrap();
            let pool = Address::from_str("0x3175Df0976dFA876431C2E9eE6Bc45b65d3473CC").unwrap();
            let slot = Bytes::from([0u8]).lpad(32, 0);
            let accounts = vec![
                InitializedAccount { address: vault.clone(), slots: Some(vec![]) },
                InitializedAccount { address: pool.clone(), slots: Some(vec![slot.clone()]) },
            ];
            let db_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");
            let chain = Chain::Ethereum;

            let (cached_gw, _) = GatewayBuilder::new(db_url.as_str())
                .set_chains(&[chain])
                .set_protocol_systems(&["vm:test".to_string()])
                .build()
                .await
                .expect("Failed to create Gateway");
            cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");
            let instance = cached_gw
                .ensure_instance("vm:test", "v0.0.1")
                .await
                .expect("Failed to create the instance")
                .id();
            initialize_accounts(instance, accounts, 20378314, &RPC, chain, &cached_gw).await;

            let contracts = cached_gw
                .get_contracts(&chain, "vm:test", None, None, true, None)
                .await
                .unwrap()
                .entity;

            assert_eq!(contracts.len(), 2);
            for contract in contracts {
                assert!(!contract.code.is_empty(), "{} has no code", contract.address);
                if contract.address == vault {
                    assert!(
                        contract.slots.is_empty(),
                        "the vault got storage: {:?}",
                        contract.slots
                    );
                } else {
                    assert_eq!(
                        contract
                            .slots
                            .keys()
                            .collect::<Vec<_>>(),
                        [&slot],
                        "the pool should hold exactly the listed slot"
                    );
                }
            }
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "require archive node (RPC)"]
    async fn initialize_multiple_accounts_saves_correct_state() {
        run_against_db(|_| async move {
            let accounts = vec![
                Address::from_str("0xba12222222228d8ba445958a75a0704d566bf2c8")
                    .unwrap()
                    .into(),
                Address::from_str("0x3175Df0976dFA876431C2E9eE6Bc45b65d3473CC")
                    .unwrap()
                    .into(),
            ];
            let block_id = 20378314;
            let db_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");
            let chain = Chain::Ethereum;

            let (cached_gw, _) = GatewayBuilder::new(db_url.as_str())
                .set_chains(&[chain])
                .set_protocol_systems(&["vm:test".to_string()])
                .build()
                .await
                .expect("Failed to create Gateway");
            cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");

            let instance = cached_gw
                .ensure_instance("vm:test", "v0.0.1")
                .await
                .expect("Failed to create the instance")
                .id();
            initialize_accounts(instance, accounts, block_id, &RPC, chain, &cached_gw).await;

            let contracts = cached_gw
                .get_contracts(&chain, "", None, None, true, None)
                .await
                .unwrap()
                .entity;

            assert_eq!(contracts.len(), 2);
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "require archive node (RPC)"]
    async fn initialize_multiple_accounts_different_blocks() {
        run_against_db(|_| async move {
            let accounts = vec![Address::from_str("0xba12222222228d8ba445958a75a0704d566bf2c8")
                .unwrap()
                .into()];
            let block_id = 20378314;
            let db_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");
            let chain = Chain::Ethereum;

            let (cached_gw, _) = GatewayBuilder::new(db_url.as_str())
                .set_chains(&[chain])
                .set_protocol_systems(&["vm:test".to_string()])
                .build()
                .await
                .expect("Failed to create Gateway");
            cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");

            let instance = cached_gw
                .ensure_instance("vm:test", "v0.0.1")
                .await
                .expect("Failed to create the instance")
                .id();
            initialize_accounts(instance, accounts, block_id, &RPC, chain, &cached_gw).await;
            let accounts = vec![Address::from_str("0x3175Df0976dFA876431C2E9eE6Bc45b65d3473CC")
                .unwrap()
                .into()];
            initialize_accounts(instance, accounts, 20378315, &RPC, chain, &cached_gw).await;

            let contracts = cached_gw
                .get_contracts(&chain, "", None, None, true, None)
                .await
                .unwrap()
                .entity;

            assert_eq!(contracts.len(), 2);
        })
        .await;
    }

    #[tokio::test]
    async fn initialize_accounts_handles_empty_accounts() {
        run_against_db(|_| async move {
            let accounts = vec![];
            let block_id = 20378314;
            let rpc_url = "http://localhost:0000";
            let db_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");
            let chain = Chain::Ethereum;

            // RPC client won't be used since an account list is empty, so we can create a stub one
            let rpc = EthereumRpcClient::new(rpc_url).expect("Failed to create RPC client");

            let (cached_gw, _) = GatewayBuilder::new(db_url.as_str())
                .set_chains(&[chain])
                .build()
                .await
                .expect("Failed to create Gateway");
            cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");

            initialize_accounts(InstanceId(1), accounts, block_id, &rpc, chain, &cached_gw).await;
        })
        .await;
    }
}

#[cfg(test)]
mod pause_load_tests {
    use async_trait::async_trait;
    use rstest::rstest;
    use tycho_common::{
        models::{
            protocol::{ComponentPause, PauseRecord, UnpauseRecord},
            ComponentId,
        },
        storage::StorageError,
    };

    use super::*;

    /// Answers every pause read with `error`.
    struct FailingPauseRead {
        error: StorageError,
    }

    #[async_trait]
    impl ComponentPauseGateway for FailingPauseRead {
        async fn pause_components(
            &self,
            _chain: &Chain,
            _system: &str,
            _pauses: &[PauseRecord],
        ) -> Result<Vec<ComponentId>, StorageError> {
            Err(StorageError::Unsupported("the pause load only reads".to_owned()))
        }

        async fn unpause_components(
            &self,
            _chain: &Chain,
            _system: &str,
            _component_ids: &[&str],
            _unpause: &UnpauseRecord,
        ) -> Result<Vec<ComponentId>, StorageError> {
            Err(StorageError::Unsupported("the pause load only reads".to_owned()))
        }

        async fn get_component_pauses(
            &self,
            _chain: &Chain,
        ) -> Result<Vec<ComponentPause>, StorageError> {
            Err(self.error.clone())
        }
    }

    #[rstest]
    #[case::db_down(StorageError::Unexpected("db down".to_owned()))]
    #[case::unsupported(StorageError::Unsupported("db down".to_owned()))]
    #[tokio::test]
    async fn test_failed_pause_read_stops_the_setup(#[case] error: StorageError) {
        let gateway = FailingPauseRead { error };

        let res = start_pause_refresher(gateway, Chain::Ethereum, HashSet::new()).await;

        assert!(
            matches!(res, Err(ExtractionError::Setup(ref msg)) if msg.contains("db down")),
            "{:?}",
            res.err()
        );
    }
}
