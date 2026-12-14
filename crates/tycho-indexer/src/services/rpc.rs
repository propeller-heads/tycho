//! This module contains Tycho RPC implementation
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, PoisonError, RwLock},
};

use actix_web::{http::StatusCode, web, HttpResponse, ResponseError};
use anyhow::Error;
use chrono::{Duration, Utc};
use diesel_async::pooled_connection::deadpool;
use thiserror::Error;
use tokio::sync::watch;
use tracing::{debug, error, info, instrument, trace, warn};
use tycho_common::{
    dto::{self, PaginationResponse},
    models::{
        blockchain::{BlockAggregatedChanges, EntryPoint, TracedEntryPoint, TracingParams},
        protocol::QualityRange,
        Address, Chain, ComponentId, EntryPointId, PaginationParams,
    },
    storage::{
        BlockIdentifier, BlockOrTimestamp, EntryPointFilter, Gateway, StorageError, Version,
        VersionKind,
    },
    traits::EntryPointTracer,
    Bytes,
};
use tycho_storage::postgres::{count_to_i64, page_window};

use crate::{
    extractor::{
        pause::PauseRegistry,
        reorg_buffer::{BlockNumberOrTimestamp, CommitStatus},
        writer_status::WriterStatus,
    },
    services::{
        cache::{RpcCache, RpcCacheKind},
        deltas_buffer::{PendingDeltasBuffer, PendingDeltasError},
        middleware::{
            compress_state_response, PlanRestrictions, PlansConfig, RequestPaginationValidation,
            ValidateRestrictions,
        },
        off_worker::{CacheReply, OffWorker},
        state::{
            service::{EntityCacheSetup, FallbackReason, StateService, StateServiceError},
            shadow::{self, Endpoint, SampledRequest, Shadow},
        },
    },
};

#[derive(Error, Debug)]
pub enum RpcError {
    #[error("Failed to parse JSON: {0}")]
    Parse(String),

    #[error("Failed to get storage: {0}")]
    Storage(#[from] StorageError),

    #[error("Failed to get database connection: {0}")]
    Connection(#[from] deadpool::PoolError),

    #[error("Failed to apply pending deltas: {0}")]
    DeltasError(#[from] PendingDeltasError),

    #[error("Page size must be less than or equal to {0}.")]
    Pagination(i64),

    #[error("Page must be at least 0 and page size at least 1, got page {page} and page size {page_size}.")]
    InvalidPagination { page: i64, page_size: i64 },

    #[error("Unknown error: {0}")]
    Unknown(String),

    #[error("Plan restriction violated: {0}")]
    PlanRestrictionViolation(String),
}

impl From<anyhow::Error> for RpcError {
    fn from(value: Error) -> Self {
        Self::Parse(value.to_string())
    }
}

impl ResponseError for RpcError {
    fn status_code(&self) -> StatusCode {
        match self {
            RpcError::Storage(_) => StatusCode::NOT_FOUND,
            RpcError::Parse(_) => StatusCode::BAD_REQUEST,
            RpcError::Connection(_) => StatusCode::INTERNAL_SERVER_ERROR,
            RpcError::DeltasError(_) => StatusCode::INTERNAL_SERVER_ERROR,
            RpcError::Pagination(_) => StatusCode::BAD_REQUEST,
            RpcError::InvalidPagination { .. } => StatusCode::BAD_REQUEST,
            RpcError::Unknown(_) => StatusCode::INTERNAL_SERVER_ERROR,
            RpcError::PlanRestrictionViolation(_) => StatusCode::BAD_REQUEST,
        }
    }

    fn error_response(&self) -> HttpResponse {
        match self {
            RpcError::Storage(e) => HttpResponse::NotFound().body(e.to_string()),
            RpcError::Parse(e) => HttpResponse::BadRequest().body(e.to_string()),
            RpcError::Connection(e) => HttpResponse::InternalServerError().body(e.to_string()),
            RpcError::DeltasError(e) => HttpResponse::InternalServerError().body(e.to_string()),
            RpcError::Pagination(e) => HttpResponse::BadRequest()
                .body(format!("Page size must be less than or equal to {e}.")),
            RpcError::InvalidPagination { .. } => HttpResponse::BadRequest().body(self.to_string()),
            RpcError::Unknown(e) => HttpResponse::InternalServerError().body(e.to_string()),
            RpcError::PlanRestrictionViolation(e) => HttpResponse::BadRequest().body(e.to_owned()),
        }
    }
}

/// Clears `handler`'s pause-dependent response caches each time `changes` is notified, until its
/// sender is dropped. Several changes that arrive during one clear trigger a single further clear.
pub async fn clear_caches_on_pause_change<G, T>(
    handler: web::Data<RpcHandler<G, T>>,
    mut changes: watch::Receiver<()>,
) where
    G: Gateway,
    T: EntryPointTracer + Sync,
{
    while changes.changed().await.is_ok() {
        debug!("Admin pauses changed; clearing the pause-dependent response caches");
        handler.clear_pause_dependent_caches();
    }
}

/// A state endpoint's answer: built by the entity cache, or read through the database path.
#[derive(Debug)]
enum StateAnswer<D> {
    /// The entity cache's answer, written to JSON from views over the cache entries. It never
    /// enters a response cache.
    EntityCache(HttpResponse),
    /// The database path's answer, shared with the response cache.
    Db(Arc<D>),
}

pub struct RpcHandler<G, T> {
    db_gateway: G,
    // TODO: remove use of Arc. It was introduced for ease of testing this deltas buffer, however
    // it potentially could make this slow. We should consider refactoring this and maybe use
    // generics
    pending_deltas: Option<Arc<dyn PendingDeltasBuffer + Send + Sync>>,
    contract_storage_cache: RpcCache<dto::StateRequestBody, dto::StateRequestResponse>,
    protocol_state_cache:
        RpcCache<dto::ProtocolStateRequestBody, dto::ProtocolStateRequestResponse>,
    component_cache:
        RpcCache<dto::ProtocolComponentsRequestBody, dto::ProtocolComponentRequestResponse>,
    traced_entry_point_cache:
        RpcCache<dto::TracedEntryPointRequestBody, dto::TracedEntryPointRequestResponse>,
    tracer: T,
    plans_config: PlansConfig,
    /// Protocol systems that use Dynamic Contract Indexing (DCI). Included in the
    /// `protocol_systems` response so clients can skip entrypoint requests for non-DCI protocols.
    dci_protocols: Vec<String>,
    protocol_systems: Vec<String>,
    /// Which path answers state requests. `Off` without extractors.
    state_service: EntityCacheSetup<Arc<StateService>, Shadow>,
    /// Builds and serializes large state responses off the request workers.
    off_worker: OffWorker,
    /// Role of this process as database writer, read by the health and readiness endpoints.
    /// `None` for a process that never writes extraction results.
    writer_status: Option<WriterStatus>,
    /// How old the newest block of a streamed extractor may be on a ready follower.
    ready_head_tolerance: chrono::Duration,
    /// Turns `true` when the process starts to shut down. `None` for a process without a
    /// shutdown sequence.
    shutdown: Option<watch::Receiver<bool>>,
    /// The admin pauses, read to flag paused components in `/protocol_components` responses.
    pause_registry: Arc<RwLock<PauseRegistry>>,
}

impl<G, T> RpcHandler<G, T>
where
    G: Gateway,
    T: EntryPointTracer + Sync,
{
    pub fn new(
        db_gateway: G,
        pending_deltas: Option<Arc<dyn PendingDeltasBuffer + Send + Sync>>,
        tracer: T,
        plans_config: PlansConfig,
        dci_protocols: Vec<String>,
        protocol_systems: Vec<String>,
        pause_registry: Arc<RwLock<PauseRegistry>>,
    ) -> Self {
        const ONE_MB: u64 = 1_024 * 1_024;
        const HUNDRED_MB: u64 = ONE_MB * 100;
        const ONE_GB: u64 = ONE_MB * 1_024;

        // Create contract storage cache with a weigher to limit memory usage
        let contract_storage_cache =
            RpcCache::<dto::StateRequestBody, dto::StateRequestResponse>::new(
                "contract_storage",
                ONE_GB,
                7 * 60,
            );

        let protocol_state_cache = RpcCache::<
            dto::ProtocolStateRequestBody,
            dto::ProtocolStateRequestResponse,
        >::new("protocol_state", HUNDRED_MB, 7 * 60);

        let component_cache = RpcCache::<
            dto::ProtocolComponentsRequestBody,
            dto::ProtocolComponentRequestResponse,
        >::new("protocol_components", ONE_GB, 7 * 60);

        let traced_entry_point_cache = RpcCache::<
            dto::TracedEntryPointRequestBody,
            dto::TracedEntryPointRequestResponse,
        >::new("traced_entry_points", HUNDRED_MB, 7 * 60);

        Self {
            db_gateway,
            pending_deltas,
            contract_storage_cache,
            protocol_state_cache,
            component_cache,
            traced_entry_point_cache,
            tracer,
            plans_config,
            dci_protocols,
            protocol_systems,
            state_service: EntityCacheSetup::Off,
            off_worker: OffWorker::new(),
            writer_status: None,
            ready_head_tolerance: DEFAULT_READY_HEAD_TOLERANCE,
            shutdown: None,
            pause_registry,
        }
    }

    /// Sets the role of this process as database writer, which the health and readiness
    /// endpoints read. Leave it `None`, the default, for a process that never writes extraction
    /// results.
    pub(crate) fn with_writer_status(mut self, writer_status: Option<WriterStatus>) -> Self {
        self.writer_status = writer_status;
        self
    }

    /// Sets how old the newest block of a streamed extractor may be on a ready follower.
    pub(crate) fn with_ready_head_tolerance(mut self, tolerance: chrono::Duration) -> Self {
        self.ready_head_tolerance = tolerance;
        self
    }

    /// Sets the signal that turns `true` when the process starts to shut down.
    pub(crate) fn with_shutdown_signal(mut self, shutdown: Option<watch::Receiver<bool>>) -> Self {
        self.shutdown = shutdown;
        self
    }

    /// Returns whether the process has started to shut down. Always `false` without a shutdown
    /// signal.
    pub(crate) fn is_shutting_down(&self) -> bool {
        self.shutdown
            .as_ref()
            .is_some_and(|shutdown| *shutdown.borrow())
    }

    /// Turns the given response caches off. A request to an endpoint whose cache is off always
    /// runs the full path and stores nothing.
    pub(crate) fn with_disabled_caches(mut self, kinds: &[RpcCacheKind]) -> Self {
        for kind in kinds {
            match kind {
                RpcCacheKind::ContractStorage => self.contract_storage_cache.disable(),
                RpcCacheKind::ProtocolState => self.protocol_state_cache.disable(),
                RpcCacheKind::ProtocolComponents => self.component_cache.disable(),
                RpcCacheKind::TracedEntryPoints => self.traced_entry_point_cache.disable(),
            }
        }
        self
    }

    /// Drops the cached `/protocol_components` and `/protocol_state` responses.
    pub(crate) fn clear_pause_dependent_caches(&self) {
        self.component_cache.clear();
        self.protocol_state_cache.clear();
    }

    /// Sets which path answers the state endpoints.
    pub(crate) fn with_state_service(
        mut self,
        state_service: EntityCacheSetup<Arc<StateService>, Shadow>,
    ) -> Self {
        if matches!(state_service, EntityCacheSetup::Serve(_)) {
            register_db_path_counters();
        }
        self.state_service = state_service;
        self
    }

    /// The state service, when it answers requests itself: `serve` mode only.
    fn serving_state_service(&self) -> Option<Arc<StateService>> {
        match &self.state_service {
            EntityCacheSetup::Serve(service) => Some(Arc::clone(service)),
            EntityCacheSetup::Shadow(_) | EntityCacheSetup::Off => None,
        }
    }

    /// The shadow comparison, when `shadow` compares `request`.
    fn sampling_shadow(&self, request: &impl std::hash::Hash) -> Option<&Shadow> {
        match &self.state_service {
            EntityCacheSetup::Shadow(shadow) if shadow.samples(request) => Some(shadow),
            EntityCacheSetup::Shadow(_) | EntityCacheSetup::Serve(_) | EntityCacheSetup::Off => {
                None
            }
        }
    }

    /// Resolves plan restrictions from the `X-User-Plan` header.
    /// Returns `None` when no header is present (no restrictions apply).
    fn resolve_plan_restrictions(&self, req: &actix_web::HttpRequest) -> Option<&PlanRestrictions> {
        req.headers()
            .get("X-User-Plan")
            .and_then(|v| v.to_str().ok())
            .and_then(|plan_name| self.plans_config.resolve(plan_name))
    }

    /// Resolves a block-only [`VersionParam`] into one with a timestamp by looking up the block in
    /// the pending deltas buffer first, then falling back to the database. If the version
    /// already has a timestamp, it is returned unchanged.
    async fn resolve_version_timestamp(
        &self,
        version: &dto::VersionParam,
        protocol_system: &str,
    ) -> Result<dto::VersionParam, RpcError> {
        if version.timestamp.is_some() || version.block.is_none() {
            return Ok(version.clone());
        }
        let block_or_ts = BlockOrTimestamp::try_from(version)?;
        let block_id = match block_or_ts {
            BlockOrTimestamp::Block(id) => id,
            BlockOrTimestamp::Timestamp(_) => return Ok(version.clone()),
        };
        // Check pending buffer first — the block may not be committed to DB yet.
        let pending_ts = self
            .pending_deltas
            .as_ref()
            .and_then(|pending| {
                let predicate: Box<dyn Fn(&BlockAggregatedChanges) -> bool> = match &block_id {
                    BlockIdentifier::Hash(hash) => {
                        let hash = hash.clone();
                        Box::new(move |b: &BlockAggregatedChanges| b.block.hash == hash)
                    }
                    BlockIdentifier::Number((_, no)) => {
                        let no = u64::try_from(*no).ok()?;
                        Box::new(move |b: &BlockAggregatedChanges| b.block.number == no)
                    }
                    BlockIdentifier::Latest(_) => return None,
                };
                pending
                    .search_block(&predicate, protocol_system)
                    .ok()
                    .flatten()
                    .map(|b| b.block.ts)
            });
        let ts = match pending_ts {
            Some(ts) => ts,
            None => {
                self.db_gateway
                    .get_block(&block_id)
                    .await?
                    .ts
            }
        };
        Ok(dto::VersionParam { timestamp: Some(ts), block: version.block.clone() })
    }

    /// Answers `/contract_state`. In `serve`, the entity cache answers first, and the response
    /// cache keeps only database answers.
    #[instrument(skip(self, request))]
    async fn get_contract_state(
        &self,
        request: &dto::StateRequestBody,
    ) -> Result<StateAnswer<dto::StateRequestResponse>, RpcError> {
        if let Some(ref contract_ids) = request.contract_ids {
            info!(
                n_contract_ids = contract_ids.len(),
                first_contract_id = ?contract_ids.first(),
                last_contract_id = ?contract_ids.last(),
                "Getting contract state"
            );
        } else {
            info!("Getting contract state (all contracts)");
        }
        if let Some(service) = self.serving_state_service() {
            // The service cannot answer without ids; skip the off-worker permit.
            if request.contract_ids.is_none() {
                count_db_path(Endpoint::ContractState, FallbackReason::NoIds);
            } else {
                let cache_request = request.clone();
                let answer = self
                    .off_worker
                    .view_json(Endpoint::ContractState, move || {
                        service.contract_state_view(&cache_request)
                    })
                    .await?;
                match answer {
                    CacheReply::Answered(response) => return Ok(StateAnswer::EntityCache(response)),
                    CacheReply::Fallback(reason) => count_db_path(Endpoint::ContractState, reason),
                }
            }
        }
        self.contract_storage_cache
            .get(request.clone(), |r| async {
                self.get_contract_state_from_db(r)
                    .await
                    .map(|res| (res, true))
            })
            .await
            .map(StateAnswer::Db)
    }

    /// Answers from the database path. In `shadow`, a sampled request also runs the cache path to
    /// compare it; the client still gets the database answer.
    async fn get_contract_state_from_db(
        &self,
        request: dto::StateRequestBody,
    ) -> Result<dto::StateRequestResponse, RpcError> {
        if let Some(shadow) = self.sampling_shadow(&request) {
            let sampled = SampledRequest {
                endpoint: Endpoint::ContractState,
                protocol_system: &request.protocol_system,
                version: &request.version,
                id_count: request
                    .contract_ids
                    .as_ref()
                    .map_or(0, Vec::len),
            };
            return shadow
                .run(
                    sampled,
                    self.get_contract_state_inner(request.clone()),
                    |service| service.contract_state(&request),
                    |service, db, cache| {
                        shadow::compare_contract_state(db, cache, |address| {
                            service.unsaved_elsewhere(
                                &request.protocol_system,
                                &request.version,
                                address,
                            )
                        })
                    },
                )
                .await;
        }
        self.get_contract_state_inner(request)
            .await
    }

    async fn get_contract_state_inner(
        &self,
        request: dto::StateRequestBody,
    ) -> Result<dto::StateRequestResponse, RpcError> {
        let at = BlockOrTimestamp::try_from(&request.version)?;
        let chain = request.chain.into();
        let (db_version, deltas_version) = self
            .calculate_versions(&at, &request.protocol_system.clone(), chain)
            .await?;

        let pagination_params: PaginationParams = (&request.pagination).into();
        let (page_offset, page_limit) = page_window(&pagination_params)?;

        // Get the contract IDs from the request
        let addresses = request.contract_ids.clone();
        trace!(?addresses, "Getting contract states.");
        let addresses = addresses.as_deref();

        // Apply pagination to the contract addresses. This is done so that we can determine which
        // contracts were not returned from the db and get them from the buffer instead.
        let mut paginated_addrs: Option<Vec<Bytes>> = None;
        if let Some(addrs) = addresses {
            paginated_addrs = Some(
                addrs
                    .iter()
                    .skip(page_offset)
                    .take(page_limit)
                    .cloned()
                    .collect(),
            );
        }

        // When addresses are given, the slice above already is the page, so the db must not
        // paginate again - its offset would be applied a second time and skip the whole page.
        // Without addresses the db owns pagination and also reports the total page count.
        let db_pagination = if paginated_addrs.is_some() { None } else { Some(&pagination_params) };

        // Get the contract states from the database
        let account_data = self
            .db_gateway
            .get_contracts(
                &chain,
                paginated_addrs.as_deref(),
                Some(&db_version),
                true,
                db_pagination,
            )
            .await
            .map_err(|err| {
                error!(error = %err, "Error while getting contract states.");
                err
            })?;
        let mut accounts = account_data.entity;

        if let Some(at) = deltas_version {
            if let Some(pending_deltas) = &self.pending_deltas {
                pending_deltas.update_vm_states(
                    paginated_addrs.as_deref(),
                    &mut accounts,
                    Some(at),
                    &request.protocol_system,
                )?;
            }
        }

        let total = match addresses {
            Some(adrs) => {
                // If contract addresses are specified, the total count is the number of addresses
                count_to_i64(adrs.len())
            }
            None => account_data.total.unwrap_or_default(), /* TODO: handle case where contract
                                                             * addresses are not specified */
        };

        Ok(dto::StateRequestResponse::new(
            accounts
                .into_iter()
                .map(dto::ResponseAccount::from)
                .collect(),
            PaginationResponse::new(pagination_params.page, pagination_params.page_size, total),
        ))
    }

    /// Calculates versions for state retrieval.
    ///
    /// This method will calculate:
    /// - The committed version to be retrieved from the database.
    /// - An "ordered" version to be retrieved from the pending deltas buffer.
    ///
    /// To calculate the finalized version, it queries the pending deltas buffer for the requested
    /// version's commit status. If the version is already committed, it can be simply passed on to
    /// the db, no deltas version is required. In case it is an uncommitted version, we downgrade
    /// the db version to the latest available version and will later apply any pending
    /// changes from the buffer on top of the retrieved version. We also return a deltas
    /// version which must be either block number or timestamps based.
    async fn calculate_versions(
        &self,
        request_version: &BlockOrTimestamp,
        protocol_system: &str,
        chain: Chain,
    ) -> Result<(Version, Option<BlockNumberOrTimestamp>), RpcError> {
        let ordered_version = match request_version {
            BlockOrTimestamp::Block(BlockIdentifier::Number((_, no))) => {
                BlockNumberOrTimestamp::Number(u64::try_from(*no).map_err(|_overflow| {
                    RpcError::Parse(format!("Block number {no} is negative"))
                })?)
            }
            BlockOrTimestamp::Block(BlockIdentifier::Hash(hash)) => {
                let block_number = if let Some(block_number) = self
                    .pending_deltas
                    .as_ref()
                    .and_then(|pending| {
                        pending
                            .search_block(
                                &|b: &BlockAggregatedChanges| &b.block.hash == hash,
                                protocol_system,
                            )
                            .ok()
                    })
                    .and_then(|block| block.map(|b| b.block.number))
                {
                    Some(block_number)
                } else {
                    self.db_gateway
                        .get_block(&BlockIdentifier::Hash(hash.clone()))
                        .await
                        .ok()
                        .map(|block| block.number)
                }
                .ok_or_else(|| {
                    RpcError::Storage(StorageError::NotFound(
                        "Version".to_string(),
                        format!("{request_version:?}",),
                    ))
                })?;

                BlockNumberOrTimestamp::Number(block_number)
            }
            BlockOrTimestamp::Timestamp(ts) => BlockNumberOrTimestamp::Timestamp(*ts),
            BlockOrTimestamp::Block(block_id) => BlockNumberOrTimestamp::Number(
                self.db_gateway
                    .get_block(block_id)
                    .await?
                    .number,
            ),
        };
        let request_version_commit_status =
            self.pending_deltas
                .as_ref()
                .map_or(CommitStatus::Committed, |pending| {
                    pending
                        .get_block_commit_status(ordered_version, protocol_system)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| {
                            warn!(
                                ?ordered_version,
                                ?protocol_system,
                                "No finality found for version."
                            );
                            CommitStatus::Committed
                        })
                });

        debug!(
            ?request_version_commit_status,
            ?request_version,
            ?ordered_version,
            "Version finality calculated!"
        );

        // Known gap on a follower that lags the leader by more than the finality delay: an
        // uncommitted version reads the database at `Latest`, which can already hold the leader's
        // newer commits (see `ProtocolExtractor::reported_committed_height`).
        match request_version_commit_status {
            CommitStatus::Committed => {
                Ok((Version(request_version.clone(), VersionKind::Last), None))
            }
            CommitStatus::Uncommitted => Ok((
                Version(BlockOrTimestamp::Block(BlockIdentifier::Latest(chain)), VersionKind::Last),
                Some(ordered_version),
            )),
            CommitStatus::Unseen => {
                match request_version {
                    BlockOrTimestamp::Timestamp(_) => {
                        // If the request is based on a timestamp, return the latest valid version
                        Ok((
                            Version(
                                BlockOrTimestamp::Block(BlockIdentifier::Latest(chain)),
                                VersionKind::Last,
                            ),
                            Some(ordered_version),
                        ))
                    }
                    BlockOrTimestamp::Block(_) => {
                        // If the request is based on a block and it's unseen, return an error
                        Err(RpcError::Storage(StorageError::NotFound(
                            "Version".to_string(),
                            format!("{request_version:?}",),
                        )))
                    }
                }
            }
        }
    }

    /// Answers `/protocol_state`. In `serve`, the entity cache answers first, and the response
    /// cache keeps only database answers.
    #[instrument(skip(self, request))]
    async fn get_protocol_state(
        &self,
        request: &dto::ProtocolStateRequestBody,
    ) -> Result<StateAnswer<dto::ProtocolStateRequestResponse>, RpcError> {
        if let Some(ref component_ids) = request.protocol_ids {
            info!(
                n_component_ids = component_ids.len(),
                first_component_id = ?component_ids.first(),
                last_component_id = ?component_ids.last(),
                "Getting protocol state"
            );
        } else {
            info!("Getting protocol state (all protocols)");
        }
        if let Some(service) = self.serving_state_service() {
            // The service cannot answer without ids; skip the off-worker permit.
            if request.protocol_ids.is_none() {
                count_db_path(Endpoint::ProtocolState, FallbackReason::NoIds);
            } else {
                let cache_request = request.clone();
                let answer = self
                    .off_worker
                    .view_json(Endpoint::ProtocolState, move || {
                        service.protocol_state_view(&cache_request)
                    })
                    .await?;
                match answer {
                    CacheReply::Answered(response) => return Ok(StateAnswer::EntityCache(response)),
                    CacheReply::Fallback(reason) => count_db_path(Endpoint::ProtocolState, reason),
                }
            }
        }
        self.protocol_state_cache
            .get(request.clone(), |r| async {
                self.get_protocol_state_from_db(r)
                    .await
                    .map(|res| (res, true))
            })
            .await
            .map(StateAnswer::Db)
    }

    /// Answers from the database path. In `shadow`, a sampled request also runs the cache path to
    /// compare it; the client still gets the database answer.
    async fn get_protocol_state_from_db(
        &self,
        request: dto::ProtocolStateRequestBody,
    ) -> Result<dto::ProtocolStateRequestResponse, RpcError> {
        if let Some(shadow) = self.sampling_shadow(&request) {
            let sampled = SampledRequest {
                endpoint: Endpoint::ProtocolState,
                protocol_system: &request.protocol_system,
                version: &request.version,
                id_count: request
                    .protocol_ids
                    .as_ref()
                    .map_or(0, Vec::len),
            };
            return shadow
                .run(
                    sampled,
                    self.get_protocol_state_inner(request.clone()),
                    |service| service.protocol_state(&request),
                    |_, db, cache| {
                        shadow::compare_protocol_state(request.include_balances, db, cache)
                    },
                )
                .await;
        }
        self.get_protocol_state_inner(request)
            .await
    }

    async fn get_protocol_state_inner(
        &self,
        request: dto::ProtocolStateRequestBody,
    ) -> Result<dto::ProtocolStateRequestResponse, RpcError> {
        let at = BlockOrTimestamp::try_from(&request.version)?;
        let chain = request.chain.into();
        let (db_version, deltas_version) = self
            .calculate_versions(&at, &request.protocol_system.clone(), chain)
            .await?;

        let pagination_params: PaginationParams = (&request.pagination).into();
        let (page_offset, page_limit) = page_window(&pagination_params)?;

        // Get the protocol IDs from the request
        let protocol_ids = request.protocol_ids.clone();
        let ids = protocol_ids.as_deref();

        // Apply pagination to the protocol ids. This is done so that we can determine which ids
        // were not returned from the db and get them from the buffer instead. For component ids
        // that do not exist in either the db or the buffer, we will return an empty state.
        // By precomputing the paginated IDs we also ensure that the fetched balances and
        // protocol state are paginated in the same way.
        // Also, by doing this in a single point prevents failures and increases performance.
        let (paginated_ids, total): (Vec<String>, i64) = match ids {
            Some(ids) => (
                ids.iter()
                    .skip(page_offset)
                    .take(page_limit)
                    .map(|s| s.to_string())
                    .collect(),
                count_to_i64(ids.len()),
            ),
            None => {
                let req = dto::ProtocolComponentsRequestBody {
                    chain: request.chain,
                    protocol_system: request.protocol_system.clone(),
                    component_ids: None,
                    tvl_gt: None,
                    pagination: request.pagination.clone(),
                };
                let protocol_components = self
                    .get_protocol_components_inner(req)
                    .await?;
                let total_components = protocol_components.pagination.total;
                (
                    protocol_components
                        .protocol_components
                        .into_iter()
                        .map(|c| c.id)
                        .collect(),
                    total_components,
                )
            }
        };
        let paginated_ids: Vec<&str> = paginated_ids
            .iter()
            .map(AsRef::as_ref)
            .collect();

        debug!(n_ids = paginated_ids.len(), "Getting protocol states for paginated IDs.");

        // Get the protocol states from the database. We skip pagination because we have already
        // paginated the protocol IDs.
        let state_data = self
            .db_gateway
            .get_protocol_states(
                &chain,
                Some(db_version),
                Some(request.protocol_system.clone()),
                Some(paginated_ids.as_slice()),
                request.include_balances,
                None,
            )
            .await
            .map_err(|err| {
                error!(error = %err, "Error while getting protocol states.");
                err
            })?;
        let mut states = state_data.entity;

        trace!(db_state = ?states, "Retrieved states from database.");

        // merge db states with pending deltas
        if let Some(at) = deltas_version {
            if let Some(pending_deltas) = &self.pending_deltas {
                pending_deltas.merge_native_states(
                    Some(paginated_ids.as_slice()),
                    &mut states,
                    Some(at),
                    &request.protocol_system,
                )?;
            }
        }

        trace!(db_state = ?states, "Updated states with buffer.");

        Ok(dto::ProtocolStateRequestResponse::new(
            states
                .into_iter()
                .map(dto::ResponseProtocolState::from)
                .collect(),
            PaginationResponse::new(pagination_params.page, pagination_params.page_size, total),
        ))
    }

    #[instrument(skip(self, request, allowed_systems))]
    async fn get_protocol_systems(
        &self,
        request: &dto::ProtocolSystemsRequestBody,
        allowed_systems: Option<&HashSet<String>>,
    ) -> Result<dto::ProtocolSystemsRequestResponse, RpcError> {
        info!(?request, "Getting protocol systems.");
        let filtered: Vec<&String> = match allowed_systems {
            Some(allowed) => self
                .protocol_systems
                .iter()
                .filter(|ps| allowed.contains(ps.as_str()))
                .collect(),
            None => self.protocol_systems.iter().collect(),
        };
        let total = count_to_i64(filtered.len());
        let page = request.pagination.page;
        let page_size = request.pagination.page_size;
        let (skip, take) = page_window(&PaginationParams::new(page, page_size))?;
        let systems: Vec<String> = filtered
            .into_iter()
            .skip(skip)
            .take(take)
            .cloned()
            .collect();
        Ok(dto::ProtocolSystemsRequestResponse::new(
            systems,
            self.dci_protocols.clone(),
            PaginationResponse::new(page, page_size, total),
        ))
    }

    #[instrument(skip(self, request))]
    async fn get_component_tvls(
        &self,
        request: &dto::ComponentTvlRequestBody,
    ) -> Result<dto::ComponentTvlRequestResponse, RpcError> {
        if let Some(ref component_ids) = request.component_ids {
            info!(
                n_component_ids = component_ids.len(),
                first_component_id = ?component_ids.first(),
                last_component_id = ?component_ids.last(),
                "Getting protocol component tvl"
            );
        } else {
            info!("Getting protocol component tvl (all components)");
        }
        let chain = request.chain.into();
        let pagination_params: PaginationParams = (&request.pagination).into();
        let ids_strs: Option<Vec<&str>> = request
            .component_ids
            .as_ref()
            .map(|vec| vec.iter().map(String::as_str).collect());

        let ids_slice = ids_strs.as_deref();

        let tvl_result = self
            .db_gateway
            .get_component_tvls(
                &chain,
                request.protocol_system.clone(),
                ids_slice,
                Some(&pagination_params),
            )
            .await;

        match tvl_result {
            Ok(tvl) => Ok(dto::ComponentTvlRequestResponse::new(
                tvl.entity,
                PaginationResponse::new(
                    pagination_params.page,
                    pagination_params.page_size,
                    tvl.total.unwrap_or_default(),
                ),
            )),
            Err(err) => {
                error!(error = %err, "Error while getting component tvls.");
                Err(err.into())
            }
        }
    }

    #[instrument(skip(self, request))]
    async fn get_tokens(
        &self,
        request: &dto::TokensRequestBody,
    ) -> Result<Arc<dto::TokensRequestResponse>, RpcError> {
        // Unlike the other endpoints there is no response cache here: the storage
        // layer answers token queries from memory, so a response cache would only
        // add staleness.
        let response = self
            .get_tokens_inner(request.clone())
            .await?;

        trace!(n_tokens_received=?response.tokens.len(), "Retrieved tokens");

        Ok(Arc::new(response))
    }

    async fn get_tokens_inner(
        &self,
        request: dto::TokensRequestBody,
    ) -> Result<dto::TokensRequestResponse, RpcError> {
        let address_refs: Option<Vec<&Address>> = request
            .token_addresses
            .as_ref()
            .map(|vec| vec.iter().collect());
        let addresses_slice = address_refs.as_deref();
        debug!(?addresses_slice, "Getting tokens.");

        let converted_params: PaginationParams = (&request.pagination).into();
        let quality = if let Some(min_quality) = request.min_quality {
            QualityRange::min_only(min_quality)
        } else {
            QualityRange::None()
        };

        let traded_n_days_ago = request.traded_n_days_ago;

        let n_days_ago = if let Some(days) = traded_n_days_ago {
            i64::try_from(days)
                .map(|days| Some(Utc::now().naive_utc() - Duration::days(days)))
                .map_err(|e| RpcError::Parse(format!("traded_n_days_ago is too big: {e}")))?
        } else {
            None
        };

        match self
            .db_gateway
            .get_tokens(
                request.chain.into(),
                addresses_slice,
                quality,
                n_days_ago,
                Some(&converted_params),
            )
            .await
        {
            Ok(token_data) => Ok(dto::TokensRequestResponse::new(
                token_data
                    .entity
                    .into_iter()
                    .map(dto::ResponseToken::from)
                    .collect(),
                &PaginationResponse::new(
                    request.pagination.page,
                    request.pagination.page_size,
                    token_data.total.unwrap_or_default(),
                ),
            )),
            Err(err) => {
                error!(error = %err, "Error while getting tokens.");
                Err(err.into())
            }
        }
    }

    #[instrument(skip(self, request))]
    async fn get_protocol_components(
        &self,
        request: &dto::ProtocolComponentsRequestBody,
    ) -> Result<Arc<dto::ProtocolComponentRequestResponse>, RpcError> {
        if let Some(ref component_ids) = request.component_ids {
            info!(
                n_component_ids = component_ids.len(),
                first_component_id = ?component_ids.first(),
                last_component_id = ?component_ids.last(),
                "Getting protocol components"
            );
        } else {
            info!("Getting protocol components (all components)");
        }
        self.component_cache
            .get(request.clone(), |r| async {
                self.get_protocol_components_inner(r)
                    .await
                    // The paused ids are cached with the response; every admin pause change
                    // clears this cache.
                    .map(|res| self.flag_paused_components(res))
                    .map(|res| {
                        // If component ids were specified, check if we have all requested
                        // components are in the response (should cache)
                        if let Some(component_ids) = &request.component_ids {
                            let all_found =
                                count_to_i64(component_ids.len()) == res.pagination.total;
                            if all_found {
                                return (res, true);
                            }
                            return (res, false);
                        }
                        // Otherwise check if request is for the last page (shouldn't cache)
                        let last_page = res.pagination.total_pages() - 1;
                        (res, request.pagination.page < last_page)
                    })
            })
            .await
    }

    /// Flags the paused components of `response` by listing their ids in
    /// `paused_component_ids`, in response order.
    fn flag_paused_components(
        &self,
        mut response: dto::ProtocolComponentRequestResponse,
    ) -> dto::ProtocolComponentRequestResponse {
        let registry = self
            .pause_registry
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        response.paused_component_ids = response
            .protocol_components
            .iter()
            .filter(|component| registry.is_paused(&component.protocol_system, &component.id))
            .map(|component| component.id.clone())
            .collect();
        response
    }

    async fn get_protocol_components_inner(
        &self,
        request: dto::ProtocolComponentsRequestBody,
    ) -> Result<dto::ProtocolComponentRequestResponse, RpcError> {
        let system = request.protocol_system.clone();
        let pagination_params: PaginationParams = (&request.pagination).into();

        let ids_strs: Option<Vec<&str>> = request
            .component_ids
            .as_ref()
            .map(|vec| vec.iter().map(String::as_str).collect());

        let ids_slice = ids_strs.as_deref();

        let buffered_components = self
            .pending_deltas
            .as_ref()
            .map_or(Ok(Vec::new()), |pending_delta| {
                pending_delta.get_new_components(ids_slice, &system, request.tvl_gt)
            })?;

        debug!(n_components = buffered_components.len(), "RetrievedBufferedComponents");

        // Check if we have all requested components in the cache
        if let Some(requested_ids) = ids_slice {
            let fetched_ids: HashSet<_> = buffered_components
                .iter()
                .map(|comp| comp.id.as_str())
                .collect();

            let n_buffered = buffered_components.len();
            let total = count_to_i64(n_buffered);
            let (page_offset, page_limit) = page_window(&pagination_params)?;

            if requested_ids.len() == fetched_ids.len() {
                let response_components: Vec<dto::ProtocolComponent> = buffered_components
                    .into_iter()
                    .skip(page_offset.min(n_buffered))
                    .take(page_limit)
                    .map(dto::ProtocolComponent::from)
                    .collect();

                return Ok(dto::ProtocolComponentRequestResponse::new(
                    response_components,
                    PaginationResponse::new(
                        pagination_params.page,
                        pagination_params.page_size,
                        total,
                    ),
                ));
            }
        }

        match self
            .db_gateway
            .get_protocol_components(
                &request.chain.into(),
                Some(system),
                ids_slice,
                request.tvl_gt,
                Some(&pagination_params),
            )
            .await
        {
            Ok(component_data) => {
                // Known gap: the window learns the committed height only from the next block
                // message, so a component the database already holds can also come from the
                // window here and appear twice (see `DeltaWindow::uncommitted_blocks`).
                let db_total = component_data.total.unwrap_or_default();
                let total = db_total + count_to_i64(buffered_components.len());
                let (_, page_limit) = page_window(&pagination_params)?;
                let mut components = component_data.entity;

                // Handle adding buffered components to the response
                let buffer_offset = pagination_params.offset() - db_total;
                if buffer_offset > 0 {
                    // Pagination page is greater than that provided by the db query - respond with
                    // buffered data only
                    components = buffered_components
                        .into_iter()
                        .skip(usize::try_from(buffer_offset).map_err(|_overflow| {
                            RpcError::Unknown(format!("Buffer offset {buffer_offset} is too large"))
                        })?)
                        .take(page_limit)
                        .collect();
                } else {
                    let remaining_capacity = page_limit - components.len();
                    if remaining_capacity > 0 {
                        // The db response does not fill a page - add buffered components to the
                        // response
                        let buf_comps = buffered_components
                            .into_iter()
                            .take(remaining_capacity);
                        components.extend(buf_comps);
                    }
                }

                let response_components = components
                    .into_iter()
                    .map(dto::ProtocolComponent::from)
                    .collect::<Vec<dto::ProtocolComponent>>();
                Ok(dto::ProtocolComponentRequestResponse::new(
                    response_components,
                    PaginationResponse::new(
                        pagination_params.page,
                        pagination_params.page_size,
                        total,
                    ),
                ))
            }
            Err(err) => {
                error!(error = %err, "Error while getting protocol components.");
                Err(err.into())
            }
        }
    }

    #[instrument(skip(self, request))]
    async fn get_traced_entry_points(
        &self,
        request: &dto::TracedEntryPointRequestBody,
    ) -> Result<Arc<dto::TracedEntryPointRequestResponse>, RpcError> {
        if let Some(ref component_ids) = request.component_ids {
            info!(
                n_component_ids = component_ids.len(),
                first_component_id = ?component_ids.first(),
                last_component_id = ?component_ids.last(),
                "Getting traced entry points"
            );
        } else {
            info!("Getting traced entry points (all components)");
        }

        self.traced_entry_point_cache
            .get(request.clone(), |r| async {
                self.get_traced_entry_points_inner(r)
                    .await
                    .map(|res| {
                        let last_page = res.pagination.total_pages() - 1;
                        (res, request.pagination.page < last_page)
                    })
            })
            .await
    }

    async fn get_traced_entry_points_inner(
        &self,
        request: dto::TracedEntryPointRequestBody,
    ) -> Result<dto::TracedEntryPointRequestResponse, RpcError> {
        let pagination_params: PaginationParams = (&request.pagination).into();
        let (page_offset, page_limit) = page_window(&pagination_params)?;

        // For consistency, we pre-apply pagination to the component ids to ensure it's
        // predetermined which components will appear on which page. The gateway then gets no
        // pagination, because it would apply the offset to the paginated ids again.
        let (paginated_component_ids, gateway_pagination, ids_total) = match request.component_ids {
            Some(component_ids) => (
                Some(
                    component_ids
                        .iter()
                        .skip(page_offset)
                        .take(page_limit)
                        .cloned()
                        .collect(),
                ),
                None,
                Some(count_to_i64(component_ids.len())),
            ),
            None => (None, Some(&pagination_params), None),
        };

        let filter = EntryPointFilter {
            protocol_system: request.protocol_system,
            component_ids: paginated_component_ids,
        };

        let traced_entry_points = self
            .db_gateway
            .get_traced_entry_points_by_component(filter, gateway_pagination)
            .await
            .map_err(|err| {
                error!(error = %err, "Error while getting traced entry points.");
                err
            })?;

        trace!(
            traced_entry_points = ?traced_entry_points,
            "Retrieved traced entry points from database."
        );

        let traced_entry_points_by_component = traced_entry_points
            .entity
            .into_iter()
            .map(|(component_id, pairs)| {
                let pairs = pairs
                    .into_iter()
                    .map(|(entry_point_with_params, result)| {
                        (entry_point_with_params.into(), result.into())
                    })
                    .collect();
                (component_id, pairs)
            })
            .collect();

        Ok(dto::TracedEntryPointRequestResponse {
            traced_entry_points: traced_entry_points_by_component,
            pagination: PaginationResponse::new(
                request.pagination.page,
                request.pagination.page_size,
                ids_total
                    .or(traced_entry_points.total)
                    .unwrap_or_default(),
            ),
        })
    }

    async fn add_entry_points(
        &self,
        request: &dto::AddEntryPointRequestBody,
    ) -> Result<dto::AddEntryPointRequestResponse, RpcError> {
        let tracing_result = self.trace_entry_points(request).await?;
        let mut entry_points: HashMap<ComponentId, HashSet<EntryPoint>> = HashMap::new();
        let mut entry_points_params: HashMap<EntryPointId, HashSet<(TracingParams, ComponentId)>> =
            HashMap::new();
        for (component_id, components_and_params) in &request.entry_points_with_tracing_data {
            for params in components_and_params {
                entry_points
                    .entry(component_id.into())
                    .or_default()
                    .insert(params.entry_point.clone().into());
                entry_points_params
                    .entry(params.entry_point.external_id.clone())
                    .or_default()
                    .insert((params.params.clone().into(), component_id.into()));
            }
        }
        self.db_gateway
            .insert_entry_points(&entry_points)
            .await?;
        self.db_gateway
            .insert_entry_point_tracing_params(&entry_points_params)
            .await?;
        self.db_gateway
            .upsert_traced_entry_points(&tracing_result)
            .await?;

        let mut traced_entry_points: HashMap<
            String,
            Vec<(dto::EntryPointWithTracingParams, dto::TracingResult)>,
        > = HashMap::new();
        let mut entry_point_to_component: HashMap<EntryPoint, ComponentId> = HashMap::new();
        for (component_id, entry_point_set) in &entry_points {
            for entry_point in entry_point_set {
                entry_point_to_component.insert(entry_point.clone(), component_id.clone());
            }
        }
        for traced_entry_point in tracing_result {
            let entry_point_with_tracing_params: dto::EntryPointWithTracingParams =
                traced_entry_point
                    .entry_point_with_params
                    .clone()
                    .into();
            let tracing_result: dto::TracingResult = traced_entry_point.tracing_result.into();
            let component_id = entry_point_to_component
                .get(
                    &entry_point_with_tracing_params
                        .entry_point
                        .clone()
                        .into(),
                )
                .cloned()
                .unwrap_or_default();
            traced_entry_points
                .insert(component_id, vec![(entry_point_with_tracing_params, tracing_result)]);
        }
        Ok(dto::AddEntryPointRequestResponse { traced_entry_points })
    }

    async fn trace_entry_points(
        &self,
        request: &dto::AddEntryPointRequestBody,
    ) -> Result<Vec<TracedEntryPoint>, RpcError> {
        let entry_points_with_params: Vec<_> = request
            .entry_points_with_tracing_data
            .iter()
            .flat_map(|(_, params)| params.iter().cloned().map(Into::into))
            .collect();
        let trace_results = self
            .tracer
            .trace(request.block_hash.clone(), entry_points_with_params)
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>() //TODO: Ideally we would want to return each error separately and not just a single
            // error for the whole batch
            .map_err(|e| RpcError::Unknown(format!("Error while tracing entry points: {e:?}")))?;
        Ok(trace_results)
    }
}

/// The response to a state service failure: the body the database path returns for the same
/// failure.
impl From<StateServiceError> for RpcError {
    fn from(err: StateServiceError) -> Self {
        match err {
            // A fallback goes to the database path before any conversion, so this arm does not run.
            StateServiceError::Fallback(reason) => {
                RpcError::Unknown(format!("Unhandled entity cache fallback: {reason:?}"))
            }
            StateServiceError::InvalidVersion(reason) => RpcError::Parse(reason),
            StateServiceError::VersionAboveTip(version) => RpcError::Storage(
                StorageError::NotFound("Version".to_string(), format!("{version:?}")),
            ),
            StateServiceError::ContractNotFound(address) => RpcError::Storage(
                StorageError::NotFound("Contract".to_string(), address.to_string()),
            ),
            StateServiceError::LockPoisoned { system, reason } => {
                PendingDeltasError::LockError(system, reason).into()
            }
            StateServiceError::WindowRead(err) => PendingDeltasError::from(err).into(),
        }
    }
}

/// Counts a state request the entity cache handed to the database path.
fn count_db_path(endpoint: Endpoint, reason: FallbackReason) {
    metrics::counter!("db_path_requests", "endpoint" => endpoint.label(), "reason" => reason.as_str())
        .increment(1);
}

/// Registers every `db_path_requests` series at zero. Alerts read the first value of a new series
/// as growth, so a series that first appears on its first fallback would fire them.
fn register_db_path_counters() {
    for endpoint in Endpoint::ALL {
        for reason in FallbackReason::ALL {
            metrics::counter!("db_path_requests", "endpoint" => endpoint.label(), "reason" => reason.as_str())
                .increment(0);
        }
    }
}

/// Retrieve contract states
///
/// This endpoint retrieves the state of contracts within a specific execution environment. If no
/// contract ids are given, all contracts are returned. Note that `protocol_system` is not a filter;
/// it's a way to specify the protocol system associated with the contracts requested and is used to
/// ensure that the correct extractor's block status is used when querying the database. If omitted,
/// the block status will be determined by a random extractor, which could be risky if the extractor
/// is out of sync. Filtering by protocol system is not currently supported on this endpoint and
/// should be done client side.
#[utoipa::path(
    post,
    path = "/v1/contract_state",
    responses(
        (status = 200, description = "OK", body = StateRequestResponse),
    ),
    request_body = StateRequestBody,
    security(
         ("apiKey" = [])
    ),
)]
#[instrument(skip_all, fields(page, page_size, protocol_system))]
pub async fn contract_state<G: Gateway, T: EntryPointTracer>(
    req: actix_web::HttpRequest,
    mut body: web::Json<dto::StateRequestBody>,
    handler: web::Data<RpcHandler<G, T>>,
) -> Result<HttpResponse, RpcError> {
    // Note - filtering by protocol system is not supported on this endpoint. This is due to the
    // complexity of paginating this endpoint with the current design.

    // Tracing and metrics
    tracing::Span::current().record("page", body.pagination.page);
    tracing::Span::current().record("page_size", body.pagination.page_size);
    tracing::Span::current().record("protocol_system", &body.protocol_system);

    body.validate_pagination(&req)?;
    if let Some(restrictions) = handler.resolve_plan_restrictions(&req) {
        body.version = handler
            .resolve_version_timestamp(&body.version, &body.protocol_system)
            .await?;
        body.validate_restrictions(restrictions)?;
    }

    // Call the handler to get the state
    let handler = handler.into_inner();
    let response = handler.get_contract_state(&body).await;

    let response = match response {
        Ok(StateAnswer::EntityCache(response)) => Ok(response),
        Ok(StateAnswer::Db(state)) => {
            handler
                .off_worker
                .json(Endpoint::ContractState, state)
                .await
        }
        Err(err) => {
            error!(error = %err, ?body, "Error while getting contract state.");
            Err(err)
        }
    }?;
    compress_state_response(&req, response).await
}

/// Retrieve tokens
///
/// This endpoint retrieves tokens for a specific execution environment, filtered by various
/// criteria. The tokens are returned in a paginated format.
#[utoipa::path(
    post,
    path = "/v1/tokens",
    responses(
        (status = 200, description = "OK", body = TokensRequestResponse),
    ),
    request_body = TokensRequestBody,
    security(
         ("apiKey" = [])
    ),
)]
#[instrument(skip_all, fields(page, page_size))]
pub async fn tokens<G: Gateway, T: EntryPointTracer>(
    req: actix_web::HttpRequest,
    body: web::Json<dto::TokensRequestBody>,
    handler: web::Data<RpcHandler<G, T>>,
) -> Result<HttpResponse, RpcError> {
    // Tracing and metrics
    tracing::Span::current().record("page", body.pagination.page);
    tracing::Span::current().record("page_size", body.pagination.page_size);

    body.validate_pagination(&req)?;
    if let Some(restrictions) = handler.resolve_plan_restrictions(&req) {
        body.validate_restrictions(restrictions)?;
    }

    // Call the handler to get tokens
    let response = handler
        .into_inner()
        .get_tokens(&body)
        .await;

    match response {
        Ok(state) => Ok(HttpResponse::Ok().json(state)),
        Err(err) => {
            error!(error = %err, ?body, "Error while getting tokens.");
            Err(err)
        }
    }
}

/// Retrieve protocol components
///
/// This endpoint retrieves components within a specific execution environment, filtered by various
/// criteria.
#[utoipa::path(
    post,
    path = "/v1/protocol_components",
    responses(
        (status = 200, description = "OK", body = ProtocolComponentRequestResponse),
    ),
    request_body = ProtocolComponentsRequestBody,
    security(
         ("apiKey" = [])
    ),
)]
#[instrument(skip_all, fields(page, page_size, protocol_system))]
pub async fn protocol_components<G: Gateway, T: EntryPointTracer>(
    req: actix_web::HttpRequest,
    body: web::Json<dto::ProtocolComponentsRequestBody>,
    handler: web::Data<RpcHandler<G, T>>,
) -> Result<HttpResponse, RpcError> {
    // Tracing and metrics
    tracing::Span::current().record("page", body.pagination.page);
    tracing::Span::current().record("page_size", body.pagination.page_size);
    tracing::Span::current().record("protocol_system", &body.protocol_system);

    body.validate_pagination(&req)?;
    if let Some(restrictions) = handler.resolve_plan_restrictions(&req) {
        body.validate_restrictions(restrictions)?;
    }

    // Call the handler to get protocol components
    let response = handler
        .into_inner()
        .get_protocol_components(&body)
        .await;

    match response {
        Ok(state) => Ok(HttpResponse::Ok().json(state)),
        Err(err) => {
            error!(error = %err, ?body, "Error while getting tokens.");
            Err(err)
        }
    }
}

/// Retrieve protocol states
///
/// This endpoint retrieves the state of protocols within a specific execution environment.
#[utoipa::path(
    post,
    path = "/v1/protocol_state",
    responses(
        (status = 200, description = "OK", body = ProtocolStateRequestResponse),
    ),
    request_body = ProtocolStateRequestBody,
    security(
         ("apiKey" = [])
    ),
)]
#[instrument(skip_all, fields(page, page_size, protocol_system))]
pub async fn protocol_state<G: Gateway, T: EntryPointTracer>(
    req: actix_web::HttpRequest,
    mut body: web::Json<dto::ProtocolStateRequestBody>,
    handler: web::Data<RpcHandler<G, T>>,
) -> Result<HttpResponse, RpcError> {
    // Tracing and metrics
    tracing::Span::current().record("page", body.pagination.page);
    tracing::Span::current().record("page_size", body.pagination.page_size);
    tracing::Span::current().record("protocol_system", &body.protocol_system);

    body.validate_pagination(&req)?;
    if let Some(restrictions) = handler.resolve_plan_restrictions(&req) {
        body.version = handler
            .resolve_version_timestamp(&body.version, &body.protocol_system)
            .await?;
        body.validate_restrictions(restrictions)?;
    }

    // Call the handler to get protocol states
    let handler = handler.into_inner();
    let response = handler.get_protocol_state(&body).await;

    let response = match response {
        Ok(StateAnswer::EntityCache(response)) => Ok(response),
        Ok(StateAnswer::Db(state)) => {
            handler
                .off_worker
                .json(Endpoint::ProtocolState, state)
                .await
        }
        Err(err) => {
            error!(error = %err, ?body, "Error while getting protocol states.");
            Err(err)
        }
    }?;
    compress_state_response(&req, response).await
}

/// Retrieve protocol systems
///
/// This endpoint retrieves the protocol systems available in the indexer.
#[utoipa::path(
    post,
    path = "/v1/protocol_systems",
    responses(
        (status = 200, description = "OK", body = ProtocolSystemsRequestResponse),
    ),
    request_body = ProtocolSystemsRequestBody,
    security(
        ("apiKey" = [])
    ),
)]
#[instrument(skip_all, fields(page, page_size))]
pub async fn protocol_systems<G: Gateway, T: EntryPointTracer>(
    req: actix_web::HttpRequest,
    body: web::Json<dto::ProtocolSystemsRequestBody>,
    handler: web::Data<RpcHandler<G, T>>,
) -> Result<HttpResponse, RpcError> {
    // Tracing and metrics
    tracing::Span::current().record("page", body.pagination.page);
    tracing::Span::current().record("page_size", body.pagination.page_size);

    body.validate_pagination(&req)?;

    let allowed_systems = handler
        .resolve_plan_restrictions(&req)
        .and_then(|r| r.allowed_protocol_systems.clone());

    match handler
        .into_inner()
        .get_protocol_systems(&body, allowed_systems.as_ref())
        .await
    {
        Ok(state) => Ok(HttpResponse::Ok().json(state)),
        Err(err) => {
            error!(error = %err, ?body, "Error while getting protocol systems.");
            Err(err)
        }
    }
}

/// Retrieve protocol component tvl
///
/// This endpoint retrieves component tvl
#[utoipa::path(
    post,
    path = "/v1/component_tvl",
    responses(
        (status = 200, description = "OK", body = ComponentTvlRequestResponse),
    ),
    request_body = ComponentTvlRequestBody,
    security(
         ("apiKey" = [])
    ),
)]
#[instrument(skip_all, fields(page, page_size))]
pub async fn component_tvl<G: Gateway, T: EntryPointTracer>(
    req: actix_web::HttpRequest,
    body: web::Json<dto::ComponentTvlRequestBody>,
    handler: web::Data<RpcHandler<G, T>>,
) -> Result<HttpResponse, RpcError> {
    // Tracing and metrics
    tracing::Span::current().record("page", body.pagination.page);
    tracing::Span::current().record("page_size", body.pagination.page_size);

    body.validate_pagination(&req)?;
    if let Some(restrictions) = handler.resolve_plan_restrictions(&req) {
        body.validate_restrictions(restrictions)?;
    }

    // Call the handler to get component tvl
    let response = handler
        .into_inner()
        .get_component_tvls(&body)
        .await;

    match response {
        Ok(state) => Ok(HttpResponse::Ok().json(state)),
        Err(err) => {
            error!(error = %err, ?body, "Error while getting component tvl.");
            Err(err)
        }
    }
}

/// Retrieve traced entry points
///
/// This endpoint retrieves the traced entry points available in the indexer
#[utoipa::path(
    post,
    path = "/v1/traced_entry_points",
    responses(
    (status = 200, description = "OK", body = TracedEntryPointRequestResponse),
    ),
    request_body = TracedEntryPointRequestBody,
    security(
    ("apiKey" = [])
    ),
)]
#[instrument(skip_all, fields(page, page_size))]
pub async fn traced_entry_points<G: Gateway, T: EntryPointTracer>(
    req: actix_web::HttpRequest,
    body: web::Json<dto::TracedEntryPointRequestBody>,
    handler: web::Data<RpcHandler<G, T>>,
) -> Result<HttpResponse, RpcError> {
    // Tracing and metrics
    tracing::Span::current().record("page", body.pagination.page);
    tracing::Span::current().record("page_size", body.pagination.page_size);

    body.validate_pagination(&req)?;
    if let Some(restrictions) = handler.resolve_plan_restrictions(&req) {
        body.validate_restrictions(restrictions)?;
    }

    // Call the handler to get traced entry points
    let response = handler
        .into_inner()
        .get_traced_entry_points(&body)
        .await;

    match response {
        Ok(state) => Ok(HttpResponse::Ok().json(state)),
        Err(err) => {
            error!(error = %err, ?body, "Error while getting traced entry points.");
            Err(err)
        }
    }
}

/// Add Entry Point
///
/// Trace the given entry points and add the entry point, tracing params and results to DB.
#[utoipa::path(
    post,
    path = "/v1/add_entry_points",
    responses(
    (status = 200, description = "OK", body = AddEntryPointRequestResponse),
    ),
    request_body = AddEntryPointRequestBody,
    security(
    ("apiKey" = [])
    ),
)]
#[instrument(skip_all)]
pub async fn add_entry_points<G: Gateway, T: EntryPointTracer>(
    body: web::Json<dto::AddEntryPointRequestBody>,
    handler: web::Data<RpcHandler<G, T>>,
) -> Result<HttpResponse, RpcError> {
    // Call the handler to add entry points
    let response = handler
        .into_inner()
        .add_entry_points(&body)
        .await;

    match response {
        Ok(state) => Ok(HttpResponse::Ok().json(state)),
        Err(err) => {
            error!(error = %err, ?body, "Error while adding entry points.");
            Err(err)
        }
    }
}

/// How long a leader may go without confirming its leader lock before it reports unhealthy.
///
/// A leader confirms its lock every second. A leader that stops confirming but keeps the lock
/// blocks every other process from taking over, so it must be restarted.
const LEAD_CONFIRMATION_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Default for how old the newest block of a streamed extractor may be on a ready follower.
pub const DEFAULT_READY_HEAD_TOLERANCE: chrono::Duration = chrono::Duration::seconds(60);

/// Health check endpoint
///
/// Reports whether the process must be restarted. It fails with 503 while this process is the
/// database writer and has not confirmed its leader lock for 30 seconds. A follower that is behind
/// the leader stays healthy. See `/v1/ready` for whether a process can serve clients.
#[utoipa::path(
    get,
    path = "/v1/health",
    responses(
        (status = 200, description = "OK", body=Health),
        (status = 503, description = "The database writer stopped confirming its lock", body=Health),
    ),
    security(
         ("apiKey" = [])
    )
)]
pub async fn health<G: Gateway, T: EntryPointTracer>(
    handler: web::Data<RpcHandler<G, T>>,
) -> HttpResponse {
    match lead_unconfirmed(handler.writer_status.as_ref()) {
        Some(reason) => HttpResponse::ServiceUnavailable().json(dto::Health::NotReady(reason)),
        None => HttpResponse::Ok().json(dto::Health::Ready),
    }
}

/// Returns a reason when this process is the database writer and has not confirmed its leader
/// lock within [`LEAD_CONFIRMATION_LIMIT`], or `None` otherwise.
fn lead_unconfirmed(writer_status: Option<&WriterStatus>) -> Option<String> {
    let elapsed = writer_status.and_then(WriterStatus::time_since_lead_confirmed)?;
    (elapsed > LEAD_CONFIRMATION_LIMIT)
        .then(|| format!("Leader has not confirmed its leader lock for {}s", elapsed.as_secs()))
}

/// Readiness check endpoint
///
/// Fails with 503 when the health check fails. A follower also fails while it is behind the chain
/// head, which means an extractor it streams has no block yet, or its newest block is older than
/// the configured tolerance (60 seconds by default). Extractors that a follower does not stream do
/// not count. These are the extractors whose history the leader syncs, and those the leader has
/// not committed a block for yet. Such a sync can last hours, and counting them would block a
/// rolling update.
#[utoipa::path(
    get,
    path = "/v1/ready",
    responses(
        (status = 200, description = "OK", body=Health),
        (status = 503, description = "Unhealthy, or a follower behind the chain head", body=Health),
    ),
    security(
         ("apiKey" = [])
    )
)]
pub async fn ready<G: Gateway, T: EntryPointTracer>(
    handler: web::Data<RpcHandler<G, T>>,
) -> HttpResponse {
    match not_ready_reason(&handler) {
        Some(reason) => HttpResponse::ServiceUnavailable().json(dto::Health::NotReady(reason)),
        None => HttpResponse::Ok().json(dto::Health::Ready),
    }
}

/// Returns why this process is not ready, or `None` when it is.
fn not_ready_reason<G: Gateway, T: EntryPointTracer>(handler: &RpcHandler<G, T>) -> Option<String> {
    if let Some(reason) = lead_unconfirmed(handler.writer_status.as_ref()) {
        return Some(reason);
    }
    let (Some(writer_status), Some(pending_deltas)) =
        (handler.writer_status.as_ref(), handler.pending_deltas.as_ref())
    else {
        return None;
    };
    let newest_blocks = match pending_deltas.newest_blocks() {
        Ok(newest_blocks) => newest_blocks,
        Err(err) => return Some(format!("Failed to read the newest received blocks: {err}")),
    };
    let behind = writer_status.extractors_behind_head(
        &newest_blocks,
        chrono::Utc::now().naive_utc(),
        handler.ready_head_tolerance,
    );
    if behind.is_empty() {
        return None;
    }
    let behind = behind
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "Behind the chain head by more than {}s: {behind}",
        handler
            .ready_head_tolerance
            .num_seconds()
    ))
}

#[cfg(test)]
// mockall::mock! parses method signatures as tokens and does not apply lifetime
// elision, so the mocked trait methods need explicit lifetime parameters.
// The allow is on the module because Clippy does not apply this lint allow
// reliably when it is placed on the macro invocation itself.
mod tests {
    use std::{collections::HashMap, env, str::FromStr, sync::Mutex};

    use actix_web::{test, App};
    use chrono::{NaiveDateTime, TimeDelta};
    use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
    use mockall::{mock, predicate::eq};
    use rstest::rstest;
    use tycho_common::{
        dto, keccak256,
        models::{
            blockchain::{
                AddressStorageLocation, EntryPoint, EntryPointWithTracingParams, RPCTracerParams,
                TracingParams, TracingResult,
            },
            contract::{Account, AccountBalance, AccountDelta},
            protocol::{PauseEvent, ProtocolComponent, ProtocolComponentState},
            token::Token,
            ChangeType,
        },
        storage::{
            AccountSnapshot, AccountWriteTimestamps, CommitWatermark, ComponentSnapshot,
            StateSnapshot, WithTotal, WriteTimestamp,
        },
        traits::MockEntryPointTracer,
    };
    use tycho_ethereum::{
        rpc::EthereumRpcClient, services::entrypoint_tracer::tracer::EVMEntrypointService,
    };

    use super::*;
    use crate::{
        extractor::models::fixtures,
        services::state::{
            cache::EntityCache,
            shadow::{testing::moved_comparisons, Sampler},
            window::{new_windows, DeltaWindow, FoldSink, WindowConfig},
        },
        testing::{self, evm_contract_slots, MockGateway},
    };

    const WETH: &str = "C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2";
    const USDC: &str = "A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48";

    #[expect(
        clippy::ref_option_ref,
        reason = "mockall's expectation API takes each argument by reference, so an Option<&T> parameter becomes &Option<&T>"
    )]
    mod pending_deltas_mock {
        use super::*;

        mock! {
            pub PendingDeltas {}

            impl PendingDeltasBuffer for PendingDeltas {
                fn merge_native_states<'a>(
                    &self,
                    protocol_ids: Option<&'a [&'a str]>,
                    db_states: &mut Vec<ProtocolComponentState>,
                    version: Option<BlockNumberOrTimestamp>,
                    protocol_system: &'a str,
                ) -> Result<(), PendingDeltasError>;

                fn update_vm_states<'a>(
                    &self,
                    addresses: Option<&'a [Bytes]>,
                    db_states: &mut Vec<Account>,
                    version: Option<BlockNumberOrTimestamp>,
                    protocol_system: &'a str,
                ) -> Result<(), PendingDeltasError>;

                fn get_new_components<'a>(
                    &self,
                    ids: Option<&'a [&'a str]>,
                    protocol_system: &'a str,
                    min_tvl: Option<f64>,
                ) -> Result<Vec<ProtocolComponent>, PendingDeltasError>;

                fn get_block_commit_status<'a>(
                    &self,
                    version: BlockNumberOrTimestamp,
                    protocol_system: &'a str,
                ) -> Result<Option<CommitStatus>, PendingDeltasError>;

                fn search_block<'a>(
                    &self,
                    f: &dyn Fn(&BlockAggregatedChanges) -> bool,
                    protocol_system: &'a str,
                ) -> Result<Option<BlockAggregatedChanges>, PendingDeltasError>;

                fn newest_blocks(
                    &self,
                ) -> Result<HashMap<String, Option<tycho_common::models::blockchain::Block>>, PendingDeltasError>;
            }
        }
    }
    use pending_deltas_mock::MockPendingDeltas;

    #[test]
    async fn test_validate_version_priority() {
        let json_str = r#"
    {
        "version": {
            "timestamp": "2069-01-01T04:20:00",
            "block": {
                "hash": "0x24101f9cb26cd09425b52da10e8c2f56ede94089a8bbe0f31f1cda5f4daa52c4",
                "number": 213,
                "chain": "ethereum"
            }
        }
    }
    "#;

        let body: dto::StateRequestBody = serde_json::from_str(json_str).unwrap();

        let version = BlockOrTimestamp::try_from(&body.version).unwrap();
        assert_eq!(
            version,
            BlockOrTimestamp::Block(BlockIdentifier::Hash(
                Bytes::from_str("24101f9cb26cd09425b52da10e8c2f56ede94089a8bbe0f31f1cda5f4daa52c4")
                    .unwrap()
            ))
        );
    }

    #[test]
    async fn test_validate_version_with_block_number() {
        let json_str = r#"
    {
        "version": {
            "block": {
                "number": 213,
                "chain": "ethereum"
            }
        }
    }
    "#;

        let body: dto::StateRequestBody =
            serde_json::from_str(json_str).expect("serde parsing error");

        let version = BlockOrTimestamp::try_from(&body.version).expect("nor block nor timestamp");
        assert_eq!(
            version,
            BlockOrTimestamp::Block(BlockIdentifier::Number((Chain::Ethereum, 213)))
        );
    }

    #[test]
    async fn test_parse_state_request_no_version_specified() {
        let json_str = r#"
    {
        "protocol_system": "uniswap_v2",
        "contractIds": [
            "0xb4eccE46b8D4e4abFd03C9B806276A6735C9c092"
        ]
    }
    "#;

        let result: dto::StateRequestBody = serde_json::from_str(json_str).unwrap();

        let contract0 = "b4eccE46b8D4e4abFd03C9B806276A6735C9c092".into();

        let expected = dto::StateRequestBody {
            contract_ids: Some(vec![contract0]),
            protocol_system: "uniswap_v2".to_string(),
            version: dto::VersionParam { timestamp: Some(Utc::now().naive_utc()), block: None },
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::default(),
        };

        let time_difference = expected
            .version
            .timestamp
            .unwrap()
            .and_utc()
            .timestamp_millis() -
            result
                .version
                .timestamp
                .unwrap()
                .and_utc()
                .timestamp_millis();

        // Allowing a small time delta (1 second)
        assert!(time_difference <= 1000);
        assert_eq!(result.contract_ids, expected.contract_ids);
        assert_eq!(result.version.block, expected.version.block);
    }

    #[tokio::test]
    async fn test_get_contract_state() {
        let expected = Account::new(
            Chain::Ethereum,
            "0x6b175474e89094c44da98b954eedeac495271d0f"
                .parse()
                .unwrap(),
            "account0".to_owned(),
            evm_contract_slots([(6, 30), (5, 25), (1, 3), (2, 1), (0, 2)]),
            Bytes::from(101u8).lpad(32, 0),
            HashMap::new(),
            Bytes::from("C0C0C0"),
            "0x106781541fd1c596ade97569d584baf47e3347d3ac67ce7757d633202061bdc4"
                .parse()
                .unwrap(),
            "0x50449de1973d86f21bfafa7c72011854a7e33a226709dc3e2e4edcca34188388"
                .parse()
                .unwrap(),
            "0xbb7e16d797a9e2fbc537e30f91ed3d27a254dd9578aa4c3af3e5f0d3e8130945"
                .parse()
                .unwrap(),
            Some(
                "0xbb7e16d797a9e2fbc537e30f91ed3d27a254dd9578aa4c3af3e5f0d3e8130945"
                    .parse()
                    .unwrap(),
            ),
        );
        let mut gw = MockGateway::new();
        let mock_response = Ok(WithTotal { entity: vec![expected.clone()], total: Some(10) });
        gw.expect_get_contracts()
            .return_once(|_, _, _, _, _| Box::pin(async move { mock_response }));

        let mut mock_buffer = MockPendingDeltas::new();
        let buf_expected = Account::new(
            Chain::Ethereum,
            "0x388C818CA8B9251b393131C08a736A67ccB19297"
                .parse()
                .unwrap(),
            "account1".to_owned(),
            evm_contract_slots([(6, 30), (5, 25), (1, 3), (2, 1), (0, 2)]),
            Bytes::from(101u8).lpad(32, 0),
            HashMap::new(),
            Bytes::from("C0C0C0"),
            "0x106781541fd1c596ade97569d584baf47e3347d3ac67ce7757d633202061bdc4"
                .parse()
                .unwrap(),
            "0x50449de1973d86f21bfafa7c72011854a7e33a226709dc3e2e4edcca34188388"
                .parse()
                .unwrap(),
            "0xbb7e16d797a9e2fbc537e30f91ed3d27a254dd9578aa4c3af3e5f0d3e8130945"
                .parse()
                .unwrap(),
            Some(
                "0xbb7e16d797a9e2fbc537e30f91ed3d27a254dd9578aa4c3af3e5f0d3e8130945"
                    .parse()
                    .unwrap(),
            ),
        );
        mock_buffer
            .expect_update_vm_states()
            .return_once({
                let buf_expected_clone = buf_expected.clone();
                move |_, db_states: &mut Vec<Account>, _, _| {
                    db_states.push(buf_expected_clone);
                    Ok(())
                }
            });
        mock_buffer
            .expect_get_block_commit_status()
            .return_once(|_, _| Ok(Some(CommitStatus::Uncommitted)));

        let req_handler = RpcHandler::new(
            gw,
            Some(Arc::new(mock_buffer)),
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        let request = dto::StateRequestBody {
            contract_ids: Some(vec![
                Bytes::from_str("6B175474E89094C44Da98b954EedeAC495271d0F").unwrap(),
                Bytes::from_str("388C818CA8B9251b393131C08a736A67ccB19297").unwrap(),
            ]),
            protocol_system: "uniswap_v2".to_string(),
            version: dto::VersionParam { timestamp: Some(Utc::now().naive_utc()), block: None },
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::default(),
        };
        let state = req_handler
            .get_contract_state_inner(request)
            .await
            .unwrap();

        assert_eq!(state.accounts.len(), 2);
        assert_eq!(state.accounts[0], expected.into());
        assert_eq!(state.accounts[1], buf_expected.into());
        assert_eq!(state.pagination.total, 2);
    }

    /// In serve mode a request without ids is answered by the database path, which lists every
    /// contract; the cache serves explicit ids only.
    #[tokio::test]
    async fn test_get_contract_state_without_ids_uses_the_database_in_serve_mode() {
        let account = Account::new(
            Chain::Ethereum,
            Bytes::from(1u64).lpad(20, 0),
            "account".to_owned(),
            evm_contract_slots([(0, 2)]),
            Bytes::from(101u8).lpad(32, 0),
            HashMap::new(),
            Bytes::from("C0C0C0"),
            Bytes::zero(32),
            Bytes::zero(32),
            Bytes::zero(32),
            None,
        );
        let mut gw = MockGateway::new();
        let mock_response = Ok(WithTotal { entity: vec![account.clone()], total: Some(1) });
        gw.expect_get_contracts()
            .return_once(|_, _, _, _, _| Box::pin(async move { mock_response }));
        let service = StateService::new(
            new_windows(["uniswap_v2"], WindowConfig::default()),
            Arc::new(EntityCache::new()),
        );
        let req_handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        )
        .with_state_service(EntityCacheSetup::Serve(Arc::new(service)));

        let request = dto::StateRequestBody {
            contract_ids: None,
            protocol_system: "uniswap_v2".to_string(),
            version: dto::VersionParam { timestamp: Some(Utc::now().naive_utc()), block: None },
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::default(),
        };
        let answer = req_handler
            .get_contract_state(&request)
            .await
            .unwrap();

        let StateAnswer::Db(state) = answer else {
            panic!("a request without ids must be answered by the database path: {answer:?}");
        };
        assert_eq!(state.accounts, vec![account.into()]);
        assert_eq!(state.pagination.total, 1);
    }

    /// Which path answers a state request, by entity cache mode.
    #[derive(Clone, Copy, Debug)]
    enum CacheMode {
        Serve,
        Shadow,
    }

    /// A handler whose state service holds one `ex` window with blocks 5 and 6: account
    /// `0x..01` and component `c1` are created in block 5. The cache starts empty. Without
    /// expectations, `gw` panics on any database call.
    fn state_routing_handler(
        gw: MockGateway,
        mode: CacheMode,
    ) -> RpcHandler<MockGateway, MockEntryPointTracer> {
        let windows = new_windows(["ex"], WindowConfig::default());
        let address = Bytes::from(1u64).lpad(20, 0);
        for n in 5..=6 {
            let mut block = testing::aggregated_changes("ex", n, n, Some(n));
            let change = if n == 5 { ChangeType::Creation } else { ChangeType::Update };
            block.account_deltas.insert(
                address.clone(),
                AccountDelta::new(
                    Chain::Ethereum,
                    address.clone(),
                    fixtures::optional_slots([(1, n)]),
                    Some(Bytes::from(n)),
                    Some(Bytes::from("0x6000")),
                    change,
                ),
            );
            let block = testing::with_state_delta(block, "c1", n);
            windows["ex"]
                .lock()
                .unwrap()
                .insert(&Arc::new(block))
                .unwrap();
        }
        let service = Arc::new(StateService::new(windows, Arc::new(EntityCache::new())));
        let setup = match mode {
            CacheMode::Serve => EntityCacheSetup::Serve(service),
            CacheMode::Shadow => EntityCacheSetup::Shadow(Shadow::new(service, Sampler::new(0.0))),
        };
        RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        )
        .with_state_service(setup)
    }

    /// A request without ids lists the component ids first; a failure there keeps its status.
    #[tokio::test]
    async fn test_get_protocol_state_without_ids_keeps_the_component_lookup_error() {
        let mut gw = MockGateway::new();
        gw.expect_get_protocol_components()
            .return_once(|_, _, _, _, _| {
                Box::pin(async {
                    Err(StorageError::NotFound("ProtocolComponent".to_string(), "ex".to_string()))
                })
            });
        let handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        let result = handler
            .get_protocol_state_inner(dto::ProtocolStateRequestBody {
                protocol_ids: None,
                protocol_system: "ex".to_string(),
                chain: dto::Chain::Ethereum,
                include_balances: true,
                version: dto::VersionParam::at_block(dto::Chain::Ethereum, 1),
                pagination: dto::PaginationParams::new(0, 100),
            })
            .await;

        assert!(matches!(result, Err(RpcError::Storage(StorageError::NotFound(..)))), "{result:?}");
    }

    fn shadow_account() -> Account {
        Account::new(
            Chain::Ethereum,
            Bytes::from(1u64).lpad(20, 0),
            "account".to_owned(),
            evm_contract_slots([(0, 2)]),
            Bytes::from(101u8).lpad(32, 0),
            HashMap::new(),
            Bytes::from("C0C0C0"),
            Bytes::zero(32),
            Bytes::zero(32),
            Bytes::zero(32),
            None,
        )
    }

    fn shadow_handler(
        gw: MockGateway,
        windows: HashMap<String, Arc<Mutex<DeltaWindow>>>,
        cache: Arc<EntityCache>,
        rate: f64,
    ) -> RpcHandler<MockGateway, MockEntryPointTracer> {
        let service = Arc::new(StateService::new(windows, cache));
        RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        )
        .with_state_service(EntityCacheSetup::Shadow(Shadow::new(service, Sampler::new(rate))))
    }

    fn uniswap_v2_windows() -> HashMap<String, Arc<Mutex<DeltaWindow>>> {
        new_windows(["uniswap_v2"], WindowConfig::default())
    }

    fn shadow_request(protocol_system: &str, ids: Option<Vec<Bytes>>) -> dto::StateRequestBody {
        dto::StateRequestBody {
            contract_ids: ids,
            protocol_system: protocol_system.to_string(),
            version: dto::VersionParam { timestamp: Some(Utc::now().naive_utc()), block: None },
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::default(),
        }
    }

    fn gateway_returning(account: Account) -> MockGateway {
        let mut gw = MockGateway::new();
        let response = Ok(WithTotal { entity: vec![account], total: Some(1) });
        gw.expect_get_contracts()
            .return_once(|_, _, _, _, _| Box::pin(async move { response }));
        gw
    }

    #[rstest]
    #[case::shadow_sampled(EntityCacheSetup::Shadow(()), 1.0, true)]
    #[case::shadow_at_rate_zero(EntityCacheSetup::Shadow(()), 0.0, false)]
    #[case::serve(EntityCacheSetup::Serve(()), 1.0, false)]
    #[case::off(EntityCacheSetup::Off, 1.0, false)]
    #[tokio::test]
    async fn test_sampling_shadow_samples_only_in_shadow_mode(
        #[case] mode: EntityCacheSetup<()>,
        #[case] rate: f64,
        #[case] expected: bool,
    ) {
        let service =
            Arc::new(StateService::new(uniswap_v2_windows(), Arc::new(EntityCache::new())));
        let state_service = match mode {
            EntityCacheSetup::Off => EntityCacheSetup::Off,
            EntityCacheSetup::Shadow(()) => {
                EntityCacheSetup::Shadow(Shadow::new(service, Sampler::new(rate)))
            }
            EntityCacheSetup::Serve(()) => EntityCacheSetup::Serve(service),
        };
        let handler = RpcHandler::new(
            MockGateway::new(),
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        )
        .with_state_service(state_service);

        let request = shadow_request("uniswap_v2", Some(vec![Bytes::from(1u64).lpad(20, 0)]));

        assert_eq!(
            handler
                .sampling_shadow(&request)
                .is_some(),
            expected
        );
    }

    #[tokio::test]
    async fn test_shadow_returns_the_database_answer_when_the_cache_path_falls_back() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder = metrics::set_default_local_recorder(&recorder);
        let account = shadow_account();
        let handler = shadow_handler(
            gateway_returning(account.clone()),
            uniswap_v2_windows(),
            Arc::new(EntityCache::new()),
            1.0,
        );
        // No window for this system: the cache path falls back to the database path.
        let request = shadow_request("curve", Some(vec![account.address.clone()]));

        let answer = handler
            .get_contract_state_from_db(request)
            .await;

        assert_eq!(answer.unwrap().accounts, vec![account.into()]);
        assert_eq!(
            moved_comparisons(&snapshotter),
            vec![("contract_state".to_string(), "fallback".to_string(), 1)]
        );
    }

    #[tokio::test]
    async fn test_shadow_discards_a_comparison_that_straddled_a_fold() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder = metrics::set_default_local_recorder(&recorder);
        let account = shadow_account();
        let cache = Arc::new(EntityCache::new());
        let folding = cache.clone();
        let mut gw = MockGateway::new();
        let response = Ok(WithTotal { entity: vec![account.clone()], total: Some(1) });
        // The fold lands while the database path runs, between the two token reads.
        gw.expect_get_contracts()
            .return_once(move |_, _, _, _, _| {
                folding
                    .fold(&crate::testing::aggregated_changes("uniswap_v2", 7, 7, Some(7)))
                    .unwrap();
                Box::pin(async move { response })
            });
        let handler = shadow_handler(gw, uniswap_v2_windows(), cache, 1.0);
        let request = shadow_request("uniswap_v2", Some(vec![account.address.clone()]));

        let answer = handler
            .get_contract_state_from_db(request)
            .await;

        assert_eq!(answer.unwrap().accounts, vec![account.into()]);
        assert_eq!(
            moved_comparisons(&snapshotter),
            vec![("contract_state".to_string(), "discarded".to_string(), 1)]
        );
    }

    #[tokio::test]
    async fn test_shadow_counts_a_request_without_ids_as_a_fallback() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder = metrics::set_default_local_recorder(&recorder);
        let account = shadow_account();
        let handler = shadow_handler(
            gateway_returning(account.clone()),
            uniswap_v2_windows(),
            Arc::new(EntityCache::new()),
            1.0,
        );

        let answer = handler
            .get_contract_state_from_db(shadow_request("uniswap_v2", None))
            .await
            .unwrap();

        assert_eq!(answer.accounts, vec![account.into()]);
        assert_eq!(
            moved_comparisons(&snapshotter),
            vec![("contract_state".to_string(), "fallback".to_string(), 1)]
        );
    }

    #[tokio::test]
    async fn test_shadow_returns_the_database_error() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder = metrics::set_default_local_recorder(&recorder);
        let mut gw = MockGateway::new();
        gw.expect_get_contracts()
            .return_once(|_, _, _, _, _| {
                Box::pin(async move { Err(StorageError::Unexpected("db down".to_string())) })
            });
        let address = Bytes::from(1u64).lpad(20, 0);
        // The window holds the account, so the cache path answers.
        let mut block = testing::aggregated_changes("uniswap_v2", 1, 0, None);
        block.account_deltas.insert(
            address.clone(),
            AccountDelta::new(
                Chain::Ethereum,
                address.clone(),
                fixtures::optional_slots([(1, 7)]),
                Some(Bytes::from(100u64)),
                Some(Bytes::from("0x6000")),
                ChangeType::Creation,
            ),
        );
        let windows = uniswap_v2_windows();
        windows["uniswap_v2"]
            .lock()
            .unwrap()
            .insert(&Arc::new(block))
            .unwrap();
        let handler = shadow_handler(gw, windows, Arc::new(EntityCache::new()), 1.0);
        let request = shadow_request("uniswap_v2", Some(vec![address]));

        let answer = handler
            .get_contract_state_from_db(request)
            .await;

        // `off` returns the gateway error as `RpcError::Storage`; shadow must return the same.
        assert!(matches!(answer, Err(RpcError::Storage(_))), "{answer:?}");
        assert_eq!(
            moved_comparisons(&snapshotter),
            vec![("contract_state".to_string(), "db_failed".to_string(), 1)]
        );
    }

    #[tokio::test]
    async fn test_shadow_returns_the_database_answer_for_protocol_state() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder = metrics::set_default_local_recorder(&recorder);
        let state = ProtocolComponentState::new("c1", HashMap::new(), HashMap::new());
        let mut gw = MockGateway::new();
        let response = Ok(WithTotal { entity: vec![state.clone()], total: Some(1) });
        gw.expect_get_protocol_states()
            .return_once(|_, _, _, _, _, _| Box::pin(async move { response }));
        let handler = shadow_handler(gw, uniswap_v2_windows(), Arc::new(EntityCache::new()), 1.0);
        let request = dto::ProtocolStateRequestBody {
            protocol_ids: Some(vec!["c1".to_string()]),
            protocol_system: "curve".to_string(),
            ..Default::default()
        };

        let answer = handler
            .get_protocol_state_from_db(request)
            .await;

        assert_eq!(answer.unwrap().states, vec![state.into()]);
        assert_eq!(
            moved_comparisons(&snapshotter),
            vec![("protocol_state".to_string(), "fallback".to_string(), 1)]
        );
    }

    #[tokio::test]
    async fn test_shadow_matches_an_account_both_paths_hold() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder = metrics::set_default_local_recorder(&recorder);
        let address = Bytes::from(1u64).lpad(20, 0);
        let delta = AccountDelta::new(
            Chain::Ethereum,
            address.clone(),
            fixtures::optional_slots([(1, 7)]),
            Some(Bytes::from(100u64)),
            Some(Bytes::from("0x6000")),
            ChangeType::Creation,
        );
        let mut block = testing::aggregated_changes("uniswap_v2", 1, 0, None);
        block
            .account_deltas
            .insert(address.clone(), delta.clone());
        let windows = uniswap_v2_windows();
        windows["uniswap_v2"]
            .lock()
            .unwrap()
            .insert(&Arc::new(block))
            .unwrap();
        let handler = shadow_handler(
            gateway_returning(delta.into_account_without_tx()),
            windows,
            Arc::new(EntityCache::new()),
            1.0,
        );

        handler
            .get_contract_state_from_db(shadow_request("uniswap_v2", Some(vec![address])))
            .await
            .unwrap();

        assert_eq!(
            moved_comparisons(&snapshotter),
            vec![("contract_state".to_string(), "match".to_string(), 1)]
        );
    }

    /// Block 1 of `uniswap_v2` creates the account and block 2 of `other` changes its slot. The
    /// database path does not apply block 2, so the answers differ. Whether `other` saved block 2
    /// decides the outcome.
    #[rstest]
    #[case::unsaved(None, "known_mismatch")]
    #[case::saved(Some(2), "mismatch")]
    #[tokio::test]
    async fn test_shadow_classifies_another_extractors_account_change(
        #[case] other_committed: Option<u64>,
        #[case] expected: &str,
    ) {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder = metrics::set_default_local_recorder(&recorder);
        let address = Bytes::from(1u64).lpad(20, 0);
        let creation = AccountDelta::new(
            Chain::Ethereum,
            address.clone(),
            fixtures::optional_slots([(1, 7)]),
            Some(Bytes::from(100u64)),
            Some(Bytes::from("0x6000")),
            ChangeType::Creation,
        );
        let update = AccountDelta::new(
            Chain::Ethereum,
            address.clone(),
            fixtures::optional_slots([(1, 9)]),
            None,
            None,
            ChangeType::Update,
        );
        let mut own_1 = testing::aggregated_changes("uniswap_v2", 1, 0, None);
        own_1
            .account_deltas
            .insert(address.clone(), creation.clone());
        // Block 2 of `uniswap_v2` moves the version up to block 2, so block 2 of `other` is at
        // or below it.
        let own_2 = testing::aggregated_changes("uniswap_v2", 2, 0, None);
        let mut other_2 = testing::aggregated_changes("other", 2, 2, other_committed);
        other_2
            .account_deltas
            .insert(address.clone(), update);
        let windows = new_windows(["uniswap_v2", "other"], WindowConfig::default());
        for (system, block) in [("uniswap_v2", own_1), ("uniswap_v2", own_2), ("other", other_2)] {
            windows[system]
                .lock()
                .unwrap()
                .insert(&Arc::new(block))
                .unwrap();
        }
        let handler = shadow_handler(
            gateway_returning(creation.into_account_without_tx()),
            windows,
            Arc::new(EntityCache::new()),
            1.0,
        );

        handler
            .get_contract_state_from_db(shadow_request("uniswap_v2", Some(vec![address])))
            .await
            .unwrap();

        assert_eq!(
            moved_comparisons(&snapshotter),
            vec![("contract_state".to_string(), expected.to_string(), 1)]
        );
    }

    #[tokio::test]
    async fn test_shadow_matches_a_component_both_paths_hold() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder = metrics::set_default_local_recorder(&recorder);
        let mut block = testing::with_state_delta(
            testing::aggregated_changes("uniswap_v2", 1, 0, None),
            "c1",
            7,
        );
        block.new_protocol_components.insert(
            "c1".to_string(),
            ProtocolComponent {
                id: "c1".to_string(),
                protocol_system: "uniswap_v2".to_string(),
                ..Default::default()
            },
        );
        let windows = uniswap_v2_windows();
        windows["uniswap_v2"]
            .lock()
            .unwrap()
            .insert(&Arc::new(block))
            .unwrap();
        let state = ProtocolComponentState::new(
            "c1",
            HashMap::from([("x".to_string(), Bytes::from(7u64))]),
            HashMap::new(),
        );
        let mut gw = MockGateway::new();
        let response = Ok(WithTotal { entity: vec![state], total: Some(1) });
        gw.expect_get_protocol_states()
            .return_once(|_, _, _, _, _, _| Box::pin(async move { response }));
        let handler = shadow_handler(gw, windows, Arc::new(EntityCache::new()), 1.0);
        let request = dto::ProtocolStateRequestBody {
            protocol_ids: Some(vec!["c1".to_string()]),
            protocol_system: "uniswap_v2".to_string(),
            version: dto::VersionParam { timestamp: Some(Utc::now().naive_utc()), block: None },
            ..Default::default()
        };

        handler
            .get_protocol_state_from_db(request)
            .await
            .unwrap();

        assert_eq!(
            moved_comparisons(&snapshotter),
            vec![("protocol_state".to_string(), "match".to_string(), 1)]
        );
    }

    /// A state service failure gets the body the database path returns for the same failure.
    #[tokio::test]
    async fn test_state_service_version_above_tip_keeps_the_database_path_body() {
        let err = StateServiceError::VersionAboveTip(BlockOrTimestamp::Block(
            BlockIdentifier::Number((Chain::Ethereum, 6)),
        ));

        assert_eq!(
            RpcError::from(err).to_string(),
            "Failed to get storage: Could not find Version with id `Block(Number((Ethereum, 6)))`!"
        );
    }

    #[tokio::test]
    async fn test_state_service_contract_not_found_keeps_the_database_path_body() {
        let err = StateServiceError::ContractNotFound(Bytes::from(4u64).lpad(20, 0));

        assert_eq!(
            RpcError::from(err).to_string(),
            "Failed to get storage: Could not find Contract with id \
             `0x0000000000000000000000000000000000000004`!"
        );
    }

    /// A serve answer from the entity cache does not enter the response cache. A database answer
    /// does.
    #[rstest]
    #[case::serve_in_window(CacheMode::Serve, 6, 0)]
    #[case::serve_below_window(CacheMode::Serve, 1, 1)]
    #[case::shadow(CacheMode::Shadow, 6, 1)]
    #[tokio::test]
    async fn test_get_contract_state_routes_by_cache_mode_and_version(
        #[case] mode: CacheMode,
        #[case] block: u64,
        #[case] db_calls: usize,
    ) {
        let mut gw = MockGateway::new();
        gw.expect_get_contracts()
            .times(db_calls)
            .returning(|_, _, _, _, _| {
                Box::pin(async { Ok(WithTotal { entity: vec![], total: Some(0) }) })
            });
        let handler = state_routing_handler(gw, mode);

        let request = dto::StateRequestBody {
            contract_ids: Some(vec![Bytes::from(1u64).lpad(20, 0)]),
            protocol_system: "ex".to_string(),
            version: dto::VersionParam::at_block(dto::Chain::Ethereum, block),
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::new(0, 100),
        };

        let result = handler
            .get_contract_state(&request)
            .await;

        let from_cache = matches!(result.unwrap(), StateAnswer::EntityCache(_));
        assert_eq!(from_cache, db_calls == 0);
        assert_eq!(
            handler
                .contract_storage_cache
                .contains(&request),
            !from_cache
        );
    }

    /// An address the cache cannot build fails in serve mode, and the database is not asked.
    #[tokio::test]
    async fn test_get_contract_state_returns_the_service_error_in_serve_mode() {
        let handler = state_routing_handler(MockGateway::new(), CacheMode::Serve);

        let request = dto::StateRequestBody {
            contract_ids: Some(vec![Bytes::from(2u64).lpad(20, 0)]),
            protocol_system: "ex".to_string(),
            version: dto::VersionParam::at_block(dto::Chain::Ethereum, 6),
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::new(0, 100),
        };

        let result = handler
            .get_contract_state(&request)
            .await;

        assert!(
            matches!(result, Err(RpcError::Storage(StorageError::NotFound(ref kind, _))) if kind == "Contract"),
            "{result:?}"
        );
    }

    /// A serve answer from the entity cache does not enter the response cache. A database answer
    /// does.
    #[rstest]
    #[case::serve_in_window(CacheMode::Serve, 6, 0)]
    #[case::serve_below_window(CacheMode::Serve, 1, 1)]
    #[case::shadow(CacheMode::Shadow, 6, 1)]
    #[tokio::test]
    async fn test_get_protocol_state_routes_by_cache_mode_and_version(
        #[case] mode: CacheMode,
        #[case] block: u64,
        #[case] db_calls: usize,
    ) {
        let mut gw = MockGateway::new();
        gw.expect_get_protocol_states()
            .times(db_calls)
            .returning(|_, _, _, _, _, _| {
                Box::pin(async { Ok(WithTotal { entity: vec![], total: Some(0) }) })
            });
        let handler = state_routing_handler(gw, mode);

        let request = dto::ProtocolStateRequestBody {
            protocol_ids: Some(vec!["c1".to_string()]),
            protocol_system: "ex".to_string(),
            chain: dto::Chain::Ethereum,
            include_balances: true,
            version: dto::VersionParam::at_block(dto::Chain::Ethereum, block),
            pagination: dto::PaginationParams::new(0, 100),
        };

        let result = handler
            .get_protocol_state(&request)
            .await;

        let from_cache = matches!(result.unwrap(), StateAnswer::EntityCache(_));
        assert_eq!(from_cache, db_calls == 0);
        assert_eq!(
            handler
                .protocol_state_cache
                .contains(&request),
            !from_cache
        );
    }

    #[tokio::test]
    async fn test_clear_pause_dependent_caches() {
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
        gw.expect_get_protocol_states()
            .returning(|_, _, _, _, _, _| {
                Box::pin(async { Ok(WithTotal { entity: vec![], total: Some(0) }) })
            });
        // Block 1 is below the window, so the state request takes the database path and is cached.
        let handler = state_routing_handler(gw, CacheMode::Serve);
        let components_request = dto::ProtocolComponentsRequestBody {
            protocol_system: "ex".to_string(),
            component_ids: Some(vec!["c1".to_string()]),
            tvl_gt: None,
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 0, page_size: 10 },
        };
        let state_request = dto::ProtocolStateRequestBody {
            protocol_ids: Some(vec!["c1".to_string()]),
            protocol_system: "ex".to_string(),
            chain: dto::Chain::Ethereum,
            include_balances: true,
            version: dto::VersionParam::at_block(dto::Chain::Ethereum, 1),
            pagination: dto::PaginationParams::new(0, 100),
        };
        handler
            .get_protocol_components(&components_request)
            .await
            .unwrap();
        handler
            .get_protocol_state(&state_request)
            .await
            .unwrap();
        assert!(handler
            .component_cache
            .contains(&components_request));
        assert!(handler
            .protocol_state_cache
            .contains(&state_request));

        handler.clear_pause_dependent_caches();

        assert!(!handler
            .component_cache
            .contains(&components_request));
        assert!(!handler
            .protocol_state_cache
            .contains(&state_request));
    }

    #[tokio::test]
    async fn test_clear_caches_on_pause_change() {
        let (handler, request) = paused_components_handler(Arc::default());
        let handler = web::Data::new(handler);
        let (changes, receiver) = watch::channel(());
        let task = tokio::spawn(clear_caches_on_pause_change(handler.clone(), receiver));

        // Each change clears the cache; the yield lets the task run on this single-threaded
        // runtime.
        let mut cleared = Vec::new();
        for _ in 0..2 {
            handler
                .get_protocol_components(&request)
                .await
                .unwrap();
            changes.send_replace(());
            tokio::task::yield_now().await;
            cleared.push(
                !handler
                    .component_cache
                    .contains(&request),
            );
        }
        drop(changes);
        let ended = tokio::time::timeout(std::time::Duration::from_secs(1), task).await;

        assert_eq!(cleared, vec![true, true]);
        assert!(ended.is_ok(), "the task outlived its sender");
    }

    /// A handler that reads admin pauses from `registry` and serves components `c1` and `c2` of
    /// protocol `ex` from its database, and a request for both.
    fn paused_components_handler(
        registry: Arc<RwLock<PauseRegistry>>,
    ) -> (RpcHandler<MockGateway, MockEntryPointTracer>, dto::ProtocolComponentsRequestBody) {
        let mut gw = MockGateway::new();
        gw.expect_get_protocol_components()
            .returning(|_, _, _, _, _| {
                let components = ["c1", "c2"]
                    .map(|id| {
                        ProtocolComponent::new(
                            id,
                            "ex",
                            "pool",
                            Chain::Ethereum,
                            vec![],
                            vec![],
                            HashMap::new(),
                            ChangeType::Creation,
                            Bytes::default(),
                            NaiveDateTime::default(),
                        )
                    })
                    .to_vec();
                Box::pin(async move { Ok(WithTotal { entity: components, total: Some(2) }) })
            });
        let handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            registry,
        );
        let request = dto::ProtocolComponentsRequestBody {
            protocol_system: "ex".to_string(),
            component_ids: Some(vec!["c1".to_string(), "c2".to_string()]),
            tvl_gt: None,
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 0, page_size: 10 },
        };
        (handler, request)
    }

    fn apply_pause_event(registry: &RwLock<PauseRegistry>, event: PauseEvent) {
        registry
            .write()
            .unwrap()
            .apply_for_test("ex", event);
    }

    #[tokio::test]
    async fn test_get_protocol_components_paused() {
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        apply_pause_event(&registry, PauseEvent::Pause("c1".to_string()));
        let (handler, request) = paused_components_handler(registry);

        let response = handler
            .get_protocol_components(&request)
            .await
            .unwrap();

        let returned: Vec<_> = response
            .protocol_components
            .iter()
            .map(|component| component.id.as_str())
            .collect();
        assert_eq!(returned, vec!["c1", "c2"]);
        assert_eq!(response.paused_component_ids, vec!["c1".to_string()]);
    }

    #[tokio::test]
    async fn test_get_protocol_components_after_unpause() {
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        apply_pause_event(&registry, PauseEvent::Pause("c1".to_string()));
        let (handler, request) = paused_components_handler(Arc::clone(&registry));
        let paused = handler
            .get_protocol_components(&request)
            .await
            .unwrap();
        assert_eq!(paused.paused_component_ids, vec!["c1".to_string()]);

        apply_pause_event(&registry, PauseEvent::Unpause("c1".to_string()));
        handler.clear_pause_dependent_caches();
        let unpaused = handler
            .get_protocol_components(&request)
            .await
            .unwrap();

        assert!(unpaused.paused_component_ids.is_empty());
    }

    #[tokio::test]
    async fn test_get_protocol_components_poisoned_registry() {
        let registry = Arc::<RwLock<PauseRegistry>>::default();
        apply_pause_event(&registry, PauseEvent::Pause("c1".to_string()));
        let poisoner = Arc::clone(&registry);
        std::thread::spawn(move || {
            let _guard = poisoner.write().unwrap();
            panic!("poison the registry lock");
        })
        .join()
        .expect_err("the thread panics");
        assert!(registry.is_poisoned());
        let (handler, request) = paused_components_handler(registry);

        let response = handler
            .get_protocol_components(&request)
            .await
            .unwrap();

        assert_eq!(response.paused_component_ids, vec!["c1".to_string()]);
    }

    /// The `db_path_requests` counters that moved since the last snapshot, as
    /// `(endpoint, reason, count)`, sorted.
    fn moved_db_path_requests(snapshotter: &Snapshotter) -> Vec<(String, String, u64)> {
        let mut moved: Vec<_> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|(key, _, _, _)| key.key().name() == "db_path_requests")
            .filter_map(|(key, _, _, value)| {
                let DebugValue::Counter(count) = value else { return None };
                let label = |name: &str| {
                    key.key()
                        .labels()
                        .find(|l| l.key() == name)
                        .map(|l| l.value().to_string())
                        .unwrap_or_default()
                };
                (count > 0).then(|| (label("endpoint"), label("reason"), count))
            })
            .collect();
        moved.sort();
        moved
    }

    /// A request below the window counts each time, also when the response cache answers it; a
    /// request the entity cache answers counts nothing.
    #[tokio::test]
    async fn test_serve_counts_every_request_it_hands_to_the_database_path() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder = metrics::set_default_local_recorder(&recorder);
        let mut gw = MockGateway::new();
        gw.expect_get_contracts()
            .times(2)
            .returning(|_, _, _, _, _| {
                Box::pin(async { Ok(WithTotal { entity: vec![], total: Some(0) }) })
            });
        let handler = state_routing_handler(gw, CacheMode::Serve);
        let request = |block| dto::StateRequestBody {
            contract_ids: Some(vec![Bytes::from(1u64).lpad(20, 0)]),
            protocol_system: "ex".to_string(),
            version: dto::VersionParam::at_block(dto::Chain::Ethereum, block),
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::new(0, 100),
        };

        for _ in 0..2 {
            handler
                .get_contract_state(&request(1))
                .await
                .unwrap();
        }
        let mut no_ids = request(1);
        no_ids.contract_ids = None;
        handler
            .get_contract_state(&no_ids)
            .await
            .unwrap();
        let below_window = moved_db_path_requests(&snapshotter);
        handler
            .get_contract_state(&request(6))
            .await
            .unwrap();

        assert_eq!(
            below_window,
            vec![
                ("contract_state".to_string(), "below_window".to_string(), 2),
                ("contract_state".to_string(), "no_ids".to_string(), 1),
            ]
        );
        assert_eq!(moved_db_path_requests(&snapshotter), vec![]);
    }

    fn word(n: u64) -> Bytes {
        Bytes::from(n).lpad(32, 0)
    }

    /// Account `0x..01` as the startup load reads it, with a title and distinct transaction
    /// hashes.
    fn loaded_account() -> Account {
        let address = Bytes::from(1u64).lpad(20, 0);
        let token = Bytes::from(9u64).lpad(20, 0);
        let code = Bytes::from("0x6000");
        Account::new(
            Chain::Ethereum,
            address.clone(),
            "loaded".to_string(),
            HashMap::from([(word(1), word(1)), (word(2), word(2))]),
            Bytes::from(4u64),
            HashMap::from([(
                token.clone(),
                AccountBalance::new(address, token, Bytes::from(5u64), word(24)),
            )]),
            code.clone(),
            keccak256(&code).into(),
            word(21),
            word(22),
            Some(word(23)),
        )
    }

    /// Component `c1` as the startup load reads it.
    fn loaded_component() -> ProtocolComponentState {
        ProtocolComponentState::new(
            "c1",
            HashMap::from([
                ("x".to_string(), Bytes::from(1u64)),
                ("y".to_string(), Bytes::from(2u64)),
            ]),
            HashMap::from([(Bytes::from(9u64).lpad(20, 0), Bytes::from(5u64))]),
        )
    }

    /// A `serve` handler whose cache holds [`loaded_account`] and [`loaded_component`] from block
    /// 4. The `ex` window then sets slot 1, the native balance and attribute `x` to `n` in blocks 5
    /// and 6. The gateway panics on any database call, so only a cache answer passes.
    fn loaded_cache_handler() -> RpcHandler<MockGateway, MockEntryPointTracer> {
        let account = loaded_account();
        let at = WriteTimestamp::from(&testing::block(4));
        let cache = EntityCache::from_snapshot(StateSnapshot {
            accounts: vec![AccountSnapshot {
                written_at: AccountWriteTimestamps::uniform(&account, at),
                account,
            }],
            components: vec![ComponentSnapshot {
                system: "ex".to_string(),
                state: loaded_component(),
                updated_at: at,
            }],
            cursors: HashMap::new(),
            watermark: CommitWatermark::new(0),
        });
        let windows = new_windows(["ex"], WindowConfig::default());
        let address = Bytes::from(1u64).lpad(20, 0);
        for n in 5..=6 {
            let mut block = testing::aggregated_changes("ex", n, n, Some(n));
            block.account_deltas.insert(
                address.clone(),
                AccountDelta::new(
                    Chain::Ethereum,
                    address.clone(),
                    fixtures::optional_slots([(1, n)]),
                    Some(Bytes::from(n)),
                    None,
                    ChangeType::Update,
                ),
            );
            let block = testing::with_state_delta(block, "c1", n);
            windows["ex"]
                .lock()
                .unwrap()
                .insert(&Arc::new(block))
                .unwrap();
        }
        let service = StateService::new(windows, Arc::new(cache));
        RpcHandler::new(
            MockGateway::new(),
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        )
        .with_state_service(EntityCacheSetup::Serve(Arc::new(service)))
    }

    #[actix_web::test]
    async fn test_contract_state_cache_answer_is_the_json_of_the_dto() {
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(loaded_cache_handler()))
                .route(
                    "/v1/contract_state",
                    web::post().to(contract_state::<MockGateway, MockEntryPointTracer>),
                ),
        )
        .await;
        let mut account = loaded_account();
        account.slots.insert(word(1), word(6));
        account.native_balance = Bytes::from(6u64);
        let expected = dto::StateRequestResponse::new(
            vec![account.into()],
            PaginationResponse::new(0, 100, 1),
        );
        let request = test::TestRequest::post()
            .uri("/v1/contract_state")
            .set_json(dto::StateRequestBody {
                contract_ids: Some(vec![Bytes::from(1u64).lpad(20, 0)]),
                protocol_system: "ex".to_string(),
                version: dto::VersionParam::at_block(dto::Chain::Ethereum, 6),
                chain: dto::Chain::Ethereum,
                pagination: dto::PaginationParams::new(0, 100),
            })
            .to_request();

        let body: serde_json::Value = test::call_and_read_body_json(&app, request).await;

        assert_eq!(body, serde_json::to_value(&expected).unwrap());
    }

    #[actix_web::test]
    async fn test_protocol_state_cache_answer_is_the_json_of_the_dto() {
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(loaded_cache_handler()))
                .route(
                    "/v1/protocol_state",
                    web::post().to(protocol_state::<MockGateway, MockEntryPointTracer>),
                ),
        )
        .await;
        let mut state = loaded_component();
        state
            .attributes
            .insert("x".to_string(), Bytes::from(6u64));
        let expected = dto::ProtocolStateRequestResponse::new(
            vec![state.into()],
            PaginationResponse::new(0, 100, 1),
        );
        let request = test::TestRequest::post()
            .uri("/v1/protocol_state")
            .set_json(dto::ProtocolStateRequestBody {
                protocol_ids: Some(vec!["c1".to_string()]),
                protocol_system: "ex".to_string(),
                chain: dto::Chain::Ethereum,
                include_balances: true,
                version: dto::VersionParam::at_block(dto::Chain::Ethereum, 6),
                pagination: dto::PaginationParams::new(0, 100),
            })
            .to_request();

        let body: serde_json::Value = test::call_and_read_body_json(&app, request).await;

        assert_eq!(body, serde_json::to_value(&expected).unwrap());
    }

    /// The requested address list is sliced to the page before the db call, so the db must not
    /// apply the offset a second time - doing so skipped every account on pages after the first.
    #[tokio::test]
    async fn test_get_contract_state_second_page() {
        let first_page_addr = Bytes::from_str("6B175474E89094C44Da98b954EedeAC495271d0F").unwrap();
        let second_page_addr = Bytes::from_str("388C818CA8B9251b393131C08a736A67ccB19297").unwrap();
        let expected = Account::new(
            Chain::Ethereum,
            second_page_addr.clone(),
            "account1".to_owned(),
            evm_contract_slots([(0, 2)]),
            Bytes::from(101u8).lpad(32, 0),
            HashMap::new(),
            Bytes::from("C1C1C1"),
            Bytes::zero(32),
            Bytes::zero(32),
            Bytes::zero(32),
            None,
        );

        // The address and pagination arguments the gateway was called with.
        type ObservedArgs = Option<(Option<Vec<Bytes>>, Option<PaginationParams>)>;

        let mut gw = MockGateway::new();
        let observed_args: Arc<Mutex<ObservedArgs>> = Arc::new(Mutex::new(None));
        let args_writer = observed_args.clone();
        let response = expected.clone();
        gw.expect_get_contracts()
            .return_once(move |_, addresses, _, _, pagination| {
                *args_writer.lock().unwrap() =
                    Some((addresses.map(|a| a.to_vec()), pagination.cloned()));
                Box::pin(async move { Ok(WithTotal { entity: vec![response], total: Some(1) }) })
            });

        let req_handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        let request = dto::StateRequestBody {
            contract_ids: Some(vec![first_page_addr, second_page_addr.clone()]),
            protocol_system: "uniswap_v2".to_string(),
            version: dto::VersionParam { timestamp: Some(Utc::now().naive_utc()), block: None },
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 1, page_size: 1 },
        };
        let state = req_handler
            .get_contract_state_inner(request)
            .await
            .unwrap();

        let (addresses, pagination) = observed_args
            .lock()
            .unwrap()
            .clone()
            .expect("get_contracts was not called");
        assert_eq!(addresses, Some(vec![second_page_addr]));
        assert_eq!(pagination, None);

        assert_eq!(state.accounts.len(), 1);
        assert_eq!(state.accounts[0], expected.into());
        // Paging is over the requested address list, so the total is its length.
        assert_eq!(state.pagination.total, 2);
    }

    /// Helper used to make tracing results comparisons deterministic.
    #[expect(
        clippy::type_complexity,
        reason = "test helper returning several parallel collections"
    )]
    fn normalize_tracing_result(
        result: &dto::TracingResult,
    ) -> (Vec<(Bytes, dto::AddressStorageLocation)>, Vec<(Bytes, Vec<Bytes>)>) {
        let mut retriggers: Vec<_> = result
            .retriggers
            .iter()
            .cloned()
            .collect();
        retriggers.sort();
        let mut accessed_slots: Vec<_> = result
            .accessed_slots
            .iter()
            .map(|(k, v)| (k.clone(), v.iter().cloned().collect()))
            .collect();
        accessed_slots.sort_by(|(a, _), (b, _)| a.cmp(b));
        (retriggers, accessed_slots)
    }

    fn sort_tracing_results(
        params_to_result: &mut [(dto::EntryPointWithTracingParams, dto::TracingResult)],
    ) {
        params_to_result.sort_by(|(a, _), (b, _)| {
            a.entry_point
                .external_id
                .cmp(&b.entry_point.external_id)
                .then_with(|| match (a.params.clone(), b.params.clone()) {
                    (dto::TracingParams::RPCTracer(a), dto::TracingParams::RPCTracer(b)) => {
                        a.caller.cmp(&b.caller)
                    }
                })
        });
    }

    #[expect(
        clippy::type_complexity,
        reason = "test helper returning several parallel collections"
    )]
    fn get_add_entry_point_test_data(
        block_hash: Bytes,
        component_id: ComponentId,
        entry_point_ids: &[String],
    ) -> (
        Vec<dto::EntryPointWithTracingParams>,
        Vec<TracedEntryPoint>,
        HashMap<ComponentId, HashSet<EntryPoint>>,
        HashMap<EntryPointId, HashSet<(TracingParams, ComponentId)>>,
        Vec<(dto::EntryPointWithTracingParams, dto::TracingResult)>,
    ) {
        let entry_points = [
            dto::EntryPoint {
                external_id: entry_point_ids[0].clone(),
                target: Bytes::from_str("0xEdf63cce4bA70cbE74064b7687882E71ebB0e988").unwrap(),
                signature: "getRate()".to_string(),
            },
            dto::EntryPoint {
                external_id: entry_point_ids[1].clone(),
                target: Bytes::from_str("0x8f4E8439b970363648421C692dd897Fb9c0Bd1D9").unwrap(),
                signature: "getRate()".to_string(),
            },
        ];
        let tracing_params = [
            dto::TracingParams::RPCTracer(dto::RPCTracerParams {
                caller: None,
                calldata: Bytes::from(&keccak256("getRate()").to_vec()[0..4]),
                state_overrides: None,
                prune_addresses: None,
            }),
            dto::TracingParams::RPCTracer(dto::RPCTracerParams {
                caller: None,
                calldata: Bytes::from(&keccak256("getRate()").to_vec()[0..4]),
                state_overrides: None,
                prune_addresses: None,
            }),
        ];
        let entry_points_with_tracing_params = vec![
            dto::EntryPointWithTracingParams {
                entry_point: entry_points[0].clone(),
                params: tracing_params[0].clone(),
            },
            dto::EntryPointWithTracingParams {
                entry_point: entry_points[1].clone(),
                params: tracing_params[1].clone(),
            },
        ];
        let tracing_results = vec![
            TracedEntryPoint {
                entry_point_with_params: entry_points_with_tracing_params[0].clone().into(),
                detection_block_hash: block_hash.clone(),
                tracing_result: TracingResult::new(
                    HashSet::from([
                    (
                        Bytes::from_str("0x7bc3485026ac48b6cf9baf0a377477fff5703af8").unwrap(),
                        AddressStorageLocation::new(Bytes::from_str("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc").unwrap(), 12),
                    ),
                    (
                        Bytes::from_str("0x87870bca3f3fd6335c3f4ce8392d69350b4fa4e2").unwrap(),
                        AddressStorageLocation::new(Bytes::from_str("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc").unwrap(), 12),
                    ),
                ]),
                HashMap::from([
                        (Bytes::from_str("0x87870bca3f3fd6335c3f4ce8392d69350b4fa4e2").unwrap(), HashSet::from([
                            Bytes::from_str("0xca6decca4edae0c692b2b0c41376a54b812edb060282d36e07a7060ccb58244d").unwrap(),
                            Bytes::from_str("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc").unwrap(),
                            Bytes::from_str("0xca6decca4edae0c692b2b0c41376a54b812edb060282d36e07a7060ccb58244f").unwrap(),
                        ])),
                        (Bytes::from_str("0x487c2c53c0866f0a73ae317bd1a28f63adcd9ad1").unwrap(), HashSet::new()),
                        (Bytes::from_str("0x9aeb8aaa1ca38634aa8c0c8933e7fb4d61091327").unwrap(), HashSet::new()),
                        (Bytes::from_str("0xedf63cce4ba70cbe74064b7687882e71ebb0e988").unwrap(), HashSet::new()),
                        (Bytes::from_str("0x7bc3485026ac48b6cf9baf0a377477fff5703af8").unwrap(), HashSet::from([
                            Bytes::from_str("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc").unwrap(),
                            Bytes::from_str("0x0773e532dfede91f04b12a73d3d2acd361424f41f76b4fb79f090161e36b4e00").unwrap(),
                        ])),
                    ]),
                ),
            },
            TracedEntryPoint {
                entry_point_with_params: entry_points_with_tracing_params[1].clone().into(),
                detection_block_hash: block_hash,
                tracing_result: TracingResult::new(
                    HashSet::from([
                        (
                        Bytes::from_str("0xd4fa2d31b7968e448877f69a96de69f5de8cd23e").unwrap(),
                        AddressStorageLocation::new(Bytes::from_str("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc").unwrap(), 12),
                    ),
                    (
                        Bytes::from_str("0x87870bca3f3fd6335c3f4ce8392d69350b4fa4e2").unwrap(),
                        AddressStorageLocation::new(Bytes::from_str("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc").unwrap(), 12),
                    ),
                    ]),
                    HashMap::from([
                        (Bytes::from_str("0x87870bca3f3fd6335c3f4ce8392d69350b4fa4e2").unwrap(), HashSet::from([
                            Bytes::from_str("0xed960c71bd5fa1333658850f076b35ec5565086b606556c3dd36a916b43ddf23").unwrap(),
                            Bytes::from_str("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc").unwrap(),
                            Bytes::from_str("0xed960c71bd5fa1333658850f076b35ec5565086b606556c3dd36a916b43ddf21").unwrap(),
                        ])),
                        (Bytes::from_str("0x487c2c53c0866f0a73ae317bd1a28f63adcd9ad1").unwrap(), HashSet::new()),
                        (Bytes::from_str("0x9aeb8aaa1ca38634aa8c0c8933e7fb4d61091327").unwrap(), HashSet::new()),
                        (Bytes::from_str("0x8f4e8439b970363648421c692dd897fb9c0bd1d9").unwrap(), HashSet::new()),
                        (Bytes::from_str("0xd4fa2d31b7968e448877f69a96de69f5de8cd23e").unwrap(), HashSet::from([
                            Bytes::from_str("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc").unwrap(),
                            Bytes::from_str("0x0773e532dfede91f04b12a73d3d2acd361424f41f76b4fb79f090161e36b4e00").unwrap(),
                        ])),
                    ]),
                ),
            }];

        let expected_inserted_entry_points: HashMap<ComponentId, HashSet<EntryPoint>> =
            HashMap::from([(
                component_id.clone(),
                HashSet::from([entry_points[0].clone().into(), entry_points[1].clone().into()]),
            )]);

        let expected_inserted_tracing_params: HashMap<
            EntryPointId,
            HashSet<(TracingParams, ComponentId)>,
        > = HashMap::from([
            (
                entry_point_ids[0].clone(),
                HashSet::from([(tracing_params[0].clone().into(), component_id.clone())]),
            ),
            (
                entry_point_ids[1].clone(),
                HashSet::from([(tracing_params[1].clone().into(), component_id)]),
            ),
        ]);

        let mut expected_traces_for_component: Vec<(
            dto::EntryPointWithTracingParams,
            dto::TracingResult,
        )> = tracing_results
            .iter()
            .map(|tep| {
                (
                    tep.entry_point_with_params
                        .clone()
                        .into(),
                    tep.tracing_result.clone().into(),
                )
            })
            .collect();

        sort_tracing_results(&mut expected_traces_for_component);
        (
            entry_points_with_tracing_params,
            tracing_results,
            expected_inserted_entry_points,
            expected_inserted_tracing_params,
            expected_traces_for_component,
        )
    }

    fn mock_gateway_add_entry_points(
        expected_inserted_entry_points: HashMap<ComponentId, HashSet<EntryPoint>>,
        expected_inserted_tracing_params: HashMap<
            EntryPointId,
            HashSet<(TracingParams, ComponentId)>,
        >,
        expected_upserted_tracing_results: Vec<TracedEntryPoint>,
    ) -> MockGateway {
        let mut gw = MockGateway::new();
        gw.expect_insert_entry_points()
            .return_once(move |inserted_entry_points| {
                assert_eq!(*inserted_entry_points, expected_inserted_entry_points);
                Box::pin(async move { Ok(()) })
            });
        gw.expect_insert_entry_point_tracing_params()
            .return_once(move |inserted_tracing_params| {
                assert_eq!(*inserted_tracing_params, expected_inserted_tracing_params);
                Box::pin(async move { Ok(()) })
            });
        gw.expect_upsert_traced_entry_points()
            .return_once(move |upserted_tracing_results| {
                assert_eq!(upserted_tracing_results, expected_upserted_tracing_results);
                Box::pin(async move { Ok(()) })
            });
        gw
    }

    #[test]
    async fn test_add_entry_points() {
        // Mocks tracer and DB.

        let mut mock_entrypoint_tracer = MockEntryPointTracer::new();

        let block_hash =
            Bytes::from_str("0x354c90a0a98912aff15b044bdff6ce3d4ace63a6fc5ac006ce53c8737d425ab2")
                .unwrap();

        // Balancer v3 stable pool
        let component_id = "0x0000000000000000000000000000000000000001".to_string();

        let entry_point_ids = [
            "0xEdf63cce4bA70cbE74064b7687882E71ebB0e988:getRate()".to_string(),
            "0x8f4E8439b970363648421C692dd897Fb9c0Bd1D9:getRate()".to_string(),
        ];

        let (
            entry_points_with_tracing_params,
            tracing_results,
            expected_inserted_entry_points,
            expected_inserted_tracing_params,
            expected_traces_for_component,
        ) = get_add_entry_point_test_data(
            block_hash.clone(),
            component_id.clone(),
            &entry_point_ids,
        );
        let entry_points_by_component =
            vec![(component_id.clone(), entry_points_with_tracing_params.clone())];

        let req_body = dto::AddEntryPointRequestBody {
            chain: Chain::Ethereum.into(),
            block_hash: block_hash.clone(),
            entry_points_with_tracing_data: entry_points_by_component.clone(),
        };

        let expected_upserted_tracing_results = tracing_results.clone();
        mock_entrypoint_tracer
            .expect_trace()
            .with(
                eq(block_hash.clone()),
                eq(entry_points_with_tracing_params
                    .iter()
                    .cloned()
                    .map(EntryPointWithTracingParams::from)
                    .collect::<Vec<_>>()),
            )
            .return_once(move |_, _| {
                tracing_results
                    .into_iter()
                    .map(Ok)
                    .collect()
            });

        let gw = mock_gateway_add_entry_points(
            expected_inserted_entry_points,
            expected_inserted_tracing_params,
            expected_upserted_tracing_results,
        );

        let req_handler = RpcHandler::new(
            gw,
            None,
            mock_entrypoint_tracer,
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );
        let response = req_handler
            .add_entry_points(&req_body)
            .await
            .unwrap();

        // Sort to make test deterministic
        let mut traced_entry_points_response = response.traced_entry_points;
        let traced_entry_points_for_component = traced_entry_points_response
            .get_mut(&component_id)
            .unwrap();
        sort_tracing_results(traced_entry_points_for_component);

        for ((actual_entry, actual_result), (expected_entry, expected_result)) in
            traced_entry_points_for_component
                .iter()
                .zip(expected_traces_for_component.iter())
        {
            assert_eq!(actual_entry, expected_entry);
            assert_eq!(
                normalize_tracing_result(actual_result),
                normalize_tracing_result(expected_result)
            );
        }
    }

    #[test]
    #[ignore = "requires a RPC connection"]
    async fn test_add_entry_points_integration() {
        // Tests the RPC integration with the tracer. The DB writing is still mocked, however.
        let url = env::var("RPC_URL").expect("RPC_URL is not set");
        let rpc = EthereumRpcClient::new(&url).expect("RPC client is not configured");
        let tracer = EVMEntrypointService::new(&rpc);

        let block_hash =
            Bytes::from_str("0x354c90a0a98912aff15b044bdff6ce3d4ace63a6fc5ac006ce53c8737d425ab2")
                .unwrap();

        // Balancer v3 stable pool
        let component_id = "0x0000000000000000000000000000000000000001".to_string();

        let entry_point_ids = [
            "0xEdf63cce4bA70cbE74064b7687882E71ebB0e988:getRate()".to_string(),
            "0x8f4E8439b970363648421C692dd897Fb9c0Bd1D9:getRate()".to_string(),
        ];
        let (
            entry_points_with_tracing_params,
            expected_upserted_tracing_results,
            expected_inserted_entry_points,
            expected_inserted_tracing_params,
            expected_traces_for_component,
        ) = get_add_entry_point_test_data(
            block_hash.clone(),
            component_id.clone(),
            &entry_point_ids,
        );
        let entry_points_by_component =
            vec![(component_id.clone(), entry_points_with_tracing_params.clone())];

        let req_body = dto::AddEntryPointRequestBody {
            chain: Chain::Ethereum.into(),
            block_hash: Bytes::from_str(
                "0x354c90a0a98912aff15b044bdff6ce3d4ace63a6fc5ac006ce53c8737d425ab2",
            )
            .unwrap(),
            entry_points_with_tracing_data: entry_points_by_component.clone(),
        };

        let gw = mock_gateway_add_entry_points(
            expected_inserted_entry_points,
            expected_inserted_tracing_params,
            expected_upserted_tracing_results,
        );

        let req_handler = RpcHandler::new(
            gw,
            None,
            tracer,
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );
        let response = req_handler
            .add_entry_points(&req_body)
            .await
            .unwrap();

        // Sort to make test deterministic
        let mut traced_entry_points_response = response.traced_entry_points;
        let traced_entry_points_for_component = traced_entry_points_response
            .get_mut(&component_id)
            .unwrap();
        sort_tracing_results(traced_entry_points_for_component);

        for ((actual_entry, actual_result), (expected_entry, expected_result)) in
            traced_entry_points_for_component
                .iter()
                .zip(expected_traces_for_component.iter())
        {
            assert_eq!(actual_entry, expected_entry);
            assert_eq!(
                normalize_tracing_result(actual_result),
                normalize_tracing_result(expected_result)
            );
        }
    }

    #[test]
    async fn test_get_traced_entry_points() {
        // We attempt to fetch results for two components.
        // Only one component will be returned, due to a pagination size of 1.
        // This component has one entry point and two tracing results.
        // This test ensures that the cache is hit on the second request.

        // Component to be included in the response
        let component_id_a = "component_a".to_string();

        // Component to be excluded due to pagination
        let component_id_c = "component_b".to_string();

        // Entry points to be included in the response
        let entry_point_id_a = "entrypoint_a".to_string();
        let entry_point_a = EntryPoint {
            external_id: entry_point_id_a.clone(),
            target: Bytes::from("0x0000000000000000000000000000000000000001"),
            signature: "sig()".to_string(),
        };
        let tracing_params_a = TracingParams::RPCTracer(RPCTracerParams {
            caller: Some(Bytes::from("0x000000000000000000000000000000000000000a")),
            calldata: Bytes::from("0x000000000000000000000000000000000000000b"),
            state_overrides: None,
            prune_addresses: None,
        });
        let tracing_params_b = TracingParams::RPCTracer(RPCTracerParams {
            caller: Some(Bytes::from("0x000000000000000000000000000000000000000b")),
            calldata: Bytes::from("0x000000000000000000000000000000000000000c"),
            state_overrides: None,
            prune_addresses: None,
        });
        let entry_point_with_params_a = EntryPointWithTracingParams {
            entry_point: entry_point_a.clone(),
            params: tracing_params_a.clone(),
        };
        let entry_point_with_params_b = EntryPointWithTracingParams {
            entry_point: entry_point_a.clone(),
            params: tracing_params_b.clone(),
        };
        let trace_result_a = TracingResult {
            retriggers: HashSet::from([(
                Bytes::from("0x00000000000000000000000000000000000000aa"),
                AddressStorageLocation::new(
                    Bytes::from("0x0000000000000000000000000000000000000aaa"),
                    12,
                ),
            )]),
            accessed_slots: HashMap::from([(
                Bytes::from("0x0000000000000000000000000000000000aaaa"),
                HashSet::from([Bytes::from("0x0000000000000000000000000000000000aaaa")]),
            )]),
        };
        let trace_result_b = TracingResult {
            retriggers: HashSet::from([(
                Bytes::from("0x00000000000000000000000000000000000000bb"),
                AddressStorageLocation::new(
                    Bytes::from("0x0000000000000000000000000000000000000bbb"),
                    12,
                ),
            )]),
            accessed_slots: HashMap::from([(
                Bytes::from("0x0000000000000000000000000000000000bbbb"),
                HashSet::from([Bytes::from("0x0000000000000000000000000000000000bbbb")]),
            )]),
        };

        // Gateway responses
        // At this point, the component ids have already been paginated, so they are not
        // queried from the gateway unless they are on page 1
        let gateway_traced_entry_points = HashMap::from([(
            component_id_a.clone(),
            vec![
                (entry_point_with_params_a.clone(), trace_result_a.clone()),
                (entry_point_with_params_b.clone(), trace_result_b.clone()),
            ],
        )]);

        let mut gw = MockGateway::new();

        let mock_traced_entry_points_response =
            Ok(WithTotal { entity: gateway_traced_entry_points, total: Some(2) });
        gw.expect_get_traced_entry_points_by_component()
            .return_once(|_, _| Box::pin(async move { mock_traced_entry_points_response }));

        let req_handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        // Request for two protocol components
        let request = dto::TracedEntryPointRequestBody {
            chain: dto::Chain::Ethereum,
            protocol_system: "uniswap_v2".to_string(),
            component_ids: Some(vec![component_id_a.clone(), component_id_c.clone()]),
            pagination: dto::PaginationParams { page: 0, page_size: 1 },
        };

        // First request
        let mut traced_entry_points = req_handler
            .get_traced_entry_points(&request)
            .await
            .unwrap()
            .as_ref()
            .clone();

        let expected_rpc_result = HashMap::from([(
            component_id_a.clone(),
            vec![
                (
                    dto::EntryPointWithTracingParams::from(entry_point_with_params_a.clone()),
                    dto::TracingResult::from(trace_result_a.clone()),
                ),
                (
                    dto::EntryPointWithTracingParams::from(entry_point_with_params_b.clone()),
                    dto::TracingResult::from(trace_result_b.clone()),
                ),
            ],
        )]);

        // One protocol component returned
        assert_eq!(
            traced_entry_points
                .traced_entry_points
                .len(),
            1
        );
        // Sort to make test deterministic
        let traced_entry_points_for_component: &mut Vec<(
            dto::EntryPointWithTracingParams,
            dto::TracingResult,
        )> = traced_entry_points
            .traced_entry_points
            .get_mut(&component_id_a)
            .unwrap();

        traced_entry_points_for_component.sort_by(|(a, _), (b, _)| {
            a.entry_point
                .external_id
                .cmp(&b.entry_point.external_id)
                .then_with(|| match (a.params.clone(), b.params.clone()) {
                    (dto::TracingParams::RPCTracer(a), dto::TracingParams::RPCTracer(b)) => {
                        a.caller.cmp(&b.caller)
                    }
                })
        });

        assert_eq!(
            traced_entry_points_for_component,
            expected_rpc_result
                .get(&component_id_a)
                .unwrap(),
        );
        assert_eq!(traced_entry_points.pagination.total, 2);
        assert_eq!(
            traced_entry_points
                .pagination
                .total_pages(),
            2
        );

        // Second request (should hit cache and not increase gateway access count)
        let mut traced_entry_points_second_request = req_handler
            .get_traced_entry_points(&request)
            .await
            .unwrap()
            .as_ref()
            .clone();

        // One protocol component returned
        assert_eq!(
            traced_entry_points_second_request
                .traced_entry_points
                .len(),
            1
        );
        // Sort to make test deterministic
        let traced_entry_points_for_component_second_request: &mut Vec<(
            dto::EntryPointWithTracingParams,
            dto::TracingResult,
        )> = traced_entry_points_second_request
            .traced_entry_points
            .get_mut(&component_id_a)
            .unwrap();

        traced_entry_points_for_component_second_request.sort_by(|(a, _), (b, _)| {
            a.entry_point
                .external_id
                .cmp(&b.entry_point.external_id)
                .then_with(|| match (a.params.clone(), b.params.clone()) {
                    (dto::TracingParams::RPCTracer(a), dto::TracingParams::RPCTracer(b)) => {
                        a.caller.cmp(&b.caller)
                    }
                })
        });

        assert_eq!(
            traced_entry_points_for_component_second_request,
            expected_rpc_result
                .get(&component_id_a)
                .unwrap(),
        );
        assert_eq!(
            traced_entry_points_second_request
                .pagination
                .total,
            2
        );
        assert_eq!(
            traced_entry_points_second_request
                .pagination
                .total_pages(),
            2
        );
    }

    #[test]
    async fn test_get_traced_entry_points_pages_component_ids_once() {
        let mut gw = MockGateway::new();
        gw.expect_get_traced_entry_points_by_component()
            .withf(|filter, pagination| {
                filter.component_ids == Some(vec!["component_b".to_string()]) &&
                    pagination.is_none()
            })
            .return_once(|_, _| {
                Box::pin(async { Ok(WithTotal { entity: HashMap::new(), total: None }) })
            });
        let req_handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        let request = dto::TracedEntryPointRequestBody {
            chain: dto::Chain::Ethereum,
            protocol_system: "uniswap_v2".to_string(),
            component_ids: Some(vec![
                "component_a".to_string(),
                "component_b".to_string(),
                "component_c".to_string(),
            ]),
            pagination: dto::PaginationParams { page: 1, page_size: 1 },
        };

        req_handler
            .get_traced_entry_points(&request)
            .await
            .unwrap();
    }

    #[test]
    async fn test_get_traced_entry_points_total_is_number_of_component_ids() {
        let mut gw = MockGateway::new();
        gw.expect_get_traced_entry_points_by_component()
            .return_once(|_, _| {
                Box::pin(async { Ok(WithTotal { entity: HashMap::new(), total: Some(100) }) })
            });
        let req_handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        let request = dto::TracedEntryPointRequestBody {
            chain: dto::Chain::Ethereum,
            protocol_system: "uniswap_v2".to_string(),
            component_ids: Some(vec![
                "component_a".to_string(),
                "component_b".to_string(),
                "component_c".to_string(),
            ]),
            pagination: dto::PaginationParams { page: 1, page_size: 1 },
        };

        let response = req_handler
            .get_traced_entry_points(&request)
            .await
            .unwrap();

        assert_eq!(response.pagination.total, 3);
        assert_eq!(response.pagination.total_pages(), 3);
    }

    #[test]
    async fn test_get_traced_entry_points_without_component_ids_passes_pagination() {
        let mut gw = MockGateway::new();
        gw.expect_get_traced_entry_points_by_component()
            .withf(|filter, pagination| {
                filter.component_ids.is_none() && *pagination == Some(&PaginationParams::new(2, 5))
            })
            .return_once(|_, _| {
                Box::pin(async { Ok(WithTotal { entity: HashMap::new(), total: Some(11) }) })
            });
        let req_handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        let request = dto::TracedEntryPointRequestBody {
            chain: dto::Chain::Ethereum,
            protocol_system: "uniswap_v2".to_string(),
            component_ids: None,
            pagination: dto::PaginationParams { page: 2, page_size: 5 },
        };

        let response = req_handler
            .get_traced_entry_points(&request)
            .await
            .unwrap();

        assert_eq!(response.pagination.total, 11);
    }
    #[test]
    async fn test_msg() {
        // Define the contract address and endpoint
        let endpoint = "http://127.0.0.1:4242/v1/ethereum/contract_state";

        // Create the request body using the dto::StateRequestBody struct
        let request_body = dto::StateRequestBody {
            contract_ids: Some(vec![
                Bytes::from_str("b4eccE46b8D4e4abFd03C9B806276A6735C9c092").unwrap()
            ]),
            protocol_system: "uniswap_v2".to_string(),
            version: dto::VersionParam::default(),
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::default(),
        };

        // Serialize the request body to JSON
        let json_data = serde_json::to_string(&request_body).expect("Failed to serialize to JSON");

        // Print the curl command
        println!("curl -X POST -H \"Content-Type: application/json\" -d '{json_data}' {endpoint}");
    }

    #[tokio::test]
    async fn test_get_tokens() {
        let expected = vec![
            Token::new(&(USDC.parse().unwrap()), "USDC", 6, 0, &[], Chain::Ethereum, 100),
            Token::new(&(WETH.parse().unwrap()), "WETH", 18, 0, &[], Chain::Ethereum, 100),
        ];
        let mut gw = MockGateway::new();
        // No response cache on this endpoint: every request reaches the gateway,
        // which serves token queries from its own in-memory store.
        let mock_entity = expected.clone();
        gw.expect_get_tokens()
            .times(2)
            .returning(move |_, _, _, _, _| {
                let response = Ok(WithTotal { entity: mock_entity.clone(), total: Some(3) });
                Box::pin(async move { response })
            });
        let req_handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        // request for 2 tokens that are in the DB (WETH and USDC)
        let request = dto::TokensRequestBody {
            token_addresses: Some(vec![
                USDC.parse::<Bytes>().unwrap(),
                WETH.parse::<Bytes>().unwrap(),
            ]),
            min_quality: None,
            traded_n_days_ago: None,
            pagination: dto::PaginationParams { page: 0, page_size: 2 },
            chain: dto::Chain::Ethereum,
        };

        // First request

        let tokens = req_handler
            .get_tokens(&request)
            .await
            .unwrap();

        assert_eq!(tokens.tokens.len(), 2);
        assert_eq!(tokens.tokens[0].symbol, "USDC");
        assert_eq!(tokens.tokens[1].symbol, "WETH");
        assert_eq!(tokens.pagination.total, 3);
        assert_eq!(tokens.pagination.total_pages(), 2);

        // Second request goes to the gateway again

        let tokens = req_handler
            .get_tokens(&request)
            .await
            .unwrap();

        assert_eq!(tokens.tokens.len(), 2);
        assert_eq!(tokens.tokens[0].symbol, "USDC");
        assert_eq!(tokens.tokens[1].symbol, "WETH");
    }

    #[tokio::test]
    async fn test_disabled_cache_sends_every_request_to_the_gateway() {
        let mut gw = MockGateway::new();
        // The component cache is off: both identical requests reach the gateway.
        gw.expect_get_protocol_components()
            .times(2)
            .returning(|_, _, _, _, _| {
                Box::pin(async { Ok(WithTotal { entity: vec![], total: Some(0) }) })
            });
        let req_handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        )
        .with_disabled_caches(&[RpcCacheKind::ProtocolComponents]);

        let request = dto::ProtocolComponentsRequestBody {
            protocol_system: "uniswap_v2".to_string(),
            component_ids: None,
            tvl_gt: None,
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 0, page_size: 10 },
        };

        for _ in 0..2 {
            let components = req_handler
                .get_protocol_components(&request)
                .await
                .unwrap();
            assert!(components
                .protocol_components
                .is_empty());
        }
    }

    #[tokio::test]
    async fn test_get_protocol_state() {
        let mut gw = MockGateway::new();
        let expected = ProtocolComponentState::new(
            "state1",
            protocol_attributes([("reserve1", 1000), ("reserve2", 500)]),
            HashMap::new(),
        );
        let mock_response = Ok(WithTotal { entity: vec![expected.clone()], total: Some(1) });
        gw.expect_get_protocol_states()
            .return_once(|_, _, _, _, _, _| Box::pin(async move { mock_response }));

        let mut mock_buffer = MockPendingDeltas::new();
        let buf_expected = ProtocolComponentState::new(
            "state_buff",
            protocol_attributes([("reserve1", 100), ("reserve2", 200)]),
            HashMap::new(),
        );
        mock_buffer
            .expect_merge_native_states()
            .return_once({
                let buf_expected_clone = buf_expected.clone();
                move |_, db_states: &mut Vec<ProtocolComponentState>, _, _| {
                    db_states.push(buf_expected_clone);
                    Ok(())
                }
            });
        mock_buffer
            .expect_get_block_commit_status()
            .return_once(|_, _| Ok(Some(CommitStatus::Uncommitted)));

        let req_handler = RpcHandler::new(
            gw,
            Some(Arc::new(mock_buffer)),
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        let request = dto::ProtocolStateRequestBody {
            protocol_ids: Some(vec!["state1".to_owned(), "state_buff".to_owned()]),
            protocol_system: "uniswap_v2".to_string(),
            chain: dto::Chain::Ethereum,
            include_balances: true,
            version: dto::VersionParam { timestamp: Some(Utc::now().naive_utc()), block: None },
            pagination: dto::PaginationParams::default(),
        };
        let res = req_handler
            .get_protocol_state_inner(request)
            .await
            .unwrap();

        assert_eq!(res.states.len(), 2);
        assert_eq!(res.states[0], expected.into());
        assert_eq!(res.states[1], buf_expected.into());
        assert_eq!(res.pagination.total, 2);
    }

    fn protocol_attributes<'a>(
        data: impl IntoIterator<Item = (&'a str, i32)>,
    ) -> HashMap<String, Bytes> {
        data.into_iter()
            .map(|(s, v)| (s.to_owned(), Bytes::from(u32::try_from(v).unwrap()).lpad(32, 0)))
            .collect()
    }

    #[tokio::test]
    async fn test_get_protocol_components() {
        let mut gw = MockGateway::new();

        let unsorted_tokens =
            vec![Bytes::from_str("0x01").unwrap(), Bytes::from_str("0x00").unwrap()];

        let expected = ProtocolComponent::new(
            "comp1",
            "ambient",
            "pool",
            Chain::Ethereum,
            vec![Bytes::from_str("0x01").unwrap(), Bytes::from_str("0x00").unwrap()],
            vec![],
            HashMap::new(),
            ChangeType::Creation,
            "0x50449de1973d86f21bfafa7c72011854a7e33a226709dc3e2e4edcca34"
                .parse()
                .unwrap(),
            NaiveDateTime::default(),
        );

        let mut mock_res = expected.clone();
        mock_res
            .tokens
            .clone_from(&unsorted_tokens);
        let mock_response = Ok(WithTotal { entity: vec![mock_res], total: Some(1) });
        gw.expect_get_protocol_components()
            .return_once(|_, _, _, _, _| Box::pin(async move { mock_response }));

        let mut mock_buffer = MockPendingDeltas::new();
        let buf_expected = ProtocolComponent::new(
            "comp_buff",
            "ambient",
            "pool",
            Chain::Ethereum,
            vec![Bytes::from_str("0x01").unwrap(), Bytes::from_str("0x00").unwrap()],
            vec![],
            HashMap::new(),
            ChangeType::Creation,
            "0x50449de1973d86f21bfafa7c72011854a7e33a226709dc3e2e4edcca34"
                .parse()
                .unwrap(),
            NaiveDateTime::default(),
        );

        let mut mock_res = buf_expected.clone();
        mock_res.tokens = unsorted_tokens;
        mock_buffer
            .expect_get_new_components()
            .return_once(move |_, _, _| Ok(vec![mock_res]));

        let req_handler = RpcHandler::new(
            gw,
            Some(Arc::new(mock_buffer)),
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        let request = dto::ProtocolComponentsRequestBody {
            protocol_system: "ambient".to_string(),
            component_ids: None,
            tvl_gt: None,
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::new(0, 2),
        };

        let components = req_handler
            .get_protocol_components_inner(request)
            .await
            .unwrap();

        assert_eq!(components.protocol_components.len(), 2);
        assert_eq!(components.protocol_components[0], expected.into());
        assert_eq!(components.protocol_components[1], buf_expected.into());
        assert_eq!(components.pagination.total, 2);
        assert_eq!(components.pagination.page, 0);
        assert_eq!(components.pagination.page_size, 2);
    }

    #[tokio::test]
    async fn test_get_protocol_components_pagination() {
        let mut gw = MockGateway::new();
        let expected = ProtocolComponent::new(
            "comp1",
            "ambient",
            "pool",
            Chain::Ethereum,
            vec![],
            vec![],
            HashMap::new(),
            ChangeType::Creation,
            "0x50449de1973d86f21bfafa7c72011854a7e33a226709dc3e2e4edcca34"
                .parse()
                .unwrap(),
            NaiveDateTime::default(),
        );
        gw.expect_get_protocol_components()
            .returning({
                let mock_response: Result<(i64, Vec<ProtocolComponent>), StorageError> =
                    Ok((1, vec![expected.clone()]));
                move |_, _, _, _, _| {
                    let mock_response_clone = match &mock_response {
                        Ok((num, components)) => {
                            Ok(WithTotal { entity: components.clone(), total: Some(*num) })
                        }
                        Err(_) => Err(StorageError::Unexpected("Mock Error".to_string())),
                    };
                    Box::pin(async move { mock_response_clone })
                }
            });

        let mut mock_buffer = MockPendingDeltas::new();
        let buf_expected1 = ProtocolComponent::new(
            "comp_buff1",
            "ambient",
            "pool",
            Chain::Ethereum,
            vec![],
            vec![],
            HashMap::new(),
            ChangeType::Creation,
            "0x2b493d2596845046d3769c6a9c763a6f983efdbd4209c62be1d024d564aa4df7"
                .parse()
                .unwrap(),
            NaiveDateTime::default(),
        );
        let buf_expected2 = ProtocolComponent::new(
            "comp_buff2",
            "ambient",
            "pool",
            Chain::Ethereum,
            vec![],
            vec![],
            HashMap::new(),
            ChangeType::Creation,
            "0x2b493d2596845046d3769c6a9c763a6f983efdbd4209c62be1d024d564aa4df7"
                .parse()
                .unwrap(),
            NaiveDateTime::default(),
        );

        mock_buffer
            .expect_get_new_components()
            .returning({
                let buf_expected1_clone = buf_expected1.clone();
                let buf_expected2_clone = buf_expected2.clone();
                move |_, _, _| Ok(vec![buf_expected1_clone.clone(), buf_expected2_clone.clone()])
            });

        let req_handler = RpcHandler::new(
            gw,
            Some(Arc::new(mock_buffer)),
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        );

        let request = dto::ProtocolComponentsRequestBody {
            protocol_system: "ambient".to_string(),
            component_ids: None,
            tvl_gt: None,
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::new(0, 2),
        };

        let response1 = req_handler
            .get_protocol_components_inner(request)
            .await
            .unwrap();

        assert_eq!(response1.protocol_components.len(), 2);
        assert_eq!(response1.protocol_components[0], expected.into());
        assert_eq!(response1.protocol_components[1], buf_expected1.into());
        assert_eq!(response1.pagination.total, 3);

        let request = dto::ProtocolComponentsRequestBody {
            protocol_system: "ambient".to_string(),
            component_ids: None,
            tvl_gt: None,
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::new(1, 2),
        };

        let response2 = req_handler
            .get_protocol_components_inner(request)
            .await
            .unwrap();

        assert_eq!(response2.protocol_components.len(), 1);
        assert_eq!(response2.protocol_components[0], buf_expected2.into());
        assert_eq!(response2.pagination.total, 3);
    }

    fn plans_config_with_restrictions() -> PlansConfig {
        use std::collections::HashSet;

        use crate::services::middleware::{NumericRestriction, Operator, PlanRestrictions};

        let restrictions = PlanRestrictions {
            allowed_protocol_systems: Some(HashSet::from([
                "ambient".to_string(),
                "uniswap_v3".to_string(),
            ])),
            component_tvl: Some(NumericRestriction { op: Operator::Gte, value: 1000.0 }),
            token_quality: Some(NumericRestriction { op: Operator::Gte, value: 50.0 }),
            traded_n_days_ago: Some(NumericRestriction { op: Operator::Lte, value: 30.0 }),
            ..Default::default()
        };
        let mut plans = std::collections::HashMap::new();
        plans.insert("restricted".to_string(), restrictions);
        serde_yaml::from_str(
            &serde_yaml::to_string(&std::collections::HashMap::from([("plans", plans)])).unwrap(),
        )
        .unwrap()
    }

    #[rstest]
    #[case::no_plan_header_passes(None, None, true)]
    #[case::plan_rejects_missing_tvl(Some("restricted"), None, false)]
    #[case::plan_rejects_below_threshold(Some("restricted"), Some(500.0), false)]
    #[case::plan_accepts_above_threshold(Some("restricted"), Some(1500.0), true)]
    #[case::unknown_plan_unrestricted(Some("nonexistent"), Some(5000.0), true)]
    #[actix_web::test]
    async fn test_protocol_components_plan_restrictions(
        #[case] plan_header: Option<&str>,
        #[case] tvl_gt: Option<f64>,
        #[case] should_pass: bool,
    ) {
        let mut gw = MockGateway::new();
        if should_pass {
            let mock_response = Ok(WithTotal { entity: vec![], total: Some(0) });
            gw.expect_get_protocol_components()
                .return_once(|_, _, _, _, _| Box::pin(async move { mock_response }));
        }
        let handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            plans_config_with_restrictions(),
            vec![],
            vec![],
            Arc::default(),
        );

        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(handler))
                .route(
                    "/v1/protocol_components",
                    web::post().to(protocol_components::<MockGateway, MockEntryPointTracer>),
                ),
        )
        .await;

        let request_body = dto::ProtocolComponentsRequestBody {
            protocol_system: "ambient".to_string(),
            component_ids: None,
            tvl_gt,
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams::new(0, 10),
        };

        let mut req_builder = test::TestRequest::post()
            .uri("/v1/protocol_components")
            .set_json(&request_body);
        if let Some(plan) = plan_header {
            req_builder = req_builder.insert_header(("X-User-Plan", plan));
        }
        let resp = test::call_service(&app, req_builder.to_request()).await;

        if should_pass {
            assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
        } else {
            assert_eq!(resp.status(), actix_web::http::StatusCode::BAD_REQUEST);
        }
    }

    #[rstest]
    #[case::no_plan_header_passes(None, None, None, true)]
    #[case::plan_rejects_missing_quality(Some("restricted"), None, None, false)]
    #[case::plan_rejects_below_quality(Some("restricted"), Some(30), None, false)]
    #[case::plan_accepts_above_quality(Some("restricted"), Some(75), Some(15), true)]
    #[case::plan_skips_with_addresses(Some("restricted"), None, None, true)]
    #[actix_web::test]
    async fn test_tokens_plan_restrictions(
        #[case] plan_header: Option<&str>,
        #[case] request_quality: Option<i32>,
        #[case] traded_n_days_ago: Option<u64>,
        #[case] should_pass: bool,
    ) {
        let use_addresses = plan_header == Some("restricted") &&
            request_quality.is_none() &&
            traded_n_days_ago.is_none() &&
            should_pass;

        let mut gw = MockGateway::new();
        if should_pass {
            let mock_response = Ok(WithTotal { entity: vec![], total: Some(0) });
            gw.expect_get_tokens()
                .return_once(|_, _, _, _, _| Box::pin(async move { mock_response }));
        }
        let handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            plans_config_with_restrictions(),
            vec![],
            vec![],
            Arc::default(),
        );

        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(handler))
                .route("/v1/tokens", web::post().to(tokens::<MockGateway, MockEntryPointTracer>)),
        )
        .await;

        let token_addresses =
            if use_addresses { Some(vec![Bytes::from_str("0x01").unwrap()]) } else { None };

        let request_body = dto::TokensRequestBody {
            chain: dto::Chain::Ethereum,
            token_addresses,
            min_quality: request_quality,
            traded_n_days_ago,
            pagination: dto::PaginationParams::new(0, 10),
        };

        let mut req_builder = test::TestRequest::post()
            .uri("/v1/tokens")
            .set_json(&request_body);
        if let Some(plan) = plan_header {
            req_builder = req_builder.insert_header(("X-User-Plan", plan));
        }
        let resp = test::call_service(&app, req_builder.to_request()).await;

        if should_pass {
            assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
        } else {
            assert_eq!(resp.status(), actix_web::http::StatusCode::BAD_REQUEST);
        }
    }

    #[actix_web::test]
    async fn test_x_user_plan_header_routes_to_correct_plan() {
        let yaml = r#"
plans:
  free:
    component_tvl:
      op: gte
      value: 10000.0
  pro:
    component_tvl:
      op: gte
      value: 100.0
"#;
        let config: PlansConfig = serde_yaml::from_str(yaml).unwrap();

        let gw_free = MockGateway::new();
        let handler_free = RpcHandler::new(
            gw_free,
            None,
            MockEntryPointTracer::new(),
            config,
            vec![],
            vec![],
            Arc::default(),
        );

        let restrictions = handler_free
            .resolve_plan_restrictions(
                &test::TestRequest::default()
                    .insert_header(("X-User-Plan", "free"))
                    .to_http_request(),
            )
            .unwrap();
        assert_eq!(
            restrictions
                .component_tvl
                .as_ref()
                .unwrap()
                .value,
            10000.0
        );

        let restrictions = handler_free
            .resolve_plan_restrictions(
                &test::TestRequest::default()
                    .insert_header(("X-User-Plan", "pro"))
                    .to_http_request(),
            )
            .unwrap();
        assert_eq!(
            restrictions
                .component_tvl
                .as_ref()
                .unwrap()
                .value,
            100.0
        );

        let no_plan =
            handler_free.resolve_plan_restrictions(&test::TestRequest::default().to_http_request());
        assert!(no_plan.is_none());
    }

    #[rstest]
    #[case::with_dci(vec!["vm:curve".to_string()])]
    #[case::no_dci(vec![])]
    #[tokio::test]
    async fn test_get_protocol_systems_dci(#[case] dci_protocols: Vec<String>) {
        let gw = MockGateway::new();
        let protocol_systems = vec!["uniswap_v2".to_string(), "vm:curve".to_string()];

        let req_handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            dci_protocols.clone(),
            protocol_systems,
            Arc::default(),
        );

        let request = dto::ProtocolSystemsRequestBody {
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 0, page_size: 100 },
        };
        let response = req_handler
            .get_protocol_systems(&request, None)
            .await
            .unwrap();

        assert_eq!(response.protocol_systems, vec!["uniswap_v2", "vm:curve"]);
        assert_eq!(response.dci_protocols, dci_protocols);
    }

    #[tokio::test]
    async fn test_get_protocol_systems_filters_by_allowed() {
        let gw = MockGateway::new();
        let protocol_systems = vec![
            "ambient".to_string(),
            "sushiswap".to_string(),
            "uniswap_v2".to_string(),
            "uniswap_v3".to_string(),
        ];

        let handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            protocol_systems,
            Arc::default(),
        );

        let allowed: HashSet<String> =
            HashSet::from(["uniswap_v2".to_string(), "uniswap_v3".to_string()]);
        let request = dto::ProtocolSystemsRequestBody {
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 0, page_size: 100 },
        };
        let response = handler
            .get_protocol_systems(&request, Some(&allowed))
            .await
            .unwrap();

        assert_eq!(response.protocol_systems, vec!["uniswap_v2", "uniswap_v3"]);
        assert_eq!(response.pagination.total, 2);
    }

    #[tokio::test]
    async fn test_get_protocol_systems_allowed_pagination() {
        let gw = MockGateway::new();
        let protocol_systems = vec![
            "ambient".to_string(),
            "sushiswap".to_string(),
            "uniswap_v2".to_string(),
            "uniswap_v3".to_string(),
            "uniswap_v4".to_string(),
        ];

        let handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            protocol_systems,
            Arc::default(),
        );

        let allowed: HashSet<String> = HashSet::from([
            "uniswap_v2".to_string(),
            "uniswap_v3".to_string(),
            "uniswap_v4".to_string(),
        ]);

        // Page 0, size 2 — should get first 2 of the 3 allowed
        let request = dto::ProtocolSystemsRequestBody {
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 0, page_size: 2 },
        };
        let response = handler
            .get_protocol_systems(&request, Some(&allowed))
            .await
            .unwrap();

        assert_eq!(response.protocol_systems.len(), 2);
        assert_eq!(response.pagination.total, 3);

        // Page 1, size 2 — should get the remaining 1
        let request = dto::ProtocolSystemsRequestBody {
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 1, page_size: 2 },
        };
        let response = handler
            .get_protocol_systems(&request, Some(&allowed))
            .await
            .unwrap();

        assert_eq!(response.protocol_systems.len(), 1);
        assert_eq!(response.pagination.total, 3);
    }

    #[tokio::test]
    async fn test_get_protocol_systems_no_allowed_returns_all() {
        let gw = MockGateway::new();
        let protocol_systems =
            vec!["ambient".to_string(), "uniswap_v2".to_string(), "uniswap_v3".to_string()];

        let handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            protocol_systems,
            Arc::default(),
        );

        let request = dto::ProtocolSystemsRequestBody {
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 0, page_size: 100 },
        };
        let response = handler
            .get_protocol_systems(&request, None)
            .await
            .unwrap();

        assert_eq!(response.protocol_systems, vec!["ambient", "uniswap_v2", "uniswap_v3"]);
        assert_eq!(response.pagination.total, 3);
    }

    #[actix_web::test]
    async fn test_protocol_systems_endpoint_with_plan_restriction() {
        let gw = MockGateway::new();
        let active_systems =
            vec!["ambient".to_string(), "sushiswap".to_string(), "uniswap_v3".to_string()];

        let handler = RpcHandler::new(
            gw,
            None,
            MockEntryPointTracer::new(),
            plans_config_with_restrictions(),
            vec![],
            active_systems,
            Arc::default(),
        );

        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(handler))
                .route(
                    "/v1/protocol_systems",
                    web::post().to(super::protocol_systems::<MockGateway, MockEntryPointTracer>),
                ),
        )
        .await;

        let request_body = dto::ProtocolSystemsRequestBody {
            chain: dto::Chain::Ethereum,
            pagination: dto::PaginationParams { page: 0, page_size: 100 },
        };

        // With plan: should only return ambient and uniswap_v3 (allowed)
        let resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/v1/protocol_systems")
                .insert_header(("X-User-Plan", "restricted"))
                .set_json(&request_body)
                .to_request(),
        )
        .await;

        assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
        let body: dto::ProtocolSystemsRequestResponse = test::read_body_json(resp).await;
        assert_eq!(body.protocol_systems, vec!["ambient", "uniswap_v3"]);
        assert_eq!(body.pagination.total, 2);

        // Without plan: should return all
        let resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/v1/protocol_systems")
                .set_json(&request_body)
                .to_request(),
        )
        .await;

        assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
        let body: dto::ProtocolSystemsRequestResponse = test::read_body_json(resp).await;
        assert_eq!(body.protocol_systems, vec!["ambient", "sushiswap", "uniswap_v3"]);
        assert_eq!(body.pagination.total, 3);
    }

    fn plans_config_restricted_history() -> PlansConfig {
        let yaml = r#"
plans:
  no_history:
    max_version_age_minutes: 5
"#;
        serde_yaml::from_str(yaml).unwrap()
    }

    #[rstest]
    #[case::recent_passes(TimeDelta::minutes(0), true)]
    #[case::old_rejects(TimeDelta::minutes(10), false)]
    #[actix_web::test]
    async fn test_contract_state_historical_restriction(
        #[case] age: TimeDelta,
        #[case] should_pass: bool,
    ) {
        let mut gw = MockGateway::new();
        if should_pass {
            let mock_response = Ok(WithTotal { entity: vec![], total: Some(0) });
            gw.expect_get_contracts()
                .return_once(|_, _, _, _, _| Box::pin(async move { mock_response }));
        }

        let mut mock_buffer = MockPendingDeltas::new();
        mock_buffer
            .expect_get_block_commit_status()
            .returning(move |_, _| Ok(Some(CommitStatus::Uncommitted)));
        if should_pass {
            mock_buffer
                .expect_update_vm_states()
                .return_once(|_, _, _, _| Ok(()));
        }

        let handler = RpcHandler::new(
            gw,
            Some(Arc::new(mock_buffer)),
            MockEntryPointTracer::new(),
            plans_config_restricted_history(),
            vec![],
            vec![],
            Arc::default(),
        );

        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(handler))
                .route(
                    "/v1/contract_state",
                    web::post().to(contract_state::<MockGateway, MockEntryPointTracer>),
                ),
        )
        .await;

        let ts = Utc::now().naive_utc() - age;
        let request_body = dto::StateRequestBody::new(
            None,
            "test_system".to_string(),
            dto::VersionParam { timestamp: Some(ts), block: None },
            dto::Chain::Ethereum,
            dto::PaginationParams::new(0, 10),
        );

        let resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/v1/contract_state")
                .insert_header(("X-User-Plan", "no_history"))
                .set_json(&request_body)
                .to_request(),
        )
        .await;

        if should_pass {
            assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
        } else {
            assert_eq!(resp.status(), actix_web::http::StatusCode::BAD_REQUEST);
        }
    }

    #[rstest]
    #[case::recent_passes(TimeDelta::minutes(0), true)]
    #[case::old_rejects(TimeDelta::minutes(10), false)]
    #[actix_web::test]
    async fn test_protocol_state_historical_restriction(
        #[case] age: TimeDelta,
        #[case] should_pass: bool,
    ) {
        let mut gw = MockGateway::new();
        if should_pass {
            let mock_response = Ok(WithTotal { entity: vec![], total: Some(0) });
            gw.expect_get_protocol_states()
                .return_once(|_, _, _, _, _, _| Box::pin(async move { mock_response }));
        }

        let mut mock_buffer = MockPendingDeltas::new();
        mock_buffer
            .expect_get_block_commit_status()
            .returning(move |_, _| Ok(Some(CommitStatus::Uncommitted)));
        if should_pass {
            mock_buffer
                .expect_merge_native_states()
                .return_once(|_, _, _, _| Ok(()));
        }

        let handler = RpcHandler::new(
            gw,
            Some(Arc::new(mock_buffer)),
            MockEntryPointTracer::new(),
            plans_config_restricted_history(),
            vec![],
            vec![],
            Arc::default(),
        );

        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(handler))
                .route(
                    "/v1/protocol_state",
                    web::post().to(protocol_state::<MockGateway, MockEntryPointTracer>),
                ),
        )
        .await;

        let ts = Utc::now().naive_utc() - age;
        let request_body = serde_json::json!({
            "protocol_ids": ["comp1"],
            "protocol_system": "test_system",
            "include_balances": true,
            "version": { "timestamp": ts.format("%Y-%m-%dT%H:%M:%S").to_string() },
            "chain": "ethereum",
            "pagination": { "page": 0, "page_size": 10 }
        });

        let resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/v1/protocol_state")
                .insert_header(("X-User-Plan", "no_history"))
                .set_json(&request_body)
                .to_request(),
        )
        .await;

        if should_pass {
            assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
        } else {
            assert_eq!(resp.status(), actix_web::http::StatusCode::BAD_REQUEST);
        }
    }
}

#[cfg(test)]
mod health_tests {
    use std::collections::HashMap;

    use actix_web::{test, App};
    use tokio::{sync::watch, time::Instant};
    use tycho_common::traits::MockEntryPointTracer;
    use tycho_storage::postgres::cache::CommittedBlock;

    use super::*;
    use crate::{
        extractor::writer_status::Role,
        services::{
            deltas_buffer::PendingDeltas,
            state::window::{new_windows, DiscardSink, WindowConfig},
        },
        testing::{self, MockGateway},
    };

    fn writer_status(role: Role, last_confirmed_ago: std::time::Duration) -> WriterStatus {
        let confirmed_at = Instant::now()
            .checked_sub(last_confirmed_ago)
            .expect("the clock should be past the duration");
        let (_, role) = watch::channel(role);
        let (_, heights) = watch::channel(HashMap::new());
        let (_, confirmed_at) = watch::channel(confirmed_at);
        WriterStatus::new(role, heights, confirmed_at)
    }

    async fn health_status(writer_status: Option<WriterStatus>) -> StatusCode {
        let handler = RpcHandler::new(
            MockGateway::new(),
            None,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        )
        .with_writer_status(writer_status);
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(handler))
                .route("/health", web::get().to(health::<MockGateway, MockEntryPointTracer>)),
        )
        .await;
        let req = test::TestRequest::get()
            .uri("/health")
            .to_request();
        test::call_service(&app, req)
            .await
            .status()
    }

    #[actix_web::test]
    async fn test_health_fails_when_the_leader_stopped_confirming_its_lock() {
        let stale = writer_status(Role::Leader, LEAD_CONFIRMATION_LIMIT * 2);

        assert_eq!(health_status(Some(stale)).await, StatusCode::SERVICE_UNAVAILABLE);
    }

    /// A follower whose leader committed block 100 of `uniswap_v2` a minute ago, so the follower
    /// streams `uniswap_v2`.
    fn follower_streaming_uniswap_v2() -> WriterStatus {
        let committed = HashMap::from([(
            "uniswap_v2".to_string(),
            CommittedBlock {
                number: 100,
                ts: chrono::Utc::now().naive_utc() - chrono::Duration::minutes(1),
            },
        )]);
        let (_, role) = watch::channel(Role::Follower);
        let (_, committed) = watch::channel(committed);
        let (_, confirmed_at) = watch::channel(Instant::now());
        WriterStatus::new(role, committed, confirmed_at)
    }

    /// Windows for `uniswap_v2` whose newest block, block 120, the chain produced `age` ago.
    fn deltas_with_newest_block_of_age(
        age: chrono::Duration,
    ) -> Arc<dyn PendingDeltasBuffer + Send + Sync> {
        let windows = new_windows(["uniswap_v2"], WindowConfig::default());
        let mut block = testing::aggregated_changes("uniswap_v2", 120, 0, None);
        block.block.ts = chrono::Utc::now().naive_utc() - age;
        windows["uniswap_v2"]
            .lock()
            .expect("the window lock is not poisoned")
            .insert(&Arc::new(block))
            .expect("an empty window takes any block");
        Arc::new(PendingDeltas::from_windows(windows, Arc::new(DiscardSink)))
    }

    fn fresh_deltas() -> Arc<dyn PendingDeltasBuffer + Send + Sync> {
        deltas_with_newest_block_of_age(chrono::Duration::seconds(5))
    }

    fn stale_deltas() -> Arc<dyn PendingDeltasBuffer + Send + Sync> {
        deltas_with_newest_block_of_age(chrono::Duration::minutes(5))
    }

    async fn ready_response(
        writer_status: Option<WriterStatus>,
        pending_deltas: Option<Arc<dyn PendingDeltasBuffer + Send + Sync>>,
    ) -> (StatusCode, String) {
        ready_response_with_tolerance(writer_status, pending_deltas, DEFAULT_READY_HEAD_TOLERANCE)
            .await
    }

    async fn ready_response_with_tolerance(
        writer_status: Option<WriterStatus>,
        pending_deltas: Option<Arc<dyn PendingDeltasBuffer + Send + Sync>>,
        tolerance: chrono::Duration,
    ) -> (StatusCode, String) {
        let handler = RpcHandler::new(
            MockGateway::new(),
            pending_deltas,
            MockEntryPointTracer::new(),
            PlansConfig::default(),
            vec![],
            vec![],
            Arc::default(),
        )
        .with_writer_status(writer_status)
        .with_ready_head_tolerance(tolerance);
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(handler))
                .route("/ready", web::get().to(ready::<MockGateway, MockEntryPointTracer>)),
        )
        .await;
        let req = test::TestRequest::get()
            .uri("/ready")
            .to_request();
        let response = test::call_service(&app, req).await;
        let status = response.status();
        let body = test::read_body(response).await;
        (status, String::from_utf8(body.to_vec()).expect("the body is UTF-8"))
    }

    #[actix_web::test]
    async fn test_ready_fails_while_a_followers_newest_block_is_older_than_the_tolerance() {
        let (status, body) =
            ready_response(Some(follower_streaming_uniswap_v2()), Some(stale_deltas())).await;

        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("uniswap_v2 at block 120, 300s old"), "unexpected body: {body}");
    }

    #[actix_web::test]
    async fn test_ready_passes_once_a_followers_newest_block_is_within_the_tolerance() {
        let (status, _) =
            ready_response(Some(follower_streaming_uniswap_v2()), Some(fresh_deltas())).await;

        assert_eq!(status, StatusCode::OK);
    }

    #[actix_web::test]
    async fn test_ready_uses_the_configured_tolerance() {
        let (status, _) = ready_response_with_tolerance(
            Some(follower_streaming_uniswap_v2()),
            Some(stale_deltas()),
            chrono::Duration::minutes(10),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
    }

    #[actix_web::test]
    async fn test_ready_fails_when_the_health_check_fails() {
        let stale = writer_status(Role::Leader, LEAD_CONFIRMATION_LIMIT * 2);

        let (status, _) = ready_response(Some(stale), Some(stale_deltas())).await;

        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[actix_web::test]
    async fn test_ready_passes_for_a_leader_and_without_writer_status_or_windows() {
        let leader = writer_status(Role::Leader, std::time::Duration::from_secs(1));

        assert_eq!(
            ready_response(Some(leader), Some(stale_deltas()))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            ready_response(None, Some(stale_deltas()))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            ready_response(Some(follower_streaming_uniswap_v2()), None)
                .await
                .0,
            StatusCode::OK
        );
    }

    #[actix_web::test]
    async fn test_health_passes_for_a_confirming_leader_a_follower_and_no_status() {
        let confirming = writer_status(Role::Leader, std::time::Duration::from_secs(1));
        let follower = writer_status(Role::Follower, LEAD_CONFIRMATION_LIMIT * 2);

        assert_eq!(health_status(Some(confirming)).await, StatusCode::OK);
        assert_eq!(health_status(Some(follower)).await, StatusCode::OK);
        assert_eq!(health_status(None).await, StatusCode::OK);
    }
}
