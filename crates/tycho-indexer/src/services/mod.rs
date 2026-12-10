//! This module contains Tycho web services implementation
use std::{
    collections::HashMap,
    sync::{mpsc, Arc},
};

use actix_cors::Cors;
use actix_web::{dev::ServerHandle, http, middleware as actix_middleware, web, App, HttpServer};
use actix_web_opentelemetry::RequestTracing;
use deltas_buffer::PendingDeltasBuffer;
use futures03::future::try_join_all;
use tokio::task::JoinHandle;
use tracing::info;
use tycho_common::{
    models::Chain,
    storage::{ComponentPauseGateway, Gateway},
};
use tycho_ethereum::{
    rpc::EthereumRpcClient, services::entrypoint_tracer::tracer::EVMEntrypointService,
};
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use crate::{
    extractor::{
        pause::PauseWatch, runner::ExtractorHandle, writer_status::WriterStatus, ExtractionError,
    },
    services::{
        api_docs::ApiDoc,
        deltas_buffer::PendingDeltas,
        middleware::{
            close_connection_on_shutdown, compression_middleware, rpc_metrics_middleware,
        },
        state::{
            service::StateService,
            shadow::{self, Sampler, Shadow},
            window::{new_windows, DiscardSink, FoldSink},
        },
    },
};

mod access_control;
mod admin;
mod api_docs;
mod cache;
mod client_metadata;
#[cfg(feature = "jemalloc")]
mod debug;
mod deltas_buffer;
mod middleware;
mod off_worker;
mod rpc;
mod state;
mod ws;

pub use cache::RpcCacheKind;
pub use middleware::PlansConfig;
pub use state::{
    cache::EntityCache, catch_up::CacheCatchUp, service::EntityCacheSetup, window::WindowConfig,
    EntityCacheMode,
};

/// Helper struct to build Tycho services such as HTTP and WS server.
pub struct ServicesBuilder<G> {
    prefix: String,
    port: u16,
    bind: String,
    rpc: EthereumRpcClient,
    api_key: String,
    extractor_handles: ws::MessageSenderMap,
    db_gateway: G,
    plans_config: PlansConfig,
    dci_protocols: Vec<String>,
    /// Active protocol systems derived from extractor config.
    protocol_systems: Vec<String>,
    /// Pre-built receivers for PendingDeltas (one per extractor).
    pending_deltas_rxs: Vec<tokio::sync::mpsc::Receiver<crate::extractor::DeltaCommand>>,
    window_config: WindowConfig,
    /// Role of this process as database writer, read by the health and readiness endpoints.
    writer_status: Option<WriterStatus>,
    /// `Off` makes the windows fold into a `DiscardSink` and every state request read the
    /// database.
    entity_cache: EntityCacheSetup<Arc<EntityCache>>,
    /// Share of state requests that shadow mode compares.
    shadow_sample_rate: f64,
    /// RPC response caches that stay off.
    disabled_rpc_caches: Vec<RpcCacheKind>,
    /// How old the newest block of a streamed extractor may be on a ready follower.
    ready_head_tolerance: chrono::Duration,
    /// Turns `true` when the process shuts down, which closes every websocket connection and
    /// ends the open HTTP/1 connections after their next response.
    shutdown: Option<tokio::sync::watch::Receiver<bool>>,
    /// The admin pauses of this process.
    pauses: PauseWatch,
    /// The chain this server serves.
    chain: Chain,
    /// Serves the admin endpoints that pause, unpause and list paused components.
    admin_endpoints: bool,
}

/// Resolves with the first error either service task produces, or with `Ok` once both end
/// cleanly. A task that ends cleanly on its own does not end the join, so the shutdown
/// sequence still drains the server.
async fn join_services(
    tasks: [JoinHandle<Result<(), ExtractionError>>; 2],
) -> Result<(), ExtractionError> {
    let flattened = tasks.map(|task| async move {
        task.await.unwrap_or_else(|join_err| {
            Err(ExtractionError::Unknown(format!("Service task panicked: {join_err}")))
        })
    });
    try_join_all(flattened).await?;
    Ok(())
}

impl<G> ServicesBuilder<G>
where
    G: Gateway + ComponentPauseGateway + Clone + Send + Sync + 'static,
{
    /// Creates a builder for a server that serves `chain`. Its `/protocol_components` responses
    /// flag the components paused in `pauses`, and each change of `pauses` clears the response
    /// caches that depend on it.
    pub fn new(
        db_gateway: G,
        rpc: EthereumRpcClient,
        api_key: String,
        pauses: PauseWatch,
        chain: Chain,
    ) -> Self {
        Self {
            prefix: "v1".to_owned(),
            port: 4242,
            bind: "0.0.0.0".to_owned(),
            rpc,
            api_key,
            extractor_handles: HashMap::new(),
            db_gateway,
            plans_config: PlansConfig::default(),
            dci_protocols: Vec::new(),
            protocol_systems: Vec::new(),
            pending_deltas_rxs: Vec::new(),
            window_config: WindowConfig::default(),
            entity_cache: EntityCacheSetup::Off,
            shadow_sample_rate: 0.0,
            disabled_rpc_caches: Vec::new(),
            writer_status: None,
            ready_head_tolerance: rpc::DEFAULT_READY_HEAD_TOLERANCE,
            shutdown: None,
            pauses,
            chain,
            admin_endpoints: false,
        }
    }

    /// Once `shutdown` turns `true`, closes every websocket connection and closes each open
    /// HTTP/1 connection after its next response, so that clients connect to another instance.
    pub fn close_connections_on(mut self, shutdown: tokio::sync::watch::Receiver<bool>) -> Self {
        self.shutdown = Some(shutdown);
        self
    }

    /// Turns on the admin endpoints that pause, unpause and list paused components.
    pub fn admin_endpoints(mut self) -> Self {
        self.admin_endpoints = true;
        self
    }

    /// Turns the given RPC response caches off. Requests to those endpoints always run the
    /// full path.
    pub fn disabled_rpc_caches(mut self, kinds: Vec<RpcCacheKind>) -> Self {
        self.disabled_rpc_caches = kinds;
        self
    }

    /// Sets the retention depth and fold batch of every extractor's `DeltaWindow`.
    pub fn window_config(mut self, v: WindowConfig) -> Self {
        self.window_config = v;
        self
    }

    /// Sets which path answers the state endpoints, and the entity cache behind it.
    ///
    /// The cache must be fully loaded: the windows fold into it and requests read it from the
    /// first block on. Ignored without extractors: the standalone rpc server has no windows, so
    /// it always runs as [`EntityCacheSetup::Off`].
    pub fn entity_cache(mut self, setup: EntityCacheSetup<Arc<EntityCache>>) -> Self {
        self.entity_cache = setup;
        self
    }

    /// Sets the share of state requests that `shadow` compares, from 0.0 to 1.0. Other modes
    /// ignore it.
    pub fn shadow_sample_rate(mut self, rate: f64) -> Self {
        self.shadow_sample_rate = rate;
        self
    }

    /// Sets the role of this process as database writer. With it, the health endpoint fails while
    /// this process is the leader and has stopped confirming its leader lock, and the readiness
    /// endpoint fails while this process is a follower behind the chain head.
    pub fn writer_status(mut self, v: WriterStatus) -> Self {
        self.writer_status = Some(v);
        self
    }

    /// Sets how old the newest block of each streamed extractor may be for the readiness endpoint
    /// to report a follower as ready.
    pub fn ready_head_tolerance(mut self, tolerance: chrono::Duration) -> Self {
        self.ready_head_tolerance = tolerance;
        self
    }

    /// Sets protocol systems that use Dynamic Contract Indexing (DCI).
    pub fn dci_protocols(mut self, dci_protocols: Vec<String>) -> Self {
        self.dci_protocols = dci_protocols;
        self
    }

    /// Sets the active protocol systems derived from extractor config.
    pub fn protocol_systems(mut self, protocol_systems: Vec<String>) -> Self {
        self.protocol_systems = protocol_systems;
        self
    }

    /// Registers extractors for the services
    pub fn register_extractors(mut self, handles: Vec<ExtractorHandle>) -> Self {
        for e in handles {
            let id = e.get_id();
            self.extractor_handles
                .insert(id, Arc::new(e));
        }
        self
    }

    /// Sets the URL prefix for the endpoints
    pub fn prefix(mut self, v: &str) -> Self {
        v.clone_into(&mut self.prefix);
        self
    }

    /// Sets the IP address for the server
    pub fn bind(mut self, v: &str) -> Self {
        v.clone_into(&mut self.bind);
        self
    }

    /// Sets the port for the server
    pub fn port(mut self, v: u16) -> Self {
        self.port = v;
        self
    }

    pub fn plans_config(mut self, v: PlansConfig) -> Self {
        self.plans_config = v;
        self
    }

    /// Sets the pre-built receivers for PendingDeltas (one per extractor).
    pub fn pending_deltas(
        mut self,
        rxs: Vec<tokio::sync::mpsc::Receiver<crate::extractor::DeltaCommand>>,
    ) -> Self {
        self.pending_deltas_rxs = rxs;
        self
    }

    /// Starts the Tycho server. Returns a tuple containing a handle for the server and a Tokio
    /// handle for the tasks. If no extractor tasks are registered, it starts the server without
    /// running the delta tasks.
    pub fn run(
        self,
    ) -> Result<(ServerHandle, JoinHandle<Result<(), ExtractionError>>), ExtractionError> {
        let open_api = ApiDoc::openapi();

        // If no extractors are registered, run the server without spawning extractor-related tasks.
        if self.extractor_handles.is_empty() {
            info!("Starting standalone rpc server");
            self.start_server(None, open_api, None, EntityCacheSetup::Off)
        } else {
            info!("Starting full server");
            self.start_server_with_deltas(open_api)
        }
    }

    /// Runs the server with both RPC and WebSocket services, and spawns tasks for handling
    /// pending delta processing.
    fn start_server_with_deltas(
        mut self,
        openapi: utoipa::openapi::OpenApi,
    ) -> Result<(ServerHandle, JoinHandle<Result<(), ExtractionError>>), ExtractionError> {
        let sink: Arc<dyn FoldSink> = match self.entity_cache.cache() {
            Some(cache) => cache.clone(),
            None => Arc::new(DiscardSink),
        };
        let windows = new_windows(
            self.extractor_handles
                .keys()
                .map(|e_id| e_id.name.as_str()),
            self.window_config,
        );
        let pending_deltas = PendingDeltas::from_windows(windows.clone(), sink);
        info!(
            depth = self.window_config.depth,
            min_fold_batch = self.window_config.min_fold_batch,
            "DeltaWindow configured"
        );

        let pending_deltas_rxs = std::mem::take(&mut self.pending_deltas_rxs);

        let pending_deltas_clone = pending_deltas.clone();
        let (start_tx, start_rx) = mpsc::sync_channel::<()>(1);
        let deltas_task = tokio::spawn(async move {
            pending_deltas_clone
                .run(pending_deltas_rxs, start_tx)
                .await
                .map_err(|err| ExtractionError::Unknown(err.to_string()))
        });

        // Wait for the pending deltas task to start
        start_rx.recv().map_err(|err| {
            ExtractionError::ServiceError(format!(
                "Failed to receive PendingDeltas start signal: {err}"
            ))
        })?;
        let state_service = match self.entity_cache.clone() {
            EntityCacheSetup::Off => EntityCacheSetup::Off,
            EntityCacheSetup::Shadow(cache) => {
                let service = Arc::new(StateService::new(windows, cache));
                EntityCacheSetup::Shadow(Shadow::new(
                    service,
                    Sampler::new(self.shadow_sample_rate),
                ))
            }
            EntityCacheSetup::Serve(cache) => {
                EntityCacheSetup::Serve(Arc::new(StateService::new(windows, cache)))
            }
        };
        if matches!(state_service, EntityCacheSetup::Shadow(_)) {
            shadow::register_metrics(self.shadow_sample_rate);
            info!(
                sample_rate = self.shadow_sample_rate,
                "Entity cache shadow comparison configured"
            );
        }

        let mut ws_data = ws::WsData::new(self.extractor_handles.clone());
        if let Some(shutdown) = &self.shutdown {
            ws_data = ws_data.close_on_shutdown(shutdown.clone());
        }
        let ws_data = web::Data::new(ws_data);
        let (server_handle, server_task) = self.start_server(
            Some(ws_data),
            openapi,
            Some(Arc::new(pending_deltas)),
            state_service,
        )?;

        let task = tokio::spawn(join_services([deltas_task, server_task]));

        Ok((server_handle, task))
    }

    /// Helper to spawn the main server task, optionally enabling WebSocket services.
    fn start_server(
        self,
        ws_data: Option<web::Data<ws::WsData>>,
        openapi: utoipa::openapi::OpenApi,
        pending_deltas: Option<Arc<dyn PendingDeltasBuffer + Send + Sync>>,
        state_service: EntityCacheSetup<Arc<StateService>, Shadow>,
    ) -> Result<(ServerHandle, JoinHandle<Result<(), ExtractionError>>), ExtractionError> {
        let tracer = EVMEntrypointService::new(&self.rpc);

        if !self.disabled_rpc_caches.is_empty() {
            info!(disabled = ?self.disabled_rpc_caches, "RPC response caches turned off");
        }
        let admin_data = self.admin_endpoints.then(|| {
            web::Data::new(admin::AdminHandler::new(
                self.db_gateway.clone(),
                self.chain,
                self.protocol_systems.clone(),
            ))
        });
        let rpc_data = web::Data::new(
            rpc::RpcHandler::new(
                self.db_gateway,
                pending_deltas,
                tracer,
                self.plans_config,
                self.dci_protocols,
                self.protocol_systems,
                Arc::clone(self.pauses.registry()),
            )
            .with_writer_status(self.writer_status)
            .with_disabled_caches(&self.disabled_rpc_caches)
            .with_ready_head_tolerance(self.ready_head_tolerance)
            .with_shutdown_signal(self.shutdown.clone())
            .with_state_service(state_service),
        );
        tokio::spawn(rpc::clear_caches_on_pause_change(rpc_data.clone(), self.pauses.changes()));

        let server = HttpServer::new(move || {
            let cors = Cors::default()
                .allowed_origin("https://open.gitbook.com")
                .allowed_origin_fn(|origin, _req_head| {
                    // Allow all propellerheads.xyz subdomains
                    origin
                        .as_bytes()
                        .ends_with(b".propellerheads.xyz")
                })
                .allow_any_method()
                .allowed_headers(vec![
                    http::header::AUTHORIZATION,
                    http::header::ACCEPT,
                    http::header::CONTENT_TYPE,
                ])
                .max_age(3600); // Cache preflight requests for 1 hour

            let mut app = App::new()
                .wrap(cors)
                .wrap(actix_middleware::from_fn(rpc_metrics_middleware))
                // Enable zstd compression while being backwards compatible with clients that do not
                .wrap(compression_middleware())
                .wrap(RequestTracing::new())
                .wrap(actix_middleware::from_fn(
                    close_connection_on_shutdown::<G, EVMEntrypointService, _>,
                ))
                .app_data(rpc_data.clone())
                .service(
                    web::resource(format!("/{}/contract_state", self.prefix))
                        .route(web::post().to(rpc::contract_state::<G, EVMEntrypointService>)),
                )
                .service(
                    web::resource(format!("/{}/protocol_state", self.prefix))
                        .route(web::post().to(rpc::protocol_state::<G, EVMEntrypointService>)),
                )
                .service(
                    web::resource(format!("/{}/tokens", self.prefix))
                        .route(web::post().to(rpc::tokens::<G, EVMEntrypointService>)),
                )
                .service(
                    web::resource(format!("/{}/protocol_components", self.prefix))
                        .route(web::post().to(rpc::protocol_components::<G, EVMEntrypointService>)),
                )
                .service(
                    web::resource(format!("/{}/traced_entry_points", self.prefix))
                        .route(web::post().to(rpc::traced_entry_points::<G, EVMEntrypointService>)),
                )
                .service(
                    web::resource(format!("/{}/add_entry_points", self.prefix))
                        // TODO: add swagger service for internal endpoints
                        .wrap(access_control::AccessControl::new(&self.api_key))
                        .route(web::post().to(rpc::add_entry_points::<G, EVMEntrypointService>)),
                )
                .service(
                    web::resource(format!("/{}/health", self.prefix))
                        .route(web::get().to(rpc::health::<G, EVMEntrypointService>)),
                )
                .service(
                    web::resource(format!("/{}/ready", self.prefix))
                        .route(web::get().to(rpc::ready::<G, EVMEntrypointService>)),
                )
                .service(
                    web::resource(format!("/{}/protocol_systems", self.prefix))
                        .route(web::post().to(rpc::protocol_systems::<G, EVMEntrypointService>)),
                )
                .service(
                    web::resource(format!("/{}/component_tvl", self.prefix))
                        .route(web::post().to(rpc::component_tvl::<G, EVMEntrypointService>)),
                )
                .service(
                    SwaggerUi::new("/docs/{_:.*}").url("/api-docs/openapi.json", openapi.clone()),
                );

            #[cfg(feature = "jemalloc")]
            {
                app = app.service(
                    web::resource("/debug/pprof/heap")
                        .wrap(access_control::AccessControl::new(&self.api_key))
                        .route(web::get().to(debug::heap_profile)),
                );
            }

            if let Some(admin_data) = admin_data.clone() {
                app = app.configure(|cfg| {
                    admin::register_admin_endpoints(cfg, &self.prefix, &self.api_key, admin_data)
                });
            }

            if let Some(ws_data) = ws_data.clone() {
                app = app.app_data(ws_data).service(
                    web::resource(format!("/{}/ws", self.prefix))
                        .route(web::get().to(ws::WsActor::ws_index)),
                );
            }

            app
        })
        // The default is 512 threads divided across the workers. A worker that serves most
        // connections could then queue state jobs behind each other inside tokio, although the
        // `OffWorker` pools already bound how many run. Idle blocking threads exit after 10 s.
        .worker_max_blocking_threads(512)
        .keep_alive(std::time::Duration::from_secs(60)) // prevents early connection closures
        // Allows clients up to 30 seconds to reconnect before forcefully closing the connection.
        // This prevents us from closing a connection the client is expecting to be able to reuse.
        .client_disconnect_timeout(std::time::Duration::from_secs(30))
        .bind_auto_h2c((self.bind, self.port)) // allow HTTP2 requests over http connections
        .map_err(|err| ExtractionError::ServiceError(err.to_string()))?
        .run();
        let handle = server.handle();
        let task = tokio::spawn(async move {
            server
                .await
                .map_err(|err| ExtractionError::Unknown(err.to_string()))
        });
        Ok((handle, task))
    }
}

#[cfg(test)]
mod test {
    use std::{collections::HashMap, net::TcpListener, sync::RwLock, time::Duration};

    use chrono::NaiveDateTime;
    use rstest::rstest;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };
    use tycho_common::{
        models::{
            protocol::{PauseEvent, ProtocolComponent},
            ChangeType,
        },
        storage::WithTotal,
        Bytes,
    };

    use super::*;
    use crate::{
        extractor::pause::{PauseRefresher, PauseRegistry},
        testing::MockGateway,
    };

    fn never() -> JoinHandle<Result<(), ExtractionError>> {
        tokio::spawn(async {
            std::future::pending::<()>().await;
            Ok(())
        })
    }

    #[tokio::test]
    async fn join_services_returns_the_error_of_a_failed_task() {
        let failing = tokio::spawn(async { Err(ExtractionError::Unknown("boom".to_string())) });

        let res = join_services([failing, never()]).await;

        assert!(matches!(res, Err(ExtractionError::Unknown(msg)) if msg == "boom"));
    }

    #[tokio::test]
    async fn join_services_reports_a_panic_as_an_error() {
        let panicking: JoinHandle<Result<(), ExtractionError>> =
            tokio::spawn(async { panic!("kaboom") });

        let res = join_services([panicking, never()]).await;

        assert!(matches!(res, Err(ExtractionError::Unknown(msg)) if msg.contains("panicked")));
    }

    #[tokio::test]
    async fn join_services_waits_for_the_other_task_after_a_clean_exit() {
        let clean = tokio::spawn(async { Ok(()) });

        let res =
            tokio::time::timeout(Duration::from_millis(100), join_services([clean, never()])).await;

        assert!(res.is_err(), "a clean exit must not resolve the join");
    }

    #[tokio::test]
    async fn join_services_is_ok_when_both_tasks_end_cleanly() {
        let first = tokio::spawn(async { Ok(()) });
        let second = tokio::spawn(async { Ok(()) });

        let res = join_services([first, second]).await;

        assert!(res.is_ok());
    }

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free local port")
            .port()
    }

    /// Shares `registry` through a refresher that never runs, so the pauses never change.
    fn pauses_of(registry: PauseRegistry) -> PauseWatch {
        PauseRefresher::new(MockGateway::new(), Chain::Ethereum, Arc::new(RwLock::new(registry)))
            .watch()
    }

    /// Sends the raw HTTP `request` to the local server at `port` and returns the raw response.
    async fn send(port: u16, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect to the server");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("send the request");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .await
            .expect("read the response");
        response
    }

    /// Sends a `GET` without an API key to `path` on the local server at `port` and returns the
    /// response's status code.
    async fn status_of(port: u16, path: &str) -> u16 {
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        send(port, &request)
            .await
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("status line")
    }

    #[rstest]
    #[case::off(false, 404)]
    #[case::on(true, 401)]
    #[tokio::test]
    async fn test_admin_endpoints(#[case] admin_on: bool, #[case] expected_status: u16) {
        let mut gw = MockGateway::new();
        gw.expect_clone()
            .returning(MockGateway::new);
        let pauses = pauses_of(PauseRegistry::default());
        let rpc = EthereumRpcClient::new("http://127.0.0.1:1").expect("rpc client");
        let port = free_port();
        let mut builder =
            ServicesBuilder::new(gw, rpc, "secret".to_owned(), pauses, Chain::Ethereum)
                .bind("127.0.0.1")
                .port(port);
        if admin_on {
            builder = builder.admin_endpoints();
        }
        let (server, _task) = builder.run().expect("server starts");

        let status = status_of(port, "/v1/admin/paused").await;

        server.stop(false).await;
        assert_eq!(status, expected_status);
    }

    #[tokio::test]
    async fn test_protocol_components_paused() {
        let mut gw = MockGateway::new();
        gw.expect_get_protocol_components()
            .returning(|_, _, _, _, _| {
                let component = ProtocolComponent::new(
                    "c1",
                    "ex",
                    "pool",
                    Chain::Ethereum,
                    vec![],
                    vec![],
                    HashMap::new(),
                    ChangeType::Creation,
                    Bytes::default(),
                    NaiveDateTime::default(),
                );
                Box::pin(async move { Ok(WithTotal { entity: vec![component], total: Some(1) }) })
            });
        let mut registry = PauseRegistry::default();
        registry.apply_for_test("ex", PauseEvent::Pause("c1".to_string()));
        let rpc = EthereumRpcClient::new("http://127.0.0.1:1").expect("rpc client");
        let port = free_port();
        let (server, _task) = ServicesBuilder::new(
            gw,
            rpc,
            "secret".to_owned(),
            pauses_of(registry),
            Chain::Ethereum,
        )
        .bind("127.0.0.1")
        .port(port)
        .run()
        .expect("server starts");
        let body = r#"{"protocol_system":"ex","component_ids":["c1"]}"#;
        let request = format!(
            "POST /v1/protocol_components HTTP/1.1\r\nHost: localhost\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n\
             {body}",
            body.len()
        );

        let response = send(port, &request).await;

        server.stop(false).await;
        assert!(response.contains(r#""paused_component_ids":["c1"]"#), "{response}");
    }
}
