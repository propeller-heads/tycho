//! Admin pausing end to end against a real database: one indexer process with its admin
//! endpoints, pause refresher, extractor and `protocol_components` endpoint, restarted mid-test.

use std::{
    collections::{HashMap, HashSet},
    net::TcpListener,
    sync::{Arc, RwLock},
    time::Duration,
};

use actix_web::dev::ServerHandle;
use serde::{de::DeserializeOwned, Serialize};
use tokio::{sync::watch, task::JoinHandle, time::timeout};
use tycho_common::{
    dto,
    models::{Chain, FinancialType, ImplementationType},
    storage::ProtocolGateway,
    traits::MockTokenPreProcessor,
    Bytes,
};
use tycho_ethereum::rpc::EthereumRpcClient;
use tycho_protobuf::pb::tycho::evm::v1::BlockChanges as PbBlockChanges;
use tycho_storage::postgres::{builder::GatewayBuilder, db_fixtures, testing::run_against_db};

use crate::{
    extractor::{
        chain_state::ChainState,
        pause::{PauseRefresher, PauseRegistry},
        protocol_cache::ProtocolMemoryCache,
        protocol_extractor::{ExtractorPgGateway, ProtocolExtractor, ResumeFrom},
        writer_status::WriterStatus,
        ExtractionError, Extractor, ExtractorMsg, MockExtractorExtension,
    },
    pb::sf::substreams::{rpc::v2::BlockUndoSignal, v1::BlockRef},
    services::ServicesBuilder,
    testing::fixtures as pb_fixtures,
};

const CHAIN: Chain = Chain::Ethereum;
const SYSTEM: &str = "test_protocol";
const EXTRACTOR: &str = "test_extractor";
/// The indexed component the test pauses and unpauses.
const COMPONENT: &str = "component_p";
const COMPONENT_TVL: f64 = 1234.5;
const API_KEY: &str = "secret";
/// Large enough that no block of the test reaches the database, so the restarted extractor has
/// no stored cursor and `Process::stop` can abort the database writer.
const COMMIT_BATCH_SIZE: usize = 100;
/// How long a pause change may take to reach the registry or the `protocol_components` endpoint.
const PROPAGATION_DEADLINE: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

type TestExtractor =
    ProtocolExtractor<ExtractorPgGateway, MockTokenPreProcessor, MockExtractorExtension>;

/// The parts of an indexing process that admin pausing goes through.
struct Process {
    extractor: TestExtractor,
    /// Notified after each refresh that changes the paused sets.
    pause_changes: watch::Receiver<()>,
    server: ServerHandle,
    server_task: JoinHandle<Result<(), ExtractionError>>,
    port: u16,
    tasks: Vec<JoinHandle<()>>,
}

impl Process {
    /// Builds the gateways and the extractor, loads the pause registry, and starts the refresher
    /// and the server with its admin endpoints. The test drives the extractor directly, as the
    /// only writer.
    async fn start() -> Self {
        let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
        let (cached_gw, rpc_gw, writer) = GatewayBuilder::new(&db_url)
            .set_chains(&[CHAIN])
            .set_protocol_systems(&[SYSTEM.to_owned()])
            .build_with_rpc_gateway()
            .await
            .expect("gateways build");

        let registry = PauseRegistry::load(&rpc_gw, &CHAIN, HashSet::from([SYSTEM.to_owned()]))
            .await
            .expect("pauses load");
        let refresher = PauseRefresher::new(rpc_gw.clone(), CHAIN, Arc::new(RwLock::new(registry)));
        let pauses = refresher.watch();
        let pause_changes = pauses.changes();
        let refresher_task = tokio::spawn(refresher.run());

        // The test blocks bring no tokens.
        let mut token_pre_processor = MockTokenPreProcessor::new();
        token_pre_processor
            .expect_get_tokens()
            .returning(|_, _, _| Vec::new());
        let protocol_cache = ProtocolMemoryCache::new(
            CHAIN,
            chrono::Duration::seconds(900),
            Arc::new(cached_gw.clone()),
        );
        let extractor = TestExtractor::new(
            ExtractorPgGateway::new(EXTRACTOR, CHAIN, COMMIT_BATCH_SIZE, cached_gw),
            COMMIT_BATCH_SIZE,
            EXTRACTOR,
            CHAIN,
            ChainState::default(),
            SYSTEM.to_owned(),
            protocol_cache,
            HashMap::new(),
            token_pre_processor,
            None,
            WriterStatus::leader(),
            ResumeFrom::Database,
        )
        .await
        .expect("extractor builds")
        .with_pause_registry(Arc::clone(pauses.registry()));

        let rpc = EthereumRpcClient::new("http://127.0.0.1:1").expect("rpc client");
        let port = free_port();
        let (server, server_task) =
            ServicesBuilder::new(rpc_gw, rpc, API_KEY.to_owned(), pauses, CHAIN)
                .bind("127.0.0.1")
                .port(port)
                .protocol_systems(vec![SYSTEM.to_owned()])
                .admin_endpoints()
                .run()
                .expect("server starts");
        Self {
            extractor,
            pause_changes,
            server,
            port,
            server_task,
            tasks: vec![refresher_task, writer],
        }
    }

    async fn stop(self) {
        self.server.stop(false).await;
        self.server_task
            .await
            .expect("server task joins")
            .expect("server stops cleanly");
        for task in self.tasks {
            task.abort();
        }
    }

    /// Feeds the extractor full block `number`, with no changes, and returns its message.
    async fn block(&self, number: u64) -> ExtractorMsg {
        let changes =
            PbBlockChanges { block: Some(pb_fixtures::pb_blocks(number)), ..Default::default() };
        let cursor = format!("cursor@{number}");
        self.extractor
            .handle_tick_scoped_data(pb_fixtures::pb_block_scoped_data(
                &changes,
                Some(&cursor),
                Some(1),
            ))
            .await
            .expect("block processes")
            .expect("a full block yields a message")
    }

    /// Reverts the extractor to block `number` and returns the revert message.
    async fn revert_to(&self, number: u64) -> ExtractorMsg {
        let hash = Bytes::from(pb_fixtures::pb_blocks(number).hash);
        self.extractor
            .handle_revert(BlockUndoSignal {
                last_valid_block: Some(BlockRef { id: hash.to_string(), number }),
                last_valid_cursor: format!("cursor@{number}"),
            })
            .await
            .expect("revert processes")
            .expect("a revert yields a message")
    }

    /// Waits until the refresher applies a pause table change to the registry.
    async fn wait_for_pause_change(&mut self) {
        timeout(PROPAGATION_DEADLINE, self.pause_changes.changed())
            .await
            .expect("the refresher picks up the change in time")
            .expect("the refresher is running");
    }

    async fn admin<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize) -> T {
        post(self.port, path, body, Some(API_KEY)).await
    }

    /// The `paused_component_ids` of a `protocol_components` request for `COMPONENT`.
    async fn paused_component_ids(&self) -> Vec<String> {
        let body = dto::ProtocolComponentsRequestBody::id_filtered(
            SYSTEM,
            vec![COMPONENT.to_owned()],
            CHAIN.into(),
        );
        let response: dto::ProtocolComponentRequestResponse =
            post(self.port, "/v1/protocol_components", &body, None).await;
        assert_eq!(response.protocol_components.len(), 1, "{COMPONENT} is indexed");
        response.paused_component_ids
    }

    /// Polls `protocol_components` until it flags exactly `expected`. The server clears its
    /// cached responses on a pause change in its own task, so a change shows up there shortly
    /// after the registry has it.
    async fn wait_for_paused_component_ids(&self, expected: &[&str]) {
        let mut last_seen = Vec::new();
        let poll = async {
            loop {
                last_seen = self.paused_component_ids().await;
                if last_seen == expected {
                    return;
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        };
        if timeout(PROPAGATION_DEADLINE, poll)
            .await
            .is_err()
        {
            panic!("protocol_components flags {last_seen:?}, never {expected:?}");
        }
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("free local port")
        .port()
}

/// Sends `body` as a JSON `POST` to `path` on the local server at `port`, with `api_key` if
/// given, and decodes the response body. Panics on a status other than 200.
async fn post<T: DeserializeOwned>(
    port: u16,
    path: &str,
    body: &impl Serialize,
    api_key: Option<&str>,
) -> T {
    let mut request = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}{path}"))
        .json(body);
    if let Some(key) = api_key {
        request = request.header("Authorization", key);
    }
    let response = request
        .send()
        .await
        .expect("send the request");
    let status = response.status();
    let body = response
        .text()
        .await
        .expect("read the response");
    assert_eq!(status, reqwest::StatusCode::OK, "POST {path} failed: {body}");
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("POST {path} returned {body}: {e}"))
}

/// Inserts `COMPONENT` of `SYSTEM` with the rows it needs, and stores its TVL as `COMPONENT_TVL`.
async fn insert_component(
    pool: &diesel_async::pooled_connection::deadpool::Pool<diesel_async::AsyncPgConnection>,
) {
    let mut conn = pool
        .get()
        .await
        .expect("pool gets a connection");
    let chain_id = db_fixtures::insert_chain(&mut conn, &CHAIN.to_string()).await;
    // The gateways load the chain's native token when they are built.
    db_fixtures::insert_token(
        &mut conn,
        chain_id,
        "0000000000000000000000000000000000000000",
        "ETH",
        18,
        Some(100),
    )
    .await;
    let blocks = db_fixtures::insert_blocks(&mut conn, chain_id).await;
    let tx_hash = "0xbb7e16d797a9e2fbc537e30f91ed3d27a254dd9578aa4c3af3e5f0d3e8130945";
    let txns = db_fixtures::insert_txns(&mut conn, &[(blocks[0], 1, tx_hash)]).await;
    let system_id = db_fixtures::insert_protocol_system(&mut conn, SYSTEM.to_owned()).await;
    let type_id = db_fixtures::insert_protocol_type(
        &mut conn,
        "pool",
        Some(FinancialType::Swap),
        None,
        Some(ImplementationType::Custom),
    )
    .await;
    let mut token_ids = Vec::new();
    for (address, symbol) in [
        ("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2", "WETH"),
        ("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48", "USDC"),
    ] {
        let (_, token_id) =
            db_fixtures::insert_token(&mut conn, chain_id, address, symbol, 18, None).await;
        token_ids.push(token_id);
    }
    db_fixtures::insert_protocol_component(
        &mut conn,
        COMPONENT,
        chain_id,
        system_id,
        type_id,
        txns[0],
        Some(token_ids),
        None,
    )
    .await;

    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    GatewayBuilder::new(&db_url)
        .set_chains(&[CHAIN])
        .build_direct_gw()
        .await
        .expect("gateway builds")
        .upsert_component_tvl(&CHAIN, &HashMap::from([(COMPONENT.to_owned(), COMPONENT_TVL)]))
        .await
        .expect("TVL stores");
}

#[tokio::test]
async fn test_serial_db_admin_pause() {
    run_against_db(|pool| async move {
        insert_component(&pool).await;
        let mut process = Process::start().await;
        process.block(1).await;
        assert!(process
            .paused_component_ids()
            .await
            .is_empty());

        let pause_request = dto::PauseComponentsRequestBody {
            protocol_system: SYSTEM.to_owned(),
            component_ids: vec![COMPONENT.to_owned()],
            reason: None,
            actor: None,
            evidence_url: None,
        };
        let paused: dto::PauseComponentsRequestResponse = process
            .admin("/v1/admin/pause", &pause_request)
            .await;
        assert_eq!(
            paused,
            dto::PauseComponentsRequestResponse {
                paused: vec![COMPONENT.to_owned()],
                already_paused: vec![],
                not_indexed: vec![],
            }
        );
        process.wait_for_pause_change().await;

        let pause_block = process.block(2).await;
        assert_eq!(pause_block.paused_components, HashSet::from([COMPONENT.to_owned()]));
        assert!(pause_block
            .unpaused_components
            .is_empty());
        process
            .wait_for_paused_component_ids(&[COMPONENT])
            .await;

        // Reverting the block that carried the pause neither ends the pause nor sends it again.
        let revert = process.revert_to(1).await;
        assert!(revert.paused_components.is_empty());
        assert!(revert.unpaused_components.is_empty());

        process.stop().await;
        let mut process = Process::start().await;
        assert_eq!(process.paused_component_ids().await, vec![COMPONENT.to_owned()]);
        let after_restart = process.block(2).await;
        assert!(after_restart
            .paused_components
            .is_empty());
        assert!(after_restart
            .unpaused_components
            .is_empty());

        let unpause_request = dto::UnpauseComponentsRequestBody {
            protocol_system: SYSTEM.to_owned(),
            component_ids: vec![COMPONENT.to_owned()],
            actor: None,
            reason: None,
        };
        let unpaused: dto::UnpauseComponentsRequestResponse = process
            .admin("/v1/admin/unpause", &unpause_request)
            .await;
        assert_eq!(
            unpaused,
            dto::UnpauseComponentsRequestResponse {
                unpaused: vec![COMPONENT.to_owned()],
                already_unpaused: vec![],
            }
        );
        process.wait_for_pause_change().await;

        let unpause_block = process.block(3).await;
        assert_eq!(unpause_block.unpaused_components, HashSet::from([COMPONENT.to_owned()]));
        assert!(unpause_block
            .paused_components
            .is_empty());
        assert_eq!(
            unpause_block
                .component_tvl
                .get(COMPONENT),
            Some(&COMPONENT_TVL)
        );
        process
            .wait_for_paused_component_ids(&[])
            .await;

        process.stop().await;
    })
    .await;
}
