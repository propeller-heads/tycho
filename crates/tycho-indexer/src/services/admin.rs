//! Admin endpoints that pause, unpause and list paused components on this indexer's chain.
//!
//! The endpoints only write the pause table. Each process's pause refresher re-reads the table, so
//! a change reaches every process within one refresh interval.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Display,
};

use actix_web::{http::StatusCode, web, HttpRequest, HttpResponse, ResponseError};
use thiserror::Error;
use tracing::{error, info};
use tycho_common::{
    dto,
    models::{
        protocol::{ComponentPause, PauseRecord, UnpauseRecord},
        Chain, ComponentId, ProtocolSystem,
    },
    storage::{ComponentPauseGateway, ProtocolGateway, StorageError},
};

use crate::services::access_control::AccessControl;

/// Why an admin request failed. Each variant maps to the HTTP status the caller receives.
#[derive(Error, Debug)]
pub enum AdminError {
    /// The request listed no component ids: 400.
    #[error("component_ids must not be empty")]
    EmptyComponentIds,

    /// The protocol system is not one this indexer runs: 404.
    #[error("Unknown protocol system: {0}")]
    UnknownProtocolSystem(String),

    /// Components are indexed or paused under another protocol system: 409. A pause of an
    /// indexed id would never apply, and a pause or unpause of a paused id would disagree with
    /// its open pause about the system. Lists each id with the other system.
    #[error("Components are indexed or paused under another protocol system: {}", list_conflicts(.0))]
    ProtocolSystemConflict(Vec<(ComponentId, ProtocolSystem)>),

    /// Reading or writing storage failed and nothing was changed: 500.
    #[error("Storage error: {0}")]
    Storage(#[from] StorageError),
}

impl ResponseError for AdminError {
    fn status_code(&self) -> StatusCode {
        match self {
            AdminError::EmptyComponentIds => StatusCode::BAD_REQUEST,
            AdminError::UnknownProtocolSystem(_) => StatusCode::NOT_FOUND,
            AdminError::ProtocolSystemConflict(_) => StatusCode::CONFLICT,
            AdminError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

fn list_conflicts(conflicts: &[(ComponentId, ProtocolSystem)]) -> String {
    conflicts
        .iter()
        .map(|(id, system)| format!("{id} ({system})"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Answers the admin pause endpoints for one chain.
pub struct AdminHandler<G> {
    gateway: G,
    chain: Chain,
    protocol_systems: HashSet<ProtocolSystem>,
}

impl<G> AdminHandler<G>
where
    G: ProtocolGateway + ComponentPauseGateway,
{
    /// Creates a handler for `chain` that accepts requests for `protocol_systems`, the systems
    /// this indexer runs.
    pub fn new(gateway: G, chain: Chain, protocol_systems: Vec<ProtocolSystem>) -> Self {
        Self { gateway, chain, protocol_systems: protocol_systems.into_iter().collect() }
    }

    /// Pauses the requested components, including ids that are not indexed yet.
    ///
    /// The protocol system check reads storage before the write, so it is best-effort: when two
    /// requests pause one id under different systems at the same time, both can pass it, and the
    /// later one reports the id as already paused.
    async fn pause(
        &self,
        request: &dto::PauseComponentsRequestBody,
    ) -> Result<dto::PauseComponentsRequestResponse, AdminError> {
        let ids = non_empty_unique_ids(&request.component_ids)?;
        let system = &request.protocol_system;
        self.ensure_known_system(system)?;
        let indexed_under = self
            .gateway
            .get_component_protocol_systems(&self.chain, &ids)
            .await?;
        let open_pauses = self
            .gateway
            .get_component_pauses(&self.chain)
            .await?;
        ensure_no_other_system(system, &ids, &indexed_under, &open_pauses)?;

        let pauses: Vec<PauseRecord> = ids
            .iter()
            .map(|id| PauseRecord {
                component_id: (*id).to_owned(),
                reason: request.reason.clone(),
                actor: request.actor.clone(),
                evidence_url: request.evidence_url.clone(),
            })
            .collect();
        let paused: HashSet<ComponentId> = self
            .gateway
            .pause_components(&self.chain, system, &pauses)
            .await?
            .into_iter()
            .collect();

        let not_indexed = ids
            .iter()
            .filter(|id| !indexed_under.contains_key(**id))
            .map(|id| (*id).to_owned())
            .collect();
        let (paused, already_paused) = partition_by_membership(&ids, &paused);
        Ok(dto::PauseComponentsRequestResponse { paused, already_paused, not_indexed })
    }

    /// Unpauses the requested components that are paused under the protocol system.
    ///
    /// An id paused under another system fails the request, because unpausing under the
    /// requested system would leave that pause in effect. This check is best-effort in the same
    /// way as the one in `pause`.
    async fn unpause(
        &self,
        request: &dto::UnpauseComponentsRequestBody,
    ) -> Result<dto::UnpauseComponentsRequestResponse, AdminError> {
        let ids = non_empty_unique_ids(&request.component_ids)?;
        let system = &request.protocol_system;
        self.ensure_known_system(system)?;
        let open_pauses = self
            .gateway
            .get_component_pauses(&self.chain)
            .await?;
        ensure_no_other_system(system, &ids, &HashMap::new(), &open_pauses)?;

        let record = UnpauseRecord { reason: request.reason.clone(), actor: request.actor.clone() };
        let unpaused: HashSet<ComponentId> = self
            .gateway
            .unpause_components(&self.chain, system, &ids, &record)
            .await?
            .into_iter()
            .collect();

        let (unpaused, not_paused) = partition_by_membership(&ids, &unpaused);
        Ok(dto::UnpauseComponentsRequestResponse { unpaused, not_paused })
    }

    /// Lists the pauses in effect, only of `params.protocol_system` when it is set.
    async fn list_pauses(
        &self,
        params: &dto::ComponentPausesParams,
    ) -> Result<dto::ComponentPausesRequestResponse, AdminError> {
        if let Some(system) = &params.protocol_system {
            self.ensure_known_system(system)?;
        }
        let pauses = self
            .gateway
            .get_component_pauses(&self.chain)
            .await?
            .into_iter()
            .filter(|pause| {
                params
                    .protocol_system
                    .as_ref()
                    .is_none_or(|system| &pause.protocol_system == system)
            })
            .map(dto::ComponentPause::from)
            .collect();
        Ok(dto::ComponentPausesRequestResponse { pauses })
    }

    fn ensure_known_system(&self, system: &str) -> Result<(), AdminError> {
        if self.protocol_systems.contains(system) {
            Ok(())
        } else {
            Err(AdminError::UnknownProtocolSystem(system.to_owned()))
        }
    }
}

/// Fails with `ProtocolSystemConflict` if any of `ids` is indexed, or has an open pause, under a
/// protocol system other than `system`. `indexed_under` maps indexed ids to their system.
fn ensure_no_other_system(
    system: &str,
    ids: &[&str],
    indexed_under: &HashMap<ComponentId, ProtocolSystem>,
    open_pauses: &[ComponentPause],
) -> Result<(), AdminError> {
    let requested: HashSet<&str> = ids.iter().copied().collect();
    let paused_under = open_pauses
        .iter()
        .map(|pause| (&pause.record.component_id, &pause.protocol_system));
    let conflicts: BTreeSet<(ComponentId, ProtocolSystem)> = indexed_under
        .iter()
        .chain(paused_under)
        .filter(|(id, other)| requested.contains(id.as_str()) && other.as_str() != system)
        .map(|(id, other)| (id.clone(), other.clone()))
        .collect();
    if conflicts.is_empty() {
        Ok(())
    } else {
        Err(AdminError::ProtocolSystemConflict(conflicts.into_iter().collect()))
    }
}

/// The requested ids without repeats, in request order. Returns `EmptyComponentIds` if `ids` is
/// empty.
fn non_empty_unique_ids(ids: &[ComponentId]) -> Result<Vec<&str>, AdminError> {
    if ids.is_empty() {
        return Err(AdminError::EmptyComponentIds);
    }
    let mut seen = HashSet::new();
    Ok(ids
        .iter()
        .map(String::as_str)
        .filter(|id| seen.insert(*id))
        .collect())
}

/// Splits `ids`, keeping their order, into those in `set` and the rest.
fn partition_by_membership(
    ids: &[&str],
    set: &HashSet<ComponentId>,
) -> (Vec<ComponentId>, Vec<ComponentId>) {
    ids.iter()
        .map(|id| (*id).to_owned())
        .partition(|id| set.contains(id))
}

/// Logs a request whose body or query string does not parse, then answers it with the
/// extractor's 400.
fn log_rejected<E>(error: E, request: &HttpRequest) -> actix_web::Error
where
    E: Display + Into<actix_web::Error>,
{
    info!(path = request.path(), %error, "Admin request rejected");
    error.into()
}

/// Registers the admin endpoints under `/{prefix}/admin`. Each request needs `api_key`, and
/// `handler` answers it.
pub fn configure<G>(
    cfg: &mut web::ServiceConfig,
    prefix: &str,
    api_key: &str,
    handler: web::Data<AdminHandler<G>>,
) where
    G: ProtocolGateway + ComponentPauseGateway + Send + Sync + 'static,
{
    cfg.service(
        web::scope(&format!("/{prefix}/admin"))
            .app_data(handler)
            .app_data(web::JsonConfig::default().error_handler(log_rejected))
            .app_data(web::QueryConfig::default().error_handler(log_rejected))
            .wrap(AccessControl::new(api_key))
            .route("/pause", web::post().to(pause::<G>))
            .route("/unpause", web::post().to(unpause::<G>))
            .route("/paused", web::get().to(list_pauses::<G>)),
    );
}

async fn pause<G>(
    body: web::Json<dto::PauseComponentsRequestBody>,
    handler: web::Data<AdminHandler<G>>,
) -> Result<HttpResponse, AdminError>
where
    G: ProtocolGateway + ComponentPauseGateway,
{
    let result = handler.pause(&body).await;
    let (system, requested, actor) = (&body.protocol_system, body.component_ids.len(), &body.actor);
    match &result {
        Ok(response) => info!(
            system,
            requested,
            ?actor,
            paused = response.paused.len(),
            already_paused = response.already_paused.len(),
            not_indexed = response.not_indexed.len(),
            "Admin pause succeeded"
        ),
        Err(error) if error.status_code().is_server_error() => {
            error!(system, requested, ?actor, %error, "Admin pause failed");
        }
        Err(error) => info!(system, requested, ?actor, %error, "Admin pause rejected"),
    }
    Ok(HttpResponse::Ok().json(result?))
}

async fn unpause<G>(
    body: web::Json<dto::UnpauseComponentsRequestBody>,
    handler: web::Data<AdminHandler<G>>,
) -> Result<HttpResponse, AdminError>
where
    G: ProtocolGateway + ComponentPauseGateway,
{
    let result = handler.unpause(&body).await;
    let (system, requested, actor) = (&body.protocol_system, body.component_ids.len(), &body.actor);
    match &result {
        Ok(response) => info!(
            system,
            requested,
            ?actor,
            unpaused = response.unpaused.len(),
            not_paused = response.not_paused.len(),
            "Admin unpause succeeded"
        ),
        Err(error) if error.status_code().is_server_error() => {
            error!(system, requested, ?actor, %error, "Admin unpause failed");
        }
        Err(error) => info!(system, requested, ?actor, %error, "Admin unpause rejected"),
    }
    Ok(HttpResponse::Ok().json(result?))
}

async fn list_pauses<G>(
    params: web::Query<dto::ComponentPausesParams>,
    handler: web::Data<AdminHandler<G>>,
) -> Result<HttpResponse, AdminError>
where
    G: ProtocolGateway + ComponentPauseGateway,
{
    let result = handler.list_pauses(&params).await;
    let system = &params.protocol_system;
    match &result {
        Ok(response) => {
            info!(?system, pauses = response.pauses.len(), "Admin pause listing succeeded");
        }
        Err(error) if error.status_code().is_server_error() => {
            error!(?system, %error, "Admin pause listing failed");
        }
        Err(error) => info!(?system, %error, "Admin pause listing rejected"),
    }
    Ok(HttpResponse::Ok().json(result?))
}
