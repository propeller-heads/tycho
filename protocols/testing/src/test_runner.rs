use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, LazyLock, RwLock},
};

use alloy::{
    eips::BlockNumberOrTag,
    primitives::{Address, U256},
    rpc::types::Block,
};
use futures::StreamExt;
use itertools::Itertools;
use miette::{ensure, miette, IntoDiagnostic, WrapErr};
use postgres::NoTls;
use tokio::runtime::Runtime;
use tracing::{debug, error, info, warn};
use tycho_execution::encoding::evm::utils::bytes_to_address;
use tycho_simulation::{
    evm::{
        protocol::{
            checkable::LimitKind, u256_num::bytes_to_u256,
            uniswap_v4::hooks::hook_handler_creator::initialize_hook_handlers,
        },
        stream::ProtocolStreamBuilder,
    },
    protocol::models::{DecoderContext, ProtocolComponent as ProtocolComponentModel, Update},
    tycho_client::feed::{
        synchronizer::{Snapshot, StateSyncMessage},
        BlockHeader, FeedMessage,
    },
    tycho_common::{
        models::{
            protocol::{ProtocolComponent, ProtocolComponentState},
            token::Token,
            Chain,
        },
        Bytes,
    },
};
use tycho_test::{
    checks::{
        execution::check_executions_match,
        ladder::{self, executable_max_input, DeclaredLimits, LadderOutput},
        tvl_only,
    },
    execution::{
        executes_in_next_block,
        models::{TychoExecutionInput, TychoExecutionResult},
        simulate_swap_transaction, simulate_swap_transaction_next_block,
    },
    expectations::PackageExpectations,
    RPCTools,
};

use crate::{
    adapter_builder::AdapterContractBuilder,
    balances,
    config::{
        component_directions, DeclaredTolerance, Direction, ExecutionTolerances, Harness,
        InitializedAccount, IntegrationTest, IntegrationTestsConfig,
        ProtocolComponentWithTestConfig, Skip,
    },
    execution,
    report::{CheckId, Checks, Finished, Report},
    rpc::RPCProvider,
    state_registry::register_protocol,
    tycho_rpc::TychoClient,
    tycho_runner::TychoRunner,
    utils::{build_spkg, extract_initial_block},
};

static CLONE_TO_BASE_PROTOCOL: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| {
    HashMap::from([
        ("base-sushiswap-v2", "ethereum-uniswap-v2"),
        ("base-dodo-amm-v2", "ethereum-uniswap-v2"),
        ("ethereum-dodo-amm-v2", "ethereum-uniswap-v2"),
        ("arbitrum-dodo-amm-v2", "ethereum-uniswap-v2"),
        ("bsc-dodo-amm-v2", "ethereum-uniswap-v2"),
        ("polygon-dodo-amm-v2", "ethereum-uniswap-v2"),
        ("bsc-lunarbase", "base-lunarbase"),
        ("ethereum-pancakeswap-v2", "ethereum-uniswap-v2"),
        ("arc-uniswap-v2", "ethereum-uniswap-v2"),
        ("arc-uniswap-v3", "ethereum-uniswap-v3-logs-only"),
        ("arc-uniswap-v4-no-hooks", "ethereum-uniswap-v4/no-hooks"),
        ("base-balancer-v3", "ethereum-balancer-v3"),
        ("robinhood-sushiswap-v3", "ethereum-uniswap-v3-logs-only"),
        ("robinhood-robinswap-v3", "ethereum-uniswap-v3-logs-only"),
        ("robinhood-gigadex-v3", "ethereum-pancakeswap-v3"),
        ("robinhood-swaphood-v3", "ethereum-pancakeswap-v3"),
        ("elysium-kleos-v3", "ethereum-uniswap-v3-logs-only"),
        ("elysium-elyspump-v3", "ethereum-uniswap-v3-logs-only"),
        ("elysium-stockiumswap-v3", "ethereum-uniswap-v3-logs-only"),
        ("unichain-curve", "ethereum-curve"),
        ("base-curve", "ethereum-curve"),
        ("arbitrum-ramses-v3", "polygon-ramses-v3"),
        ("robinhood-ramses-v3", "polygon-ramses-v3"),
        ("robinhood-ekubo-v3", "ethereum-ekubo-v3"),
        ("bsc-ekubo-v3", "ethereum-ekubo-v3"),
        ("base-ekubo-v3", "ethereum-ekubo-v3"),
        ("robinhood-up-v3", "base-aerodrome-slipstreams"),
        ("elysium-aero-cl", "evm-aero-cl"),
        ("robinhood-pancakeswap-infinity-cl", "base-pancakeswap-infinity-cl"),
        ("bsc-pancakeswap-infinity-bin", "base-pancakeswap-infinity-bin"),
        ("robinhood-uniswap-v4-with-hooks", "ethereum-uniswap-v4/with-hooks"),
        ("elysium-uniswap-v4-with-hooks", "ethereum-uniswap-v4/with-hooks"),
        ("bsc-ring-swap-v2", "ethereum-ring-swap-v2"),
        ("arbitrum-unipool-v3", "ethereum-unipool-v3"),
    ])
});

/// The chain the balance check reads, at one block.
struct RpcChain<'a> {
    runner: &'a TestRunner,
    block: u64,
}

impl balances::Chain for RpcChain<'_> {
    fn call_code(&self, code: Bytes, calldata: Bytes) -> Result<Bytes, String> {
        // Both `Bytes` wrap `bytes::Bytes`, so the conversions copy nothing.
        let returned = self
            .runner
            .runtime
            .block_on(self.runner.rpc_provider.call_code(
                alloy::primitives::Bytes(code.0),
                alloy::primitives::Bytes(calldata.0),
                self.block,
            ))
            .map_err(|e| format!("{e:#}"))?;
        Ok(Bytes(returned.0))
    }
}

/// The limit `package` declares for every direction of every component in `update`, with where it
/// comes from, keyed as [`ladder::run_ladder`] reads it: by lowercase id and direction. A strict
/// package declares a default, so every direction has a declaration.
fn declared_limits_of(
    update: &Update,
    protocol_components: &HashMap<String, ProtocolComponentModel>,
    package: &PackageExpectations,
) -> DeclaredLimits {
    let mut declared = HashMap::new();
    for id in update.states.keys() {
        let Some(component) = protocol_components.get(id) else {
            continue;
        };
        for pair in component.tokens.iter().permutations(2) {
            let direction =
                Direction { token_in: pair[0].address.clone(), token_out: pair[1].address.clone() };
            if let Some((limits, by)) = package.declaration_for(id, &direction) {
                declared.insert((id.to_lowercase(), direction), (limits.clone(), by));
            }
        }
    }
    declared
}

/// Strict mode's balance checks of one test: each expected component's `balances`, read by the
/// package's `lens` (`check_component`), or skipped for the component's reason.
///
/// A lens that failed to build fails `balances` once for the test, not once per component: the
/// build failed, not a component's balances. `lens` is `Ok(None)` only when no `balance_lens` is
/// declared, which `from_yaml` allows only when every component skips the check. The error
/// [`Checks::run`] returns in legacy mode is passed on; in strict mode this returns `Ok`.
fn record_strict_balances(
    checks: &mut Checks,
    lens: miette::Result<Option<balances::Lens>>,
    components: &[ProtocolComponentWithTestConfig],
    mut check_component: impl FnMut(&ProtocolComponentWithTestConfig, &balances::Lens) -> Vec<String>,
) -> miette::Result<()> {
    let lens = match lens {
        Ok(lens) => Some(lens),
        Err(e) => {
            checks.run(CheckId::Balances, || Err::<(), _>(e))?;
            None
        }
    };
    for component in components {
        let id = &component.base.id;
        if let Some(reason) = component.skip_balance_check.reason() {
            info!("[{id}] Skipping the balance check: {reason}");
            checks.skip_component(CheckId::Balances, id, reason);
            continue;
        }
        // A failed lens build was recorded once, above.
        let Some(lens) = &lens else {
            continue;
        };
        let failures = match lens {
            Some(lens) => check_component(component, lens),
            None => vec!["no `balance_lens` is declared".to_string()],
        };
        checks.record_balances(CheckId::Balances, id, component.tvl_only.as_ref(), &failures);
    }
    Ok(())
}

/// What became of one update's swaps in strict `full`.
enum UpdateExecutions {
    /// The ladder queued no swap.
    Nothing,
    /// The node did not serve the update's block, with its error, so nothing was executed.
    Unserved(String),
    /// The swaps were executed, or the batch failed with this error.
    Ran(miette::Result<HashMap<String, TychoExecutionResult>>),
}

/// Strict `full`'s checks of one update at `block_number`: the ladder's `output`, then the
/// executions of its swaps.
///
/// A pool that trades no direction at this block is passed over (`failure_of_traded`): every
/// pool of the protocol is laddered at every update, and one with no capacity says nothing about
/// the package. At a block the node does not serve, `exec.ladder` is not run, with the node's
/// error, so the report says why nothing was executed.
fn judge_strict_update(
    block_number: u64,
    output: &LadderOutput,
    executions: UpdateExecutions,
    tolerances: &ExecutionTolerances,
) -> Checks {
    let mut checks = Checks::new(Harness::Strict, "full").with_block(block_number);
    let failure = output.failure_of_traded();
    let ladder_failed = failure.is_some();
    // Strict mode records each failure and goes on, so neither of these returns an error.
    if let Err(e) = checks.run(CheckId::SimLadder, || failure.map_or(Ok(()), Err)) {
        error!("Recording the ladder of block {block_number} failed: {e:#}");
    }
    let executed = match executions {
        UpdateExecutions::Ran(executed) => Some(executed),
        UpdateExecutions::Nothing | UpdateExecutions::Unserved(_) if ladder_failed => {
            checks.not_run(CheckId::ExecLadder, CheckId::SimLadder);
            None
        }
        UpdateExecutions::Nothing => None,
        UpdateExecutions::Unserved(error) => {
            checks.not_run_for(
                CheckId::ExecLadder,
                &format!("the node does not serve block {block_number}: {error}"),
            );
            None
        }
    };
    if let Err(e) = record_strict_executions(output, executed, tolerances, None, &mut checks) {
        error!("Recording the executions of block {block_number} failed: {e:#}");
    }
    checks
}

/// How many updates strict `full` has checked, how many of them had a failed check, and at how
/// many the node did not serve the block, so nothing was executed.
#[derive(Default)]
struct StrictTally {
    checked: usize,
    failed: usize,
    unexecuted: usize,
}

impl StrictTally {
    fn add(&mut self, update: UpdateVerdict) {
        self.checked += 1;
        self.failed += usize::from(update.failed);
        self.unexecuted += usize::from(update.unexecuted);
    }
}

/// How one update of strict `full` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UpdateVerdict {
    /// A check failed.
    failed: bool,
    /// The node did not serve the block, so its swaps were not executed.
    unexecuted: bool,
}

/// Records strict mode's execution checks for `output`: the ladder, then per direction the quote
/// at the limit, the swap past it, and the max output.
///
/// `executed` is `None` when nothing was executed, as at an update with nothing to execute:
/// nothing is recorded for the ladder, and the limit checks are recorded from the simulation
/// alone. An error fails the ladder and `limits.at_limit`, and leaves a hard or under-cap limit's
/// `limits.past_limit` not run, since nothing past a limit that did not execute proves anything; a
/// soft limit's still passes on its simulation, and a capped one is still not run. With
/// `execution_skip_reason`, the reason every component skips execution, the ladder is recorded as
/// skipped.
fn record_strict_executions(
    output: &LadderOutput,
    executed: Option<miette::Result<HashMap<String, TychoExecutionResult>>>,
    tolerances: &ExecutionTolerances,
    execution_skip_reason: Option<&str>,
    checks: &mut Checks,
) -> miette::Result<()> {
    let executed = match executed {
        None => None,
        Some(Ok(results)) => {
            observe_executions(checks, output.executions(), &results);
            // A swap past the limit pays against the quote at the limit, so only the swaps at the
            // limit measure drift.
            observe_executions(checks, &output.at_limit_executions(), &results);
            match execution_skip_reason {
                Some(reason) => checks.skip(CheckId::ExecLadder, reason),
                None => {
                    checks.run(CheckId::ExecLadder, || {
                        check_executions_match(output.executions(), &results, tolerances)
                    })?;
                }
            }
            Some(Ok(results))
        }
        Some(Err(e)) => {
            checks.fail(CheckId::ExecLadder, &e);
            // Every execution a limit check needs fails with the batch's error.
            Some(Err(format!("the executions could not be simulated: {e:#}")))
        }
    };
    let executed = executed.as_ref().map(|executed| {
        executed
            .as_ref()
            .map_err(String::as_str)
    });
    for judged in ladder::judge_limits(output, executed, tolerances) {
        checks.record_direction(
            judged.check,
            &judged.component,
            &judged.direction,
            &judged.limit,
            judged.unfailed,
            &judged.failures,
        );
    }
    Ok(())
}

/// Notes every execution in `inputs` that returned an output, for the report's drift.
fn observe_executions(
    checks: &mut Checks,
    inputs: &HashMap<String, TychoExecutionInput>,
    results: &HashMap<String, TychoExecutionResult>,
) {
    // Sorted, so a tie between executions resolves the same way on every run.
    for (simulation_id, input) in inputs
        .iter()
        .sorted_by(|a, b| a.0.cmp(b.0))
    {
        if let Some(TychoExecutionResult::Success { amount_out, .. }) = results.get(simulation_id) {
            checks.observe_execution(
                simulation_id,
                &input.component_id,
                &input.token_out,
                &input.expected_amount_out,
                amount_out,
            );
        }
    }
}

pub enum TestType {
    Full(TestTypeFull),
    Range(TestTypeRange),
}

pub struct TestTypeFull {
    pub initial_block: Option<u64>,
    /// Strict: where to append the checks of every update with a failed check, one line of JSON
    /// per update, if anywhere.
    pub report: Option<PathBuf>,
}

pub struct TestTypeRange {
    pub match_test: Option<String>,
    /// Where to write the outcome of every check, if anywhere.
    pub report: Option<PathBuf>,
}

pub struct RunnerConfig {
    pub test_type: TestType,
    /// Directory holding `substreams/` and `adapter-integration/evm/`.
    pub root_path: PathBuf,
    pub chain: Chain,
    pub protocol: String,
    pub db_url: String,
    pub rpc_url: String,
    pub tycho_server_port: u16,
    pub vm_simulation_traces: bool,
    pub reuse_last_sync: bool,
    /// Skip compiling the Substreams WASM binaries and pack the ones already present.
    pub prebuilt_wasm: bool,
}

pub struct TestRunner {
    test_type: TestType,
    /// The package name as given on the command line, clone names included.
    protocol: String,
    chain: Chain,
    db_url: String,
    tycho_server_port: u16,
    substreams_path: PathBuf,
    config_file_path: PathBuf,
    vm_simulation_traces: bool,
    adapter_contract_builder: AdapterContractBuilder,
    runtime: Runtime,
    rpc_provider: RPCProvider,
    protocol_components: Arc<RwLock<HashMap<String, ProtocolComponentModel>>>,
    reuse_last_sync: bool,
    prebuilt_wasm: bool,
}

impl TestRunner {
    pub fn new(config: RunnerConfig) -> miette::Result<Self> {
        let RunnerConfig {
            test_type,
            root_path,
            chain,
            protocol,
            db_url,
            rpc_url,
            tycho_server_port,
            vm_simulation_traces,
            reuse_last_sync,
            prebuilt_wasm,
        } = config;

        let base_protocol = CLONE_TO_BASE_PROTOCOL
            .get(protocol.as_str())
            .unwrap_or(&protocol.as_str())
            .to_string();
        let substreams_path = root_path
            .join("substreams")
            .join(&base_protocol);
        let evm_path = root_path.join("adapter-integration/evm");
        let adapter_contract_builder =
            AdapterContractBuilder::new(evm_path.to_string_lossy().to_string());

        // Calculate config file path based on protocol. Clone protocols use their full name
        // in the integration test filename (e.g. integration_test_unichain_curve.tycho.yaml).
        let config_file_name = if protocol != base_protocol {
            format!("integration_test_{}.tycho.yaml", protocol.replace('-', "_"))
        } else {
            "integration_test.tycho.yaml".to_string()
        };
        let config_file_path = substreams_path.join(&config_file_name);

        let rpc_provider = RPCProvider::new(&rpc_url);
        let runtime = Runtime::new().into_diagnostic()?;

        Ok(Self {
            test_type,
            protocol,
            chain,
            db_url,
            tycho_server_port,
            substreams_path,
            config_file_path,
            vm_simulation_traces,
            adapter_contract_builder,
            runtime,
            rpc_provider,
            reuse_last_sync,
            prebuilt_wasm,
            protocol_components: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    pub fn run(&self) -> miette::Result<()> {
        let terminal_width = termsize::get()
            .map(|size| size.cols as usize - 35) // Remove length of log prefix (35)
            .unwrap_or(80);
        info!("{}\n", "-".repeat(terminal_width));

        if !self.config_file_path.exists() {
            return Err(miette!("Config file not found at {}", self.config_file_path.display()));
        }

        let config = Self::parse_config(&self.config_file_path)?;

        let substreams_yaml_path = self
            .substreams_path
            .join(&config.substreams_yaml_path);
        if !substreams_yaml_path.exists() {
            return Err(miette!("substreams.yaml not found at {}", substreams_yaml_path.display()));
        }

        match &self.test_type {
            TestType::Full(test_type) => {
                self.runtime.block_on(async {
                    self.run_full_test(config, &substreams_yaml_path, test_type)
                        .await
                })?;
            }
            TestType::Range(test_type) => {
                self.run_tests_in_range(&config, &substreams_yaml_path, test_type, terminal_width)?;
            }
        }

        Ok(())
    }

    fn parse_config(config_yaml_path: &PathBuf) -> miette::Result<IntegrationTestsConfig> {
        info!("Parsing config YAML at {}", config_yaml_path.display());
        let file = std::fs::File::open(config_yaml_path)
            .into_diagnostic()
            .wrap_err_with(|| format!("Failed to open {}", config_yaml_path.display()))?;
        IntegrationTestsConfig::from_yaml(file, &config_yaml_path.display().to_string())
    }

    async fn run_full_test(
        &self,
        config: IntegrationTestsConfig,
        substreams_yaml_path: &PathBuf,
        test_type: &TestTypeFull,
    ) -> miette::Result<()> {
        // Read before the build and the sync, so a yaml it rejects fails at the start.
        let strict = match config.harness {
            Harness::Strict => Some(self.package_expectations()?),
            Harness::Legacy => {
                if let Some(path) = &test_type.report {
                    warn!(
                        "`--report {}` is ignored: `full` writes a report for a strict package \
                         only",
                        path.display()
                    );
                }
                None
            }
        };
        let start_block = match test_type.initial_block {
            Some(b) => b,
            None => {
                let yaml = std::fs::read_to_string(substreams_yaml_path)
                    .into_diagnostic()
                    .wrap_err_with(|| {
                        format!("Failed to read {}", substreams_yaml_path.display())
                    })?;
                extract_initial_block(&yaml).wrap_err_with(|| {
                    format!(
                        "Failed to determine the initial block from {}",
                        substreams_yaml_path.display()
                    )
                })?
            }
        };
        // Only an explicit override rewrites the manifest — a start block derived from the manifest
        // is where the package already starts.
        let spkg_path =
            build_spkg(substreams_yaml_path, test_type.initial_block, self.prebuilt_wasm)
                .wrap_err("Failed to build spkg")?;
        let initialized_accounts = config
            .initialized_accounts
            .iter()
            .flatten()
            .map(InitializedAccount::indexer_spec)
            .collect();

        // Use tycho-indexer's Index command which handles both continuous syncing and RPC server
        let tycho_runner = self
            .tycho_runner(initialized_accounts)
            .await?;

        let spkg_path_for_index = spkg_path.clone();
        let protocol_type_names = config.protocol_type_names.clone();
        let protocol_system = config.protocol_system.clone();
        let module_name = config.module_name.clone();

        let _index_handle = std::thread::spawn(move || {
            if let Err(e) = tycho_runner.run_tycho_index(
                &spkg_path_for_index,
                start_block,
                &protocol_type_names,
                &protocol_system,
                module_name.as_deref(),
            ) {
                error!("Tycho Index command failed: {:#}", e);
            }
        });

        // Wait for protocol to be synced before starting live testing
        let tycho_client = TychoClient::new(&self.tycho_http_url(), Some("dummy".to_string()))
            .into_diagnostic()
            .wrap_err("Failed to create Tycho client for sync check")?;

        tycho_client
            .wait_for_protocol_sync(&config.protocol_system, self.chain)
            .await
            .into_diagnostic()
            .wrap_err("Failed to wait for protocol sync")?;

        self.run_tvl_import()?;

        // Start live testing with streaming (updates will come as indexer catches up)
        self.run_live_testing(&config, strict.as_ref(), test_type.report.as_deref())
            .await
    }

    /// Runs live testing by streaming from Tycho RPC and processing updates in real-time.
    /// Processes each update immediately with simulation and batched execution for scalability.
    ///
    /// A strict package's checks run on every update, and each update with a failed check is
    /// logged and appended to `report`, one line of JSON per update; the run keeps going. A legacy
    /// package logs failures and keeps going.
    async fn run_live_testing(
        &self,
        config: &IntegrationTestsConfig,
        strict: Option<&PackageExpectations>,
        report: Option<&Path>,
    ) -> miette::Result<()> {
        info!("Starting live testing for protocol {}", &config.protocol_system);
        if let (Some(_), Some(path)) = (strict, report) {
            // A new run starts a new report, rather than appending to an earlier run's.
            std::fs::write(path, "")
                .into_diagnostic()
                .wrap_err_with(|| format!("Failed to create the test report {}", path.display()))?;
        }
        let mut tally = StrictTally::default();

        let chain = self.chain;
        // Load tokens for the stream
        let all_tokens = tycho_simulation::utils::load_all_tokens(
            &self.tycho_host(),
            true,
            Some("dummy"),
            true,
            chain,
            None,
            None,
        )
        .await
        .into_diagnostic()
        .wrap_err("Failed to load tokens from Tycho RPC")?;

        tycho_simulation::evm::engine_db::SHARED_TYCHO_DB
            .clear()
            .into_diagnostic()?;

        let protocol_stream_builder =
            ProtocolStreamBuilder::new(&format!("{}/", self.tycho_host()), chain)
                .skip_state_decode_failures(true);

        let adapter_contract_path = self.get_adapter_contract_path(
            config.adapter_contract.as_deref(),
            config
                .adapter_build_signature
                .as_deref(),
            config.adapter_build_args.as_deref(),
        )?;
        let adapter_contract_path_str = adapter_contract_path
            .as_ref()
            .map(|p| p.to_str().unwrap());

        let mut decoder_context = DecoderContext::new().vm_traces(self.vm_simulation_traces);
        if let Some(vm_adapter_path) = adapter_contract_path_str {
            decoder_context = decoder_context.vm_adapter_path(vm_adapter_path);
        }
        let protocol_stream_builder = register_protocol(
            protocol_stream_builder,
            &config.protocol_system,
            chain,
            decoder_context,
        );

        let stream_builder = protocol_stream_builder
            .skip_state_decode_failures(true)
            .set_tokens(all_tokens)
            .await;

        let stream = stream_builder
            .build()
            .await
            .into_diagnostic()
            .wrap_err("Failed to build protocol stream")?;
        tokio::pin!(stream);

        info!("Live testing started. Processing stream updates...");

        // Process stream updates sequentially
        while let Some(result) = stream.next().await {
            match result {
                Ok(update) => {
                    info!(
                        "Received protocol update with {} new pairs and {} states for block {}",
                        update.new_pairs.len(),
                        update.states.len(),
                        update.block_number
                    );

                    match self.protocol_components.write() {
                        Ok(mut components) => {
                            for (id, component) in update.new_pairs.iter() {
                                components.insert(id.clone(), component.clone());
                            }
                        }
                        Err(e) => {
                            error!("Failed to acquire write lock on protocol components: {:#}. Skipping component update.", e);
                        }
                    }

                    let protocol_components: HashMap<String, ProtocolComponentModel> = match self
                        .protocol_components
                        .read()
                    {
                        Ok(components) => update
                            .states
                            .keys()
                            .filter_map(|id| {
                                components
                                    .get(id)
                                    .map(|comp| (id.clone(), comp.clone()))
                            })
                            .collect(),
                        Err(e) => {
                            error!("Failed to acquire read lock on protocol components: {:#}. Using fallback to new_pairs only.", e);
                            // Fallback to the old behavior if we can't read the persistent state
                            update
                                .new_pairs
                                .iter()
                                .map(|(id, component)| (id.clone(), component.clone()))
                                .collect()
                        }
                    };

                    match strict {
                        Some(package) => {
                            let verdict = self
                                .check_strict_update(&update, &protocol_components, package, report)
                                .await;
                            tally.add(verdict);
                            if verdict.failed {
                                error!(
                                    "{} of the {} updates checked so far have a failed check",
                                    tally.failed, tally.checked
                                );
                            }
                            if verdict.unexecuted {
                                warn!(
                                    "The node did not serve the block of {} of the {} updates \
                                     checked so far, so their swaps were not executed",
                                    tally.unexecuted, tally.checked
                                );
                            }
                        }
                        None => {
                            self.run_legacy_update(&update, &protocol_components, config)
                                .await
                        }
                    }
                }
                Err(e) => {
                    error!("Stream error: {:#}", e);
                    // Continue processing instead of breaking - streams can have temporary errors
                }
            }
        }

        info!("Stream ended, live testing completed");
        Ok(())
    }

    /// The package's declarations, from its test yaml, for checking pools its tests do not list.
    fn package_expectations(&self) -> miette::Result<PackageExpectations> {
        let source = self
            .config_file_path
            .display()
            .to_string();
        let file = std::fs::File::open(&self.config_file_path)
            .into_diagnostic()
            .wrap_err_with(|| format!("Failed to open {source}"))?;
        PackageExpectations::from_yaml(file, &source)
    }

    /// Legacy full mode on one update: runs the ladder, executes its quotes at the update's block,
    /// and logs whatever fails.
    async fn run_legacy_update(
        &self,
        update: &Update,
        protocol_components: &HashMap<String, ProtocolComponentModel>,
        config: &IntegrationTestsConfig,
    ) {
        // Step 1: Run simulation get amount out
        let output = self.run_simulation(
            update,
            protocol_components,
            &[], // No skip filters for live testing
            &config.protocol_system,
            None,
        );
        if let Some(e) = output.failure() {
            error!("Failed to run simulation: {:#}", e);
        }
        let execution_data = output.into_executions();

        if execution_data.is_empty() {
            info!("No simulation data to execute for this update");
            return;
        }

        info!(
            "Gathered {} simulation entries, fetching the update's block...",
            execution_data.len()
        );

        // Step 2: Get the actual block from RPC
        let block = match self
            .rpc_provider
            .get_block(BlockNumberOrTag::Number(update.block_number))
            .await
        {
            Ok(block) => block,
            Err(e) => {
                error!("Failed to fetch block {}: {}", update.block_number, e);
                return;
            }
        };

        info!(
            "Fetched block {}, executing {} execution simulations...",
            block.header.number,
            execution_data.len()
        );

        // Step 3: Execute the batch against the real block
        match self
            .run_execution(execution_data, &block, &config.protocol_system)
            .await
        {
            Ok(_) => {
                info!("Batch execution completed successfully for block {}", block.header.number);
            }
            Err(e) => {
                error!("Batch execution failed for block {}: {}", block.header.number, e);
            }
        }
    }

    /// Strict full mode on one update: runs the ladder and the declared limits' checks, executes
    /// on the update's block state, in the next block's context for a protocol
    /// [`executes_in_next_block`] lists, and records every check at that block. Returns whether a
    /// check failed and whether the swaps were executed; a failed update is logged, naming its
    /// checks, and appended to `report`.
    ///
    /// At a block the node does not serve, the update is judged from the simulation alone, with
    /// `exec.ladder` not run. Executions that cannot be simulated fail every check that needs them,
    /// with the reason, so a package whose swaps cannot be executed fails rather than going
    /// unnoticed.
    async fn check_strict_update(
        &self,
        update: &Update,
        protocol_components: &HashMap<String, ProtocolComponentModel>,
        package: &PackageExpectations,
        report: Option<&Path>,
    ) -> UpdateVerdict {
        let block_number = update.block_number;
        let declared = declared_limits_of(update, protocol_components, package);
        let output = self.run_simulation(
            update,
            protocol_components,
            &[],
            &package.protocol_system,
            Some(&declared),
        );
        let inputs = output.all_executions();
        let executions = if inputs.is_empty() {
            UpdateExecutions::Nothing
        } else {
            match self
                .rpc_provider
                .get_block(BlockNumberOrTag::Number(block_number))
                .await
            {
                Ok(block) => UpdateExecutions::Ran(
                    self.simulate_executions(
                        inputs,
                        &block,
                        &package.protocol_system,
                        Harness::Strict,
                    )
                    .await,
                ),
                Err(e) => {
                    warn!(
                        "The node does not serve block {block_number}, so its swaps are not \
                         executed; judging the update from the simulation alone: {e}"
                    );
                    UpdateExecutions::Unserved(format!("{e:#}"))
                }
            }
        };
        let unexecuted = matches!(executions, UpdateExecutions::Unserved(_));
        let checks = judge_strict_update(block_number, &output, executions, &package.tolerances());
        let Finished { outcome, results, drift } = checks.finish();
        let Err(failed) = outcome else {
            if unexecuted {
                info!("Block {block_number}: every check that ran passed; nothing was executed");
            } else {
                info!("Block {block_number}: every check passed");
            }
            return UpdateVerdict { failed: false, unexecuted };
        };
        error!("Block {block_number}: {failed}");
        if let Some(path) = report {
            let appended = Report {
                package: self.protocol.clone(),
                chain: self.chain.to_string(),
                harness: Harness::Strict,
                results,
                drift: drift.into_iter().collect(),
            }
            .append_line(path);
            match appended {
                Ok(()) => {
                    info!("Appended the checks of block {block_number} to {}", path.display())
                }
                Err(e) => error!("{e:#}"),
            }
        }
        UpdateVerdict { failed: true, unexecuted }
    }

    fn run_tests_in_range(
        &self,
        config: &IntegrationTestsConfig,
        substreams_yaml_path: &PathBuf,
        test_type: &TestTypeRange,
        terminal_width: usize,
    ) -> miette::Result<()> {
        let tests = match &test_type.match_test {
            Some(filter) => config
                .tests
                .iter()
                .filter(|test| test.name.contains(filter))
                .collect::<Vec<&IntegrationTest>>(),
            None => config
                .tests
                .iter()
                .collect::<Vec<&IntegrationTest>>(),
        };
        let tests_count = tests.len();
        if tests_count == 0 {
            return match &test_type.match_test {
                Some(filter) => Err(miette!(
                    "No test in {} matches --match-test '{}'",
                    self.config_file_path.display(),
                    filter
                )),
                None => Err(miette!("{} defines no tests", self.config_file_path.display())),
            };
        }

        info!("Running {} tests on Chain {}...\n", tests_count, self.chain);

        let mut failed_tests: Vec<String> = Vec::new();
        let mut report = Report {
            package: self.protocol.clone(),
            chain: self.chain.to_string(),
            harness: config.harness,
            results: Vec::new(),
            drift: Vec::new(),
        };

        for (idx, test) in tests.iter().enumerate() {
            info!("TEST {}: {}", idx + 1, test.name);
            let initialized_accounts = config
                .initialized_accounts
                .iter()
                .chain(&test.initialized_accounts)
                .flatten()
                .map(InitializedAccount::indexer_spec)
                .collect();
            let tycho_runner = self
                .runtime
                .block_on(self.tycho_runner(initialized_accounts))?;
            let mut checks = Checks::new(config.harness, &test.name);
            if self.reuse_last_sync {
                info!("Skipping indexing and using existent DB")
            } else {
                let indexed =
                    build_spkg(substreams_yaml_path, Some(test.start_block), self.prebuilt_wasm)
                        .wrap_err("Failed to build spkg")
                        .and_then(|spkg_path| {
                            tycho_runner
                                .run_tycho(
                                    &spkg_path,
                                    test.start_block,
                                    test.stop_block,
                                    &config.protocol_type_names,
                                    &config.protocol_system,
                                    config.module_name.as_deref(),
                                )
                                .wrap_err("Failed to run Tycho")
                        });
                if let Err(e) = indexed {
                    checks.fail(CheckId::Index, &e);
                    let result = report.add_test(checks.finish(), Err(e));
                    Self::write_report(test_type, &report)?;
                    return result;
                }
            }
            let rpc_server = tycho_runner.start_rpc_server();
            let result = match self
                .runtime
                .block_on(self.last_indexed_block(&config.protocol_system))
                .and_then(|last_indexed| snapshot_block(last_indexed, test.stop_block))
            {
                Ok(block) => {
                    info!(
                        "Reading the snapshot at block {block}, the last one the indexer committed \
                         (stop block {})",
                        test.stop_block
                    );
                    let run = self.run_test(test, config, block, &mut checks);
                    report.add_test(checks.finish(), run)
                }
                Err(e) => {
                    checks.fail(CheckId::Index, &e);
                    report.add_test(checks.finish(), Err(e))
                }
            };
            match result {
                Ok(_) => {
                    info!("✅ {} passed\n", test.name);
                }
                Err(e) => {
                    failed_tests.push(test.name.clone());
                    error!("❗️{} failed: {:#}\n", test.name, e);
                }
            }
            TychoRunner::stop_rpc_server(rpc_server)?;
            info!("{}\n", "-".repeat(terminal_width));
        }

        Self::write_report(test_type, &report)?;

        info!("Tests finished!");
        info!("Passed {}/{}\n", tests_count - failed_tests.len(), tests_count);
        if !failed_tests.is_empty() {
            Err(miette!("Failed tests: {}", failed_tests.join(", ")))
        } else {
            Ok(())
        }
    }

    /// Runs the checks of one test on the snapshot at `block`, recording each in `checks`.
    ///
    /// In legacy mode the first failing check returns its error. In strict mode every check that
    /// does not depend on a failed one still runs, and the caller reads the outcome from `checks`.
    fn run_test(
        &self,
        test: &IntegrationTest,
        config: &IntegrationTestsConfig,
        block: u64,
        checks: &mut Checks,
    ) -> miette::Result<()> {
        let expected_ids = test
            .expected_components
            .iter()
            .map(|c| c.base.id.to_lowercase())
            .collect::<Vec<String>>();
        // Strict: the components whose balances are declared to feed only TVL, which the runner
        // verifies by quoting them again with their balances scaled down.
        let tvl_only: Vec<(String, &DeclaredTolerance)> = match config.harness {
            Harness::Strict => test
                .expected_components
                .iter()
                .filter_map(|component| {
                    component
                        .tvl_only
                        .as_ref()
                        .map(|declared| (component.base.id.clone(), declared))
                })
                .collect(),
            Harness::Legacy => Vec::new(),
        };

        let Some((header, (protocol_components, snapshot, all_tokens))) =
            checks.run(CheckId::Index, || {
                // The header carries the timestamp the decoder and the execution run with.
                let header = self
                    .runtime
                    .block_on(
                        self.rpc_provider
                            .get_block_header(block),
                    )
                    .wrap_err("Failed to get block header")?;
                let fetched =
                    self.fetch_from_tycho_rpc(&config.protocol_system, expected_ids, block)?;
                Ok((header, fetched))
            })?
        else {
            for id in [
                CheckId::StateComponents,
                CheckId::StateExcluded,
                CheckId::Balances,
                CheckId::Decode,
                CheckId::SimLadder,
                CheckId::ExecLadder,
            ] {
                checks.not_run(id, CheckId::Index);
            }
            if !tvl_only.is_empty() {
                checks.not_run(CheckId::BalancesTvlOnly, CheckId::Index);
            }
            checks.limits_not_run(CheckId::Index);
            return Ok(());
        };

        let response_protocol_states_by_id: HashMap<String, ProtocolComponentState> = snapshot
            .states
            .clone()
            .into_iter()
            .map(|(id, component_with_state)| (id.to_lowercase(), component_with_state.state))
            .collect();

        let tokens_by_component: HashMap<String, Vec<Token>> = protocol_components
            .iter()
            .map(|component| {
                let tokens = component
                    .tokens
                    .iter()
                    .filter_map(|token| all_tokens.get(token).cloned())
                    .collect();
                (component.id.clone(), tokens)
            })
            .collect();

        checks.run(CheckId::StateComponents, || {
            Self::validate_state(
                &test.expected_components,
                &protocol_components,
                &response_protocol_states_by_id,
            )
        })?;
        checks.run(CheckId::StateExcluded, || {
            Self::validate_excluded_components(&test.excluded_components, &protocol_components)
        })?;

        if config.harness == Harness::Strict {
            // `from_yaml` rejected a package-level skip, and a missing lens unless every
            // component skips the check.
            let lens = config
                .balance_lens
                .as_deref()
                .map(|name| self.build_balance_lens(name))
                .transpose();
            record_strict_balances(checks, lens, &test.expected_components, |component, lens| {
                self.check_component_balances(
                    component,
                    lens,
                    &protocol_components,
                    &response_protocol_states_by_id,
                    &all_tokens,
                    block,
                )
            })?;
        } else if let Some(reason) = config.skip_balance_check.reason() {
            info!("Skipping balance check: {reason}");
            checks.skip(CheckId::Balances, reason);
        } else {
            checks.run(CheckId::Balances, || {
                self.validate_token_balances(
                    &tokens_by_component,
                    &response_protocol_states_by_id,
                    block,
                )?;
                info!("All token balances match the values found onchain");
                Ok(())
            })?;
        }

        let ladder_skips = record_ladder_skips(&test.expected_components, checks);
        if config.harness == Harness::Strict {
            for component in &test.expected_components {
                if let Some(reason) = component.skip_simulation.reason() {
                    for limit_check in CheckId::LIMITS {
                        checks.skip_component(limit_check, &component.base.id, reason);
                    }
                }
            }
        }

        let adapter_contract_path = || {
            self.get_adapter_contract_path(
                config.adapter_contract.as_deref(),
                config
                    .adapter_build_signature
                    .as_deref(),
                config.adapter_build_args.as_deref(),
            )
        };
        // The copy with scaled-down balances holds only the `tvl_only` components, and is decoded
        // first: VM states read a shared database each decode replaces, so the original decode
        // below must come last for the ladders to run on it.
        let scaled = (!tvl_only.is_empty()).then(|| {
            let mut scaled = snapshot.clone();
            let ids: Vec<String> = tvl_only
                .iter()
                .map(|(id, _)| id.clone())
                .collect();
            let changed = tvl_only::scale_balances(&mut scaled, &ids);
            let decoded = adapter_contract_path().and_then(|path| {
                self.decode_snapshot(
                    &config.protocol_system,
                    &header,
                    scaled,
                    all_tokens.clone(),
                    path.as_deref(),
                    self.vm_simulation_traces,
                )
            });
            (decoded, changed)
        });

        let Some(update) = checks.run(CheckId::Decode, || {
            let adapter_contract_path_str = adapter_contract_path()?;
            let update = self.decode_snapshot(
                &config.protocol_system,
                &header,
                snapshot,
                all_tokens,
                adapter_contract_path_str.as_deref(),
                self.vm_simulation_traces,
            )?;
            let undecoded = undecoded_components(&test.expected_components, update.states.keys());
            ensure!(
                undecoded.is_empty(),
                "Expected components failed to decode, see the StateDecodingFailure warnings: {}",
                undecoded.join(", ")
            );
            Ok(update)
        })?
        else {
            checks.not_run(CheckId::SimLadder, CheckId::Decode);
            checks.not_run(CheckId::ExecLadder, CheckId::Decode);
            if scaled.is_some() {
                checks.not_run(CheckId::BalancesTvlOnly, CheckId::Decode);
            }
            checks.limits_not_run(CheckId::Decode);
            return Ok(());
        };

        if let Some((decoded, changed)) = &scaled {
            for (id, declared) in &tvl_only {
                let failures = match decoded {
                    Ok(scaled) => tvl_only::check(id, &update, scaled, changed, |limit| {
                        executable_max_input(limit).amount
                    }),
                    Err(e) => vec![format!(
                        "decoding the snapshot with scaled-down balances failed: {e:#}"
                    )],
                };
                checks.record_balances(CheckId::BalancesTvlOnly, id, Some(declared), &failures);
            }
        }

        let protocol_components_simulation: HashMap<String, ProtocolComponentModel> =
            update.new_pairs.clone();

        // Strict mode tests each direction's limit as declared; `from_yaml` made sure every
        // direction of every expected component has a declaration.
        let declared_limits: Option<DeclaredLimits> =
            (config.harness == Harness::Strict).then(|| {
                test.expected_components
                    .iter()
                    .flat_map(|component| {
                        component_directions(component)
                            .into_iter()
                            .filter_map(move |direction| {
                                let (limits, by) = config.declaration_for(component, &direction)?;
                                let key = (component.base.id.to_lowercase(), direction);
                                Some((key, (limits.clone(), by)))
                            })
                    })
                    .collect()
            });
        if let Some(declared) = &declared_limits {
            // A reviewer sees at a glance how many directions pass on a soft or under_cap claim.
            let counts = declared
                .values()
                .counts_by(|(limits, _)| limits.kind());
            info!(
                "[{}] limits: {} hard, {} soft, {} under_cap",
                test.name,
                counts
                    .get(&LimitKind::Hard)
                    .unwrap_or(&0),
                counts
                    .get(&LimitKind::Soft)
                    .unwrap_or(&0),
                counts
                    .get(&LimitKind::UnderCap)
                    .unwrap_or(&0)
            );
        }

        if let Some(reason) = ladder_skips.simulation {
            checks.skip(CheckId::SimLadder, reason);
            checks.skip(CheckId::ExecLadder, reason);
            checks.limits_skipped(reason);
            return Ok(());
        }

        // A component whose ladder fails fails `sim.ladder`; in strict mode the other components
        // are still executed and their limits checked, and legacy mode stops here.
        let output = self.run_simulation(
            &update,
            &protocol_components_simulation,
            &test.expected_components,
            &config.protocol_system,
            declared_limits.as_ref(),
        );
        checks.run(CheckId::SimLadder, || output.failure().map_or(Ok(()), Err))?;
        if output.failure().is_some() && !output.has_executions() {
            checks.not_run(CheckId::ExecLadder, CheckId::SimLadder);
            return record_strict_executions(&output, None, &config.tolerances(), None, checks);
        }

        let execution_skip_reason = ladder_skips.execution;
        if declared_limits.is_some() {
            return self.check_strict_executions(
                &output,
                &header,
                &config.protocol_system,
                &config.tolerances(),
                execution_skip_reason,
                checks,
            );
        }
        if let Some(reason) = execution_skip_reason {
            checks.skip(CheckId::ExecLadder, reason);
            return Ok(());
        }

        let executed = self
            .runtime
            .block_on(self.execute_inputs(
                output.into_executions(),
                &header,
                &config.protocol_system,
            ));
        // Noted before the check, so a failing run still reports how far off it was.
        if let Ok((inputs, results)) = &executed {
            observe_executions(checks, inputs, results);
        }
        checks.run(CheckId::ExecLadder, || {
            let (inputs, results) = executed?;
            check_executions_match(&inputs, &results, &config.tolerances())
        })?;

        Ok(())
    }

    /// Writes `report` to the path the range command was given, if it was given one.
    fn write_report(test_type: &TestTypeRange, report: &Report) -> miette::Result<()> {
        let Some(path) = &test_type.report else {
            return Ok(());
        };
        report.write(path)?;
        info!("Wrote the test report to {}", path.display());
        Ok(())
    }

    /// Host and port of the spawned tycho-indexer server, e.g. `localhost:4242`.
    fn tycho_host(&self) -> String {
        format!("localhost:{}", self.tycho_server_port)
    }

    /// HTTP URL of the spawned tycho-indexer server, e.g. `http://localhost:4242`.
    fn tycho_http_url(&self) -> String {
        format!("http://{}", self.tycho_host())
    }

    async fn empty_database(&self) -> miette::Result<()> {
        // Split the URL into the server part and the database name. We must connect without the
        // database name because we cannot drop a database that we are currently connected to.
        let (base_url, db_name) = match self.db_url.rfind('/') {
            Some(pos) => (&self.db_url[..pos], &self.db_url[pos + 1..]),
            None => (self.db_url.as_str(), ""),
        };
        if db_name.is_empty() {
            return Err(miette!(
                "Database URL '{}' has no database name; expected e.g. \
                 postgres://user:password@host:port/db_name",
                self.db_url
            ));
        }
        let (client, connection) = tokio_postgres::connect(base_url, NoTls)
            .await
            .into_diagnostic()?;

        // Spawn the connection handler
        tokio::spawn(async move {
            if let Err(e) = connection.await {
                eprintln!("Database connection error: {:#}", e);
            }
        });

        // Identifiers cannot be bound as query parameters; quote them, escaping embedded quotes.
        let quoted_name = format!("\"{}\"", db_name.replace('"', "\"\""));
        client
            .execute(&format!("DROP DATABASE IF EXISTS {quoted_name} WITH (FORCE)"), &[])
            .await
            .into_diagnostic()?;
        client
            .execute(&format!("CREATE DATABASE {quoted_name}"), &[])
            .await
            .into_diagnostic()?;

        Ok(())
    }

    /// Returns the last main-chain block committed by the protocol's extractor on this chain,
    /// or `None` when it has no committed extraction state.
    ///
    /// Stopgap: `tycho-indexer run` does not wait for its final commit before exiting, so the
    /// committed block is `stop_block` or `stop_block + 1` depending on how fast the stream
    /// ends. Once the indexer commits through its stop block on stream end, read at
    /// `stop_block` and remove this query, which depends on the indexer's private storage schema.
    async fn last_indexed_block(&self, protocol_system: &str) -> miette::Result<Option<u64>> {
        let (client, connection) = tokio_postgres::connect(&self.db_url, NoTls)
            .await
            .into_diagnostic()
            .wrap_err("Failed to connect to the test database")?;

        tokio::spawn(async move {
            if let Err(e) = connection.await {
                eprintln!("Database connection error: {:#}", e);
            }
        });

        let row = client
            .query_opt(
                "SELECT b.number FROM extraction_state e \
                 JOIN chain c ON c.id = e.chain_id \
                 JOIN block b ON b.id = e.block_id AND b.chain_id = e.chain_id \
                 WHERE c.name = $1 AND e.name = $2 AND b.main",
                &[&self.chain.to_string(), &protocol_system],
            )
            .await
            .into_diagnostic()
            .wrap_err_with(|| {
                format!(
                    "Failed to query the last indexed block for {protocol_system} on {}",
                    self.chain
                )
            })?;
        row.map(|row| u64::try_from(row.get::<_, i64>(0)))
            .transpose()
            .into_diagnostic()
    }

    async fn tycho_runner(&self, initialized_accounts: Vec<String>) -> miette::Result<TychoRunner> {
        if !self.reuse_last_sync {
            self.empty_database()
                .await
                .wrap_err("Failed to empty the database")?;
        }
        Ok(TychoRunner::new(
            self.chain,
            self.db_url.to_string(),
            self.tycho_server_port,
            initialized_accounts,
        ))
    }

    fn run_tvl_import(&self) -> miette::Result<()> {
        debug!("Running token price import for chain: {}", self.chain);

        const IMPORT_SCRIPT: &str = include_str!("../scripts/import_token_prices.sh");
        const TVL_SCRIPT: &str = include_str!("../scripts/update_component_tvl.sh");

        let temp_dir = std::env::temp_dir();
        let import_script_path = temp_dir.join("import_token_prices.sh");

        std::fs::write(&import_script_path, IMPORT_SCRIPT)
            .into_diagnostic()
            .wrap_err("Failed to write import_token_prices.sh to temp directory")?;

        let import_output = std::process::Command::new("bash")
            .arg(&import_script_path)
            .arg("--chain")
            .arg(self.chain.to_string())
            .arg("--db-url")
            .arg(&self.db_url)
            .output()
            .into_diagnostic()
            .wrap_err("Failed to execute import_token_prices.sh")?;

        if !import_output.status.success() {
            let stderr = String::from_utf8_lossy(&import_output.stderr);
            let stdout = String::from_utf8_lossy(&import_output.stdout);
            error!("Token price import failed: {}, {}", stderr, stdout);
            return Err(miette::miette!("Token price import failed: {}, {}", stderr, stdout));
        }

        let stdout = String::from_utf8_lossy(&import_output.stdout);
        debug!("Imported token prices successfully:\n{}", stdout);

        // Step 2: Update component TVL
        debug!("Running component TVL update");

        let tvl_script_path = temp_dir.join("update_component_tvl.sh");

        std::fs::write(&tvl_script_path, TVL_SCRIPT)
            .into_diagnostic()
            .wrap_err("Failed to write update_component_tvl.sh to temp directory")?;

        let tvl_output = std::process::Command::new("bash")
            .arg(&tvl_script_path)
            .arg("--db-url")
            .arg(&self.db_url)
            .output()
            .into_diagnostic()
            .wrap_err("Failed to execute update_component_tvl.sh")?;

        if !tvl_output.status.success() {
            let stderr = String::from_utf8_lossy(&tvl_output.stderr);
            let stdout = String::from_utf8_lossy(&tvl_output.stdout);
            error!("Component TVL update failed: {}, {}", stderr, stdout);
            return Err(miette::miette!("Component TVL update failed: {}", stderr));
        }

        let stdout = String::from_utf8_lossy(&tvl_output.stdout);
        debug!("Updated component TVL successfully:\n{}", stdout);

        info!("TVL import completed successfully");
        Ok(())
    }

    /// Fetches protocol data from the Tycho RPC server for validation and decoding.
    ///
    /// Retrieves the protocol's components, then the snapshot of the expected components at
    /// `block`, including the contracts and storage slots their traced entry points access.
    ///
    /// # Arguments
    /// * `protocol_system` - The protocol system identifier (e.g., "uniswap_v2", "balancer_v2")
    /// * `expected_component_ids` - Lowercase ids of the components to snapshot; empty means all of
    ///   the protocol's components
    /// * `block` - The block number to fetch the snapshot at
    ///
    /// # Returns
    /// A tuple containing:
    /// - `Vec<ProtocolComponent>` - Every component of the protocol system
    /// - `Snapshot` - States and contract storage of the expected components at `block`
    /// - `HashMap<Bytes, Token>` - All tokens on the chain, by address
    fn fetch_from_tycho_rpc(
        &self,
        protocol_system: &str,
        expected_component_ids: Vec<String>,
        block: u64,
    ) -> miette::Result<(Vec<ProtocolComponent>, Snapshot, HashMap<Bytes, Token>)> {
        info!("Fetching protocol data from Tycho at block {block}...");

        // Create Tycho client for the RPC server
        let tycho_client = TychoClient::new(&self.tycho_http_url(), None)
            .into_diagnostic()
            .wrap_err("Failed to create Tycho client")?;

        let chain = self.chain;

        // Fetch data from Tycho RPC. We use block_on to avoid using async functions on the testing
        // module, in order to simplify debugging
        let protocol_components = self
            .runtime
            .block_on(tycho_client.get_protocol_components(protocol_system, chain))
            .into_diagnostic()
            .wrap_err("Failed to get protocol components")?;

        // If no expected component IDs are provided, use all components from the protocol
        let expected_component_ids = if expected_component_ids.is_empty() {
            protocol_components
                .iter()
                .map(|c| c.id.to_lowercase())
                .collect::<Vec<String>>()
        } else {
            expected_component_ids
        };

        let traced_entry_points = self
            .runtime
            .block_on(tycho_client.get_traced_entry_points(
                protocol_system,
                expected_component_ids.clone(),
                chain,
            ))
            .into_diagnostic()
            .wrap_err("Failed to get trace points")?;

        // Create a map of component IDs to components for easy lookup
        let mut components_by_id: HashMap<String, ProtocolComponent> = protocol_components
            .clone()
            .into_iter()
            .map(|c| (c.id.to_lowercase(), c))
            .collect();
        if !expected_component_ids.is_empty() {
            components_by_id.retain(|id, _| expected_component_ids.contains(id))
        };

        let contract_ids: Vec<Bytes> = protocol_components
            .clone()
            .into_iter()
            .flat_map(|component| component.contract_addresses)
            .chain(
                traced_entry_points
                    .values()
                    .flatten()
                    .flat_map(|(_, results)| results.accessed_slots.keys().cloned()),
            )
            .collect();

        let snapshot = self
            .runtime
            .block_on(tycho_client.get_snapshots(
                chain,
                block,
                protocol_system,
                &components_by_id,
                &contract_ids,
                &traced_entry_points,
            ))
            .into_diagnostic()
            .wrap_err("Failed to get snapshot")?;

        debug!("Found {} protocol components", components_by_id.len());
        debug!("Found {} protocol states", snapshot.states.len());
        debug!("Found {} traced entry points", traced_entry_points.len());

        let all_tokens = self
            .runtime
            .block_on(tycho_client.get_tokens(self.chain, None, None))
            .into_diagnostic()
            .wrap_err("Failed to get tokens")?;
        debug!("Loaded {} tokens", all_tokens.len());

        Ok((protocol_components, snapshot, all_tokens))
    }

    fn decode_snapshot(
        &self,
        protocol_system: &str,
        block: &Block,
        snapshot: Snapshot,
        all_tokens: HashMap<Bytes, Token>,
        adapter_contract_path: Option<&Path>,
        vm_simulation_traces: bool,
    ) -> miette::Result<Update> {
        // Clear the shared database state to ensure test isolation
        // This prevents state from previous tests from affecting the current test
        tycho_simulation::evm::engine_db::SHARED_TYCHO_DB
            .clear()
            .into_diagnostic()?;

        let protocol_stream_builder =
            ProtocolStreamBuilder::new("", self.chain).skip_state_decode_failures(true);

        let mut decoder_context = DecoderContext::new().vm_traces(vm_simulation_traces);
        if let Some(vm_adapter_path) = adapter_contract_path {
            if let Some(path_str) = vm_adapter_path.to_str() {
                decoder_context = decoder_context.vm_adapter_path(path_str);
            }
        }
        let protocol_stream_builder = register_protocol(
            protocol_stream_builder,
            protocol_system,
            self.chain,
            decoder_context,
        );

        let decoder = protocol_stream_builder.get_decoder();
        initialize_hook_handlers().into_diagnostic()?;

        let state_msgs: HashMap<String, StateSyncMessage<BlockHeader>> = HashMap::from([(
            String::from(protocol_system),
            StateSyncMessage {
                header: BlockHeader {
                    hash: (*block.hash()).into(),
                    number: block.number(),
                    parent_hash: Bytes::default(),
                    revert: false,
                    timestamp: block.header.timestamp,
                    partial_block_index: None,
                },
                snapshots: snapshot,
                deltas: None,
                removed_components: HashMap::new(),
            },
        )]);

        self.runtime
            .block_on(decoder.set_tokens(all_tokens));

        let message: FeedMessage = FeedMessage { state_msgs, sync_states: Default::default() };

        let block_msg = self
            .runtime
            .block_on(decoder.decode(&message))
            .into_diagnostic()
            .wrap_err("Failed to decode message")?;
        debug!("Decoded message for block {}", block_msg.block_number);
        debug!("Update contains {} component states", block_msg.states.len());

        Ok(block_msg)
    }

    /// Validates that the protocol components retrieved from Tycho match the expected
    /// configuration.
    ///
    /// This method compares each expected component from the test configuration against
    /// the actual components found in the protocol state update. It ensures that all
    /// expected components are present and their properties (tokens, addresses, fees, etc.)
    /// match the expected values.
    ///
    /// # Arguments
    /// * `expected_components` - Vector of expected protocol components with their test
    ///   configuration
    /// * `protocol_components` - HashMap of component ID to component. These components are the raw
    ///   Tycho RPC response ones. Not the ones from tycho simulation
    /// * `states` - The indexed state of each component, by lowercase component ID
    ///
    /// # Returns
    /// Returns `Ok(())` if all expected components are found and match their expected state.
    ///
    /// # Errors
    /// Returns an error if:
    /// - Any expected component is missing from the Tycho state
    /// - Any component's properties don't match the expected values (shows detailed diff)
    fn validate_state(
        expected_components: &Vec<ProtocolComponentWithTestConfig>,
        protocol_components: &[ProtocolComponent],
        states: &HashMap<String, ProtocolComponentState>,
    ) -> miette::Result<()> {
        if expected_components.is_empty() {
            debug!("No expected components defined for this test. Skipping state validation.");
            return Ok(());
        }

        let protocol_components_by_id: HashMap<String, ProtocolComponent> = protocol_components
            .iter()
            .map(|component| (component.id.clone().to_lowercase(), component.clone()))
            .collect();
        debug!("Validating {:?} expected components", expected_components.len());
        for expected_component in expected_components {
            let component_id = expected_component
                .base
                .id
                .to_lowercase();

            let component = protocol_components_by_id
                .get(&component_id)
                .ok_or_else(|| miette!("Component {:?} was not found on Tycho", component_id))?;

            let diff = expected_component
                .base
                .compare(component, true);
            match diff {
                Some(diff) => {
                    return Err(miette!(
                        "Component {} does not match the expected state:\n{}",
                        component_id,
                        diff
                    ));
                }
                None => {
                    info!("Component {} matches the expected state", component_id);
                }
            }
            if expected_component
                .base
                .state_attributes
                .is_empty()
            {
                continue;
            }
            let state = states
                .get(&component_id)
                .ok_or_else(|| miette!("Component {component_id} has no indexed state"))?;
            if let Some(diff) = expected_component
                .base
                .compare_state_attributes(&state.attributes)
            {
                return Err(miette!(
                    "Component {component_id} does not match the expected state:\n{diff}"
                ));
            }
        }
        info!(
            "All expected components were successfully found on Tycho and match the expected state"
        );
        Ok(())
    }

    fn validate_excluded_components(
        excluded_components: &[String],
        protocol_components: &[ProtocolComponent],
    ) -> miette::Result<()> {
        if excluded_components.is_empty() {
            return Ok(());
        }

        let indexed_ids: HashSet<String> = protocol_components
            .iter()
            .map(|c| c.id.to_lowercase())
            .collect();

        for excluded_id in excluded_components {
            let excluded = excluded_id.to_lowercase();
            if indexed_ids.contains(&excluded) {
                return Err(miette!(
                    "Component {excluded_id} was indexed but is listed in excluded_components"
                ));
            }
            info!("Component {excluded_id} correctly absent from Tycho output");
        }

        Ok(())
    }

    /// Runs the ladder on `update` for the expected components, honoring their skips.
    fn run_simulation(
        &self,
        update: &Update,
        protocol_components: &HashMap<String, ProtocolComponentModel>,
        expected_components: &[ProtocolComponentWithTestConfig],
        protocol_system: &str,
        declared_limits: Option<&DeclaredLimits>,
    ) -> LadderOutput {
        ladder::run_ladder(
            self.chain,
            update,
            protocol_components,
            ladder::Skips {
                simulation: &skip_reasons(expected_components, |c| &c.skip_simulation),
                execution: &skip_reasons(expected_components, |c| &c.skip_execution),
            },
            protocol_system,
            declared_limits,
        )
    }

    /// Simulates executing trades through RPC requests using historical block data
    /// and validates the accuracy of the Tycho simulation predictions.
    ///
    /// tycho-test splits the executions into JSON-RPC batches of at most 30 calls, a few in flight
    /// at once, to stay under the RPC's request size limit with large state overwrites.
    ///
    /// # Arguments
    /// * `execution_data` - HashMap of simulation IDs to TychoExecutionInput data
    /// * `block` - The historical block to use for execution testing
    /// * `protocol_system` - The protocol system identifier
    ///
    /// # Errors
    /// Returns an error if an execution cannot be simulated, reverts, or differs from its
    /// simulation by more than 0.5%, the legacy tolerance, whatever the package declares.
    async fn run_execution(
        &self,
        execution_data: HashMap<String, TychoExecutionInput>,
        block: &Block,
        protocol_system: &str,
    ) -> miette::Result<()> {
        let (inputs, results) = self
            .execute_inputs(execution_data, block, protocol_system)
            .await?;
        check_executions_match(&inputs, &results, &ExecutionTolerances::legacy())
    }

    /// Simulates executing every input, returning the inputs and their results.
    async fn execute_inputs(
        &self,
        execution_data: HashMap<String, TychoExecutionInput>,
        block: &Block,
        protocol_system: &str,
    ) -> miette::Result<(HashMap<String, TychoExecutionInput>, HashMap<String, TychoExecutionResult>)>
    {
        if execution_data.is_empty() {
            info!("No execution data to process");
            return Ok((HashMap::new(), HashMap::new()));
        }

        let results = self
            .simulate_executions(execution_data.clone(), block, protocol_system, Harness::Legacy)
            .await?;
        Ok((execution_data, results))
    }

    /// Simulates executing every input on `block`'s state, keyed like the inputs, in the next
    /// block's context when [`should_execute_in_next_block`] says so and in `block`'s own
    /// otherwise. tycho-test splits them into JSON-RPC batches.
    async fn simulate_executions(
        &self,
        inputs: HashMap<String, TychoExecutionInput>,
        block: &Block,
        protocol_system: &str,
        harness: Harness,
    ) -> miette::Result<HashMap<String, TychoExecutionResult>> {
        if inputs.is_empty() {
            return Ok(HashMap::new());
        }
        let rpc_tools = RPCTools::new(self.rpc_provider.url.as_ref(), &self.chain).await?;
        let router_overwrites_data =
            execution::create_router_overwrites_data(self.chain, protocol_system)?;

        info!("Executing {} simulations ...", inputs.len());

        let results = if should_execute_in_next_block(harness, self.chain, protocol_system) {
            simulate_swap_transaction_next_block(
                &rpc_tools,
                inputs,
                block,
                router_overwrites_data,
                self.chain.block_time_secs(),
            )
            .await
        } else {
            simulate_swap_transaction(&rpc_tools, inputs, block, router_overwrites_data).await
        };
        results.map_err(|(error, _, _)| error)
    }

    /// Strict mode's execution checks: the ladder, then per direction the quote at the limit,
    /// the swap one unit past it (reverting past a hard limit, executing past an under-cap one),
    /// and the max output. Every execution is simulated in one call to
    /// [`Self::simulate_executions`], which splits them into JSON-RPC batches, and each limit check
    /// is recorded per component and direction. With `execution_skip_reason`, the
    /// reason every component skips execution, the ladder is recorded as skipped.
    fn check_strict_executions(
        &self,
        output: &LadderOutput,
        block: &Block,
        protocol_system: &str,
        tolerances: &ExecutionTolerances,
        execution_skip_reason: Option<&str>,
        checks: &mut Checks,
    ) -> miette::Result<()> {
        let executed = self
            .runtime
            .block_on(self.simulate_executions(
                output.all_executions(),
                block,
                protocol_system,
                Harness::Strict,
            ));
        record_strict_executions(output, Some(executed), tolerances, execution_skip_reason, checks)
    }

    /// Strict: checks an expected component's indexed balances against what the package's lens
    /// reads on chain at `block`, exactly or within its `tvl_only`. Returns every failure, empty
    /// when all its balances match.
    fn check_component_balances(
        &self,
        expected: &ProtocolComponentWithTestConfig,
        lens: &balances::Lens,
        indexed_components: &[ProtocolComponent],
        states: &HashMap<String, ProtocolComponentState>,
        all_tokens: &HashMap<Bytes, Token>,
        block: u64,
    ) -> Vec<String> {
        let id = expected.base.id.to_lowercase();
        let (Some(indexed), Some(state)) = (
            indexed_components
                .iter()
                .find(|component| component.id.to_lowercase() == id),
            states.get(&id),
        ) else {
            return vec!["the component is not in the snapshot".to_string()];
        };
        let tokens: Vec<(Bytes, String)> = indexed
            .tokens
            .iter()
            .map(|address| {
                let symbol = all_tokens
                    .get(address)
                    .map_or_else(|| address.to_string(), |token| token.symbol.clone());
                (address.clone(), symbol)
            })
            .collect();
        let component = balances::Component {
            id: &id,
            tokens: &tokens,
            balances: &state.balances,
            static_attributes: &indexed.static_attributes,
            state_attributes: &state.attributes,
        };
        balances::check_component(
            &component,
            lens,
            expected.tvl_only.as_ref(),
            &RpcChain { runner: self, block },
        )
    }

    /// Validate that the token balances of the components match the values
    /// on-chain, extracted by querying the token balances using a node.
    fn validate_token_balances(
        &self,
        component_tokens: &HashMap<String, Vec<Token>>,
        protocol_states_by_id: &HashMap<String, ProtocolComponentState>,
        block: u64,
    ) -> miette::Result<()> {
        for (id, component) in protocol_states_by_id.iter() {
            let tokens = component_tokens.get(id);
            if let Some(tokens) = tokens {
                for token in tokens {
                    let mut balance: U256 = U256::from(0);
                    let bal = component.balances.get(&token.address);
                    if let Some(bal) = bal {
                        let bal = bal.clone().into();
                        balance = bytes_to_u256(bal);
                    }

                    info!(
                        "Validating token balance for component {} and token {}",
                        id, token.symbol
                    );
                    let token_address = bytes_to_address(&token.address).into_diagnostic()?;
                    let component_address = Address::from_str(id.as_str())
                        .into_diagnostic()
                        .wrap_err("Failed to parse component address")?;
                    let node_balance =
                        self.runtime
                            .block_on(self.rpc_provider.get_token_balance(
                                token_address,
                                component_address,
                                block,
                            ))?;
                    if balance != node_balance {
                        return Err(miette!(
                            "Token balance mismatch for component {id} and token {}. Balance: {balance}, Node balance: {node_balance}",
                            token.symbol
                        ));
                    }
                    info!(
                        "Token balance for component {} and token {} matches the expected value",
                        id, token.symbol
                    );
                }
            } else {
                return Err(miette!("Couldn't find tokens for component {}", id,));
            }
        }
        Ok(())
    }

    /// Builds the balance lens `name` from `protocols/adapter-integration/evm/src/` and reads its
    /// runtime bytecode. It is built every time, so a changed lens is never read stale; forge
    /// recompiles only what changed.
    fn build_balance_lens(&self, name: &str) -> miette::Result<balances::Lens> {
        let path = self
            .adapter_contract_builder
            .build_target(name, None, None)
            .wrap_err_with(|| format!("Failed to build the balance lens {name}"))?;
        let code = std::fs::read(&path)
            .into_diagnostic()
            .wrap_err_with(|| format!("Failed to read {}", path.display()))?;
        Ok(balances::Lens { name: name.to_string(), code: Bytes::from(code) })
    }

    /// Gets the adapter contract path if needed, building it if not found.
    fn get_adapter_contract_path(
        &self,
        adapter_contract: Option<&str>,
        adapter_build_signature: Option<&str>,
        adapter_build_args: Option<&str>,
    ) -> miette::Result<Option<PathBuf>> {
        // Adapter contract will only be configured for VM protocols, not natively implemented
        // protocols.
        if let Some(adapter_contract_name) = adapter_contract {
            let adapter_contract_path = match self
                .adapter_contract_builder
                .find_contract(adapter_contract_name)
            {
                Ok(path) => path,
                Err(_) => {
                    info!("Adapter contract not found, building it...");
                    self.adapter_contract_builder
                        .build_target(
                            adapter_contract_name,
                            adapter_build_signature,
                            adapter_build_args,
                        )
                        .wrap_err("Failed to build adapter contract")?
                }
            };
            debug!("Using adapter contract: {}", adapter_contract_path.display());
            Ok(Some(adapter_contract_path))
        } else {
            Ok(None)
        }
    }
}

/// Whether a swap of `protocol_system` on `chain`, from a snapshot at a block, executes in the next
/// block's context rather than in that block's own. A strict package's swaps must pay exactly what
/// their quotes say, so they execute in the block the quotes are priced for: the next one for a
/// protocol whose quotes move with it ([`executes_in_next_block`]). A legacy package's swaps all
/// execute in the snapshot's block.
fn should_execute_in_next_block(harness: Harness, chain: Chain, protocol_system: &str) -> bool {
    harness == Harness::Strict && executes_in_next_block(chain, protocol_system)
}

/// Returns the block a range test reads its snapshot at: the last block the indexer committed.
///
/// The indexer keeps only the latest version of every attribute and may commit one block past
/// `stop_block`, depending on how fast the stream ends. A read at an earlier block would miss
/// every attribute written after it, so the read targets the committed block instead. Fails
/// when that block is missing or below `stop_block`, because the database then lacks the range
/// under test, and when it is past `stop_block + 1`, because the database then holds a later
/// range, such as one reused with `--reuse-last-sync` from a longer run.
fn snapshot_block(last_indexed_block: Option<u64>, stop_block: u64) -> miette::Result<u64> {
    let Some(block) = last_indexed_block else {
        return Err(miette!(
            "The extractor has no committed block, expected at least stop block {stop_block}"
        ));
    };
    ensure!(
        block >= stop_block,
        "The indexer committed up to block {block}, below the stop block {stop_block}"
    );
    ensure!(
        block <= stop_block + 1,
        "The indexer committed up to block {block}, past the stop block {stop_block}; the \
         database holds a later range, rerun without --reuse-last-sync"
    );
    Ok(block)
}

/// Returns the lowercase ids of the expected components without `skip_simulation` that are
/// absent from `decoded_ids`, compared case-insensitively. Returns an empty list when every such
/// component decoded.
fn undecoded_components<'a>(
    expected_components: &[ProtocolComponentWithTestConfig],
    decoded_ids: impl IntoIterator<Item = &'a String>,
) -> Vec<String> {
    let decoded: HashSet<String> = decoded_ids
        .into_iter()
        .map(|id| id.to_lowercase())
        .collect();
    expected_components
        .iter()
        .filter(|component| !component.skip_simulation.is_skipped())
        .map(|component| component.base.id.to_lowercase())
        .filter(|id| !decoded.contains(id))
        .collect()
}

/// Which ladder the whole test skips, because every expected component skips it.
#[derive(Debug, Default, PartialEq, Eq)]
struct LadderSkips {
    /// Why `sim.ladder` and `exec.ladder` do not run, when every component skips simulation.
    simulation: Option<&'static str>,
    /// Why `exec.ladder` does not run, when every component skips simulation or execution.
    execution: Option<&'static str>,
}

/// Records and logs each expected component's ladder skips, once per component: a
/// `skip_simulation` skips both ladders, a `skip_execution` the execution one. Returns which
/// ladder every component skips, if any; an empty list skips nothing, since it stands for every
/// component of the protocol.
fn record_ladder_skips(
    expected_components: &[ProtocolComponentWithTestConfig],
    checks: &mut Checks,
) -> LadderSkips {
    for component in expected_components {
        let id = &component.base.id;
        if let Some(reason) = component.skip_simulation.reason() {
            info!("Skipping simulation and execution for component {id}: {reason}");
            checks.skip_component(CheckId::SimLadder, id, reason);
            checks.skip_component(CheckId::ExecLadder, id, reason);
        } else if let Some(reason) = component.skip_execution.reason() {
            info!("Skipping execution for component {id}: {reason}");
            checks.skip_component(CheckId::ExecLadder, id, reason);
        }
    }
    let every = |skips: fn(&ProtocolComponentWithTestConfig) -> bool| {
        !expected_components.is_empty() && expected_components.iter().all(skips)
    };
    LadderSkips {
        simulation: every(|c| c.skip_simulation.is_skipped())
            .then_some("every expected component skips simulation"),
        execution: every(|c| c.execution_skip_reason().is_some())
            .then_some("every expected component skips execution"),
    }
}

/// The lowercase ids of the expected components whose `flag` is skipped, each with its reason.
fn skip_reasons<'a>(
    expected_components: &'a [ProtocolComponentWithTestConfig],
    flag: impl Fn(&'a ProtocolComponentWithTestConfig) -> &'a Skip,
) -> HashMap<String, &'a str> {
    let mut reasons = HashMap::new();
    for component in expected_components {
        if let Some(reason) = flag(component).reason() {
            reasons.insert(component.base.id.to_lowercase(), reason);
        }
    }
    reasons
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, env, str::FromStr};

    use dotenvy::dotenv;
    use num_bigint::BigUint;
    use num_traits::Zero;
    use tycho_execution::encoding::models::Solution;
    use tycho_simulation::tycho_common::{
        models::protocol::ProtocolComponentState, simulation::protocol_sim::ProtocolSim, Bytes,
    };
    use tycho_test::{execution::models::Transaction, expectations::DeclaredBy};

    use super::*;
    use crate::{
        config::{Harness, ProtocolComponentExpectation},
        report::{CheckResult, Outcome},
    };

    fn component(
        id: &str,
        skip_simulation: Skip,
        skip_execution: Skip,
    ) -> ProtocolComponentWithTestConfig {
        ProtocolComponentWithTestConfig {
            base: ProtocolComponentExpectation {
                id: id.to_string(),
                tokens: Vec::new(),
                static_attributes: HashMap::new(),
                state_attributes: HashMap::new(),
                creation_tx: Bytes::default(),
            },
            skip_simulation,
            skip_execution,
            limits: None,
            skip_balance_check: Skip::No,
            execution_tolerance: None,
            tvl_only: None,
        }
    }

    fn reason(text: &str) -> Skip {
        Skip::Reason(text.to_string())
    }

    #[test]
    fn a_lens_that_does_not_build_fails_balances_once_for_the_test() {
        let mut skipped = component("0xb", Skip::No, Skip::No);
        skipped.skip_balance_check = reason("a singleton");
        let components =
            [component("0xa", Skip::No, Skip::No), skipped, component("0xc", Skip::No, Skip::No)];
        let mut checks = Checks::new(Harness::Strict, "t");
        record_strict_balances(
            &mut checks,
            Err(miette!("Failed to build the balance lens PoolLens")),
            &components,
            |component, _| vec![format!("{} was checked without a lens", component.base.id)],
        )
        .unwrap();
        let results = checks.finish().results;
        let balances: Vec<(Option<&str>, &Outcome)> = results
            .iter()
            .map(|result| (result.component.as_deref(), &result.outcome))
            .collect();
        assert_eq!(
            balances,
            vec![
                (
                    None,
                    &Outcome::Fail {
                        detail: "Failed to build the balance lens PoolLens".to_string()
                    }
                ),
                (Some("0xb"), &Outcome::Skipped { reason: "a singleton".to_string() }),
            ]
        );
    }

    /// The skips recorded for `components`, as `(check, component, reason)`, and what the whole
    /// test skips.
    fn ladder_skips(
        components: &[ProtocolComponentWithTestConfig],
    ) -> (Vec<(CheckId, Option<String>, String)>, LadderSkips) {
        let mut checks = Checks::new(Harness::Strict, "t");
        let skips = record_ladder_skips(components, &mut checks);
        let results = checks.finish().results;
        let recorded = results
            .into_iter()
            .map(|CheckResult { check, component, outcome, .. }| {
                let Outcome::Skipped { reason } = outcome else {
                    panic!("{check} recorded {outcome:?}")
                };
                (check, component, reason)
            })
            .collect();
        (recorded, skips)
    }

    /// An update with a uniswap v2 pool for each id, all over tokens 0x01 and 0x02.
    fn pools_update(ids: &[&str]) -> (Update, HashMap<String, ProtocolComponentModel>) {
        pools_update_over(ids, ["0x01", "0x02"])
    }

    /// An update with a constant-product pool for each id, all over `tokens`: an Aerodrome V1
    /// volatile pool, whose limit is soft.
    fn pools_update_over(
        ids: &[&str],
        tokens: [&str; 2],
    ) -> (Update, HashMap<String, ProtocolComponentModel>) {
        use tycho_simulation::evm::protocol::aerodrome_v1::state::AerodromeV1State;
        let token = |address: &str| {
            Token::new(&Bytes::from_str(address).unwrap(), "T", 18, 0, &[], Chain::Ethereum, 100)
        };
        let mut states: HashMap<String, Box<dyn ProtocolSim>> = HashMap::new();
        let mut components = HashMap::new();
        for id in ids {
            let reserve = U256::from(1_000_000u64);
            states.insert(
                id.to_string(),
                Box::new(AerodromeV1State::new(reserve, reserve, false, 30, 18, 18)),
            );
            components.insert(
                id.to_string(),
                ProtocolComponentModel::new(
                    Bytes::from_str(id).unwrap(),
                    "vault".to_string(),
                    "pool".to_string(),
                    Chain::Ethereum,
                    tokens
                        .iter()
                        .map(|address| token(address))
                        .collect(),
                    Vec::new(),
                    HashMap::new(),
                    Bytes::default(),
                    Default::default(),
                ),
            );
        }
        (Update::new(1, states, components.clone()), components)
    }

    #[test]
    fn full_mode_checks_a_listed_pool_as_declared_and_an_unlisted_one_by_the_package_default() {
        let package = PackageExpectations::from_yaml(
            r#"
protocol_system: "vault"
harness: strict
limits: {kind: soft, reason: "any input trades"}
substreams_yaml_path: ./substreams.yaml
tests:
  - name: first
    expected_components:
      - id: "0xAA"
        tokens: ["0x01", "0x02"]
        limits:
          "0x01->0x02": {kind: hard}
"#
            .as_bytes(),
            "vault",
        )
        .unwrap();
        let (update, components) = pools_update(&["0xAA", "0xbb"]);
        let declared = declared_limits_of(&update, &components, &package);
        let kind = |id: &str, token_in: &str, token_out: &str| {
            let direction = Direction {
                token_in: Bytes::from_str(token_in).unwrap(),
                token_out: Bytes::from_str(token_out).unwrap(),
            };
            declared
                .get(&(id.to_string(), direction))
                .map(|(limits, by)| (limits.kind(), *by))
        };
        // Keyed by lowercase id, as the ladder looks limits up.
        assert_eq!(kind("0xaa", "0x01", "0x02"), Some((LimitKind::Hard, DeclaredBy::Component)));
        assert_eq!(
            kind("0xaa", "0x02", "0x01"),
            Some((LimitKind::Soft, DeclaredBy::PackageDefault))
        );
        assert_eq!(
            kind("0xbb", "0x01", "0x02"),
            Some((LimitKind::Soft, DeclaredBy::PackageDefault))
        );
        assert_eq!(declared.len(), 4);
    }

    const POOL_A: &str = "0x00000000000000000000000000000000000000aa";
    const POOL_B: &str = "0x00000000000000000000000000000000000000bb";

    /// The ladder of strict `full` over `ids`, every direction declared soft; `missing` is left
    /// out of the components, so its ladder fails.
    fn strict_full_ladder(ids: &[&str], missing: Option<&str>) -> LadderOutput {
        strict_full_ladder_with(ids, missing, None)
    }

    /// [`strict_full_ladder`], with the pool `empty` holding no reserves, so every direction of it
    /// has a zero limit.
    fn strict_full_ladder_with(
        ids: &[&str],
        missing: Option<&str>,
        empty: Option<&str>,
    ) -> LadderOutput {
        use tycho_simulation::evm::protocol::uniswap_v2::state::UniswapV2State;
        // Addresses the router encodes, unlike `pools_update`'s.
        let (mut update, mut components) = pools_update_over(
            ids,
            [
                "0x00000000000000000000000000000000000000a1",
                "0x00000000000000000000000000000000000000b1",
            ],
        );
        let package = PackageExpectations::from_yaml(
            "protocol_system: \"uniswap_v2\"\nharness: strict\nlimits: {kind: soft, reason: \"r\"}\nsubstreams_yaml_path: ./substreams.yaml\ntests: []\n"
                .as_bytes(),
            "uniswap_v2",
        )
        .unwrap();
        let declared = declared_limits_of(&update, &components, &package);
        for component in components.values_mut() {
            component.protocol_system = "uniswap_v2".to_string();
        }
        if let Some(id) = missing {
            components.remove(id);
        }
        if let Some(id) = empty {
            update.states.insert(
                id.to_string(),
                Box::new(UniswapV2State::new(Default::default(), Default::default())),
            );
        }
        let no_skips = HashMap::new();
        ladder::run_ladder(
            Chain::Ethereum,
            &update,
            &components,
            ladder::Skips { simulation: &no_skips, execution: &no_skips },
            "uniswap_v2",
            Some(&declared),
        )
    }

    /// A check's result: the check, its component, and its outcome's kind.
    type Kind = (CheckId, Option<String>, &'static str);

    /// The error naming the failed checks, if any, and each check's outcome kind.
    fn outcomes(checks: Checks) -> (Option<String>, Vec<Kind>) {
        let Finished { outcome, results, .. } = checks.finish();
        assert!(results
            .iter()
            .all(|result| result.block == Some(7)));
        let kinds = results
            .into_iter()
            .map(|result| {
                let kind = match result.outcome {
                    Outcome::Pass => "pass",
                    Outcome::Fail { .. } => "fail",
                    Outcome::Skipped { .. } => "skipped",
                    Outcome::NotRun { .. } => "not_run",
                };
                (result.check, result.component, kind)
            })
            .dedup()
            .collect();
        (outcome.err().map(|e| e.to_string()), kinds)
    }

    #[test]
    fn strict_full_fails_the_checks_whose_executions_could_not_be_simulated() {
        let output = strict_full_ladder(&[POOL_A], None);
        let (failed, kinds) = outcomes(judge_strict_update(
            7,
            &output,
            UpdateExecutions::Ran(Err(miette!("the RPC is down"))),
            &ExecutionTolerances::exact(),
        ));
        assert!(failed
            .unwrap()
            .contains(CheckId::ExecLadder.as_str()));
        assert!(kinds.contains(&(CheckId::SimLadder, None, "pass")));
        assert!(kinds.contains(&(CheckId::ExecLadder, None, "fail")));
    }

    #[test]
    fn strict_full_judges_an_update_the_node_does_not_serve_from_the_simulation() {
        let output = strict_full_ladder(&[POOL_A], None);
        let unserved = UpdateExecutions::Unserved("block 7 not found".to_string());
        let Finished { outcome, results, .. } =
            judge_strict_update(7, &output, unserved, &ExecutionTolerances::exact()).finish();
        assert!(outcome.is_ok(), "{results:?}");
        let outcome_of = |check: CheckId| {
            results
                .iter()
                .find(|result| result.check == check)
                .map(|result| result.outcome.clone())
        };
        assert_eq!(outcome_of(CheckId::SimLadder), Some(Outcome::Pass));
        assert_eq!(
            outcome_of(CheckId::ExecLadder),
            Some(Outcome::NotRun {
                reason: "the node does not serve block 7: block 7 not found".to_string()
            })
        );
        assert!(results
            .iter()
            .any(|result| CheckId::LIMITS.contains(&result.check)));
    }

    #[test]
    fn strict_full_passes_over_a_pool_that_trades_nothing_at_the_block() {
        let output = strict_full_ladder_with(&[POOL_A, POOL_B], None, Some(POOL_B));
        // `range` still fails it: a test lists the pools it expects to trade.
        assert!(output.failure().is_some());
        let (failed, kinds) = outcomes(judge_strict_update(
            7,
            &output,
            UpdateExecutions::Nothing,
            &ExecutionTolerances::exact(),
        ));
        assert_eq!(failed, None, "{kinds:?}");
        assert!(kinds.contains(&(CheckId::SimLadder, None, "pass")));
        for check in CheckId::LIMITS {
            assert!(kinds.contains(&(check, Some(POOL_B.to_string()), "skipped")), "{kinds:?}");
        }
    }

    #[test]
    fn strict_full_checks_the_other_pools_of_an_update_one_pool_fails() {
        let output = strict_full_ladder(&[POOL_A, POOL_B], Some(POOL_B));
        assert!(output
            .executions()
            .keys()
            .all(|id| id.contains(POOL_A)));
        assert!(!output.executions().is_empty());
        let (failed, kinds) = outcomes(judge_strict_update(
            7,
            &output,
            UpdateExecutions::Nothing,
            &ExecutionTolerances::exact(),
        ));
        assert!(failed
            .unwrap()
            .contains(CheckId::SimLadder.as_str()));
        assert!(kinds.contains(&(CheckId::SimLadder, None, "fail")));
        for check in CheckId::LIMITS {
            assert!(kinds.contains(&(check, Some(POOL_B.to_string()), "not_run")), "{kinds:?}");
            assert!(kinds
                .iter()
                .any(|(c, component, kind)| *c == check &&
                    component.as_deref() == Some(POOL_A) &&
                    *kind != "not_run"));
        }
    }

    #[test]
    fn without_a_package_default_only_the_declared_directions_are_checked() {
        let package = PackageExpectations::from_yaml(
            r#"
protocol_system: "vault"
substreams_yaml_path: ./substreams.yaml
tests:
  - name: first
    expected_components:
      - id: "0xAA"
        tokens: ["0x01", "0x02"]
        limits:
          "0x01->0x02": {kind: hard}
"#
            .as_bytes(),
            "vault",
        )
        .unwrap();
        let (update, components) = pools_update(&["0xAA", "0xbb"]);
        let declared = declared_limits_of(&update, &components, &package);
        let direction = Direction { token_in: Bytes::from("0x01"), token_out: Bytes::from("0x02") };
        assert_eq!(
            declared
                .into_iter()
                .map(|(key, (limits, by))| (key, limits.kind(), by))
                .collect::<Vec<_>>(),
            [(("0xaa".to_string(), direction), LimitKind::Hard, DeclaredBy::Component)]
        );
    }

    #[test]
    fn every_component_skipping_simulation_skips_both_ladders() {
        let (recorded, skips) = ladder_skips(&[
            component("0xAA", reason("no adapter"), Skip::No),
            component("0xbb", reason("no state"), Skip::No),
        ]);
        assert_eq!(
            recorded,
            vec![
                (CheckId::SimLadder, Some("0xaa".to_string()), "no adapter".to_string()),
                (CheckId::ExecLadder, Some("0xaa".to_string()), "no adapter".to_string()),
                (CheckId::SimLadder, Some("0xbb".to_string()), "no state".to_string()),
                (CheckId::ExecLadder, Some("0xbb".to_string()), "no state".to_string()),
            ]
        );
        assert_eq!(
            skips,
            LadderSkips {
                simulation: Some("every expected component skips simulation"),
                execution: Some("every expected component skips execution"),
            }
        );
    }

    #[test]
    fn every_component_skipping_execution_skips_only_the_execution_ladder() {
        let (recorded, skips) = ladder_skips(&[component("0xaa", Skip::No, reason("no fork"))]);
        assert_eq!(
            recorded,
            vec![(CheckId::ExecLadder, Some("0xaa".to_string()), "no fork".to_string())]
        );
        assert_eq!(
            skips,
            LadderSkips {
                simulation: None,
                execution: Some("every expected component skips execution")
            }
        );
    }

    #[test]
    fn a_simulation_skip_counts_as_an_execution_skip_for_the_whole_test() {
        let (_, skips) = ladder_skips(&[
            component("0xaa", reason("no adapter"), Skip::No),
            component("0xbb", Skip::No, reason("no fork")),
        ]);
        assert_eq!(
            skips,
            LadderSkips {
                simulation: None,
                execution: Some("every expected component skips execution")
            }
        );
    }

    #[test]
    fn a_mix_with_an_unskipped_component_skips_nothing_test_wide() {
        let (recorded, skips) = ladder_skips(&[
            component("0xaa", Skip::No, reason("no fork")),
            component("0xbb", Skip::No, Skip::Bool(false)),
        ]);
        assert_eq!(recorded.len(), 1);
        assert_eq!(skips, LadderSkips::default());
    }

    #[test]
    fn no_expected_components_skips_nothing() {
        let (recorded, skips) = ladder_skips(&[]);
        assert!(recorded.is_empty());
        assert_eq!(skips, LadderSkips::default());
    }

    #[test]
    fn strict_runs_execute_next_block_protocols_in_the_next_block() {
        for (chain, protocol_system) in [
            (Chain::Ethereum, "lunarbase"),
            (Chain::Arbitrum, "unipool_v3"),
            (Chain::Elysium, "uniswap_v4_hooks"),
        ] {
            assert!(
                should_execute_in_next_block(Harness::Strict, chain, protocol_system),
                "{chain} {protocol_system}"
            );
        }
    }

    #[test]
    fn strict_runs_execute_other_protocols_in_the_snapshot_block() {
        for (chain, protocol_system) in [
            (Chain::Ethereum, "uniswap_v2"),
            (Chain::Ethereum, "uniswap_v4_hooks"),
            (Chain::Arbitrum, "vm:curve"),
        ] {
            assert!(
                !should_execute_in_next_block(Harness::Strict, chain, protocol_system),
                "{chain} {protocol_system}"
            );
        }
    }

    #[test]
    fn legacy_runs_execute_every_protocol_in_the_snapshot_block() {
        for (chain, protocol_system) in [
            (Chain::Ethereum, "lunarbase"),
            (Chain::Arbitrum, "unipool_v3"),
            (Chain::Elysium, "uniswap_v4_hooks"),
            (Chain::Ethereum, "uniswap_v2"),
        ] {
            assert!(
                !should_execute_in_next_block(Harness::Legacy, chain, protocol_system),
                "{chain} {protocol_system}"
            );
        }
    }

    #[test]
    fn snapshot_block_reads_at_the_last_committed_block() {
        assert_eq!(snapshot_block(Some(51_696_284), 51_696_283).unwrap(), 51_696_284);
        assert_eq!(snapshot_block(Some(51_696_283), 51_696_283).unwrap(), 51_696_283);
    }

    #[test]
    fn snapshot_block_rejects_a_database_short_of_the_stop_block() {
        assert!(snapshot_block(Some(51_696_282), 51_696_283).is_err());
        assert!(snapshot_block(None, 51_696_283).is_err());
    }

    #[test]
    fn snapshot_block_rejects_a_database_past_the_stop_block() {
        assert!(snapshot_block(Some(51_696_285), 51_696_283).is_err());
    }

    #[test]
    fn undecoded_components_lists_expected_components_missing_from_the_update() {
        let expected: Vec<ProtocolComponentWithTestConfig> = serde_yaml::from_str(
            r#"
            - id: "0xAA"
              tokens: []
              creation_tx: "0x01"
            - id: "0xbb"
              tokens: []
              creation_tx: "0x02"
            - id: "0xcc"
              tokens: []
              creation_tx: "0x03"
              skip_simulation: true
            "#,
        )
        .unwrap();
        let decoded = ["0xaa".to_string()];

        assert_eq!(undecoded_components(&expected, &decoded), vec!["0xbb".to_string()]);
        assert!(
            undecoded_components(&expected, &["0xaa".to_string(), "0xBB".to_string()]).is_empty()
        );
    }

    fn execution_input(component: &str, amount_in: u32, simulated: u32) -> TychoExecutionInput {
        TychoExecutionInput {
            solution: Solution::new(
                Bytes::default(),
                Bytes::default(),
                Bytes::from("0x01"),
                Bytes::from("0x02"),
                BigUint::from(amount_in),
                BigUint::from(simulated),
                BigUint::from(simulated),
                Vec::new(),
            ),
            transaction: Transaction::new(
                Bytes::default(),
                BigUint::zero(),
                Vec::new(),
                BigUint::zero(),
            ),
            expected_amount_out: BigUint::from(simulated),
            protocol_system: "vault".to_string(),
            component_id: component.to_string(),
            token_in: "A".to_string(),
            token_out: "B".to_string(),
            estimated_gas: BigUint::zero(),
            account_overwrites: None,
        }
    }

    fn success(amount_out: u32) -> TychoExecutionResult {
        TychoExecutionResult::Success {
            amount_out: BigUint::from(amount_out),
            gas_used: 0,
            state_overwrites: None,
            overwrite_metadata: None,
        }
    }

    #[test]
    fn drift_is_noted_for_ladder_and_at_limit_executions_when_the_ladder_fails() {
        let ladder = HashMap::from([("test_a".to_string(), execution_input("0x01", 10, 1000))]);
        let at_limit =
            HashMap::from([("at_limit_b".to_string(), execution_input("0x02", 99, 997))]);
        let results = HashMap::from([
            ("test_a".to_string(), success(999)),
            ("at_limit_b".to_string(), success(1000)),
        ]);
        assert!(check_executions_match(&ladder, &results, &ExecutionTolerances::exact()).is_err());

        let mut checks = Checks::new(Harness::Strict, "t");
        observe_executions(&mut checks, &ladder, &results);
        observe_executions(&mut checks, &at_limit, &results);
        let drift = checks.finish().drift.unwrap();
        // The at-limit execution is 30 bps off, the ladder's 10.
        assert_eq!(
            (drift.test.as_str(), drift.simulation.as_str(), drift.component.as_str()),
            ("t", "at_limit_b", "0x02")
        );
        assert_eq!(
            (drift.largest_difference.as_str(), drift.largest_difference_token.as_str()),
            ("3", "B")
        );
    }

    #[test]
    fn drift_ties_resolve_the_same_way_on_every_run() {
        let inputs: HashMap<String, TychoExecutionInput> = (0..20)
            .map(|i| (format!("test_{i:02}"), execution_input("0x01", 10, 1000)))
            .collect();
        let results: HashMap<String, TychoExecutionResult> = inputs
            .keys()
            .map(|id| (id.clone(), success(1000)))
            .collect();
        let mut checks = Checks::new(Harness::Strict, "t");
        observe_executions(&mut checks, &inputs, &results);
        assert_eq!(
            checks
                .finish()
                .drift
                .unwrap()
                .simulation,
            "test_00"
        );
    }

    /// Every integration test yaml under `protocols/substreams/`, clone, nested and template
    /// ones included, as paths relative to `protocols/`: the files `load_packages` walks, and the
    /// templates.
    fn all_test_yamls() -> Vec<String> {
        let protocols_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let yamls: Vec<String> =
            tycho_test::expectations::test_yamls(&protocols_dir.join("substreams"), true)
                .unwrap()
                .into_iter()
                .map(|path| {
                    path.strip_prefix(&protocols_dir)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
        assert!(!yamls.is_empty(), "No integration test yamls found under substreams/");
        yamls
    }

    fn protocols_path(relative: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join(relative)
    }

    #[test]
    fn test_parse_all_configs() {
        let errors: Vec<String> = all_test_yamls()
            .into_iter()
            .filter_map(|path| {
                TestRunner::parse_config(&protocols_path(&path))
                    .err()
                    .map(|e| format!("{path}: {e:?}"))
            })
            .collect();
        assert!(errors.is_empty(), "Config files failed to parse:\n{}", errors.join("\n"));
    }

    /// `PackageExpectations`, which reads a package's declarations alone, agrees with the test
    /// configuration on every package: the tolerance, and the limit of every direction of every
    /// expected component.
    #[test]
    fn package_expectations_agree_with_every_test_configuration() {
        for path in all_test_yamls() {
            let full = protocols_path(&path);
            let config = TestRunner::parse_config(&full).unwrap();
            let package = tycho_test::expectations::PackageExpectations::from_yaml(
                std::fs::File::open(&full).unwrap(),
                &path,
            )
            .unwrap();
            assert_eq!(package.tolerances(), config.tolerances(), "{path}");
            for component in config
                .tests
                .iter()
                .flat_map(|test| &test.expected_components)
            {
                for direction in component_directions(component) {
                    assert_eq!(
                        package.limits_for(&component.base.id, &direction),
                        config.limits_for(component, &direction),
                        "{path}: {} {direction}",
                        component.base.id
                    );
                }
                assert_eq!(
                    package
                        .component(&component.base.id)
                        .and_then(|declared| declared.tvl_only.as_ref()),
                    component.tvl_only.as_ref(),
                    "{path}: {} tvl_only",
                    component.base.id
                );
            }
        }
    }

    #[test]
    fn arc_uniswap_packages_use_shared_packages_and_arc_manifests() {
        let root_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("protocols/testing must live below protocols")
            .to_path_buf();

        for (protocol, base_protocol, config_file_name, manifest_path) in [
            (
                "arc-uniswap-v2",
                "ethereum-uniswap-v2",
                "integration_test_arc_uniswap_v2.tycho.yaml",
                "./arc-uniswap-v2.yaml",
            ),
            (
                "arc-uniswap-v3",
                "ethereum-uniswap-v3-logs-only",
                "integration_test_arc_uniswap_v3.tycho.yaml",
                "./arc-uniswap-v3.yaml",
            ),
            (
                "arc-uniswap-v4-no-hooks",
                "ethereum-uniswap-v4/no-hooks",
                "integration_test_arc_uniswap_v4_no_hooks.tycho.yaml",
                "./arc-uniswap-v4-no-hooks.yaml",
            ),
        ] {
            let runner = TestRunner::new(RunnerConfig {
                test_type: TestType::Range(TestTypeRange { match_test: None, report: None }),
                root_path: root_path.clone(),
                chain: Chain::Arc,
                protocol: protocol.to_string(),
                db_url: String::new(),
                rpc_url: "http://localhost:8545".to_string(),
                tycho_server_port: 4242,
                vm_simulation_traces: false,
                reuse_last_sync: false,
                prebuilt_wasm: false,
            })
            .expect("Arc package resolution must produce a runner");

            assert!(
                runner
                    .substreams_path
                    .ends_with(PathBuf::from("substreams").join(base_protocol)),
                "unexpected shared package for {protocol}",
            );
            assert!(
                runner
                    .config_file_path
                    .ends_with(config_file_name),
                "unexpected config file for {protocol}",
            );

            let config = TestRunner::parse_config(&runner.config_file_path)
                .expect("Arc integration test configuration must parse");
            assert_eq!(
                config.substreams_yaml_path, manifest_path,
                "unexpected manifest for {protocol}",
            );
            assert!(
                runner
                    .substreams_path
                    .join(config.substreams_yaml_path)
                    .is_file(),
                "manifest must exist for {protocol}",
            );
        }
    }

    fn get_mocked_runner() -> TestRunner {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a missing .env file is normal; the variables may come from the environment"
        )]
        let _ = dotenv();
        let rpc_url = env::var("RPC_URL").unwrap();
        get_mocked_runner_for(Chain::Ethereum, "test-protocol", rpc_url)
    }

    /// Builds a runner for `protocol` on `chain` rooted at the current directory. The RPC URL
    /// is only stored, so callers that never reach the network can pass a placeholder.
    fn get_mocked_runner_for(chain: Chain, protocol: &str, rpc_url: String) -> TestRunner {
        let current_dir = std::env::current_dir().unwrap();
        TestRunner::new(RunnerConfig {
            test_type: TestType::Range(TestTypeRange { match_test: None, report: None }),
            root_path: current_dir,
            chain,
            protocol: protocol.to_string(),
            db_url: "".to_string(),
            rpc_url,
            tycho_server_port: 4242,
            vm_simulation_traces: false,
            reuse_last_sync: false,
            prebuilt_wasm: false,
        })
        .unwrap()
    }

    #[test]
    fn robinhood_uniswap_v4_with_hooks_resolves_to_the_nested_with_hooks_config() {
        uniswap_v4_with_hooks_resolves_to_the_nested_with_hooks_config(
            Chain::Robinhood,
            "robinhood-uniswap-v4-with-hooks",
            "integration_test_robinhood_uniswap_v4_with_hooks.tycho.yaml",
        );
    }

    #[test]
    fn elysium_uniswap_v4_with_hooks_resolves_to_the_nested_with_hooks_config() {
        uniswap_v4_with_hooks_resolves_to_the_nested_with_hooks_config(
            Chain::Elysium,
            "elysium-uniswap-v4-with-hooks",
            "integration_test_elysium_uniswap_v4_with_hooks.tycho.yaml",
        );
    }

    fn uniswap_v4_with_hooks_resolves_to_the_nested_with_hooks_config(
        chain: Chain,
        protocol: &str,
        config_file: &str,
    ) {
        // Path resolution never contacts the RPC, so a placeholder URL keeps this test runnable
        // in the no-external-deps CI job, which does not set RPC_URL.
        let runner = get_mocked_runner_for(chain, protocol, "http://localhost:8545".to_string());

        assert!(
            runner
                .substreams_path
                .ends_with("ethereum-uniswap-v4/with-hooks"),
            "unexpected substreams_path: {}",
            runner.substreams_path.display()
        );
        assert_eq!(
            runner
                .config_file_path
                .file_name()
                .and_then(|name| name.to_str()),
            Some(config_file)
        );
    }

    #[test]
    fn bsc_ring_swap_v2_uses_shared_package_config() {
        let runner = get_mocked_runner_for(
            Chain::Bsc,
            "bsc-ring-swap-v2",
            "http://localhost:8545".to_string(),
        );

        assert!(
            runner
                .substreams_path
                .ends_with("substreams/ethereum-ring-swap-v2"),
            "unexpected substreams_path: {}",
            runner.substreams_path.display()
        );
        assert_eq!(
            runner
                .config_file_path
                .file_name()
                .and_then(|name| name.to_str()),
            Some("integration_test_bsc_ring_swap_v2.tycho.yaml")
        );
    }

    #[test]
    fn arbitrum_unipool_v3_uses_shared_package_config() {
        let runner = get_mocked_runner_for(
            Chain::Arbitrum,
            "arbitrum-unipool-v3",
            "http://localhost:8545".to_string(),
        );

        assert!(
            runner
                .substreams_path
                .ends_with("substreams/ethereum-unipool-v3"),
            "unexpected substreams_path: {}",
            runner.substreams_path.display()
        );
        assert_eq!(
            runner
                .config_file_path
                .file_name()
                .and_then(|name| name.to_str()),
            Some("integration_test_arbitrum_unipool_v3.tycho.yaml")
        );
    }

    #[test]
    fn test_token_balance_validation() {
        let runner = get_mocked_runner();
        // Setup mock data
        let block_number = 21998530;
        let token_bytes = Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap();
        let component_id = "0x787B8840100d9BaAdD7463f4a73b5BA73B00C6cA".to_string();
        let token = Token::new(&token_bytes, "FAKE", 18, 0, &[], Chain::Ethereum, 100);

        let mut balances = HashMap::new();
        let balance_bytes = Bytes::from(
            U256::from_str("1070041574684539264153")
                .unwrap()
                .to_be_bytes::<32>(),
        );
        balances.insert(token_bytes, balance_bytes);
        let protocol_state = ProtocolComponentState::new(&component_id, HashMap::new(), balances);

        let mut component_tokens = HashMap::new();
        component_tokens.insert(component_id.clone(), vec![token]);
        let mut protocol_states_by_id = HashMap::new();
        protocol_states_by_id.insert(component_id, protocol_state);

        let result =
            runner.validate_token_balances(&component_tokens, &protocol_states_by_id, block_number);
        assert!(result.is_ok(), "Should pass when balance check is performed and balances match");
    }

    #[test]
    fn test_token_balance_validation_fails_on_mismatch() {
        let runner = get_mocked_runner();

        // Setup mock data
        let block_number = 21998530;
        let token_bytes = Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap();
        let component_id = "0x787B8840100d9BaAdD7463f4a73b5BA73B00C6cA".to_string();
        let token = Token::new(&token_bytes, "FAKE", 18, 0, &[], Chain::Ethereum, 100);

        // Set expected balance to zero
        let mut balances = HashMap::new();
        let balance_bytes = Bytes::from(U256::from(0).to_be_bytes::<32>());
        balances.insert(token_bytes, balance_bytes);
        let protocol_state = ProtocolComponentState::new(&component_id, HashMap::new(), balances);

        let mut component_tokens = HashMap::new();
        component_tokens.insert(component_id.clone(), vec![token]);
        let mut protocol_states_by_id = HashMap::new();
        protocol_states_by_id.insert(component_id, protocol_state);

        #[expect(
            clippy::let_underscore_must_use,
            reason = "a missing .env file is normal; the variables may come from the environment"
        )]
        let _ = dotenv();
        let result =
            runner.validate_token_balances(&component_tokens, &protocol_states_by_id, block_number);
        assert!(
            result.is_err(),
            "Should fail when balance check is performed and balances do not match"
        );
    }
}
