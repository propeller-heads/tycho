use clap::{
    builder::TypedValueParser as _, error::ErrorKind, Arg, ArgGroup, ArgMatches, Args,
    FromArgMatches, Parser, Subcommand, ValueEnum,
};
use tycho_common::models::Chain;
use tycho_ethereum::rpc::{
    config::{RPCBatchingConfig, RPCRetryConfig},
    EthereumRpcClient,
};

use crate::{
    extractor::{supervisor::InitializedAccount, ExtractionError},
    services::{EntityCacheMode, RpcCacheKind, WindowConfig},
    substreams::SubstreamsAuth,
};

/// Tycho Indexer using Substreams
///
/// Extracts state from the Ethereum blockchain and stores it in a Postgres database.
#[derive(Parser, PartialEq, Debug)]
#[command(version, about, long_about = None)]
#[command(propagate_version = true)]
pub struct Cli {
    #[command(flatten)]
    global_args: GlobalArgs,
    #[command(subcommand)]
    command: Command,
}

impl Cli {
    pub fn args(&self) -> GlobalArgs {
        self.global_args.clone()
    }

    pub fn subcommand(&self) -> Command {
        self.command.clone()
    }
}

#[derive(Subcommand, Clone, PartialEq, Debug)]
pub enum Command {
    /// Starts the indexing service.
    Index(IndexArgs),
    /// Runs a single substream, intended for testing.
    Run(RunSpkgArgs),
    /// Starts a job to analyze stored tokens for tax and gas cost.
    AnalyzeTokens(AnalyzeTokenArgs),
    /// Starts Tycho RPC only. No extractors.
    Rpc(RpcServerArgs),
}

#[derive(Parser, Debug, Clone, PartialEq)]
#[command(version, about, long_about = None)]
pub struct GlobalArgs {
    /// PostgresDB Connection Url
    #[clap(
        long,
        env,
        hide_env_values = true,
        default_value = "postgres://postgres:mypassword@localhost:5431/tycho_indexer_0"
    )]
    pub database_url: String,

    /// Batch size for the database inserts
    #[clap(long, default_value = "0")]
    pub database_insert_batch_size: usize,

    /// Minimum number of blocks each extractor's delta window retains in memory
    #[clap(
        long,
        env,
        default_value_t = WindowConfig::default().depth,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub delta_window_depth: u64,

    /// Number of retired blocks the delta window collects before it folds them out in one batch
    #[clap(
        long,
        env,
        default_value_t = WindowConfig::default().min_fold_batch,
        value_parser = clap::value_parser!(u64).range(1..).try_map(usize::try_from)
    )]
    pub delta_window_fold_batch: usize,

    /// Which path answers `/contract_state` and `/protocol_state`: `off` reads the database;
    /// `shadow` serves the database answer and, on a sample of requests set by
    /// `--entity-cache-shadow-sample-rate`, compares it with the entity cache answer; `serve`
    /// serves the entity cache answer and reads the database for versions the cache cannot
    /// rebuild and for requests without ids. The `rpc` command has no entity cache and always
    /// runs as `off`.
    #[clap(long, env = "ENTITY_CACHE_MODE", value_enum, default_value_t = EntityCacheMode::Off)]
    pub entity_cache_mode: EntityCacheMode,

    /// Share of state requests that `shadow` also answers from the entity cache and compares,
    /// from 0.0 to 1.0. Clients always get the database answer. Other modes ignore it.
    #[clap(long, env = "ENTITY_CACHE_SHADOW_SAMPLE_RATE", default_value_t = 0.0, value_parser = parse_sample_rate)]
    pub entity_cache_shadow_sample_rate: f64,

    /// RPC response caches to turn off, comma-separated: `contract_storage`, `protocol_state`,
    /// `protocol_components`, `traced_entry_points`. A request to an endpoint whose cache is off
    /// always runs the full path. Blank entries are ignored, so an empty value keeps every
    /// cache on (the default).
    #[clap(
        long,
        env = "DISABLED_RPC_CACHES",
        default_value = "",
        hide_default_value = true,
        value_parser = parse_disabled_rpc_caches
    )]
    pub disabled_rpc_caches: DisabledRpcCaches,

    /// Count and page `/protocol_components` requests by protocol system from an in-memory index
    /// of component ids and TVLs, instead of SQL. Postgres then loads only the components on the
    /// requested page. On by default; `false` serves these requests entirely from SQL.
    #[clap(long, env = "COMPONENT_INDEX", default_value_t = true, action = clap::ArgAction::Set)]
    pub component_index: bool,

    /// How many seconds old the newest block of each streamed extractor may be for `/v1/ready`
    /// to report a follower as ready.
    #[clap(long, env = "READY_HEAD_TOLERANCE_SECS", default_value_t = 60)]
    pub ready_head_tolerance_secs: u32,

    /// Name of the s3 bucket used to retrieve spkgs
    #[clap(env = "TYCHO_S3_BUCKET", long, default_value = "repo.propellerheads-propellerheads")]
    //Default is for backward compatibility but needs to be removed later
    pub s3_bucket: Option<String>,

    /// Substreams API endpoint
    #[clap(name = "endpoint", long, default_value = "https://mainnet.eth.streamingfast.io")]
    pub endpoint_url: String,

    /// The server IP
    #[clap(long, default_value = "0.0.0.0")]
    pub server_ip: String,

    /// The server port
    #[clap(long, default_value = "4242")]
    pub server_port: u16,

    /// The server version prefix
    #[clap(long, default_value = "v1")]
    pub server_version_prefix: String,

    /// RPC configuration (URL and retry settings)
    #[command(flatten)]
    pub rpc: RPCArgs,
}

/// The caches named by `--disabled-rpc-caches`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisabledRpcCaches(pub Vec<RpcCacheKind>);

/// Parses a comma-separated list of cache names. Blank entries are ignored, so an empty value
/// names no cache.
fn parse_disabled_rpc_caches(value: &str) -> Result<DisabledRpcCaches, String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| {
            RpcCacheKind::from_str(name, false).map_err(|err| {
                let valid: Vec<String> = RpcCacheKind::value_variants()
                    .iter()
                    .filter_map(|kind| {
                        Some(
                            kind.to_possible_value()?
                                .get_name()
                                .to_string(),
                        )
                    })
                    .collect();
                format!("unknown RPC cache '{name}' ({err}), expected one of: {}", valid.join(", "))
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(DisabledRpcCaches)
}

/// Parses a share from 0.0 to 1.0. Rejects NaN.
fn parse_sample_rate(value: &str) -> Result<f64, String> {
    let rate: f64 = value
        .parse()
        .map_err(|err| format!("`{value}` is not a number: {err}"))?;
    if (0.0..=1.0).contains(&rate) {
        Ok(rate)
    } else {
        Err(format!("must be from 0.0 to 1.0, got {rate}"))
    }
}

/// RPC configuration arguments (url, retry settings, and potentially others, such as batching)
#[derive(Args, Debug, Clone, PartialEq)]
pub struct RPCArgs {
    /// The RPC URL to connect to the Blockchain node
    #[clap(long = "rpc-url", env = "RPC_URL", hide_env_values = true)]
    pub url: String,

    /// Maximum number of RPC retry attempts for failed requests
    #[clap(long = "rpc-max-retries", env = "RPC_MAX_RETRIES", default_value = "5")]
    pub max_retries: usize,

    /// Initial backoff delay in milliseconds before the first retry
    #[clap(long = "rpc-initial-backoff-ms", env = "RPC_INITIAL_BACKOFF_MS", default_value = "150")]
    pub initial_backoff_ms: u64,

    /// Maximum backoff delay in milliseconds (backoff is capped at this value)
    #[clap(long = "rpc-max-backoff-ms", env = "RPC_MAX_BACKOFF_MS", default_value = "5000")]
    pub max_backoff_ms: u64,

    /// Maximum number of requests per RPC batch call. Set to 0 to disable batching.
    /// If not set, uses the client default.
    #[clap(long = "rpc-max-batch-size", env = "RPC_MAX_BATCH_SIZE")]
    pub max_batch_size: Option<usize>,

    /// Maximum number of eth_getStorageAt requests per batch. Overrides max_batch_size for storage
    /// slot queries. If not set, falls back to max_batch_size.
    #[clap(long = "rpc-storage-slot-max-batch-size", env = "RPC_STORAGE_SLOT_MAX_BATCH_SIZE")]
    pub storage_slot_max_batch_size: Option<usize>,
}

impl RPCArgs {
    pub fn build_client(&self) -> Result<EthereumRpcClient, ExtractionError> {
        let retry_config =
            RPCRetryConfig::new(self.max_retries, self.initial_backoff_ms, self.max_backoff_ms);

        if self.storage_slot_max_batch_size == Some(0) {
            return Err(ExtractionError::Setup(
                "--rpc-storage-slot-max-batch-size must be greater than 0".to_string(),
            ));
        }

        let batching_config = match self.max_batch_size {
            Some(0) => Some(RPCBatchingConfig::Disabled),
            Some(max_batch_size) => Some(RPCBatchingConfig::Enabled {
                max_batch_size,
                storage_slot_max_batch_size_override: self.storage_slot_max_batch_size,
            }),
            None => None,
        };

        EthereumRpcClient::new(&self.url)
            .map_err(|e| ExtractionError::Setup(format!("Failed to create RPC client: {e}")))
            .map(|client| {
                let client = client.with_retry(retry_config);
                match batching_config {
                    Some(config) => client.with_batching(config),
                    None => client,
                }
            })
    }
}

#[derive(Args, Debug, Clone, PartialEq)]
pub struct SubstreamsArgs {
    #[clap(flatten)]
    pub auth: SubstreamsAuth,
    /// Enable partial blocks
    #[clap(long, default_value = "false")]
    pub enable_partial_blocks: bool,
}

/// Id and environment variable of `--substreams-api-token`.
const SUBSTREAMS_API_TOKEN: &str = "SUBSTREAMS_API_TOKEN";
/// Id and environment variable of `--substreams-api-key`.
const SUBSTREAMS_API_KEY: &str = "SUBSTREAMS_API_KEY";

/// Exactly one of `--substreams-api-token` and `--substreams-api-key`.
impl Args for SubstreamsAuth {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        cmd.arg(
            Arg::new(SUBSTREAMS_API_TOKEN)
                .long("substreams-api-token")
                .alias("api_token")
                .env(SUBSTREAMS_API_TOKEN)
                .hide_env_values(true)
                .value_parser(clap::value_parser!(String))
                .help("Substreams JWT, sent as the `authorization` header"),
        )
        .arg(
            Arg::new(SUBSTREAMS_API_KEY)
                .long("substreams-api-key")
                .env(SUBSTREAMS_API_KEY)
                .hide_env_values(true)
                .value_parser(clap::value_parser!(String))
                .help("Substreams API key, sent as the `x-api-key` header"),
        )
        .group(
            ArgGroup::new("substreams_auth")
                .args([SUBSTREAMS_API_TOKEN, SUBSTREAMS_API_KEY])
                .required(true)
                .multiple(false),
        )
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        Self::augment_args(cmd)
    }
}

impl FromArgMatches for SubstreamsAuth {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        if let Some(token) = matches.get_one::<String>(SUBSTREAMS_API_TOKEN) {
            return Ok(SubstreamsAuth::Jwt(token.clone()));
        }
        if let Some(key) = matches.get_one::<String>(SUBSTREAMS_API_KEY) {
            return Ok(SubstreamsAuth::ApiKey(key.clone()));
        }
        Err(clap::Error::raw(
            ErrorKind::MissingRequiredArgument,
            "one of --substreams-api-token and --substreams-api-key is required",
        ))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

#[derive(Args, Debug, Clone, PartialEq)]
pub struct IndexArgs {
    #[clap(flatten)]
    pub substreams_args: SubstreamsArgs,

    /// Extractors configuration file
    #[clap(long, env, default_value = "./extractors.yaml")]
    pub extractors_config: String,

    /// Custom chains configuration file
    #[clap(long, env = "TYCHO_CHAINS_CONFIG", default_value = "./chains.yaml")]
    pub chain_config: String,

    /// A comma separated list of blockchains to index on
    #[clap(long, default_value = "ethereum", value_delimiter = ',')]
    pub chains: Vec<String>,

    /// Retention horizon date
    ///
    /// Any data before this date is not kept in storage.
    #[clap(long, env, default_value = "2024-01-01T00:00:00")]
    pub retention_horizon: String,

    /// Settlement contract address used for token transfer simulation.
    /// Defaults to the CoW Swap settlement contract on Ethereum mainnet.
    #[clap(long, default_value = "0xc9f2e6ea1637E499406986ac50ddC92401ce1f58")]
    pub settlement_contract: alloy::primitives::Address,
}

#[derive(Args, Debug, Clone, PartialEq)]
#[expect(
    clippy::partial_pub_fields,
    reason = "the raw `stop_block` may carry a `+` increment prefix, so it is read through the parsing `stop_block()` accessor"
)]
pub struct RunSpkgArgs {
    /// The blockchain to index on
    #[clap(long, default_value = "ethereum")]
    pub chain: String,

    /// Custom chains configuration file
    #[clap(long, env = "TYCHO_CHAINS_CONFIG", default_value = "./chains.yaml")]
    pub chain_config: String,

    #[clap(flatten)]
    pub substreams_args: SubstreamsArgs,

    /// Substreams Package file
    #[clap(long)]
    pub spkg: String,

    /// Substreams Module name
    #[clap(long)]
    pub module: String,

    // The names of the protocol_types to index
    #[clap(long, value_delimiter = ',')]
    pub protocol_type_names: Vec<String>,

    // Protocol system to index
    #[clap(long)]
    pub protocol_system: String,

    /// Substreams start block
    #[clap(long)]
    pub start_block: i64,

    /// Substreams stop block
    ///
    /// Optional. If not provided, the extractor will run until the latest block.
    /// The stop block itself is not indexed: the process exits once the extractor has committed
    /// every block before it, and restarts the extractor while one of them is not final yet.
    /// If prefixed with a `+` the value is interpreted as an increment to the start block.
    /// Defaults to STOP_BLOCK env var or None.
    #[clap(long)]
    stop_block: Option<String>,

    /// Accounts to be initialized before indexing, comma separated. `<address>` reads the full
    /// storage with `debug_storageRangeAt`; `<address>:<slot>:<slot>` reads only the listed
    /// slots with `eth_getStorageAt`, and `<address>:` reads none.
    #[clap(long, value_delimiter = ',')]
    pub initialized_accounts: Vec<InitializedAccount>,

    /// Block number to initialize the accounts at
    #[clap(long, default_value = "0")]
    pub initialization_block: u64,

    /// DCI plugin to use
    ///
    /// Optional. If not provided, the extractor will not use DCI. Available plugins:
    /// - `rpc` - RPC is used to trace and retrieve detected accounts.
    #[clap(long)]
    pub dci_plugin: Option<String>,

    /// Settlement contract address used for token transfer simulation.
    /// Defaults to the CoW Swap settlement contract on Ethereum mainnet.
    #[clap(long, default_value = "0xc9f2e6ea1637E499406986ac50ddC92401ce1f58")]
    pub settlement_contract: alloy::primitives::Address,
}

impl RunSpkgArgs {
    pub fn stop_block(&self) -> Result<Option<i64>, ExtractionError> {
        let Some(stop_block) = &self.stop_block else {
            return Ok(None);
        };
        let invalid = |e: std::num::ParseIntError| {
            ExtractionError::Setup(format!("Invalid stop block '{stop_block}': {e}"))
        };
        match stop_block.strip_prefix('+') {
            Some(increment) => {
                let increment: i64 = increment.parse().map_err(invalid)?;
                Ok(Some(self.start_block + increment))
            }
            None => Ok(Some(stop_block.parse().map_err(invalid)?)),
        }
    }
}

#[derive(Args, Debug, Clone, PartialEq)]
pub struct RpcServerArgs {
    /// The blockchain the database is dedicated to
    #[clap(long, default_value = "ethereum")]
    pub chain: String,

    /// Custom chains configuration file
    #[clap(long, env = "TYCHO_CHAINS_CONFIG", default_value = "./chains.yaml")]
    pub chain_config: String,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct AnalyzeTokenArgs {
    /// Blockchain to execute analysis for.
    #[clap(long)]
    pub chain: Chain,
    /// Settlement contract address used for transfer simulation.
    /// Defaults to the CoW Swap settlement contract on Ethereum mainnet.
    #[clap(long, default_value = "0xc9f2e6ea1637E499406986ac50ddC92401ce1f58")]
    pub settlement_contract: alloy::primitives::Address,
    /// How many concurrent threads to use for token analysis.
    #[clap(long)]
    pub concurrency: usize,
    /// How many tokens to update in a batch per thread.
    #[clap(long)]
    pub update_batch_size: usize,
    /// How many tokens to fetch from the db to distribute to threads (page size). This
    /// should be at least `concurrency * update_batch_size`.
    #[clap(long)]
    pub fetch_batch_size: usize,
    /// Also re-analyze quality-5 tokens that traded within this many days. Quality 5 is
    /// the analysis floor and is otherwise never revisited; a recently traded token gets
    /// a recovery pass because its behavior may have changed after listing (e.g. launch
    /// transfer restrictions lifted). Set to 0 to disable; a large value re-checks every
    /// quality-5 token with active liquidity (backfill).
    #[clap(long, default_value_t = 1)]
    pub recovery_lookback_days: u32,
}

#[cfg(test)]
mod cli_tests {
    use rstest::rstest;

    use super::*;

    #[tokio::test]
    async fn test_arg_parsing_run_cmd() {
        let cli = Cli::try_parse_from(vec![
            "tycho-indexer",
            "--endpoint",
            "http://example.com",
            "--database-url",
            "my_db",
            "--database-insert-batch-size",
            "256",
            "--rpc-url",
            "http://example.com",
            "run",
            "--api_token",
            "your_api_token",
            "--spkg",
            "package.spkg",
            "--module",
            "module_name",
            "--start-block",
            "17361664",
            "--protocol-type-names",
            "pt1,pt2",
            "--protocol-system",
            "test_protocol",
        ])
        .expect("parse errored");

        let expected_args = Cli {
            global_args: GlobalArgs {
                endpoint_url: "http://example.com".to_string(),
                database_url: "my_db".to_string(),
                database_insert_batch_size: 256,
                delta_window_depth: 128,
                delta_window_fold_batch: 1,
                entity_cache_mode: EntityCacheMode::Off,
                entity_cache_shadow_sample_rate: 0.0,
                disabled_rpc_caches: DisabledRpcCaches::default(),
                component_index: true,
                ready_head_tolerance_secs: 60,
                s3_bucket: Some("repo.propellerheads-propellerheads".to_string()),
                server_ip: "0.0.0.0".to_string(),
                server_port: 4242,
                server_version_prefix: "v1".to_string(),
                rpc: RPCArgs {
                    url: "http://example.com".to_string(),
                    max_retries: 5,
                    initial_backoff_ms: 150,
                    max_backoff_ms: 5000,
                    max_batch_size: None,
                    storage_slot_max_batch_size: None,
                },
            },
            command: Command::Run(RunSpkgArgs {
                chain: "ethereum".to_string(),
                chain_config: "./chains.yaml".to_string(),
                spkg: "package.spkg".to_string(),
                module: "module_name".to_string(),
                protocol_type_names: vec!["pt1".to_string(), "pt2".to_string()],
                protocol_system: "test_protocol".to_string(),
                start_block: 17361664,
                stop_block: None,
                substreams_args: SubstreamsArgs {
                    auth: SubstreamsAuth::Jwt("your_api_token".to_string()),
                    enable_partial_blocks: false,
                },
                initialized_accounts: vec![],
                initialization_block: 0,
                dci_plugin: None,
                settlement_contract: "0xc9f2e6ea1637E499406986ac50ddC92401ce1f58"
                    .parse()
                    .unwrap(),
            }),
        };

        assert_eq!(cli, expected_args);
    }

    fn run_args_with_auth(auth: &[&'static str]) -> Vec<&'static str> {
        let mut args = vec![
            "tycho-indexer",
            "--endpoint",
            "http://example.com",
            "--database-url",
            "my_db",
            "--rpc-url",
            "http://example.com",
            "run",
            "--spkg",
            "package.spkg",
            "--module",
            "module_name",
            "--protocol-type-names",
            "pt1",
            "--protocol-system",
            "test_protocol",
            "--start-block",
            "17361664",
        ];
        args.extend_from_slice(auth);
        args
    }

    fn parsed_auth(auth: &[&'static str]) -> SubstreamsAuth {
        let cli = Cli::try_parse_from(run_args_with_auth(auth)).expect("parse errored");
        let Command::Run(run_args) = cli.command else {
            panic!("expected the run command");
        };
        run_args.substreams_args.auth
    }

    #[test]
    fn substreams_api_token_is_a_jwt() {
        assert_eq!(
            parsed_auth(&["--substreams-api-token", "a.b.c"]),
            SubstreamsAuth::Jwt("a.b.c".to_string())
        );
    }

    #[test]
    fn substreams_api_key_is_an_api_key() {
        assert_eq!(
            parsed_auth(&["--substreams-api-key", "server_0123"]),
            SubstreamsAuth::ApiKey("server_0123".to_string())
        );
    }

    #[test]
    fn substreams_token_and_key_together_are_rejected() {
        let err = Cli::try_parse_from(run_args_with_auth(&[
            "--substreams-api-token",
            "a.b.c",
            "--substreams-api-key",
            "server_0123",
        ]))
        .expect_err("both credentials should be rejected");

        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    fn args_with_delta_window(depth: &'static str, fold_batch: &'static str) -> Vec<&'static str> {
        vec![
            "tycho-indexer",
            "--endpoint",
            "http://example.com",
            "--database-url",
            "my_db",
            "--rpc-url",
            "http://example.com",
            "--rpc-max-retries",
            "10",
            "--rpc-initial-backoff-ms",
            "200",
            "--rpc-max-backoff-ms",
            "10000",
            "--delta-window-depth",
            depth,
            "--delta-window-fold-batch",
            fold_batch,
            "index",
            "--extractors-config",
            "/opt/extractors.yaml",
            "--api_token",
            "your_api_token",
            "--enable-partial-blocks",
        ]
    }

    #[test]
    fn test_arg_parsing_delta_window_flags() {
        let cli = Cli::try_parse_from(args_with_delta_window("64", "4")).expect("parse errored");

        assert_eq!(cli.global_args.delta_window_depth, 64);
        assert_eq!(cli.global_args.delta_window_fold_batch, 4);
    }

    #[test]
    fn test_arg_parsing_rejects_zero_delta_window_flags() {
        assert!(Cli::try_parse_from(args_with_delta_window("0", "1")).is_err());
        assert!(Cli::try_parse_from(args_with_delta_window("128", "0")).is_err());
    }

    #[rstest]
    #[case::off("off", EntityCacheMode::Off)]
    #[case::shadow("shadow", EntityCacheMode::Shadow)]
    #[case::serve("serve", EntityCacheMode::Serve)]
    fn test_arg_parsing_entity_cache_mode(
        #[case] value: &'static str,
        #[case] expected: EntityCacheMode,
    ) {
        let mut args = args_with_delta_window("128", "1");
        args.splice(1..1, ["--entity-cache-mode", value]);

        let cli = Cli::try_parse_from(args).expect("parse errored");

        assert_eq!(cli.global_args.entity_cache_mode, expected);
    }

    #[rstest]
    #[case::empty("", vec![])]
    #[case::one("protocol_state", vec![RpcCacheKind::ProtocolState])]
    #[case::two(
        "contract_storage,traced_entry_points",
        vec![RpcCacheKind::ContractStorage, RpcCacheKind::TracedEntryPoints]
    )]
    #[case::blank_entries_and_spaces(" protocol_components , ,", vec![RpcCacheKind::ProtocolComponents])]
    fn test_arg_parsing_disabled_rpc_caches(
        #[case] value: &'static str,
        #[case] expected: Vec<RpcCacheKind>,
    ) {
        let mut args = args_with_delta_window("128", "1");
        args.splice(1..1, ["--disabled-rpc-caches", value]);

        let cli = Cli::try_parse_from(args).expect("parse errored");

        assert_eq!(cli.global_args.disabled_rpc_caches, DisabledRpcCaches(expected));
    }

    #[test]
    fn test_arg_parsing_rejects_unknown_rpc_cache() {
        let mut args = args_with_delta_window("128", "1");
        args.splice(1..1, ["--disabled-rpc-caches", "tokens"]);

        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test]
    fn test_arg_parsing_component_index_is_on_by_default() {
        let default =
            Cli::try_parse_from(args_with_delta_window("128", "1")).expect("parse errored");
        let mut args = args_with_delta_window("128", "1");
        args.splice(1..1, ["--component-index", "false"]);
        let disabled = Cli::try_parse_from(args).expect("parse errored");

        assert!(default.global_args.component_index);
        assert!(!disabled.global_args.component_index);
    }

    #[test]
    fn test_arg_parsing_rejects_unknown_entity_cache_mode() {
        let mut args = args_with_delta_window("128", "1");
        args.splice(1..1, ["--entity-cache-mode", "on"]);

        assert!(Cli::try_parse_from(args).is_err());
    }

    #[rstest]
    #[case::none("0.0", 0.0)]
    #[case::share("0.25", 0.25)]
    #[case::all("1.0", 1.0)]
    fn test_arg_parsing_shadow_sample_rate(#[case] value: &'static str, #[case] expected: f64) {
        let mut args = args_with_delta_window("128", "1");
        args.splice(1..1, ["--entity-cache-shadow-sample-rate", value]);

        let cli = Cli::try_parse_from(args).expect("parse errored");

        assert_eq!(
            cli.global_args
                .entity_cache_shadow_sample_rate,
            expected
        );
    }

    #[test]
    fn test_arg_parsing_shadow_sample_rate_defaults_to_zero() {
        let cli = Cli::try_parse_from(args_with_delta_window("128", "1")).expect("parse errored");

        assert_eq!(
            cli.global_args
                .entity_cache_shadow_sample_rate,
            0.0
        );
    }

    #[rstest]
    #[case::negative("-0.1")]
    #[case::above_one("1.5")]
    #[case::not_a_number("NaN")]
    #[case::text("often")]
    fn test_arg_parsing_rejects_a_bad_shadow_sample_rate(#[case] value: &'static str) {
        let mut args = args_with_delta_window("128", "1");
        args.splice(1..1, ["--entity-cache-shadow-sample-rate", value]);

        assert!(Cli::try_parse_from(args).is_err());
    }

    #[tokio::test]
    async fn test_arg_parsing_index_cmd() {
        let cli = Cli::try_parse_from(vec![
            "tycho-indexer",
            "--endpoint",
            "http://example.com",
            "--database-url",
            "my_db",
            "--rpc-url",
            "http://example.com",
            "--rpc-max-retries",
            "10",
            "--rpc-initial-backoff-ms",
            "200",
            "--rpc-max-backoff-ms",
            "10000",
            "index",
            "--extractors-config",
            "/opt/extractors.yaml",
            "--api_token",
            "your_api_token",
            "--enable-partial-blocks",
        ])
        .expect("parse errored");

        let expected_args = Cli {
            global_args: GlobalArgs {
                endpoint_url: "http://example.com".to_string(),
                database_url: "my_db".to_string(),
                database_insert_batch_size: 0,
                delta_window_depth: 128,
                delta_window_fold_batch: 1,
                entity_cache_mode: EntityCacheMode::Off,
                entity_cache_shadow_sample_rate: 0.0,
                disabled_rpc_caches: DisabledRpcCaches::default(),
                component_index: true,
                ready_head_tolerance_secs: 60,
                s3_bucket: Some("repo.propellerheads-propellerheads".to_string()),
                server_ip: "0.0.0.0".to_string(),
                server_port: 4242,
                server_version_prefix: "v1".to_string(),
                rpc: RPCArgs {
                    url: "http://example.com".to_string(),
                    max_retries: 10,
                    initial_backoff_ms: 200,
                    max_backoff_ms: 10000,
                    max_batch_size: None,
                    storage_slot_max_batch_size: None,
                },
            },
            command: Command::Index(IndexArgs {
                substreams_args: SubstreamsArgs {
                    auth: SubstreamsAuth::Jwt("your_api_token".to_string()),
                    enable_partial_blocks: true,
                },
                chains: vec!["ethereum".to_string()],
                extractors_config: "/opt/extractors.yaml".to_string(),
                chain_config: "./chains.yaml".to_string(),
                retention_horizon: "2024-01-01T00:00:00".to_string(),
                settlement_contract: "0xc9f2e6ea1637E499406986ac50ddC92401ce1f58"
                    .parse()
                    .unwrap(),
            }),
        };

        assert_eq!(cli, expected_args);
    }

    #[test]
    fn test_arg_parsing_missing_val() {
        let args = Cli::try_parse_from(vec![
            "tycho-indexer",
            "--spkg",
            "package.spkg",
            "--module",
            "module_name",
        ]);

        assert!(args.is_err());
    }

    #[test]
    fn test_rpc_args_conversion_to_rpc() {
        let rpc_args = RPCArgs {
            url: "https://eth.example.com".to_string(),
            max_retries: 7,
            initial_backoff_ms: 250,
            max_backoff_ms: 8000,
            max_batch_size: Some(100),
            storage_slot_max_batch_size: Some(2000),
        };

        let rpc_client = rpc_args.build_client().unwrap();

        let rpc_config = rpc_client.get_retry_config();
        assert_eq!(rpc_config.max_retries, 7);
        assert_eq!(rpc_config.initial_backoff_ms, 250);
        assert_eq!(rpc_config.max_backoff_ms, 8000);
        assert_eq!(rpc_client.get_url(), "https://eth.example.com");

        let batching_config = rpc_client.get_batching_config();
        assert_eq!(batching_config.max_batch_size(), Some(100));
        assert_eq!(batching_config.storage_slot_max_batch_size(), Some(2000));
    }

    #[test]
    fn test_rpc_args_storage_slot_falls_back_to_max_batch_size() {
        let rpc_args = RPCArgs {
            url: "https://eth.example.com".to_string(),
            max_retries: 3,
            initial_backoff_ms: 100,
            max_backoff_ms: 5000,
            max_batch_size: Some(10),
            storage_slot_max_batch_size: None,
        };

        let rpc_client = rpc_args.build_client().unwrap();
        let batching_config = rpc_client.get_batching_config();
        assert_eq!(batching_config.max_batch_size(), Some(10));
        assert_eq!(batching_config.storage_slot_max_batch_size(), Some(10));
    }

    #[test]
    fn test_rpc_args_batching_disabled() {
        let rpc_args = RPCArgs {
            url: "https://eth.example.com".to_string(),
            max_retries: 3,
            initial_backoff_ms: 100,
            max_backoff_ms: 5000,
            max_batch_size: Some(0),
            storage_slot_max_batch_size: None,
        };

        let rpc_client = rpc_args.build_client().unwrap();
        let batching_config = rpc_client.get_batching_config();
        assert_eq!(batching_config.max_batch_size(), None);
        assert_eq!(batching_config.storage_slot_max_batch_size(), None);
    }

    #[test]
    #[should_panic(expected = "--rpc-storage-slot-max-batch-size must be greater than 0")]
    fn test_rpc_args_zero_storage_slot_batch_size_panics() {
        let rpc_args = RPCArgs {
            url: "https://eth.example.com".to_string(),
            max_retries: 3,
            initial_backoff_ms: 100,
            max_backoff_ms: 5000,
            max_batch_size: Some(50),
            storage_slot_max_batch_size: Some(0),
        };

        rpc_args.build_client().unwrap();
    }
}
