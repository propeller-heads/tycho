mod adapter_builder;
mod balances;
mod config;
mod execution;
mod report;
mod rpc;
mod state_registry;
mod test_runner;
mod tycho_rpc;
mod tycho_runner;
mod utils;

use std::{fmt::Display, path::PathBuf};

use clap::{Args, Parser, Subcommand};
use dotenvy::dotenv;
use miette::{miette, IntoDiagnostic, WrapErr};
use tracing_subscriber::EnvFilter;
use tycho_simulation::tycho_common::models::Chain;

use crate::test_runner::{
    Coverage, RunnerConfig, TestRunner, TestType, TestTypeFull, TestTypeRange,
};

#[derive(Parser)]
#[command(version, long_version = Version::clap_long(), subcommand_required = false, arg_required_else_help = true)]
struct TestsCli {
    #[command(subcommand)]
    subcommand: Option<TestSubcommand>,
}

#[derive(Subcommand)]
enum TestSubcommand {
    Full(FullTestCommand),
    Range(RangeTestCommand),
}

/// Run continuous sync test from a specific initial block
#[derive(Args)]
pub struct FullTestCommand {
    #[command(flatten)]
    common_args: CommonArgs,

    /// Start the test from this block number.
    /// If not provided, it will use the lowest initialBlock defined by any module in the
    /// protocol's substreams configuration.
    #[arg(long)]
    initial_block: Option<u64>,

    /// In strict mode, write the checks of every update with a failed check to this file, one line
    /// of JSON per update
    #[arg(long)]
    report: Option<PathBuf>,
}

impl FullTestCommand {
    fn run(self) -> miette::Result<()> {
        let test_type =
            TestType::Full(TestTypeFull { initial_block: self.initial_block, report: self.report });
        TestRunner::new(
            self.common_args
                .into_config(test_type)?,
        )?
        .run()
    }
}

/// Run the tests defined in the protocol's integration_test.tycho.yaml file
#[derive(Args)]
pub struct RangeTestCommand {
    #[command(flatten)]
    common_args: CommonArgs,

    /// If provided, only run the tests with a matching name
    #[arg(long)]
    match_test: Option<String>,

    /// Write every check's outcome, per test, to this file as JSON
    #[arg(long)]
    report: Option<PathBuf>,

    /// Trace every execution check once more under a JavaScript tracer and write what they
    /// executed (branches, storage reads, calls) to this file as JSON. The traces run on a local
    /// anvil fork of the RPC, which the run starts: `anvil` must be on the PATH
    #[arg(long)]
    coverage: Option<PathBuf>,
}

impl RangeTestCommand {
    fn run(self) -> miette::Result<()> {
        let test_type = TestType::Range(TestTypeRange {
            match_test: self.match_test,
            report: self.report,
            coverage: self
                .coverage
                .map(|path| Box::new(Coverage::new(path))),
        });
        TestRunner::new(
            self.common_args
                .into_config(test_type)?,
        )?
        .run()
    }
}

#[derive(Args)]
struct CommonArgs {
    /// Path to the root directory containing all packages. If not provided, it will look for
    /// packages in the current working directory.
    root_path: Option<PathBuf>,

    /// Name of the package to test
    #[arg(long)]
    package: String,

    /// Name of the chain to test
    #[arg(long, default_value = "ethereum")]
    chain: Chain,

    /// Postgres database URL for the Tycho indexer
    #[arg(
        long,
        env = "DATABASE_URL",
        default_value = "postgres://postgres:mypassword@localhost:5431/tycho_indexer_0"
    )]
    db_url: String,

    #[arg(long, env = "RPC_URL")]
    rpc_url: String,

    /// Port for the spawned tycho-indexer HTTP/WS server. Set this to a free port when
    /// another tycho-indexer instance (e.g. a full sync) already occupies the default.
    #[arg(long, env = "TYCHO_SERVER_PORT", default_value_t = 4242)]
    tycho_server_port: u16,

    /// Enable tracing during vm simulations
    #[arg(long, default_value_t = false)]
    vm_simulation_traces: bool,

    /// Pack the Substreams WASM binaries that are already present instead of compiling them. Set
    /// by the Docker image's entrypoint, whose runtime stage carries no Rust toolchain.
    #[arg(long, default_value_t = false)]
    prebuilt_wasm: bool,

    /// If false (default), clears the DB and re-syncs from start. If true, the DB is kept:
    ///   - for the ranged test, indexing is skipped and the current state is used
    ///   - for the full test, the indexer still runs from the start block; whether it resumes from
    ///     what the DB holds is the indexer's behaviour
    #[arg(long, default_value_t = false)]
    reuse_last_sync: bool,
}

impl CommonArgs {
    fn into_config(self, test_type: TestType) -> miette::Result<RunnerConfig> {
        Ok(RunnerConfig {
            test_type,
            root_path: self.root_path()?,
            chain: self.chain,
            protocol: self.package,
            db_url: self.db_url,
            rpc_url: self.rpc_url,
            tycho_server_port: self.tycho_server_port,
            vm_simulation_traces: self.vm_simulation_traces,
            reuse_last_sync: self.reuse_last_sync,
            prebuilt_wasm: self.prebuilt_wasm,
        })
    }

    fn root_path(&self) -> miette::Result<PathBuf> {
        match self.root_path.as_ref() {
            Some(path) => Ok(path.clone()),
            None => {
                let current_dir = std::env::current_dir()
                    .into_diagnostic()
                    .wrap_err("Failed to get current directory")?;
                let expected_child_dirs = ["substreams", "adapter-integration/evm"];
                let mut dir = current_dir.as_path();
                loop {
                    if expected_child_dirs
                        .iter()
                        .all(|child| dir.join(child).exists())
                    {
                        return Ok(dir.to_path_buf());
                    }
                    dir = dir.parent().ok_or_else(|| {
                        miette!(
                            "Couldn't find a valid root path (containing \
                             substreams/ and adapter-integration/evm/) \
                             in any ancestor of {}",
                            current_dir.display()
                        )
                    })?;
                }
            }
        }
    }
}

struct Version {
    version: String,
    hash: String,
}

impl Version {
    fn from_env() -> Self {
        let version = option_env!("CARGO_PKG_VERSION")
            .unwrap_or("unknown")
            .to_string();
        let hash = option_env!("GIT_HASH")
            .unwrap_or("unknown")
            .to_string();
        Self { version, hash }
    }

    fn clap_long() -> &'static str {
        Box::leak(
            Self::from_env()
                .to_string()
                .into_boxed_str(),
        )
    }
}

impl Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "version: {}, hash: {}", self.version, self.hash)
    }
}

fn main() -> miette::Result<()> {
    match dotenv() {
        Ok(_) => {}
        Err(e) if e.not_found() => {}
        Err(e) => return Err(miette::miette!("Failed to load .env file: {e}")),
    }

    // The checks protocol-testing runs from tycho-test log their failures under `tycho_test`, so
    // the default shows both.
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("protocol_testing=info,tycho_test=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let cli = TestsCli::parse();
    match cli.subcommand {
        Some(TestSubcommand::Full(cmd)) => cmd.run(),
        Some(TestSubcommand::Range(cmd)) => cmd.run(),
        None => Err(miette!("No subcommand provided. Use --help for more information.")),
    }
}
