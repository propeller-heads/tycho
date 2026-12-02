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
    async fn pause_components(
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
        ensure_no_other_system_for_ids(system, &ids, &indexed_under, &open_pauses)?;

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
    /// way as the one in `pause_components`.
    async fn unpause_components(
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
        ensure_no_other_system_for_ids(system, &ids, &HashMap::new(), &open_pauses)?;

        let record = UnpauseRecord { reason: request.reason.clone(), actor: request.actor.clone() };
        let unpaused: HashSet<ComponentId> = self
            .gateway
            .unpause_components(&self.chain, system, &ids, &record)
            .await?
            .into_iter()
            .collect();

        let (unpaused, already_unpaused) = partition_by_membership(&ids, &unpaused);
        Ok(dto::UnpauseComponentsRequestResponse { unpaused, already_unpaused })
    }

    /// Lists the pauses in effect, only of `params.protocol_system` when it is set.
    async fn list_component_pauses(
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
fn ensure_no_other_system_for_ids(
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
pub fn register_admin_endpoints<G>(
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
            .route("/pause", web::post().to(pause_components::<G>))
            .route("/unpause", web::post().to(unpause_components::<G>))
            .route("/paused", web::get().to(list_component_pauses::<G>)),
    );
}

async fn pause_components<G>(
    body: web::Json<dto::PauseComponentsRequestBody>,
    handler: web::Data<AdminHandler<G>>,
) -> Result<HttpResponse, AdminError>
where
    G: ProtocolGateway + ComponentPauseGateway,
{
    let result = handler.pause_components(&body).await;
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

async fn unpause_components<G>(
    body: web::Json<dto::UnpauseComponentsRequestBody>,
    handler: web::Data<AdminHandler<G>>,
) -> Result<HttpResponse, AdminError>
where
    G: ProtocolGateway + ComponentPauseGateway,
{
    let result = handler.unpause_components(&body).await;
    let (system, requested, actor) = (&body.protocol_system, body.component_ids.len(), &body.actor);
    match &result {
        Ok(response) => info!(
            system,
            requested,
            ?actor,
            unpaused = response.unpaused.len(),
            already_unpaused = response.already_unpaused.len(),
            "Admin unpause succeeded"
        ),
        Err(error) if error.status_code().is_server_error() => {
            error!(system, requested, ?actor, %error, "Admin unpause failed");
        }
        Err(error) => info!(system, requested, ?actor, %error, "Admin unpause rejected"),
    }
    Ok(HttpResponse::Ok().json(result?))
}

async fn list_component_pauses<G>(
    params: web::Query<dto::ComponentPausesParams>,
    handler: web::Data<AdminHandler<G>>,
) -> Result<HttpResponse, AdminError>
where
    G: ProtocolGateway + ComponentPauseGateway,
{
    let result = handler
        .list_component_pauses(&params)
        .await;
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

#[cfg(test)]
mod test {
    use actix_web::{dev::ServiceResponse, test, App};
    use chrono::{DateTime, NaiveDateTime};
    use rstest::rstest;
    use serde::de::DeserializeOwned;
    use serde_json::json;

    use super::*;
    use crate::testing::MockGateway;

    const KEY: &str = "secret";
    const SYSTEM: &str = "ex";
    const OTHER_SYSTEM: &str = "other";

    fn paused_at() -> NaiveDateTime {
        DateTime::from_timestamp(1_700_000_000, 0)
            .expect("valid timestamp")
            .naive_utc()
    }

    fn stored_pause(system: &str, id: &str) -> ComponentPause {
        ComponentPause {
            protocol_system: system.to_owned(),
            record: PauseRecord {
                component_id: id.to_owned(),
                reason: Some("bad quotes".to_owned()),
                actor: Some("responder".to_owned()),
                evidence_url: Some("https://example.com/incident".to_owned()),
            },
            paused_at: paused_at(),
        }
    }

    /// Answers component lookups with `indexed`, pairs of id and protocol system.
    fn expect_indexed(gw: &mut MockGateway, indexed: &'static [(&'static str, &'static str)]) {
        gw.expect_get_component_protocol_systems()
            .returning(move |_, _| {
                let systems = indexed
                    .iter()
                    .map(|(id, system)| ((*id).to_owned(), (*system).to_owned()))
                    .collect();
                Box::pin(async move { Ok(systems) })
            });
    }

    fn expect_pauses(gw: &mut MockGateway, pauses: Vec<ComponentPause>) {
        gw.expect_get_component_pauses()
            .return_once(|_| Ok(pauses));
    }

    fn storage_error() -> StorageError {
        StorageError::Unexpected("db down".to_owned())
    }

    /// Sends `request` to the admin endpoints of an Ethereum indexer that runs `SYSTEM` and
    /// `OTHER_SYSTEM`.
    async fn call(gw: MockGateway, request: test::TestRequest) -> ServiceResponse {
        let systems = vec![SYSTEM.to_owned(), OTHER_SYSTEM.to_owned()];
        let handler = web::Data::new(AdminHandler::new(gw, Chain::Ethereum, systems));
        let app = test::init_service(
            App::new().configure(|cfg| register_admin_endpoints(cfg, "v1", KEY, handler)),
        )
        .await;
        test::call_service(&app, request.to_request()).await
    }

    fn post(path: &str, body: serde_json::Value) -> test::TestRequest {
        test::TestRequest::post()
            .uri(path)
            .insert_header(("Authorization", KEY))
            .set_json(body)
    }

    fn get(path: &str) -> test::TestRequest {
        test::TestRequest::get()
            .uri(path)
            .insert_header(("Authorization", KEY))
    }

    fn pause_ids(system: &str, ids: &[&str]) -> test::TestRequest {
        post("/v1/admin/pause", json!({"protocol_system": system, "component_ids": ids}))
    }

    fn unpause_ids(system: &str, ids: &[&str]) -> test::TestRequest {
        post("/v1/admin/unpause", json!({"protocol_system": system, "component_ids": ids}))
    }

    async fn read_ok<T: DeserializeOwned>(response: ServiceResponse) -> T {
        assert_eq!(response.status(), StatusCode::OK);
        test::read_body_json(response).await
    }

    #[tokio::test]
    async fn test_pause() {
        let mut gw = MockGateway::new();
        expect_indexed(&mut gw, &[("c1", SYSTEM), ("c2", SYSTEM)]);
        // `c9` is paused under `OTHER_SYSTEM` but not requested, so it is no conflict.
        expect_pauses(&mut gw, vec![stored_pause(SYSTEM, "c2"), stored_pause(OTHER_SYSTEM, "c9")]);
        gw.expect_pause_components()
            .return_once(|_, _, _| Ok(vec!["c3".to_owned(), "c1".to_owned()]));

        let response = call(gw, pause_ids(SYSTEM, &["c1", "c2", "c3"])).await;

        let body: dto::PauseComponentsRequestResponse = read_ok(response).await;
        assert_eq!(
            body,
            dto::PauseComponentsRequestResponse {
                paused: vec!["c1".to_owned(), "c3".to_owned()],
                already_paused: vec!["c2".to_owned()],
                not_indexed: vec!["c3".to_owned()],
            }
        );
    }

    #[tokio::test]
    async fn test_pause_record_fields() {
        let mut gw = MockGateway::new();
        expect_indexed(&mut gw, &[]);
        expect_pauses(&mut gw, vec![]);
        gw.expect_pause_components()
            .return_once(|chain, system, pauses| {
                let expected = PauseRecord {
                    component_id: "c1".to_owned(),
                    reason: Some("bad quotes".to_owned()),
                    actor: Some("responder".to_owned()),
                    evidence_url: Some("https://example.com".to_owned()),
                };
                assert_eq!((chain, system, pauses), (&Chain::Ethereum, SYSTEM, &[expected][..]));
                Ok(vec![])
            });

        let response = call(
            gw,
            post(
                "/v1/admin/pause",
                json!({
                    "protocol_system": SYSTEM,
                    "component_ids": ["c1"],
                    "reason": "bad quotes",
                    "actor": "responder",
                    "evidence_url": "https://example.com",
                }),
            ),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_pause_repeated_ids() {
        let mut gw = MockGateway::new();
        gw.expect_get_component_protocol_systems()
            .return_once(|_, ids| {
                assert_eq!(ids, ["c1", "c2"]);
                Box::pin(async { Ok(HashMap::new()) })
            });
        expect_pauses(&mut gw, vec![]);
        gw.expect_pause_components()
            .return_once(|_, _, pauses| {
                let ids: Vec<&str> = pauses
                    .iter()
                    .map(|p| p.component_id.as_str())
                    .collect();
                assert_eq!(ids, ["c1", "c2"]);
                Ok(vec![])
            });

        let response = call(gw, pause_ids(SYSTEM, &["c1", "c2", "c1"])).await;

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_pause_unknown_field() {
        let response = call(
            MockGateway::new(),
            post(
                "/v1/admin/pause",
                json!({
                    "protocol_system": SYSTEM,
                    "component_ids": ["c1"],
                    "evidenceUrl": "https://example.com",
                }),
            ),
        )
        .await;

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_pause_lookup_error() {
        let mut gw = MockGateway::new();
        gw.expect_get_component_protocol_systems()
            .return_once(|_, _| Box::pin(async { Err(storage_error()) }));

        let response = call(gw, pause_ids(SYSTEM, &["c1"])).await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn test_pause_write_error() {
        let mut gw = MockGateway::new();
        expect_indexed(&mut gw, &[("c1", SYSTEM)]);
        expect_pauses(&mut gw, vec![]);
        gw.expect_pause_components()
            .return_once(|_, _, _| Err(storage_error()));

        let response = call(gw, pause_ids(SYSTEM, &["c1"])).await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn test_unpause() {
        let mut gw = MockGateway::new();
        expect_pauses(&mut gw, vec![stored_pause(SYSTEM, "c1")]);
        gw.expect_unpause_components()
            .withf(|chain, system, ids, record| {
                *chain == Chain::Ethereum &&
                    system == SYSTEM &&
                    ids.to_vec() == ["c1", "c2"] &&
                    record.actor.as_deref() == Some("operator") &&
                    record.reason.as_deref() == Some("healthy")
            })
            .return_once(|_, _, _, _| Box::pin(async { Ok(vec!["c1".to_owned()]) }));

        let response = call(
            gw,
            post(
                "/v1/admin/unpause",
                json!({
                    "protocol_system": SYSTEM,
                    "component_ids": ["c1", "c2", "c1"],
                    "actor": "operator",
                    "reason": "healthy",
                }),
            ),
        )
        .await;

        let body: dto::UnpauseComponentsRequestResponse = read_ok(response).await;
        assert_eq!(
            body,
            dto::UnpauseComponentsRequestResponse {
                unpaused: vec!["c1".to_owned()],
                already_unpaused: vec!["c2".to_owned()],
            }
        );
    }

    #[tokio::test]
    async fn test_unpause_storage_error() {
        let mut gw = MockGateway::new();
        expect_pauses(&mut gw, vec![]);
        gw.expect_unpause_components()
            .return_once(|_, _, _, _| Box::pin(async { Err(storage_error()) }));

        let response = call(gw, unpause_ids(SYSTEM, &["c1"])).await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[rstest]
    #[case::pause(pause_ids(SYSTEM, &[]))]
    #[case::unpause(unpause_ids(SYSTEM, &[]))]
    #[tokio::test]
    async fn test_empty_component_ids(#[case] request: test::TestRequest) {
        let response = call(MockGateway::new(), request).await;

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[rstest]
    #[case::pause(pause_ids("nope", &["c1"]))]
    #[case::unpause(unpause_ids("nope", &["c1"]))]
    #[case::paused(get("/v1/admin/paused?protocol_system=nope"))]
    #[tokio::test]
    async fn test_unknown_protocol_system(#[case] request: test::TestRequest) {
        let response = call(MockGateway::new(), request).await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[rstest]
    #[case::pause_indexed(pause_ids(SYSTEM, &["c1"]), &[("c1", OTHER_SYSTEM)], vec![])]
    #[case::pause_paused(pause_ids(SYSTEM, &["c1"]), &[], vec![stored_pause(OTHER_SYSTEM, "c1")])]
    #[case::unpause_paused(
        unpause_ids(SYSTEM, &["c1"]),
        &[],
        vec![stored_pause(OTHER_SYSTEM, "c1")]
    )]
    #[tokio::test]
    async fn test_protocol_system_conflict(
        #[case] request: test::TestRequest,
        #[case] indexed: &'static [(&'static str, &'static str)],
        #[case] pauses: Vec<ComponentPause>,
    ) {
        let mut gw = MockGateway::new();
        expect_indexed(&mut gw, indexed);
        expect_pauses(&mut gw, pauses);

        let response = call(gw, request).await;

        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = test::read_body(response).await;
        assert!(body.ends_with(b"c1 (other)"), "got {body:?}");
    }

    #[tokio::test]
    async fn test_protocol_system_conflict_ids() {
        let mut gw = MockGateway::new();
        expect_indexed(&mut gw, &[("c1", OTHER_SYSTEM)]);
        expect_pauses(
            &mut gw,
            vec![stored_pause(OTHER_SYSTEM, "c1"), stored_pause(OTHER_SYSTEM, "c2")],
        );

        let response = call(gw, pause_ids(SYSTEM, &["c2", "c1"])).await;

        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = test::read_body(response).await;
        assert!(body.ends_with(b": c1 (other), c2 (other)"), "got {body:?}");
    }

    #[tokio::test]
    async fn test_list_pauses() {
        let mut gw = MockGateway::new();
        expect_pauses(&mut gw, vec![stored_pause(SYSTEM, "c1"), stored_pause(OTHER_SYSTEM, "c2")]);

        let response = call(gw, get("/v1/admin/paused")).await;

        let body: dto::ComponentPausesRequestResponse = read_ok(response).await;
        let ids: Vec<(String, String)> = body
            .pauses
            .into_iter()
            .map(|p| (p.protocol_system, p.component_id))
            .collect();
        assert_eq!(
            ids,
            [(SYSTEM.to_owned(), "c1".to_owned()), (OTHER_SYSTEM.to_owned(), "c2".to_owned())]
        );
    }

    #[tokio::test]
    async fn test_list_pauses_of_system() {
        let mut gw = MockGateway::new();
        expect_pauses(&mut gw, vec![stored_pause(SYSTEM, "c1"), stored_pause(OTHER_SYSTEM, "c2")]);

        let response = call(gw, get(&format!("/v1/admin/paused?protocol_system={SYSTEM}"))).await;

        let body: dto::ComponentPausesRequestResponse = read_ok(response).await;
        assert_eq!(
            body.pauses,
            [dto::ComponentPause {
                protocol_system: SYSTEM.to_owned(),
                component_id: "c1".to_owned(),
                reason: Some("bad quotes".to_owned()),
                actor: Some("responder".to_owned()),
                evidence_url: Some("https://example.com/incident".to_owned()),
                paused_at: paused_at(),
            }]
        );
    }

    #[tokio::test]
    async fn test_list_pauses_unknown_param() {
        let response =
            call(MockGateway::new(), get(&format!("/v1/admin/paused?system={SYSTEM}"))).await;

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_list_pauses_storage_error() {
        let mut gw = MockGateway::new();
        gw.expect_get_component_pauses()
            .return_once(|_| Err(storage_error()));

        let response = call(gw, get("/v1/admin/paused")).await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[rstest]
    #[case::pause_no_key(test::TestRequest::post().uri("/v1/admin/pause"), None)]
    #[case::pause_wrong_key(test::TestRequest::post().uri("/v1/admin/pause"), Some("wrong"))]
    #[case::unpause_no_key(test::TestRequest::post().uri("/v1/admin/unpause"), None)]
    #[case::unpause_wrong_key(test::TestRequest::post().uri("/v1/admin/unpause"), Some("wrong"))]
    #[case::paused_no_key(test::TestRequest::get().uri("/v1/admin/paused"), None)]
    #[case::paused_wrong_key(test::TestRequest::get().uri("/v1/admin/paused"), Some("wrong"))]
    #[tokio::test]
    async fn test_admin_api_key(#[case] request: test::TestRequest, #[case] key: Option<&str>) {
        let mut request =
            request.set_json(json!({"protocol_system": SYSTEM, "component_ids": ["c1"]}));
        if let Some(key) = key {
            request = request.insert_header(("Authorization", key));
        }

        let response = call(MockGateway::new(), request).await;

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
