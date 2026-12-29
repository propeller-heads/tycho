//! # Tycho RPC Client
//!
//! The objective of this module is to provide swift and simplified access to the Remote Procedure
//! Call (RPC) endpoints of Tycho. These endpoints are chiefly responsible for facilitating data
//! queries, especially querying snapshots of data.
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use async_trait::async_trait;
use backoff::{exponential::ExponentialBackoffBuilder, ExponentialBackoff};
use futures03::future::try_join_all;
#[cfg(test)]
use mockall::automock;
use reqwest::{header, Client, ClientBuilder, Response, StatusCode, Url};
use serde::Serialize;
use thiserror::Error;
use time::{format_description::well_known::Rfc2822, OffsetDateTime};
use tokio::{
    sync::{RwLock, Semaphore},
    time::sleep,
};
use tracing::{debug, error, instrument, trace, warn};
use tycho_common::{
    dto::{
        ComponentTvlRequestBody, ComponentTvlRequestResponse, PaginationLimits, PaginationParams,
        ProtocolComponentRequestResponse, ProtocolComponentsRequestBody, ProtocolStateRequestBody,
        ProtocolStateRequestResponse, ProtocolSystemsRequestBody, ProtocolSystemsRequestResponse,
        StateRequestBody, StateRequestResponse, TokensRequestBody, TokensRequestResponse,
        TracedEntryPointRequestBody, TracedEntryPointRequestResponse, VersionParam,
        INSTANCE_HEADER,
    },
    models::{
        blockchain::{EntryPointWithTracingParams, TracedEntryPoints, TracingResult},
        contract::Account,
        protocol::{ProtocolComponent, ProtocolComponentState},
        token::Token,
        Chain, ComponentId,
    },
    Bytes,
};

/// Data payload returned by `RPCClient::get_protocol_systems`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolSystems {
    protocol_systems: Vec<String>,
    dci_protocols: Vec<String>,
}

impl ProtocolSystems {
    pub(crate) fn new(protocol_systems: Vec<String>, dci_protocols: Vec<String>) -> Self {
        Self { protocol_systems, dci_protocols }
    }

    pub fn protocol_systems(&self) -> &[String] {
        &self.protocol_systems
    }

    pub fn dci_protocols(&self) -> &[String] {
        &self.dci_protocols
    }
}

/// Protocol components, with the ids of those that are paused.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComponentsWithPauses {
    components: Vec<ProtocolComponent>,
    paused_component_ids: HashSet<ComponentId>,
    instance: Option<String>,
}

impl ComponentsWithPauses {
    pub fn new(
        components: Vec<ProtocolComponent>,
        paused_component_ids: HashSet<ComponentId>,
    ) -> Self {
        Self { components, paused_component_ids, instance: None }
    }

    /// Sets the instance the components belong to.
    pub fn with_instance(mut self, instance: Option<String>) -> Self {
        self.instance = instance;
        self
    }

    /// The instance the components belong to. `None` when the server does not name it.
    pub fn instance(&self) -> Option<&str> {
        self.instance.as_deref()
    }

    /// Every returned component, paused ones included.
    pub fn components(&self) -> &[ProtocolComponent] {
        &self.components
    }

    /// Ids of the paused components in `components`. Clients should not track them.
    pub fn paused_component_ids(&self) -> &HashSet<ComponentId> {
        &self.paused_component_ids
    }

    /// Returns every returned component, paused ones included.
    pub fn into_components(self) -> Vec<ProtocolComponent> {
        self.components
    }

    /// Returns the components that are not paused.
    pub fn into_not_paused(self) -> impl Iterator<Item = ProtocolComponent> {
        let paused_component_ids = self.paused_component_ids;
        self.components
            .into_iter()
            .filter(move |component| !paused_component_ids.contains(&component.id))
    }

    /// Adds the components of `other`. Fails when the two name different instances.
    fn extend(&mut self, other: ComponentsWithPauses) -> Result<(), RPCError> {
        if let Some(instance) = other.instance {
            check_instance(self.instance.as_deref(), &instance)?;
            self.instance = Some(instance);
        }
        self.components.extend(other.components);
        self.paused_component_ids
            .extend(other.paused_component_ids);
        Ok(())
    }
}

/// Returns `components` as a response with no paused ids.
#[cfg(test)]
pub(crate) fn none_paused(components: Vec<ProtocolComponent>) -> ComponentsWithPauses {
    ComponentsWithPauses::new(components, HashSet::new())
}

/// An RPC response page, bundling data with the pagination metadata the server returned.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<T> {
    data: T,
    total: i64,
    page: i64,
    page_size: i64,
}

impl<T> Page<T> {
    pub fn new(data: T, total: i64, page: i64, page_size: i64) -> Self {
        Page { data, total, page, page_size }
    }

    pub fn data(&self) -> &T {
        &self.data
    }

    pub fn into_data(self) -> T {
        self.data
    }

    pub fn total(&self) -> i64 {
        self.total
    }

    pub fn page(&self) -> i64 {
        self.page
    }

    pub fn page_size(&self) -> i64 {
        self.page_size
    }
}

impl<T> Page<Vec<T>> {
    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

impl<K, V, S: std::hash::BuildHasher> Page<HashMap<K, V, S>> {
    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

impl<T: IntoIterator> IntoIterator for Page<T> {
    type Item = T::Item;
    type IntoIter = T::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.data.into_iter()
    }
}

impl<'a, T> IntoIterator for &'a Page<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        (&self.data).into_iter()
    }
}

use crate::{
    client_metadata::CLIENT_METADATA_HEADER,
    feed::synchronizer::{ComponentWithState, Snapshot},
    TYCHO_SERVER_VERSION,
};

/// Suggested concurrency level for RPC clients.
pub const RPC_CLIENT_CONCURRENCY: usize = 4;

/// Default number of contracts per `/contract_state` request. A few large contracts can hold most
/// of a protocol's storage, so smaller requests let the server build them and the client decode
/// them in parallel.
pub const CONTRACT_STATE_CHUNK_SIZE: usize = 100;

/// Parameters for [`RPCClient::get_contract_state`].
#[derive(Clone, PartialEq, Debug)]
pub struct ContractStateParams {
    chain: Chain,
    protocol_system: String,
    instance: Option<String>,
    contract_ids: Option<Vec<Bytes>>,
    version: VersionParam,
    page: i64,
    page_size: i64,
}

impl ContractStateParams {
    pub fn new(chain: Chain, protocol_system: impl Into<String>) -> Self {
        Self {
            chain,
            protocol_system: protocol_system.into(),
            instance: None,
            contract_ids: None,
            version: VersionParam::default(),
            page: 0,
            page_size: StateRequestBody::MAX_PAGE_SIZE_COMPRESSED,
        }
    }

    /// Refuses answers that name another instance ([`RPCError::NotReady`]). Accepts an answer that
    /// names none, as older servers send it. `None` accepts every answer.
    pub fn with_instance(mut self, instance: Option<String>) -> Self {
        self.instance = instance;
        self
    }

    pub fn with_contract_ids(mut self, ids: Vec<Bytes>) -> Self {
        self.contract_ids = Some(ids);
        self
    }

    pub fn with_version(mut self, version: VersionParam) -> Self {
        self.version = version;
        self
    }

    pub fn with_block_number(mut self, block_number: u64) -> Self {
        self.version = VersionParam::at_block(self.chain.into(), block_number);
        self
    }

    pub(crate) fn with_pagination(mut self, page: i64, page_size: i64) -> Self {
        self.page = page;
        self.page_size = page_size;
        self
    }
}

/// Parameters for [`RPCClient::get_protocol_components`].
#[derive(Clone, PartialEq, Debug)]
pub struct ProtocolComponentsParams {
    chain: Chain,
    protocol_system: String,
    instance: Option<String>,
    component_ids: Option<Vec<ComponentId>>,
    tvl_gt: Option<f64>,
    page: i64,
    page_size: i64,
}

impl ProtocolComponentsParams {
    pub fn new(chain: Chain, protocol_system: impl Into<String>) -> Self {
        Self {
            chain,
            protocol_system: protocol_system.into(),
            instance: None,
            component_ids: None,
            tvl_gt: None,
            page: 0,
            page_size: ProtocolComponentsRequestBody::MAX_PAGE_SIZE_COMPRESSED,
        }
    }

    /// Refuses answers that name another instance ([`RPCError::NotReady`]). Accepts an answer that
    /// names none, as older servers send it. `None` accepts every answer.
    pub fn with_instance(mut self, instance: Option<String>) -> Self {
        self.instance = instance;
        self
    }

    pub fn with_component_ids(mut self, ids: Vec<ComponentId>) -> Self {
        self.component_ids = Some(ids);
        self
    }

    pub fn with_tvl_gt(mut self, tvl_gt: f64) -> Self {
        self.tvl_gt = Some(tvl_gt);
        self
    }

    pub(crate) fn with_pagination(mut self, page: i64, page_size: i64) -> Self {
        self.page = page;
        self.page_size = page_size;
        self
    }

    #[cfg(test)]
    pub(crate) fn component_ids(&self) -> Option<&Vec<ComponentId>> {
        self.component_ids.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn instance(&self) -> Option<&str> {
        self.instance.as_deref()
    }
}

/// Parameters for [`RPCClient::get_protocol_states`].
#[derive(Clone, PartialEq, Debug)]
pub struct ProtocolStatesParams {
    chain: Chain,
    protocol_system: String,
    instance: Option<String>,
    protocol_ids: Option<Vec<String>>,
    include_balances: bool,
    version: VersionParam,
    page: i64,
    page_size: i64,
}

impl ProtocolStatesParams {
    pub fn new(chain: Chain, protocol_system: impl Into<String>) -> Self {
        Self {
            chain,
            protocol_system: protocol_system.into(),
            instance: None,
            protocol_ids: None,
            include_balances: false,
            version: VersionParam::default(),
            page: 0,
            page_size: ProtocolStateRequestBody::MAX_PAGE_SIZE_COMPRESSED,
        }
    }

    /// Refuses answers that name another instance ([`RPCError::NotReady`]). Accepts an answer that
    /// names none, as older servers send it. `None` accepts every answer.
    pub fn with_instance(mut self, instance: Option<String>) -> Self {
        self.instance = instance;
        self
    }

    pub fn with_protocol_ids(mut self, ids: Vec<String>) -> Self {
        self.protocol_ids = Some(ids);
        self
    }

    pub fn with_include_balances(mut self, include_balances: bool) -> Self {
        self.include_balances = include_balances;
        self
    }

    pub fn with_version(mut self, version: VersionParam) -> Self {
        self.version = version;
        self
    }

    pub fn with_block_number(mut self, block_number: u64) -> Self {
        self.version = VersionParam::at_block(self.chain.into(), block_number);
        self
    }

    pub(crate) fn with_pagination(mut self, page: i64, page_size: i64) -> Self {
        self.page = page;
        self.page_size = page_size;
        self
    }
}

/// Parameters for [`RPCClient::get_tokens`].
#[derive(Clone, PartialEq, Debug)]
pub struct TokensParams {
    chain: Chain,
    token_addresses: Option<Vec<Bytes>>,
    min_quality: Option<i32>,
    traded_n_days_ago: Option<u64>,
    page: i64,
    page_size: i64,
}

impl TokensParams {
    pub fn new(chain: Chain) -> Self {
        Self {
            chain,
            token_addresses: None,
            min_quality: None,
            traded_n_days_ago: None,
            page: 0,
            page_size: TokensRequestBody::MAX_PAGE_SIZE_COMPRESSED,
        }
    }

    /// Returns only the tokens at `addresses`. An address Tycho does not know is left out of the
    /// response; an empty list returns no tokens.
    pub fn with_token_addresses(mut self, addresses: Vec<Bytes>) -> Self {
        self.token_addresses = Some(addresses);
        self
    }

    pub fn with_min_quality(mut self, min_quality: i32) -> Self {
        self.min_quality = Some(min_quality);
        self
    }

    pub fn with_traded_n_days_ago(mut self, days: u64) -> Self {
        self.traded_n_days_ago = Some(days);
        self
    }

    pub(crate) fn with_pagination(mut self, page: i64, page_size: i64) -> Self {
        self.page = page;
        self.page_size = page_size;
        self
    }
}

/// Parameters for [`RPCClient::get_protocol_systems`].
#[derive(Clone, PartialEq, Debug)]
pub struct ProtocolSystemsParams {
    chain: Chain,
    page: i64,
    page_size: i64,
}

impl ProtocolSystemsParams {
    pub fn new(chain: Chain) -> Self {
        Self { chain, page: 0, page_size: ProtocolSystemsRequestBody::MAX_PAGE_SIZE_COMPRESSED }
    }

    pub(crate) fn with_pagination(mut self, page: i64, page_size: i64) -> Self {
        self.page = page;
        self.page_size = page_size;
        self
    }
}

/// Parameters for [`RPCClient::get_component_tvl`].
#[derive(Clone, PartialEq, Debug)]
pub struct ComponentTvlParams {
    chain: Chain,
    protocol_system: Option<String>,
    component_ids: Option<Vec<String>>,
    page: i64,
    page_size: i64,
}

impl ComponentTvlParams {
    pub fn new(chain: Chain) -> Self {
        Self {
            chain,
            protocol_system: None,
            component_ids: None,
            page: 0,
            page_size: ComponentTvlRequestBody::MAX_PAGE_SIZE_COMPRESSED,
        }
    }

    pub fn with_protocol_system(mut self, protocol_system: impl Into<String>) -> Self {
        self.protocol_system = Some(protocol_system.into());
        self
    }

    pub fn with_component_ids(mut self, ids: Vec<String>) -> Self {
        self.component_ids = Some(ids);
        self
    }

    pub(crate) fn with_pagination(mut self, page: i64, page_size: i64) -> Self {
        self.page = page;
        self.page_size = page_size;
        self
    }
}

/// Parameters for [`RPCClient::get_traced_entry_points`].
#[derive(Clone, PartialEq, Debug)]
pub struct TracedEntryPointsParams {
    chain: Chain,
    protocol_system: String,
    instance: Option<String>,
    component_ids: Option<Vec<String>>,
    page: i64,
    page_size: i64,
}

impl TracedEntryPointsParams {
    pub fn new(chain: Chain, protocol_system: impl Into<String>) -> Self {
        Self {
            chain,
            protocol_system: protocol_system.into(),
            instance: None,
            component_ids: None,
            page: 0,
            page_size: TracedEntryPointRequestBody::MAX_PAGE_SIZE_COMPRESSED,
        }
    }

    /// Refuses answers that name another instance ([`RPCError::NotReady`]). Accepts an answer that
    /// names none, as older servers send it. `None` accepts every answer.
    pub fn with_instance(mut self, instance: Option<String>) -> Self {
        self.instance = instance;
        self
    }

    pub fn with_component_ids(mut self, ids: Vec<String>) -> Self {
        self.component_ids = Some(ids);
        self
    }

    pub(crate) fn with_pagination(mut self, page: i64, page_size: i64) -> Self {
        self.page = page;
        self.page_size = page_size;
        self
    }

    #[cfg(test)]
    pub(crate) fn instance(&self) -> Option<&str> {
        self.instance.as_deref()
    }
}

/// Parameters for [`RPCClient::get_protocol_components_paginated`].
#[derive(Clone, PartialEq, Debug)]
pub struct ProtocolComponentsPaginatedParams {
    chain: Chain,
    protocol_system: String,
    instance: Option<String>,
    component_ids: Option<Vec<ComponentId>>,
    tvl_gt: Option<f64>,
    chunk_size: Option<usize>,
    concurrency: usize,
}

impl ProtocolComponentsPaginatedParams {
    pub fn new(chain: Chain, protocol_system: impl Into<String>, concurrency: usize) -> Self {
        Self {
            chain,
            protocol_system: protocol_system.into(),
            instance: None,
            component_ids: None,
            tvl_gt: None,
            chunk_size: None,
            concurrency,
        }
    }

    /// Refuses answers that name another instance ([`RPCError::NotReady`]). Accepts an answer that
    /// names none, as older servers send it. `None` accepts every answer.
    pub fn with_instance(mut self, instance: Option<String>) -> Self {
        self.instance = instance;
        self
    }

    pub fn with_component_ids(mut self, ids: Vec<ComponentId>) -> Self {
        self.component_ids = Some(ids);
        self
    }

    pub fn with_tvl_gt(mut self, tvl_gt: f64) -> Self {
        self.tvl_gt = Some(tvl_gt);
        self
    }

    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = Some(chunk_size);
        self
    }

    #[cfg(test)]
    pub(crate) fn instance(&self) -> Option<&str> {
        self.instance.as_deref()
    }
}

/// Parameters for [`RPCClient::get_traced_entry_points_paginated`].
#[derive(Clone, PartialEq, Debug)]
pub struct TracedEntryPointsPaginatedParams {
    chain: Chain,
    protocol_system: String,
    instance: Option<String>,
    component_ids: Vec<String>,
    chunk_size: Option<usize>,
    concurrency: usize,
}

impl TracedEntryPointsPaginatedParams {
    pub fn new(
        chain: Chain,
        protocol_system: impl Into<String>,
        component_ids: Vec<String>,
        concurrency: usize,
    ) -> Self {
        Self {
            chain,
            protocol_system: protocol_system.into(),
            instance: None,
            component_ids,
            chunk_size: None,
            concurrency,
        }
    }

    /// Refuses answers that name another instance ([`RPCError::NotReady`]). Accepts an answer that
    /// names none, as older servers send it. `None` accepts every answer.
    pub fn with_instance(mut self, instance: Option<String>) -> Self {
        self.instance = instance;
        self
    }

    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = Some(chunk_size);
        self
    }
}

/// Parameters for [`RPCClient::get_protocol_states_paginated`].
#[derive(Clone, PartialEq, Debug)]
pub struct ProtocolStatesPaginatedParams {
    chain: Chain,
    protocol_system: String,
    instance: Option<String>,
    protocol_ids: Vec<String>,
    include_balances: bool,
    version: VersionParam,
    chunk_size: Option<usize>,
    concurrency: usize,
}

impl ProtocolStatesPaginatedParams {
    pub fn new(chain: Chain, protocol_system: impl Into<String>, concurrency: usize) -> Self {
        Self {
            chain,
            protocol_system: protocol_system.into(),
            instance: None,
            protocol_ids: Vec::new(),
            include_balances: true,
            version: VersionParam::default(),
            chunk_size: None,
            concurrency,
        }
    }

    /// Refuses answers that name another instance ([`RPCError::NotReady`]). Accepts an answer that
    /// names none, as older servers send it. `None` accepts every answer.
    pub fn with_instance(mut self, instance: Option<String>) -> Self {
        self.instance = instance;
        self
    }

    pub fn with_protocol_ids(mut self, ids: Vec<String>) -> Self {
        self.protocol_ids = ids;
        self
    }

    pub fn with_include_balances(mut self, include_balances: bool) -> Self {
        self.include_balances = include_balances;
        self
    }

    pub fn with_version(mut self, version: VersionParam) -> Self {
        self.version = version;
        self
    }

    pub fn with_block_number(mut self, block_number: u64) -> Self {
        self.version = VersionParam::at_block(self.chain.into(), block_number);
        self
    }

    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = Some(chunk_size);
        self
    }
}

/// Parameters for [`RPCClient::get_all_tokens`].
#[derive(Clone, PartialEq, Debug)]
pub struct AllTokensParams {
    chain: Chain,
    min_quality: Option<i32>,
    traded_n_days_ago: Option<u64>,
    chunk_size: Option<usize>,
    concurrency: usize,
}

impl AllTokensParams {
    pub fn new(chain: Chain, concurrency: usize) -> Self {
        Self { chain, min_quality: None, traded_n_days_ago: None, chunk_size: None, concurrency }
    }

    pub fn with_min_quality(mut self, min_quality: i32) -> Self {
        self.min_quality = Some(min_quality);
        self
    }

    pub fn with_traded_n_days_ago(mut self, days: u64) -> Self {
        self.traded_n_days_ago = Some(days);
        self
    }

    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = Some(chunk_size);
        self
    }
}

/// Parameters for [`RPCClient::get_component_tvl_paginated`].
#[derive(Clone, PartialEq, Debug)]
pub struct ComponentTvlPaginatedParams {
    chain: Chain,
    protocol_system: Option<String>,
    component_ids: Option<Vec<String>>,
    chunk_size: Option<usize>,
    concurrency: usize,
}

impl ComponentTvlPaginatedParams {
    pub fn new(chain: Chain, concurrency: usize) -> Self {
        Self { chain, protocol_system: None, component_ids: None, chunk_size: None, concurrency }
    }

    pub fn with_protocol_system(mut self, protocol_system: impl Into<String>) -> Self {
        self.protocol_system = Some(protocol_system.into());
        self
    }

    pub fn with_component_ids(mut self, ids: Vec<String>) -> Self {
        self.component_ids = Some(ids);
        self
    }

    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = Some(chunk_size);
        self
    }
}

/// Parameters for [`RPCClient::get_contract_state_paginated`].
#[derive(Clone, PartialEq, Debug)]
pub struct ContractStatePaginatedParams {
    chain: Chain,
    protocol_system: String,
    instance: Option<String>,
    contract_ids: Vec<Bytes>,
    version: VersionParam,
    chunk_size: Option<usize>,
    concurrency: usize,
}

impl ContractStatePaginatedParams {
    pub fn new(chain: Chain, protocol_system: impl Into<String>, concurrency: usize) -> Self {
        Self {
            chain,
            protocol_system: protocol_system.into(),
            instance: None,
            contract_ids: Vec::new(),
            version: VersionParam::default(),
            chunk_size: None,
            concurrency,
        }
    }

    /// Refuses answers that name another instance ([`RPCError::NotReady`]). Accepts an answer that
    /// names none, as older servers send it. `None` accepts every answer.
    pub fn with_instance(mut self, instance: Option<String>) -> Self {
        self.instance = instance;
        self
    }

    pub fn with_contract_ids(mut self, ids: Vec<Bytes>) -> Self {
        self.contract_ids = ids;
        self
    }

    pub fn with_version(mut self, version: VersionParam) -> Self {
        self.version = version;
        self
    }

    pub fn with_block_number(mut self, block_number: u64) -> Self {
        self.version = VersionParam::at_block(self.chain.into(), block_number);
        self
    }

    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = Some(chunk_size);
        self
    }
}

/// Request body for fetching a snapshot of protocol states and VM storage.
///
/// This struct helps to coordinate fetching  multiple pieces of related data
/// (protocol states, contract storage, TVL, entry points).
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotParameters<'a> {
    /// Which chain to fetch snapshots for
    pub chain: Chain,
    /// Protocol system name, required for correct state resolution
    pub protocol_system: &'a str,
    /// Components to fetch protocol states for
    pub components: &'a HashMap<ComponentId, ProtocolComponent>,
    /// Traced entry points data mapped by component id (model types)
    pub entrypoints: Option<&'a TracedEntryPoints>,
    /// Contract addresses to fetch VM storage for
    pub contract_ids: &'a [Bytes],
    /// Block number for versioning
    pub block_number: u64,
    /// Whether to include balance information
    pub include_balances: bool,
    /// Whether to fetch TVL data
    pub include_tvl: bool,
    /// The instance to accept states and contract storage from (see [`Self::instance`])
    pub instance: Option<&'a str>,
}

impl<'a> SnapshotParameters<'a> {
    pub fn new(
        chain: Chain,
        protocol_system: &'a str,
        components: &'a HashMap<ComponentId, ProtocolComponent>,
        contract_ids: &'a [Bytes],
        block_number: u64,
    ) -> Self {
        Self {
            chain,
            protocol_system,
            components,
            entrypoints: None,
            contract_ids,
            block_number,
            include_balances: true,
            include_tvl: true,
            instance: None,
        }
    }

    /// Set whether to include balance information (default: true)
    pub fn include_balances(mut self, include_balances: bool) -> Self {
        self.include_balances = include_balances;
        self
    }

    /// Set whether to fetch TVL data (default: true)
    pub fn include_tvl(mut self, include_tvl: bool) -> Self {
        self.include_tvl = include_tvl;
        self
    }

    pub fn entrypoints(mut self, entrypoints: &'a TracedEntryPoints) -> Self {
        self.entrypoints = Some(entrypoints);
        self
    }

    /// Set the instance to accept answers from (default: any). Use the one of the component list,
    /// [`ComponentsWithPauses::instance`].
    ///
    /// Without it, a snapshot taken while the server switches instances can combine the states of
    /// one with the storage of another. An answer that names no instance is always accepted.
    pub fn instance(mut self, instance: Option<&'a str>) -> Self {
        self.instance = instance;
        self
    }
}

#[derive(Error, Debug)]
pub enum RPCError {
    /// The passed tycho url failed to parse.
    #[error("Failed to parse URL: {0}. Error: {1}")]
    UrlParsing(String, String),

    /// The request data is not correctly formed.
    #[error("Failed to format request: {0}")]
    FormatRequest(String),

    /// Errors forwarded from the HTTP protocol.
    #[error("Unexpected HTTP client error: {0}")]
    HttpClient(String, #[source] reqwest::Error),

    /// The response from the server could not be parsed correctly.
    #[error("Failed to parse response: {0}")]
    ParseResponse(String),

    /// The server has no state for the requested block: it is outside the retention window, or the
    /// server has not received it yet.
    #[error("Snapshot block is stale: {0}")]
    StaleBlock(String),

    /// The requested extractor does not exist on the server.
    #[error("Unknown extractor: {0}")]
    UnknownExtractor(String),

    /// Other fatal errors.
    #[error("Fatal error: {0}")]
    Fatal(String),

    #[error("Rate limited until {0:?}")]
    RateLimited(Option<SystemTime>),

    #[error("Server unreachable: {0}")]
    ServerUnreachable(String),

    /// The server cannot answer the request yet: it says so itself, or it answered from another
    /// instance than the expected one. The same request can succeed after `retry_after`.
    #[error("Server not ready, retry in {retry_after:?}: {reason}")]
    NotReady { reason: String, retry_after: Duration },
}

impl RPCError {
    /// Converts an HTTP response body parse failure into the correct `RPCError`.
    ///
    /// The tycho server returns plain-text error messages (not JSON) when a requested block falls
    /// outside its retention window, or when it has not received the block yet. Detecting these
    /// here gives callers a typed signal to retry with a more recent block rather than treating it
    /// as an unrecoverable parse failure.
    ///
    /// NOTE: The string matching below is coupled to the server's error message text. If those
    /// messages change server-side this silently regresses to `ParseResponse`. Replace with a
    /// structured error code if the server ever returns typed error responses.
    fn from_parse_error(err: &serde_json::Error, body: &str) -> Self {
        if ["version is older than", "Could not find Block", "Could not find Version"]
            .iter()
            .any(|message| body.contains(message))
        {
            RPCError::StaleBlock(body.to_string())
        } else if body.starts_with("Unknown extractor:") {
            RPCError::UnknownExtractor(body.to_string())
        } else {
            RPCError::ParseResponse(format!("Error: {err}, Body: {body}"))
        }
    }
}

#[cfg_attr(test, automock)]
#[async_trait]
pub trait RPCClient: Send + Sync {
    /// Returns whether compression is enabled for requests.
    fn compression(&self) -> bool;

    /// Retrieves a snapshot of contract state for the given contract addresses.
    ///
    /// `block_number` pins the query to a specific block; pass `None` to use the latest state.
    async fn get_contract_state(
        &self,
        params: ContractStateParams,
    ) -> Result<Page<Vec<Account>>, RPCError>;

    /// Retrieves a snapshot of contract state for a set of contract IDs.
    ///
    /// If `chunk_size` is `None`, it defaults to [`CONTRACT_STATE_CHUNK_SIZE`], capped at the
    /// maximum page size.
    async fn get_contract_state_paginated(
        &self,
        params: ContractStatePaginatedParams,
    ) -> Result<Vec<Account>, RPCError> {
        let semaphore = Arc::new(Semaphore::new(params.concurrency));

        // Sort the ids to maximize server-side cache hits
        let mut sorted_ids = params.contract_ids;
        sorted_ids.sort();

        let (chunk_size, page_size) = resolve_chunk_size(
            Some(
                params
                    .chunk_size
                    .unwrap_or(CONTRACT_STATE_CHUNK_SIZE),
            ),
            StateRequestBody::effective_max_page_size(self.compression()),
        );

        let mut tasks = Vec::new();
        for chunk in sorted_ids.chunks(chunk_size) {
            let sem = semaphore.clone();
            let base_params =
                ContractStateParams::new(params.chain, params.protocol_system.as_str())
                    .with_instance(params.instance.clone())
                    .with_contract_ids(chunk.to_vec())
                    .with_version(params.version.clone())
                    .with_pagination(0, page_size);
            tasks.push(async move {
                let _permit = sem
                    .acquire()
                    .await
                    .map_err(|_closed| RPCError::Fatal("Semaphore dropped".to_string()))?;
                self.get_contract_state(base_params)
                    .await
            });
        }

        let pages = try_join_all(tasks).await?;

        let accounts = pages
            .into_iter()
            .flat_map(|p| p.into_iter())
            .collect();

        Ok(accounts)
    }

    /// Retrieves protocol components matching the given filters.
    ///
    /// Pass `component_ids` to filter by specific IDs, or `tvl_gt` to filter by minimum TVL.
    /// The response includes paused components; their ids are in
    /// [`ComponentsWithPauses::paused_component_ids`].
    async fn get_protocol_components(
        &self,
        params: ProtocolComponentsParams,
    ) -> Result<Page<ComponentsWithPauses>, RPCError>;

    /// Retrieves protocol components, fetching all pages automatically.
    ///
    /// If `chunk_size` is `None`, it defaults to the maximum page size. The response includes
    /// paused components; their ids are in [`ComponentsWithPauses::paused_component_ids`].
    async fn get_protocol_components_paginated(
        &self,
        params: ProtocolComponentsPaginatedParams,
    ) -> Result<ComponentsWithPauses, RPCError> {
        let chain = params.chain;
        let protocol_system = params.protocol_system;
        let instance = params.instance;
        let component_ids = params.component_ids;
        let tvl_gt = params.tvl_gt;
        let chunk_size = params.chunk_size;
        let concurrency = params.concurrency;

        let semaphore = Arc::new(Semaphore::new(concurrency));

        let (chunk_size, page_size) = resolve_chunk_size(
            chunk_size,
            ProtocolComponentsRequestBody::effective_max_page_size(self.compression()),
        );

        // If a set of component IDs is specified, the maximum return size is already known,
        // allowing us to pre-compute the number of requests to be made.
        match component_ids {
            Some(ids) => {
                // The server pages within the requested ids, so every chunk is page 0.
                let tasks: Vec<_> = ids
                    .chunks(chunk_size)
                    .map(|chunk| {
                        let sem = semaphore.clone();
                        let mut base =
                            ProtocolComponentsParams::new(chain, protocol_system.as_str())
                                .with_instance(instance.clone())
                                .with_component_ids(chunk.to_vec())
                                .with_pagination(0, page_size);
                        if let Some(tvl) = tvl_gt {
                            base = base.with_tvl_gt(tvl);
                        }
                        async move {
                            let _permit = sem.acquire().await.map_err(|_closed| {
                                RPCError::Fatal("Semaphore dropped".to_string())
                            })?;
                            self.get_protocol_components(base).await
                        }
                    })
                    .collect();

                let pages = try_join_all(tasks).await?;
                let mut all = ComponentsWithPauses::default();
                for page in pages {
                    all.extend(page.into_data())?;
                }
                Ok(all)
            }
            None => {
                // If no component ids are specified, we need to make requests based on the total
                // number of results from the first response.
                let mut base_params =
                    ProtocolComponentsParams::new(chain, protocol_system.as_str())
                        .with_instance(instance.clone())
                        .with_pagination(0, page_size);
                if let Some(tvl) = tvl_gt {
                    base_params = base_params.with_tvl_gt(tvl);
                }

                let first_page = self
                    .get_protocol_components(base_params)
                    .await?;

                let total_items = first_page.total();
                let total_pages = total_pages(total_items, page_size);

                let mut all = first_page.into_data();
                // The other pages must come from the instance of the first one.
                let instance = instance.or_else(|| all.instance.clone());

                let mut page = 1;
                while page < total_pages {
                    let requests_in_this_iteration =
                        (total_pages - page).min(saturating_i64(concurrency));

                    let tasks: Vec<_> = (0..requests_in_this_iteration)
                        .map(|iter| {
                            let sem = semaphore.clone();
                            let mut p =
                                ProtocolComponentsParams::new(chain, protocol_system.as_str())
                                    .with_instance(instance.clone())
                                    .with_pagination(page + iter, page_size);
                            if let Some(tvl) = tvl_gt {
                                p = p.with_tvl_gt(tvl);
                            }
                            async move {
                                let _permit = sem.acquire().await.map_err(|_closed| {
                                    RPCError::Fatal("Semaphore dropped".to_string())
                                })?;
                                self.get_protocol_components(p).await
                            }
                        })
                        .collect();

                    let responses = try_join_all(tasks).await?;

                    for resp in responses {
                        all.extend(resp.into_data())?;
                    }

                    page += requests_in_this_iteration;
                }
                Ok(all)
            }
        }
    }

    /// Retrieves a page of protocol component states.
    ///
    /// `block_number` pins the query to a specific block; pass `None` to use the latest state.
    async fn get_protocol_states(
        &self,
        params: ProtocolStatesParams,
    ) -> Result<Page<Vec<ProtocolComponentState>>, RPCError>;

    /// Retrieves protocol states for a set of protocol IDs, fetching all pages automatically.
    ///
    /// If `chunk_size` is `None`, it defaults to the maximum page size.
    async fn get_protocol_states_paginated(
        &self,
        params: ProtocolStatesPaginatedParams,
    ) -> Result<Vec<ProtocolComponentState>, RPCError> {
        let semaphore = Arc::new(Semaphore::new(params.concurrency));

        let (chunk_size, page_size) = resolve_chunk_size(
            params.chunk_size,
            ProtocolStateRequestBody::effective_max_page_size(self.compression()),
        );

        let tasks: Vec<_> = params
            .protocol_ids
            .chunks(chunk_size)
            .map(|c| {
                let sem = semaphore.clone();
                let p = ProtocolStatesParams::new(params.chain, params.protocol_system.as_str())
                    .with_instance(params.instance.clone())
                    .with_protocol_ids(c.to_vec())
                    .with_include_balances(params.include_balances)
                    .with_version(params.version.clone())
                    .with_pagination(0, page_size);
                async move {
                    let _permit = sem
                        .acquire()
                        .await
                        .map_err(|_closed| RPCError::Fatal("Semaphore dropped".to_string()))?;
                    self.get_protocol_states(p).await
                }
            })
            .collect();

        try_join_all(tasks)
            .await
            .map(|pages| pages.into_iter().flatten().collect())
    }

    /// Retrieves a page of tokens.
    ///
    /// Use `get_all_tokens` to fetch all matching tokens automatically.
    async fn get_tokens(&self, params: TokensParams) -> Result<Page<Vec<Token>>, RPCError>;

    /// Retrieves all tokens matching the given criteria, fetching all pages automatically.
    ///
    /// If `chunk_size` is `None`, it defaults to the maximum page size.
    async fn get_all_tokens(&self, params: AllTokensParams) -> Result<Vec<Token>, RPCError> {
        let (_, page_size) = resolve_chunk_size(
            params.chunk_size,
            TokensRequestBody::effective_max_page_size(self.compression()),
        );

        let semaphore = Arc::new(Semaphore::new(params.concurrency));

        let mut base_params = TokensParams::new(params.chain).with_pagination(0, page_size);
        if let Some(q) = params.min_quality {
            base_params = base_params.with_min_quality(q);
        }
        if let Some(d) = params.traded_n_days_ago {
            base_params = base_params.with_traded_n_days_ago(d);
        }

        let first_page = self.get_tokens(base_params).await?;
        let total_pages = total_pages(first_page.total(), page_size);

        let mut all_tokens: Vec<Token> = first_page.into_data();

        if total_pages <= 1 {
            return Ok(all_tokens);
        }

        let tasks: Vec<_> = (1..total_pages)
            .map(|page| {
                let sem = semaphore.clone();
                let mut p = TokensParams::new(params.chain).with_pagination(page, page_size);
                if let Some(q) = params.min_quality {
                    p = p.with_min_quality(q);
                }
                if let Some(d) = params.traded_n_days_ago {
                    p = p.with_traded_n_days_ago(d);
                }
                async move {
                    let _permit = sem
                        .acquire()
                        .await
                        .map_err(|_closed| RPCError::Fatal("Semaphore dropped".to_string()))?;
                    self.get_tokens(p).await
                }
            })
            .collect();

        let pages = try_join_all(tasks).await?;
        for page in pages {
            all_tokens.extend(page);
        }

        Ok(all_tokens)
    }

    /// Retrieves the protocol systems known to the server.
    async fn get_protocol_systems(
        &self,
        params: ProtocolSystemsParams,
    ) -> Result<Page<ProtocolSystems>, RPCError>;

    /// Retrieves component TVL values.
    ///
    /// Filter by `component_ids` or by `protocol_system`; both are optional.
    async fn get_component_tvl(
        &self,
        params: ComponentTvlParams,
    ) -> Result<Page<HashMap<String, f64>>, RPCError>;

    /// Retrieves component TVL values, fetching all pages automatically.
    ///
    /// If `chunk_size` is `None`, it defaults to the maximum page size.
    async fn get_component_tvl_paginated(
        &self,
        params: ComponentTvlPaginatedParams,
    ) -> Result<HashMap<String, f64>, RPCError> {
        let semaphore = Arc::new(Semaphore::new(params.concurrency));

        let (chunk_size, page_size) = resolve_chunk_size(
            params.chunk_size,
            ComponentTvlRequestBody::effective_max_page_size(self.compression()),
        );

        match params.component_ids {
            Some(ids) => {
                // The server pages within the requested ids, so every chunk is page 0.
                let tasks: Vec<_> = ids
                    .chunks(chunk_size)
                    .map(|chunk| {
                        let sem = semaphore.clone();
                        let mut p = ComponentTvlParams::new(params.chain)
                            .with_component_ids(chunk.to_vec())
                            .with_pagination(0, page_size);
                        if let Some(ref ps) = params.protocol_system {
                            p = p.with_protocol_system(ps.as_str());
                        }
                        async move {
                            let _permit = sem.acquire().await.map_err(|_closed| {
                                RPCError::Fatal("Semaphore dropped".to_string())
                            })?;
                            self.get_component_tvl(p).await
                        }
                    })
                    .collect();

                let pages = try_join_all(tasks).await?;

                let mut merged_tvl = HashMap::new();
                for page in pages {
                    for (key, value) in page {
                        *merged_tvl.entry(key).or_insert(0.0) = value;
                    }
                }

                Ok(merged_tvl)
            }
            None => {
                let mut base = ComponentTvlParams::new(params.chain).with_pagination(0, page_size);
                if let Some(ref ps) = params.protocol_system {
                    base = base.with_protocol_system(ps.as_str());
                }

                let first_page = self.get_component_tvl(base).await?;
                let total_items = first_page.total();
                let total_pages = total_pages(total_items, page_size);

                let mut merged_tvl: HashMap<String, f64> = first_page.into_data();

                let mut page = 1;
                while page < total_pages {
                    let requests_in_this_iteration =
                        (total_pages - page).min(saturating_i64(params.concurrency));

                    let tasks: Vec<_> = (0..requests_in_this_iteration)
                        .map(|i| {
                            let sem = semaphore.clone();
                            let mut p = ComponentTvlParams::new(params.chain)
                                .with_pagination(page + i, page_size);
                            if let Some(ref ps) = params.protocol_system {
                                p = p.with_protocol_system(ps.as_str());
                            }
                            async move {
                                let _permit = sem.acquire().await.map_err(|_closed| {
                                    RPCError::Fatal("Semaphore dropped".to_string())
                                })?;
                                self.get_component_tvl(p).await
                            }
                        })
                        .collect();

                    let responses = try_join_all(tasks).await?;

                    for resp in responses {
                        for (key, value) in resp {
                            *merged_tvl.entry(key).or_insert(0.0) = value;
                        }
                    }

                    page += requests_in_this_iteration;
                }

                Ok(merged_tvl)
            }
        }
    }

    /// Retrieves a page of traced entry points.
    ///
    /// Use `get_traced_entry_points_paginated` to fetch all pages automatically.
    async fn get_traced_entry_points(
        &self,
        params: TracedEntryPointsParams,
    ) -> Result<Page<TracedEntryPoints>, RPCError>;

    /// Retrieves traced entry points for a set of component IDs, fetching all pages automatically.
    ///
    /// If `chunk_size` is `None`, it defaults to the maximum page size.
    async fn get_traced_entry_points_paginated(
        &self,
        params: TracedEntryPointsPaginatedParams,
    ) -> Result<TracedEntryPoints, RPCError> {
        let chain = params.chain;
        let protocol_system = params.protocol_system;
        let instance = params.instance;
        let component_ids = params.component_ids;
        let chunk_size = params.chunk_size;
        let concurrency = params.concurrency;

        let semaphore = Arc::new(Semaphore::new(concurrency));

        let (chunk_size, page_size) = resolve_chunk_size(
            chunk_size,
            TracedEntryPointRequestBody::effective_max_page_size(self.compression()),
        );

        let tasks: Vec<_> = component_ids
            .chunks(chunk_size)
            .map(|c| {
                let sem = semaphore.clone();
                let params = TracedEntryPointsParams::new(chain, protocol_system.as_str())
                    .with_instance(instance.clone())
                    .with_component_ids(c.to_vec())
                    .with_pagination(0, page_size);
                async move {
                    let _permit = sem
                        .acquire()
                        .await
                        .map_err(|_closed| RPCError::Fatal("Semaphore dropped".to_string()))?;
                    self.get_traced_entry_points(params)
                        .await
                }
            })
            .collect();

        try_join_all(tasks)
            .await
            .map(|pages| pages.into_iter().flatten().collect())
    }

    // clippy false positive: `'a` is required by the trait method signature and is
    // used in `SnapshotParameters<'a>`, but `async_trait` makes Clippy miss it.
    async fn get_snapshots<'a>(
        &self,
        request: &SnapshotParameters<'a>,
        chunk_size: Option<usize>,
        concurrency: usize,
    ) -> Result<Snapshot, RPCError>;
}

/// Configuration options for HttpRPCClient
#[derive(Debug, Clone)]
pub struct HttpRPCClientOptions {
    /// Optional API key for authentication
    pub auth_key: Option<String>,
    /// Enable compression for requests (default: true)
    /// When enabled, adds Accept-Encoding: zstd header
    pub compression: bool,
    /// Pre-serialized `X-Tycho-Client-Metadata` header value. `None` sends no header.
    pub client_metadata_header: Option<String>,
}

impl Default for HttpRPCClientOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpRPCClientOptions {
    /// Create new options with default values (compression enabled)
    pub fn new() -> Self {
        Self { auth_key: None, compression: true, client_metadata_header: None }
    }

    /// Set the authentication key
    pub fn with_auth_key(mut self, auth_key: Option<String>) -> Self {
        self.auth_key = auth_key;
        self
    }

    /// Set whether to enable compression (default: true)
    pub fn with_compression(mut self, compression: bool) -> Self {
        self.compression = compression;
        self
    }

    /// Set the pre-serialized client-metadata header value. `None` sends no header.
    pub fn with_client_metadata_header(mut self, header: Option<String>) -> Self {
        self.client_metadata_header = header;
        self
    }
}

/// The HTTP/2 connection that carries all requests, so behind a load balancer they all reach the
/// same server.
#[derive(Debug)]
struct Connection {
    client: Client,
    /// How many connections came before this one.
    id: u64,
}

#[derive(Debug, Clone)]
pub struct HttpRPCClient {
    connection: Arc<RwLock<Connection>>,
    headers: header::HeaderMap,
    url: Url,
    retry_after: Arc<RwLock<Option<SystemTime>>>,
    backoff_policy: ExponentialBackoff,
    server_restart_duration: Duration,
    compression: bool,
}

impl HttpRPCClient {
    #[expect(
        clippy::needless_pass_by_value,
        reason = "public API; taking `&HttpRPCClientOptions` is a breaking change"
    )]
    pub fn new(base_uri: &str, options: HttpRPCClientOptions) -> Result<Self, RPCError> {
        let uri = base_uri
            .parse::<Url>()
            .map_err(|e| RPCError::UrlParsing(base_uri.to_string(), e.to_string()))?;

        // Add default headers
        let mut headers = header::HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static("application/json"));
        let user_agent = format!("tycho-client-{version}", version = env!("CARGO_PKG_VERSION"));
        headers.insert(
            header::USER_AGENT,
            header::HeaderValue::from_str(&user_agent)
                .map_err(|e| RPCError::FormatRequest(format!("Invalid user agent format: {e}")))?,
        );

        // Add Authorization if one is given
        if let Some(key) = options.auth_key.as_deref() {
            let mut auth_value = header::HeaderValue::from_str(key).map_err(|e| {
                RPCError::FormatRequest(format!("Invalid authorization key format: {e}"))
            })?;
            auth_value.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, auth_value);
        }

        // Add generic client metadata if one is given. Pre-validated by the serializer, but mirror
        // the auth pattern so any residual formatting error surfaces as a FormatRequest error.
        if let Some(metadata) = options
            .client_metadata_header
            .as_deref()
        {
            let value = header::HeaderValue::from_str(metadata).map_err(|e| {
                RPCError::FormatRequest(format!("Invalid client metadata format: {e}"))
            })?;
            headers.insert(header::HeaderName::from_static(CLIENT_METADATA_HEADER), value);
        }

        let client = build_http_client(headers.clone(), options.compression)
            .map_err(|e| RPCError::HttpClient(e.to_string(), e))?;

        Ok(Self {
            connection: Arc::new(RwLock::new(Connection { client, id: 0 })),
            headers,
            url: uri,
            retry_after: Arc::new(RwLock::new(None)),
            backoff_policy: ExponentialBackoffBuilder::new()
                .with_initial_interval(Duration::from_millis(250))
                // increase backoff time by 75% each failure
                .with_multiplier(1.75)
                // keep retrying every 30s
                .with_max_interval(Duration::from_secs(30))
                // if all retries take longer than 2m, give up
                .with_max_elapsed_time(Some(Duration::from_secs(125)))
                .build(),
            server_restart_duration: Duration::from_secs(120),
            compression: options.compression,
        })
    }

    #[cfg(test)]
    pub fn with_test_backoff_policy(mut self) -> Self {
        // Extremely short intervals for very fast testing
        self.backoff_policy = ExponentialBackoffBuilder::new()
            .with_initial_interval(Duration::from_millis(1))
            .with_multiplier(1.1)
            .with_max_interval(Duration::from_millis(5))
            .with_max_elapsed_time(Some(Duration::from_millis(50)))
            .build();
        self.server_restart_duration = Duration::from_millis(50);
        self
    }

    /// Converts a error response to a Result.
    ///
    /// Raises an error if the response status code id 429, 502, 503 or 504. In the 429
    /// case it will try to look for a retry-after header an parse it accordingly. The
    /// parsed value is then passed as part of the error. A 503 with that header becomes
    /// [`RPCError::NotReady`].
    async fn error_for_response(
        &self,
        response: reqwest::Response,
    ) -> Result<reqwest::Response, RPCError> {
        match response.status() {
            StatusCode::TOO_MANY_REQUESTS => {
                let retry_after_raw = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|h| h.to_str().ok())
                    .and_then(parse_retry_value);

                let reason = response
                    .text()
                    .await
                    .unwrap_or_default();
                warn!(reason, retry_after = ?retry_after_raw, "Rate limited by server");

                Err(RPCError::RateLimited(retry_after_raw))
            }
            status @ (StatusCode::BAD_GATEWAY |
            StatusCode::SERVICE_UNAVAILABLE |
            StatusCode::GATEWAY_TIMEOUT) => {
                let until = response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .filter(|_| status == StatusCode::SERVICE_UNAVAILABLE)
                    .and_then(|h| h.to_str().ok())
                    .and_then(parse_retry_value);
                let reason = response
                    .text()
                    .await
                    .unwrap_or_else(|_| "Server Unreachable".to_string());
                Err(match until {
                    Some(until) => RPCError::NotReady {
                        reason,
                        // A date in the past means now.
                        retry_after: until
                            .duration_since(SystemTime::now())
                            .unwrap_or_default()
                            .max(NOT_READY_RETRY),
                    },
                    None => RPCError::ServerUnreachable(reason),
                })
            }
            _ => Ok(response),
        }
    }

    /// Classifies errors into transient or permanent ones.
    ///
    /// Transient errors are retried with a potential backoff, permanent ones are not.
    /// If the error is RateLimited, this method will set the self.retry_after value so
    /// future requests wait until the rate limit has been reset.
    async fn handle_error_for_backoff(&self, e: RPCError) -> backoff::Error<RPCError> {
        match e {
            RPCError::ServerUnreachable(_) => {
                backoff::Error::retry_after(e, self.server_restart_duration)
            }
            RPCError::NotReady { retry_after, .. } => backoff::Error::retry_after(e, retry_after),
            RPCError::RateLimited(Some(until)) => {
                let mut retry_after_guard = self.retry_after.write().await;
                *retry_after_guard = Some(
                    retry_after_guard
                        .unwrap_or(until)
                        .max(until),
                );

                if let Ok(duration) = until.duration_since(SystemTime::now()) {
                    backoff::Error::retry_after(e, duration)
                } else {
                    e.into()
                }
            }
            RPCError::RateLimited(None) => e.into(),
            RPCError::UrlParsing(..) |
            RPCError::FormatRequest(_) |
            RPCError::HttpClient(..) |
            RPCError::ParseResponse(_) |
            RPCError::StaleBlock(_) |
            RPCError::UnknownExtractor(_) |
            RPCError::Fatal(_) => backoff::Error::permanent(e),
        }
    }

    /// Waits until the current rate limit time has passed.
    ///
    /// Only waits if there is a time and that time is in the future, else return
    /// immediately.
    async fn wait_until_retry_after(&self) {
        if let Some(&until) = self.retry_after.read().await.as_ref() {
            let now = SystemTime::now();
            if until > now {
                if let Ok(duration) = until.duration_since(now) {
                    sleep(duration).await
                }
            }
        }
    }

    /// Lets the next requests use a new connection, which a load balancer can give to another
    /// server. Does nothing when another request has replaced the connection `used` already.
    async fn reconnect(&self, used: u64) {
        let mut connection = self.connection.write().await;
        if connection.id != used {
            return;
        }
        match build_http_client(self.headers.clone(), self.compression) {
            Ok(client) => *connection = Connection { client, id: used + 1 },
            Err(error) => warn!(%error, "Cannot open a new connection; keeping the current one"),
        }
    }

    /// Makes a post request handling transient failures.
    ///
    /// If a retry-after header is received it will be respected. Else the configured
    /// backoff policy is used to deal with transient network or server errors.
    ///
    /// An answer that names another instance than `instance` is an [`RPCError::NotReady`]: another
    /// server, or this one a moment later, can have the right one. The next try then uses a new
    /// connection.
    async fn make_post_request<T: Serialize + ?Sized>(
        &self,
        request: &T,
        uri: &String,
        instance: Option<&str>,
    ) -> Result<Response, RPCError> {
        self.wait_until_retry_after().await;
        let started = Instant::now();
        let response = backoff::future::retry(self.backoff_policy.clone(), || async {
            let (client, connection_id) = {
                let connection = self.connection.read().await;
                (connection.client.clone(), connection.id)
            };
            let server_response = client
                .post(uri)
                .json(request)
                .send()
                .await
                .map_err(|e| RPCError::HttpClient(e.to_string(), e))?;

            let error = match self
                .error_for_response(server_response)
                .await
            {
                Ok(response) => match named_instance(&response)
                    .map_or(Ok(()), |named| check_instance(instance, named))
                {
                    Ok(()) => return Ok(response),
                    Err(e) => e,
                },
                Err(e) => e,
            };
            // The policy's time limit does not count a wait given with the error. Without a limit
            // the caller would never learn that no server has the instance any more. A wait beyond
            // the limit ends there without another request: it would be too early, and its error
            // could be one that the caller does not retry.
            if let RPCError::NotReady { retry_after, .. } = &error {
                self.reconnect(connection_id).await;
                if let Some(limit) = self.backoff_policy.max_elapsed_time {
                    let left = limit.saturating_sub(started.elapsed());
                    if *retry_after >= left {
                        sleep(left).await;
                        return Err(backoff::Error::permanent(error));
                    }
                }
            }
            Err(self
                .handle_error_for_backoff(error)
                .await)
        })
        .await?;
        Ok(response)
    }
}

fn build_http_client(headers: header::HeaderMap, compression: bool) -> reqwest::Result<Client> {
    let mut builder = ClientBuilder::new()
        .default_headers(headers)
        .http2_prior_knowledge();
    // When compression is disabled, turn off all automatic compression
    if !compression {
        builder = builder.no_zstd();
    }
    builder.build()
}

/// Wait before the next request when an answer came from another instance than the expected one,
/// and the shortest wait when a server asks for one.
const NOT_READY_RETRY: Duration = Duration::from_secs(1);

/// The instance that `response` names, `None` when the server does not name one.
fn named_instance(response: &Response) -> Option<&str> {
    response
        .headers()
        .get(INSTANCE_HEADER)?
        .to_str()
        .ok()
}

/// Fails with [`RPCError::NotReady`] when an answer named another instance than `expected`.
fn check_instance(expected: Option<&str>, named: &str) -> Result<(), RPCError> {
    match expected {
        Some(expected) if expected != named => Err(RPCError::NotReady {
            reason: format!("expected instance {expected}, got an answer from {named}"),
            retry_after: NOT_READY_RETRY,
        }),
        Some(_) | None => Ok(()),
    }
}

/// Resolves a requested chunk size against the server's maximum page size. Returns the chunk size
/// as an item count and as the page size to put in a request; `None` selects the maximum.
fn resolve_chunk_size(requested: Option<usize>, max_page_size: i64) -> (usize, i64) {
    let max_chunk_size =
        usize::try_from(max_page_size).expect("maximum page sizes are positive constants");
    let chunk_size = requested
        .unwrap_or(max_chunk_size)
        .min(max_chunk_size);
    let page_size =
        i64::try_from(chunk_size).expect("the chunk size is clamped to the maximum page size");
    (chunk_size, page_size)
}

/// Number of pages of `page_size` items needed to hold `total_items`.
fn total_pages(total_items: i64, page_size: i64) -> i64 {
    total_items / page_size + i64::from(total_items % page_size > 0)
}

/// Converts a count to `i64`, clamping to `i64::MAX`.
fn saturating_i64(count: usize) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

/// Parses a `Retry-After` header. A time too far away to represent counts as malformed.
fn parse_retry_value(val: &str) -> Option<SystemTime> {
    if let Ok(secs) = val.parse::<u64>() {
        return SystemTime::now().checked_add(Duration::from_secs(secs));
    }
    if let Ok(date) = OffsetDateTime::parse(val, &Rfc2822) {
        return Some(date.into());
    }
    None
}

#[async_trait]
impl RPCClient for HttpRPCClient {
    fn compression(&self) -> bool {
        self.compression
    }

    #[instrument(skip(self))]
    async fn get_contract_state(
        &self,
        params: ContractStateParams,
    ) -> Result<Page<Vec<Account>>, RPCError> {
        if params
            .contract_ids
            .as_ref()
            .is_none_or(|ids| ids.is_empty())
        {
            warn!("No contract ids specified in request.");
        }

        let request = StateRequestBody {
            contract_ids: params.contract_ids,
            protocol_system: params.protocol_system,
            chain: params.chain.into(),
            version: params.version,
            pagination: PaginationParams { page: params.page, page_size: params.page_size },
        };

        let uri = format!(
            "{}/{}/contract_state",
            self.url
                .to_string()
                .trim_end_matches('/'),
            TYCHO_SERVER_VERSION
        );
        debug!(%uri, "Sending contract_state request to Tycho server");
        trace!(?request, "Sending request to Tycho server");
        let response = self
            .make_post_request(&request, &uri, params.instance.as_deref())
            .await?;
        trace!(?response, "Received response from Tycho server");

        let body = response
            .text()
            .await
            .map_err(|e| RPCError::ParseResponse(e.to_string()))?;
        if body.is_empty() {
            // Pure native protocols will return empty contract states
            return Ok(Page::new(vec![], 0, 0, 0));
        }

        // Decoding a large response takes seconds of CPU: run it on the blocking pool, so the
        // runtime stays responsive and concurrent requests decode in parallel.
        let (data, pagination) = tokio::task::spawn_blocking(move || {
            let dto_response = serde_json::from_str::<StateRequestResponse>(&body)
                .map_err(|err| RPCError::from_parse_error(&err, &body))?;
            trace!(?dto_response, "Received contract_state response from Tycho server");

            let data: Vec<Account> = dto_response
                .accounts
                .into_iter()
                .map(Account::from)
                .collect();
            Ok::<_, RPCError>((data, dto_response.pagination))
        })
        .await
        .map_err(|err| RPCError::Fatal(format!("Decoding contract_state failed: {err}")))??;
        Ok(Page::new(data, pagination.total, pagination.page, pagination.page_size))
    }

    async fn get_protocol_components(
        &self,
        params: ProtocolComponentsParams,
    ) -> Result<Page<ComponentsWithPauses>, RPCError> {
        let request = ProtocolComponentsRequestBody {
            protocol_system: params.protocol_system,
            component_ids: params.component_ids,
            tvl_gt: params.tvl_gt,
            chain: params.chain.into(),
            pagination: PaginationParams { page: params.page, page_size: params.page_size },
        };

        let uri = format!(
            "{}/{}/protocol_components",
            self.url
                .to_string()
                .trim_end_matches('/'),
            TYCHO_SERVER_VERSION,
        );
        debug!(%uri, "Sending protocol_components request to Tycho server");
        trace!(?request, "Sending request to Tycho server");

        let response = self
            .make_post_request(&request, &uri, params.instance.as_deref())
            .await?;

        trace!(?response, "Received response from Tycho server");

        let instance = named_instance(&response).map(str::to_string);
        let body = response
            .text()
            .await
            .map_err(|e| RPCError::ParseResponse(e.to_string()))?;
        let dto_response = serde_json::from_str::<ProtocolComponentRequestResponse>(&body)
            .map_err(|err| RPCError::from_parse_error(&err, &body))?;
        trace!(?dto_response, "Received protocol_components response from Tycho server");

        let components = dto_response
            .protocol_components
            .into_iter()
            .map(ProtocolComponent::from)
            .collect();
        let paused_component_ids = dto_response
            .paused_component_ids
            .into_iter()
            .collect();
        Ok(Page::new(
            ComponentsWithPauses::new(components, paused_component_ids).with_instance(instance),
            dto_response.pagination.total,
            dto_response.pagination.page,
            dto_response.pagination.page_size,
        ))
    }

    async fn get_protocol_states(
        &self,
        params: ProtocolStatesParams,
    ) -> Result<Page<Vec<ProtocolComponentState>>, RPCError> {
        if params
            .protocol_ids
            .as_ref()
            .is_none_or(|ids| ids.is_empty())
        {
            warn!("No protocol ids specified in request.");
        }

        let request = ProtocolStateRequestBody {
            protocol_ids: params.protocol_ids,
            protocol_system: params.protocol_system,
            chain: params.chain.into(),
            include_balances: params.include_balances,
            version: params.version,
            pagination: PaginationParams { page: params.page, page_size: params.page_size },
        };

        let uri = format!(
            "{}/{}/protocol_state",
            self.url
                .to_string()
                .trim_end_matches('/'),
            TYCHO_SERVER_VERSION
        );
        debug!(%uri, "Sending protocol_states request to Tycho server");
        trace!(?request, "Sending request to Tycho server");

        let response = self
            .make_post_request(&request, &uri, params.instance.as_deref())
            .await?;
        trace!(?response, "Received response from Tycho server");

        let body = response
            .text()
            .await
            .map_err(|e| RPCError::ParseResponse(e.to_string()))?;

        if body.is_empty() {
            // Pure VM protocols will return empty states
            return Ok(Page::new(vec![], 0, 0, 0));
        }

        let dto_response = serde_json::from_str::<ProtocolStateRequestResponse>(&body)
            .map_err(|err| RPCError::from_parse_error(&err, &body))?;
        trace!(?dto_response, "Received protocol_states response from Tycho server");

        let data: Vec<ProtocolComponentState> = dto_response
            .states
            .into_iter()
            .map(ProtocolComponentState::from)
            .collect();
        Ok(Page::new(
            data,
            dto_response.pagination.total,
            dto_response.pagination.page,
            dto_response.pagination.page_size,
        ))
    }

    async fn get_tokens(&self, params: TokensParams) -> Result<Page<Vec<Token>>, RPCError> {
        let request = TokensRequestBody {
            token_addresses: params.token_addresses,
            min_quality: params.min_quality,
            traded_n_days_ago: params.traded_n_days_ago,
            pagination: PaginationParams { page: params.page, page_size: params.page_size },
            chain: params.chain.into(),
        };

        let uri = format!(
            "{}/{}/tokens",
            self.url
                .to_string()
                .trim_end_matches('/'),
            TYCHO_SERVER_VERSION
        );
        debug!(%uri, "Sending tokens request to Tycho server");

        let response = self
            .make_post_request(&request, &uri, None)
            .await?;

        let body = response
            .text()
            .await
            .map_err(|e| RPCError::ParseResponse(e.to_string()))?;
        let dto_response = serde_json::from_str::<TokensRequestResponse>(&body)
            .map_err(|err| RPCError::ParseResponse(format!("Error: {err}, Body: {body}")))?;

        let data: Vec<Token> = dto_response
            .tokens
            .into_iter()
            .map(Token::from)
            .collect();
        Ok(Page::new(
            data,
            dto_response.pagination.total,
            dto_response.pagination.page,
            dto_response.pagination.page_size,
        ))
    }

    async fn get_protocol_systems(
        &self,
        params: ProtocolSystemsParams,
    ) -> Result<Page<ProtocolSystems>, RPCError> {
        let request = ProtocolSystemsRequestBody {
            chain: params.chain.into(),
            pagination: PaginationParams { page: params.page, page_size: params.page_size },
        };

        let uri = format!(
            "{}/{}/protocol_systems",
            self.url
                .to_string()
                .trim_end_matches('/'),
            TYCHO_SERVER_VERSION
        );
        debug!(%uri, "Sending protocol_systems request to Tycho server");
        trace!(?request, "Sending request to Tycho server");
        let response = self
            .make_post_request(&request, &uri, None)
            .await?;
        trace!(?response, "Received response from Tycho server");
        let body = response
            .text()
            .await
            .map_err(|e| RPCError::ParseResponse(e.to_string()))?;
        let dto = serde_json::from_str::<ProtocolSystemsRequestResponse>(&body)
            .map_err(|err| RPCError::ParseResponse(format!("Error: {err}, Body: {body}")))?;
        trace!(?dto, "Received protocol_systems response from Tycho server");
        Ok(Page::new(
            ProtocolSystems::new(dto.protocol_systems, dto.dci_protocols),
            dto.pagination.total,
            dto.pagination.page,
            dto.pagination.page_size,
        ))
    }

    async fn get_component_tvl(
        &self,
        params: ComponentTvlParams,
    ) -> Result<Page<HashMap<String, f64>>, RPCError> {
        let request = ComponentTvlRequestBody {
            chain: params.chain.into(),
            protocol_system: params.protocol_system,
            component_ids: params.component_ids,
            pagination: PaginationParams { page: params.page, page_size: params.page_size },
        };

        let uri = format!(
            "{}/{}/component_tvl",
            self.url
                .to_string()
                .trim_end_matches('/'),
            TYCHO_SERVER_VERSION
        );
        debug!(%uri, "Sending get_component_tvl request to Tycho server");
        trace!(?request, "Sending request to Tycho server");
        let response = self
            .make_post_request(&request, &uri, None)
            .await?;
        trace!(?response, "Received response from Tycho server");
        let body = response
            .text()
            .await
            .map_err(|e| RPCError::ParseResponse(e.to_string()))?;
        let dto_response =
            serde_json::from_str::<ComponentTvlRequestResponse>(&body).map_err(|err| {
                error!("Failed to parse component_tvl response: {:?}", &body);
                RPCError::ParseResponse(format!("Error: {err}, Body: {body}"))
            })?;
        trace!(?dto_response, "Received component_tvl response from Tycho server");
        Ok(Page::new(
            dto_response.tvl,
            dto_response.pagination.total,
            dto_response.pagination.page,
            dto_response.pagination.page_size,
        ))
    }

    async fn get_traced_entry_points(
        &self,
        params: TracedEntryPointsParams,
    ) -> Result<Page<TracedEntryPoints>, RPCError> {
        let request = TracedEntryPointRequestBody {
            chain: params.chain.into(),
            protocol_system: params.protocol_system,
            component_ids: params.component_ids,
            pagination: PaginationParams { page: params.page, page_size: params.page_size },
        };

        let uri = format!(
            "{}/{TYCHO_SERVER_VERSION}/traced_entry_points",
            self.url
                .to_string()
                .trim_end_matches('/')
        );
        debug!(%uri, "Sending traced_entry_points request to Tycho server");
        trace!(?request, "Sending request to Tycho server");

        let response = self
            .make_post_request(&request, &uri, params.instance.as_deref())
            .await?;

        trace!(?response, "Received response from Tycho server");

        let body = response
            .text()
            .await
            .map_err(|e| RPCError::ParseResponse(e.to_string()))?;
        let dto_response =
            serde_json::from_str::<TracedEntryPointRequestResponse>(&body).map_err(|err| {
                error!("Failed to parse traced_entry_points response: {:?}", &body);
                RPCError::ParseResponse(format!("Error: {err}, Body: {body}"))
            })?;
        trace!(?dto_response, "Received traced_entry_points response from Tycho server");
        let data: TracedEntryPoints = dto_response
            .traced_entry_points
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    v.into_iter()
                        .map(|(ep, tr)| {
                            (EntryPointWithTracingParams::from(ep), TracingResult::from(tr))
                        })
                        .collect(),
                )
            })
            .collect();
        Ok(Page::new(
            data,
            dto_response.pagination.total,
            dto_response.pagination.page,
            dto_response.pagination.page_size,
        ))
    }

    async fn get_snapshots<'a>(
        &self,
        request: &SnapshotParameters<'a>,
        chunk_size: Option<usize>,
        concurrency: usize,
    ) -> Result<Snapshot, RPCError> {
        let component_ids: Vec<_> = request
            .components
            .keys()
            .cloned()
            .collect();

        let component_tvl = if request.include_tvl && !component_ids.is_empty() {
            self.get_component_tvl_paginated(
                ComponentTvlPaginatedParams::new(request.chain, concurrency)
                    .with_protocol_system(request.protocol_system)
                    .with_component_ids(component_ids.clone()),
            )
            .await?
        } else {
            HashMap::new()
        };

        let version = VersionParam::at_block(request.chain.into(), request.block_number);

        let mut protocol_states = if !component_ids.is_empty() {
            self.get_protocol_states_paginated(
                ProtocolStatesPaginatedParams::new(
                    request.chain,
                    request.protocol_system,
                    concurrency,
                )
                .with_instance(request.instance.map(str::to_string))
                .with_protocol_ids(component_ids.clone())
                .with_include_balances(request.include_balances)
                .with_version(version.clone()),
            )
            .await?
            .into_iter()
            .map(|state| (state.component_id.clone(), state))
            .collect()
        } else {
            HashMap::new()
        };

        // Convert to ComponentWithState, which includes entrypoint information.
        let states = request
            .components
            .values()
            .filter_map(|component| {
                if let Some(state) = protocol_states.remove(&component.id) {
                    Some((
                        component.id.clone(),
                        ComponentWithState {
                            state,
                            component: component.clone(),
                            component_tvl: component_tvl
                                .get(&component.id)
                                .cloned(),
                            entrypoints: request
                                .entrypoints
                                .as_ref()
                                .and_then(|map| map.get(&component.id))
                                .cloned()
                                .unwrap_or_default(),
                        },
                    ))
                } else if component_ids.contains(&component.id) {
                    // only emit error event if we requested this component
                    let component_id = &component.id;
                    error!(?component_id, "Missing state for native component!");
                    None
                } else {
                    None
                }
            })
            .collect();

        let vm_storage = if !request.contract_ids.is_empty() {
            let mut cp_params = ContractStatePaginatedParams::new(
                request.chain,
                request.protocol_system,
                concurrency,
            )
            .with_instance(request.instance.map(str::to_string))
            .with_contract_ids(request.contract_ids.to_vec())
            .with_version(version.clone());
            if let Some(cs) = chunk_size {
                cp_params = cp_params.with_chunk_size(cs);
            }
            let contract_states = self
                .get_contract_state_paginated(cp_params)
                .await?
                .into_iter()
                .map(|acc| (acc.address.clone(), acc))
                .collect::<HashMap<_, _>>();

            trace!(states=?&contract_states, "Retrieved ContractState");

            let contract_address_to_components = request
                .components
                .iter()
                .filter_map(|(id, comp)| {
                    if component_ids.contains(id) {
                        Some(
                            comp.contract_addresses
                                .iter()
                                .map(|address| (address.clone(), comp.id.clone())),
                        )
                    } else {
                        None
                    }
                })
                .flatten()
                .fold(HashMap::<Bytes, Vec<String>>::new(), |mut acc, (addr, c_id)| {
                    acc.entry(addr).or_default().push(c_id);
                    acc
                });

            request
                .contract_ids
                .iter()
                .filter_map(|address| {
                    if let Some(state) = contract_states.get(address) {
                        Some((address.clone(), state.clone()))
                    } else if let Some(ids) = contract_address_to_components.get(address) {
                        // only emit error even if we did actually request this address
                        error!(
                            ?address,
                            ?ids,
                            "Component with lacking contract storage encountered!"
                        );
                        None
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            HashMap::new()
        };

        Ok(Snapshot { states, vm_storage })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        str::FromStr,
    };

    use mockito::Server;
    use rstest::rstest;
    use tycho_common::models::blockchain::AddressStorageLocation;

    use super::*;

    // Dummy implementation of `get_protocol_states_paginated` for backwards compatibility testing
    // purposes
    impl MockRPCClient {
        #[expect(
            clippy::too_many_arguments,
            reason = "mirrors the parameters of the paginated RPC method it records calls for"
        )]
        async fn test_get_protocol_states_paginated<T>(
            &self,
            chain: Chain,
            ids: &[T],
            protocol_system: &str,
            include_balances: bool,
            block_number: Option<u64>,
            chunk_size: usize,
            _concurrency: usize,
        ) -> Vec<(Chain, Vec<String>, String, bool, Option<u64>, PaginationParams)>
        where
            T: AsRef<str> + Clone + Send + Sync + 'static,
        {
            ids.chunks(chunk_size)
                .map(|chunk| {
                    (
                        chain,
                        chunk
                            .iter()
                            .map(|id| id.as_ref().to_string())
                            .collect(),
                        protocol_system.to_string(),
                        include_balances,
                        block_number,
                        PaginationParams { page: 0, page_size: i64::try_from(chunk_size).unwrap() },
                    )
                })
                .collect()
        }
    }

    const GET_CONTRACT_STATE_RESP: &str = r#"
        {
            "accounts": [
                {
                    "chain": "ethereum",
                    "address": "0x0000000000000000000000000000000000000000",
                    "title": "",
                    "slots": {},
                    "native_balance": "0x01f4",
                    "token_balances": {},
                    "code": "0x00",
                    "code_hash": "0x5c06b7c5b3d910fd33bc2229846f9ddaf91d584d9b196e16636901ac3a77077e",
                    "balance_modify_tx": "0x0000000000000000000000000000000000000000000000000000000000000000",
                    "code_modify_tx": "0x0000000000000000000000000000000000000000000000000000000000000000",
                    "creation_tx": null
                }
            ],
            "pagination": {
                "page": 0,
                "page_size": 20,
                "total": 10
            }
        }
        "#;

    #[rstest]
    #[case::string_input(vec![
        "id1".to_string(),
        "id2".to_string()
    ])]
    #[tokio::test]
    async fn test_get_protocol_states_paginated<T>(#[case] ids: Vec<T>)
    where
        T: AsRef<str> + Clone + Send + Sync + 'static,
    {
        let mock_client = MockRPCClient::new();

        let request_args = mock_client
            .test_get_protocol_states_paginated(
                Chain::Ethereum,
                &ids,
                "test_system",
                true,
                None,
                2,
                2,
            )
            .await;

        // Verify that the request args have been split into chunks correctly
        assert_eq!(request_args.len(), 1);
        assert_eq!(request_args[0].1.len(), 2);
    }

    #[tokio::test]
    async fn test_get_contract_state() {
        let mut server = Server::new_async().await;
        let server_resp = GET_CONTRACT_STATE_RESP;
        // test that the response is deserialized correctly
        serde_json::from_str::<StateRequestResponse>(server_resp).expect("deserialize");

        let mocked_server = server
            .mock("POST", "/v1/contract_state")
            .match_body(mockito::Matcher::PartialJson(
                serde_json::json!({"protocol_system": "uniswap_v2"}),
            ))
            .expect(1)
            .with_body(server_resp)
            .create_async()
            .await;

        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let accounts = client
            .get_contract_state(ContractStateParams::new(Chain::Ethereum, "uniswap_v2"))
            .await
            .expect("get state");

        mocked_server.assert();
        assert_eq!(accounts.data().len(), 1);
        assert_eq!(accounts.data()[0].slots, HashMap::new());
        assert_eq!(accounts.data()[0].native_balance, Bytes::from(500u16.to_be_bytes()));
        assert_eq!(accounts.data()[0].code, [0].to_vec());
        assert_eq!(
            accounts.data()[0].code_hash,
            hex::decode("5c06b7c5b3d910fd33bc2229846f9ddaf91d584d9b196e16636901ac3a77077e")
                .unwrap()
        );
    }

    #[tokio::test]
    async fn test_get_contract_state_paginated_requests_default_sized_chunks() {
        let mut server = Server::new_async().await;
        let full_chunks = server
            .mock("POST", "/v1/contract_state")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "pagination": {"page": 0, "page_size": 100}
            })))
            .expect(3)
            .with_body(GET_CONTRACT_STATE_RESP)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let ids: Vec<Bytes> = (0..250u16)
            .map(|i| Bytes::from(i.to_be_bytes()))
            .collect();

        let accounts = client
            .get_contract_state_paginated(
                ContractStatePaginatedParams::new(
                    Chain::Ethereum,
                    "uniswap_v2",
                    RPC_CLIENT_CONCURRENCY,
                )
                .with_contract_ids(ids),
            )
            .await
            .expect("get state");

        full_chunks.assert();
        assert_eq!(accounts.len(), 3);
    }

    #[tokio::test]
    async fn test_get_protocol_components_paginated_requests_every_id_chunk_as_page_zero() {
        let mut server = Server::new_async().await;
        let chunks = server
            .mock("POST", "/v1/protocol_components")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "pagination": {"page": 0, "page_size": 100}
            })))
            .expect(3)
            .with_body(r#"{"protocol_components": [], "pagination": {"page": 0, "page_size": 100, "total": 0}}"#)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let ids: Vec<String> = (0..250)
            .map(|i| format!("component_{i}"))
            .collect();

        client
            .get_protocol_components_paginated(
                ProtocolComponentsPaginatedParams::new(
                    Chain::Ethereum,
                    "uniswap_v2",
                    RPC_CLIENT_CONCURRENCY,
                )
                .with_component_ids(ids)
                .with_chunk_size(100),
            )
            .await
            .expect("get components");

        chunks.assert();
    }

    #[rstest]
    #[case::by_count(false)]
    #[case::by_id_chunk(true)]
    #[tokio::test]
    async fn test_get_protocol_components_paginated_merges_paused_ids(#[case] by_id: bool) {
        let mut server = Server::new_async().await;
        let page = |page: i64, id: &str| {
            format!(
                r#"{{"protocol_components": [{{"id": "{id}", "protocol_system": "uniswap_v2",
                    "protocol_type_name": "Pool", "chain": "ethereum", "tokens": [],
                    "contract_ids": [], "static_attributes": {{}}, "change": "Creation",
                    "creation_tx": "0x00", "created_at": "2022-01-01T00:00:00"}}],
                    "pagination": {{"page": {page}, "page_size": 1, "total": 2}},
                    "paused_component_ids": ["{id}"]}}"#
            )
        };
        for (page_number, id) in [(0, "pool_a"), (1, "pool_b")] {
            // Id chunks are each requested as page 0, so match them by id instead.
            let (matcher, page_number) = if by_id {
                (serde_json::json!({"component_ids": [id]}), 0)
            } else {
                (serde_json::json!({"pagination": {"page": page_number}}), page_number)
            };
            server
                .mock("POST", "/v1/protocol_components")
                .match_body(mockito::Matcher::PartialJson(matcher))
                .with_body(page(page_number, id))
                .create_async()
                .await;
        }
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let mut params = ProtocolComponentsPaginatedParams::new(
            Chain::Ethereum,
            "uniswap_v2",
            RPC_CLIENT_CONCURRENCY,
        )
        .with_chunk_size(1);
        if by_id {
            params = params.with_component_ids(vec!["pool_a".to_string(), "pool_b".to_string()]);
        }

        let components = client
            .get_protocol_components_paginated(params)
            .await
            .expect("get components");

        assert_eq!(components.components().len(), 2);
        assert_eq!(
            components.paused_component_ids(),
            &HashSet::from(["pool_a".to_string(), "pool_b".to_string()])
        );
    }

    /// The requests of a snapshot, in the forms that callers use.
    #[derive(Clone, Copy, Debug)]
    enum SnapshotRequest {
        Components,
        ComponentsById,
        States,
        Contracts,
        EntryPoints,
    }

    impl SnapshotRequest {
        async fn send(
            self,
            client: &HttpRPCClient,
            instance: Option<&str>,
        ) -> Result<(), RPCError> {
            let system = "uniswap_v2";
            let owned = instance.map(str::to_string);
            let components = ProtocolComponentsPaginatedParams::new(Chain::Ethereum, system, 1)
                .with_instance(owned.clone());
            let pool = HashMap::from([("pool".to_string(), ProtocolComponent::default())]);
            let no_pool = HashMap::new();
            let contract = [Bytes::from("0x01")];
            let snapshot = |components, contracts| {
                SnapshotParameters::new(Chain::Ethereum, system, components, contracts, 1)
                    .include_tvl(false)
                    .instance(instance)
            };
            match self {
                SnapshotRequest::Components => client
                    .get_protocol_components_paginated(components)
                    .await
                    .map(drop),
                SnapshotRequest::ComponentsById => client
                    .get_protocol_components_paginated(
                        components.with_component_ids(vec!["pool".to_string()]),
                    )
                    .await
                    .map(drop),
                SnapshotRequest::States => client
                    .get_snapshots(&snapshot(&pool, &[]), None, 1)
                    .await
                    .map(drop),
                SnapshotRequest::Contracts => client
                    .get_snapshots(&snapshot(&no_pool, &contract), None, 1)
                    .await
                    .map(drop),
                SnapshotRequest::EntryPoints => client
                    .get_traced_entry_points_paginated(
                        TracedEntryPointsPaginatedParams::new(
                            Chain::Ethereum,
                            system,
                            vec!["pool".to_string()],
                            1,
                        )
                        .with_instance(owned),
                    )
                    .await
                    .map(drop),
            }
        }
    }

    #[rstest]
    #[tokio::test]
    async fn test_answer_of_another_instance_is_not_accepted(
        #[values(
            SnapshotRequest::Components,
            SnapshotRequest::ComponentsById,
            SnapshotRequest::States,
            SnapshotRequest::Contracts,
            SnapshotRequest::EntryPoints
        )]
        request: SnapshotRequest,
        #[values(None, Some("v2"))] named: Option<&str>,
    ) {
        let mut server = Server::new_async().await;
        let mut mock = server
            .mock("POST", mockito::Matcher::Any)
            .with_body(
                r#"{"protocol_components": [], "states": [], "accounts": [],
                    "traced_entry_points": {},
                    "pagination": {"page": 0, "page_size": 1, "total": 0}}"#,
            );
        if let Some(named) = named {
            mock = mock.with_header(INSTANCE_HEADER, named);
        }
        mock.create_async().await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client")
            .with_test_backoff_policy();

        for expected in [None, Some("v1"), Some("v2")] {
            let result = request.send(&client, expected).await;

            if expected == Some("v1") && named.is_some() {
                assert!(matches!(result, Err(RPCError::NotReady { .. })), "{result:?}");
            } else {
                assert!(result.is_ok(), "{expected:?}: {result:?}");
            }
        }
    }

    /// The second page first comes from a server that still runs the former instance.
    #[tokio::test]
    async fn test_page_of_another_instance_is_requested_again() {
        let mut server = Server::new_async().await;
        let mut mocks = Vec::new();
        for (page, named) in [(0, "v2"), (1, "v1"), (1, "v2")] {
            mocks.push(
                server
                    .mock("POST", "/v1/protocol_components")
                    .match_body(mockito::Matcher::PartialJson(
                        serde_json::json!({"pagination": {"page": page}}),
                    ))
                    .with_header(INSTANCE_HEADER, named)
                    .with_body(
                        r#"{"protocol_components": [],
                            "pagination": {"page": 0, "page_size": 1, "total": 2}}"#,
                    )
                    .expect(1)
                    .create_async()
                    .await,
            );
        }
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let components = client
            .get_protocol_components_paginated(
                ProtocolComponentsPaginatedParams::new(Chain::Ethereum, "uniswap_v2", 1)
                    .with_chunk_size(1),
            )
            .await
            .expect("the last answer is from v2");

        assert_eq!(components.instance(), Some("v2"));
        for mock in mocks {
            mock.assert();
        }
    }

    #[rstest]
    #[case::same("v1", true)]
    #[case::changed("v2", false)]
    #[tokio::test]
    async fn test_component_pages_name_one_instance(
        #[case] second: &str,
        #[case] accepted: bool,
        #[values(false, true)] by_id: bool,
    ) {
        let mut server = Server::new_async().await;
        for (page, named) in [(0, "v1"), (1, second)] {
            let matcher = if by_id {
                serde_json::json!({"component_ids": [format!("pool_{page}")]})
            } else {
                serde_json::json!({"pagination": {"page": page}})
            };
            server
                .mock("POST", "/v1/protocol_components")
                .match_body(mockito::Matcher::PartialJson(matcher))
                .with_header(INSTANCE_HEADER, named)
                .with_body(
                    r#"{"protocol_components": [],
                        "pagination": {"page": 0, "page_size": 1, "total": 2}}"#,
                )
                .create_async()
                .await;
        }
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client")
            .with_test_backoff_policy();
        let mut params = ProtocolComponentsPaginatedParams::new(Chain::Ethereum, "uniswap_v2", 1)
            .with_chunk_size(1);
        if by_id {
            params = params.with_component_ids(vec!["pool_0".to_string(), "pool_1".to_string()]);
        }

        let result = client
            .get_protocol_components_paginated(params)
            .await;

        if accepted {
            assert_eq!(result.expect("one instance").instance(), Some("v1"));
        } else {
            assert!(matches!(result, Err(RPCError::NotReady { .. })), "{result:?}");
        }
    }

    /// Mocks `count` answers with a 503 that asks for a wait.
    async fn mock_not_ready(server: &mut Server, retry_after: &str, count: usize) -> mockito::Mock {
        server
            .mock("POST", "/v1/protocol_components")
            .with_status(503)
            .with_header("Retry-After", retry_after)
            .with_body("not ready")
            .expect(count)
            .create_async()
            .await
    }

    /// The client waits as long as the server asks, at least a second, and asks again.
    #[rstest]
    #[case::no_wait("0", 1_000)]
    #[case::date_in_the_past("Sat, 01 Jan 2000 12:00:00 +0000", 1_000)]
    #[case::within_limit("2", 2_000)]
    #[tokio::test]
    async fn test_not_ready_server_is_asked_again_after_the_wait(
        #[case] retry_after: &str,
        #[case] expected_wait_ms: u64,
    ) {
        let mut server = Server::new_async().await;
        let not_ready = mock_not_ready(&mut server, retry_after, 1).await;
        let ready = server
            .mock("POST", "/v1/protocol_components")
            .with_body(
                r#"{"protocol_components": [],
                    "pagination": {"page": 0, "page_size": 1, "total": 0}}"#,
            )
            .expect(1)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let started = Instant::now();

        let request = client
            .get_protocol_components(ProtocolComponentsParams::new(Chain::Ethereum, "uniswap_v2"));
        tokio::time::timeout(Duration::from_secs(20), request)
            .await
            .expect("the client does not wait beyond its limit")
            .expect("the second answer is ready");

        // The wait counts from when the client read the header, so allow a small difference.
        let waited = started.elapsed() + Duration::from_millis(50);
        assert!(waited >= Duration::from_millis(expected_wait_ms), "{waited:?}");
        not_ready.assert();
        ready.assert();
    }

    /// A load balancer gives the first connection to a server that is not ready, and the next ones
    /// to a ready one. Two requests get a 503, and both move to one new connection.
    #[tokio::test]
    async fn test_not_ready_server_is_left_for_another_connection() {
        let mut waiting = Server::new_async().await;
        let not_ready = mock_not_ready(&mut waiting, "1", 2).await;
        let mut serving = Server::new_async().await;
        let ready = serving
            .mock("POST", "/v1/protocol_components")
            .with_body(
                r#"{"protocol_components": [],
                    "pagination": {"page": 0, "page_size": 1, "total": 0}}"#,
            )
            .expect(2)
            .create_async()
            .await;
        let load_balancer = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the load balancer");
        let url = format!(
            "http://{}",
            load_balancer
                .local_addr()
                .expect("a local address")
        );
        let servers = [waiting.host_with_port(), serving.host_with_port()];
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accepted = connections.clone();
        tokio::spawn(async move {
            while let Ok((mut inbound, _)) = load_balancer.accept().await {
                let connection = accepted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let server = servers[connection.min(1)].clone();
                tokio::spawn(async move {
                    let mut outbound = tokio::net::TcpStream::connect(server)
                        .await
                        .expect("connect to the server");
                    drop(tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await);
                });
            }
        });
        let client =
            HttpRPCClient::new(&url, HttpRPCClientOptions::default()).expect("create client");
        let request = || {
            client.get_protocol_components(ProtocolComponentsParams::new(
                Chain::Ethereum,
                "uniswap_v2",
            ))
        };

        let answers = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(request(), request())
        })
        .await
        .expect("the client leaves the server that is not ready");

        assert!(answers.0.is_ok() && answers.1.is_ok(), "{answers:?}");
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 2);
        not_ready.assert();
        ready.assert();
    }

    /// The server asks for a wait beyond the client's limit. The client waits until the limit and
    /// does not ask again, and the caller can retry the error.
    #[tokio::test]
    async fn test_not_ready_server_ends_at_the_limit() {
        let mut server = Server::new_async().await;
        let not_ready = mock_not_ready(&mut server, "180", 1).await;
        let mut client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let limit = Duration::from_millis(500);
        client.backoff_policy.max_elapsed_time = Some(limit);
        let started = Instant::now();

        let request = client
            .get_protocol_components(ProtocolComponentsParams::new(Chain::Ethereum, "uniswap_v2"));
        let error = tokio::time::timeout(Duration::from_secs(20), request)
            .await
            .expect("the client does not wait beyond its limit")
            .expect_err("the server is never ready");

        assert!(started.elapsed() >= limit, "{:?}", started.elapsed());
        not_ready.assert();
        assert!(matches!(error, RPCError::NotReady { .. }), "{error:?}");
        assert!(crate::feed::synchronizer::SynchronizerError::from(error).is_transient());
    }

    #[tokio::test]
    async fn test_get_component_tvl_paginated_requests_every_id_chunk_as_page_zero() {
        let mut server = Server::new_async().await;
        let chunks = server
            .mock("POST", "/v1/component_tvl")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "pagination": {"page": 0, "page_size": 100}
            })))
            .expect(3)
            .with_body(r#"{"tvl": {}, "pagination": {"page": 0, "page_size": 100, "total": 0}}"#)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let ids: Vec<String> = (0..250)
            .map(|i| format!("component_{i}"))
            .collect();

        client
            .get_component_tvl_paginated(
                ComponentTvlPaginatedParams::new(Chain::Ethereum, RPC_CLIENT_CONCURRENCY)
                    .with_component_ids(ids)
                    .with_chunk_size(100),
            )
            .await
            .expect("get component tvl");

        chunks.assert();
    }

    #[tokio::test]
    async fn test_get_protocol_components_paginated_clamps_chunk_size_to_max_page_size() {
        let mut server = Server::new_async().await;
        let max = ProtocolComponentsRequestBody::MAX_PAGE_SIZE_COMPRESSED;
        let chunks = server
            .mock("POST", "/v1/protocol_components")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "pagination": {"page": 0, "page_size": max}
            })))
            .expect(2)
            .with_body(format!(
                r#"{{"protocol_components": [], "pagination": {{"page": 0, "page_size": {max}, "total": 0}}}}"#
            ))
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let ids: Vec<String> = (0..max + 1)
            .map(|i| format!("component_{i}"))
            .collect();

        client
            .get_protocol_components_paginated(
                ProtocolComponentsPaginatedParams::new(
                    Chain::Ethereum,
                    "uniswap_v2",
                    RPC_CLIENT_CONCURRENCY,
                )
                .with_component_ids(ids)
                .with_chunk_size(usize::try_from(max).unwrap() * 2),
            )
            .await
            .expect("get components");

        chunks.assert();
    }

    #[tokio::test]
    async fn test_get_component_tvl_paginated_clamps_chunk_size_to_max_page_size() {
        let mut server = Server::new_async().await;
        let max = ComponentTvlRequestBody::MAX_PAGE_SIZE_COMPRESSED;
        let chunks = server
            .mock("POST", "/v1/component_tvl")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "pagination": {"page": 0, "page_size": max}
            })))
            .expect(2)
            .with_body(format!(
                r#"{{"tvl": {{}}, "pagination": {{"page": 0, "page_size": {max}, "total": 0}}}}"#
            ))
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let ids: Vec<String> = (0..max + 1)
            .map(|i| format!("component_{i}"))
            .collect();

        client
            .get_component_tvl_paginated(
                ComponentTvlPaginatedParams::new(Chain::Ethereum, RPC_CLIENT_CONCURRENCY)
                    .with_component_ids(ids)
                    .with_chunk_size(usize::try_from(max).unwrap() * 2),
            )
            .await
            .expect("get component tvl");

        chunks.assert();
    }

    #[tokio::test]
    async fn test_client_metadata_header_sent_when_set() {
        let mut server = Server::new_async().await;
        let expected_ua = format!("tycho-client-{}", env!("CARGO_PKG_VERSION"));
        let mock = server
            .mock("POST", "/v1/contract_state")
            .match_header(CLIENT_METADATA_HEADER, "fynd_version=0.57.0;preset=best")
            .match_header("user-agent", expected_ua.as_str())
            .with_body(GET_CONTRACT_STATE_RESP)
            .expect(1)
            .create_async()
            .await;

        let client = HttpRPCClient::new(
            server.url().as_str(),
            HttpRPCClientOptions::default()
                .with_client_metadata_header(Some("fynd_version=0.57.0;preset=best".to_string())),
        )
        .expect("create client");

        client
            .get_contract_state(ContractStateParams::new(Chain::Ethereum, "uniswap_v2"))
            .await
            .expect("get state");

        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_no_client_metadata_header_when_unset() {
        let mut server = Server::new_async().await;
        let expected_ua = format!("tycho-client-{}", env!("CARGO_PKG_VERSION"));
        let mock = server
            .mock("POST", "/v1/contract_state")
            .match_header(CLIENT_METADATA_HEADER, mockito::Matcher::Missing)
            .match_header("user-agent", expected_ua.as_str())
            .with_body(GET_CONTRACT_STATE_RESP)
            .expect(1)
            .create_async()
            .await;

        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        client
            .get_contract_state(ContractStateParams::new(Chain::Ethereum, "uniswap_v2"))
            .await
            .expect("get state");

        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_get_protocol_components() {
        let mut server = Server::new_async().await;
        let server_resp = r#"
        {
            "protocol_components": [
                {
                    "id": "State1",
                    "protocol_system": "ambient",
                    "protocol_type_name": "Pool",
                    "chain": "ethereum",
                    "tokens": [
                        "0x0000000000000000000000000000000000000000",
                        "0x0000000000000000000000000000000000000001"
                    ],
                    "contract_ids": [
                        "0x0000000000000000000000000000000000000000"
                    ],
                    "static_attributes": {
                        "attribute_1": "0x00000000000003e8"
                    },
                    "change": "Creation",
                    "creation_tx": "0x0000000000000000000000000000000000000000000000000000000000000000",
                    "created_at": "2022-01-01T00:00:00"
                }
            ],
            "pagination": {
                "page": 0,
                "page_size": 20,
                "total": 10
            }
        }
        "#;
        // test that the response is deserialized correctly
        serde_json::from_str::<ProtocolComponentRequestResponse>(server_resp).expect("deserialize");

        let mocked_server = server
            .mock("POST", "/v1/protocol_components")
            .expect(1)
            .with_body(server_resp)
            .create_async()
            .await;

        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let components = client
            .get_protocol_components(ProtocolComponentsParams::new(Chain::Ethereum, ""))
            .await
            .expect("get state");

        mocked_server.assert();
        assert_eq!(components.data().components().len(), 1);
        let component = &components.data().components()[0];
        assert_eq!(component.id, "State1");
        assert_eq!(component.protocol_system, "ambient");
        assert_eq!(component.protocol_type_name, "Pool");
        assert_eq!(component.tokens.len(), 2);
        let expected_attributes =
            [("attribute_1".to_string(), Bytes::from(1000_u64.to_be_bytes()))]
                .iter()
                .cloned()
                .collect::<HashMap<String, Bytes>>();
        assert_eq!(component.static_attributes, expected_attributes);
    }

    #[tokio::test]
    async fn test_get_protocol_states() {
        let mut server = Server::new_async().await;
        let server_resp = r#"
        {
            "states": [
                {
                    "component_id": "State1",
                    "attributes": {
                        "attribute_1": "0x00000000000003e8"
                    },
                    "balances": {
                        "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2": "0x01f4"
                    }
                }
            ],
            "pagination": {
                "page": 0,
                "page_size": 20,
                "total": 10
            }
        }
        "#;
        // test that the response is deserialized correctly
        serde_json::from_str::<ProtocolStateRequestResponse>(server_resp).expect("deserialize");

        let mocked_server = server
            .mock("POST", "/v1/protocol_state")
            .match_body(mockito::Matcher::PartialJson(
                serde_json::json!({"protocol_system": "uniswap_v2"}),
            ))
            .expect(1)
            .with_body(server_resp)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let states = client
            .get_protocol_states(
                ProtocolStatesParams::new(Chain::Ethereum, "uniswap_v2")
                    .with_include_balances(true),
            )
            .await
            .expect("get state");

        mocked_server.assert();
        assert_eq!(states.data().len(), 1);
        assert_eq!(states.data()[0].component_id, "State1");
        let expected_attributes =
            [("attribute_1".to_string(), Bytes::from(1000_u64.to_be_bytes()))]
                .iter()
                .cloned()
                .collect::<HashMap<String, Bytes>>();
        assert_eq!(states.data()[0].attributes, expected_attributes);
        let expected_balances = [(
            Bytes::from_str("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2")
                .expect("Unsupported address format"),
            Bytes::from_str("0x01f4").unwrap(),
        )]
        .iter()
        .cloned()
        .collect::<HashMap<Bytes, Bytes>>();
        assert_eq!(states.data()[0].balances, expected_balances);
    }

    #[tokio::test]
    async fn test_get_tokens() {
        let mut server = Server::new_async().await;
        let server_resp = r#"
        {
            "tokens": [
              {
                "chain": "ethereum",
                "address": "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
                "symbol": "WETH",
                "decimals": 18,
                "tax": 0,
                "gas": [
                  29962
                ],
                "quality": 100
              },
              {
                "chain": "ethereum",
                "address": "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
                "symbol": "USDC",
                "decimals": 6,
                "tax": 0,
                "gas": [
                  40652
                ],
                "quality": 100
              }
            ],
            "pagination": {
              "page": 0,
              "page_size": 20,
              "total": 10
            }
          }
        "#;
        // test that the response is deserialized correctly
        serde_json::from_str::<TokensRequestResponse>(server_resp).expect("deserialize");

        let weth = Bytes::from_str("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2").unwrap();
        let usdc = Bytes::from_str("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48").unwrap();
        let mocked_server = server
            .mock("POST", "/v1/tokens")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "token_addresses": [weth.to_string(), usdc.to_string()],
            })))
            .expect(1)
            .with_body(server_resp)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let tokens = client
            .get_tokens(TokensParams::new(Chain::Ethereum).with_token_addresses(vec![weth, usdc]))
            .await
            .expect("get tokens");

        let expected = vec![
            Token {
                chain: tycho_common::models::Chain::Ethereum,
                address: Bytes::from_str("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2").unwrap(),
                symbol: "WETH".to_string(),
                decimals: 18,
                tax: 0,
                gas: vec![Some(29962)],
                quality: 100,
            },
            Token {
                chain: tycho_common::models::Chain::Ethereum,
                address: Bytes::from_str("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48").unwrap(),
                symbol: "USDC".to_string(),
                decimals: 6,
                tax: 0,
                gas: vec![Some(40652)],
                quality: 100,
            },
        ];

        mocked_server.assert();
        assert_eq!(*tokens.data(), expected);
    }

    #[rstest]
    #[case::with_dci(Some(vec!["system2"]), vec!["system2"])]
    #[case::backward_compat(None, vec![])]
    #[tokio::test]
    async fn test_get_protocol_systems(
        #[case] dci_protocols: Option<Vec<&str>>,
        #[case] expected_dci: Vec<&str>,
    ) {
        use serde_json::json;

        let mut json_value = json!({
            "protocol_systems": ["system1", "system2"],
            "pagination": { "page": 0, "page_size": 20, "total": 2 }
        });
        if let Some(dci) = dci_protocols {
            json_value["dci_protocols"] = json!(dci);
        }
        let server_resp = serde_json::to_string(&json_value).unwrap();

        let mut server = Server::new_async().await;
        let mocked_server = server
            .mock("POST", "/v1/protocol_systems")
            .expect(1)
            .with_body(&server_resp)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let response = client
            .get_protocol_systems(ProtocolSystemsParams::new(Chain::Ethereum))
            .await
            .expect("get protocol systems");

        mocked_server.assert();
        assert_eq!(response.data().protocol_systems(), ["system1", "system2"]);
        assert_eq!(response.data().dci_protocols(), expected_dci.as_slice());
    }

    #[tokio::test]
    async fn test_get_component_tvl() {
        let mut server = Server::new_async().await;
        let server_resp = r#"
        {
            "tvl": {
                "component1": 100.0
            },
            "pagination": {
                "page": 0,
                "page_size": 20,
                "total": 10
            }
        }
        "#;
        // test that the response is deserialized correctly
        serde_json::from_str::<ComponentTvlRequestResponse>(server_resp).expect("deserialize");

        let mocked_server = server
            .mock("POST", "/v1/component_tvl")
            .expect(1)
            .with_body(server_resp)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let component_tvl = client
            .get_component_tvl(ComponentTvlParams::new(Chain::Ethereum))
            .await
            .expect("get component tvl");

        mocked_server.assert();
        assert_eq!(component_tvl.data().get("component1"), Some(&100.0));
    }

    #[tokio::test]
    async fn test_get_traced_entry_points() {
        let mut server = Server::new_async().await;
        let server_resp = r#"
        {
            "traced_entry_points": {
                "component_1": [
                    [
                        {
                            "entry_point": {
                                "external_id": "entrypoint_a",
                                "target": "0x0000000000000000000000000000000000000001",
                                "signature": "sig()"
                            },
                            "params": {
                                "method": "rpctracer",
                                "caller": "0x000000000000000000000000000000000000000a",
                                "calldata": "0x000000000000000000000000000000000000000b"
                            }
                        },
                        {
                            "retriggers": [
                                [
                                    "0x00000000000000000000000000000000000000aa",
                                    {"key": "0x0000000000000000000000000000000000000aaa", "offset": 12}
                                ]
                            ],
                            "accessed_slots": {
                                "0x0000000000000000000000000000000000aaaa": [
                                    "0x0000000000000000000000000000000000aaaa"
                                ]
                            }
                        }
                    ]
                ]
            },
            "pagination": {
                "page": 0,
                "page_size": 20,
                "total": 1
            }
        }
        "#;
        // test that the response is deserialized correctly
        serde_json::from_str::<TracedEntryPointRequestResponse>(server_resp).expect("deserialize");

        let mocked_server = server
            .mock("POST", "/v1/traced_entry_points")
            .expect(1)
            .with_body(server_resp)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let entrypoints = client
            .get_traced_entry_points(TracedEntryPointsParams::new(Chain::Ethereum, ""))
            .await
            .expect("get traced entry points");

        mocked_server.assert();
        assert_eq!(entrypoints.data().len(), 1);
        let comp1_entrypoints = entrypoints
            .data()
            .get("component_1")
            .expect("component_1 entrypoints should exist");
        assert_eq!(comp1_entrypoints.len(), 1);

        let (entrypoint, trace_result) = &comp1_entrypoints[0];
        assert_eq!(entrypoint.entry_point.external_id, "entrypoint_a");
        assert_eq!(
            entrypoint.entry_point.target,
            Bytes::from_str("0x0000000000000000000000000000000000000001").unwrap()
        );
        assert_eq!(entrypoint.entry_point.signature, "sig()");
        let tycho_common::models::blockchain::TracingParams::RPCTracer(rpc_params) =
            &entrypoint.params;
        assert_eq!(
            rpc_params.caller,
            Some(Bytes::from("0x000000000000000000000000000000000000000a"))
        );
        assert_eq!(rpc_params.calldata, Bytes::from("0x000000000000000000000000000000000000000b"));

        assert_eq!(
            trace_result.retriggers,
            HashSet::from([(
                Bytes::from("0x00000000000000000000000000000000000000aa"),
                AddressStorageLocation::new(
                    Bytes::from("0x0000000000000000000000000000000000000aaa"),
                    12
                )
            )])
        );
        assert_eq!(trace_result.accessed_slots.len(), 1);
        assert_eq!(
            trace_result.accessed_slots,
            HashMap::from([(
                Bytes::from("0x0000000000000000000000000000000000aaaa"),
                HashSet::from([Bytes::from("0x0000000000000000000000000000000000aaaa")])
            )])
        );
    }

    #[tokio::test]
    async fn test_parse_retry_value_numeric() {
        let result = parse_retry_value("60");
        assert!(result.is_some());

        let expected_time = SystemTime::now() + Duration::from_secs(60);
        let actual_time = result.unwrap();

        // Allow for small timing differences during test execution
        let diff = if actual_time > expected_time {
            actual_time
                .duration_since(expected_time)
                .unwrap()
        } else {
            expected_time
                .duration_since(actual_time)
                .unwrap()
        };
        assert!(diff < Duration::from_secs(1), "Time difference too large: {:?}", diff);
    }

    #[tokio::test]
    async fn test_parse_retry_value_rfc2822() {
        // Use a fixed future date in RFC2822 format
        let rfc2822_date = "Sat, 01 Jan 2030 12:00:00 +0000";
        let result = parse_retry_value(rfc2822_date);
        assert!(result.is_some());

        let parsed_time = result.unwrap();
        assert!(parsed_time > SystemTime::now());
    }

    #[tokio::test]
    async fn test_parse_retry_value_invalid_formats() {
        // Test various invalid formats
        assert!(parse_retry_value("invalid").is_none());
        assert!(parse_retry_value("").is_none());
        assert!(parse_retry_value("not_a_number").is_none());
        assert!(parse_retry_value("-1").is_none());
        assert!(parse_retry_value(&u64::MAX.to_string()).is_none());
        assert!(parse_retry_value("Mon, 32 Jan 2030 25:00:00 +0000").is_none());
        // Invalid date
    }

    #[tokio::test]
    async fn test_parse_retry_value_zero_seconds() {
        let result = parse_retry_value("0");
        assert!(result.is_some());

        let expected_time = SystemTime::now();
        let actual_time = result.unwrap();

        // Should be very close to current time
        let diff = if actual_time > expected_time {
            actual_time
                .duration_since(expected_time)
                .unwrap()
        } else {
            expected_time
                .duration_since(actual_time)
                .unwrap()
        };
        assert!(diff < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn test_error_for_response_rate_limited() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/test")
            .with_status(429)
            .with_header("Retry-After", "60")
            .create_async()
            .await;

        let client = reqwest::Client::new();
        let response = client
            .get(format!("{}/test", server.url()))
            .send()
            .await
            .unwrap();

        let http_client =
            HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let result = http_client
            .error_for_response(response)
            .await;

        mock.assert();
        assert!(matches!(result, Err(RPCError::RateLimited(_))));
        if let Err(RPCError::RateLimited(retry_after)) = result {
            assert!(retry_after.is_some());
        }
    }

    #[tokio::test]
    async fn test_error_for_response_rate_limited_no_header() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/test")
            .with_status(429)
            .create_async()
            .await;

        let client = reqwest::Client::new();
        let response = client
            .get(format!("{}/test", server.url()))
            .send()
            .await
            .unwrap();

        let http_client =
            HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let result = http_client
            .error_for_response(response)
            .await;

        mock.assert();
        assert!(matches!(result, Err(RPCError::RateLimited(None))));
    }

    #[tokio::test]
    async fn test_error_for_response_server_errors() {
        let test_cases =
            vec![(502, "Bad Gateway"), (503, "Service Unavailable"), (504, "Gateway Timeout")];

        for (status_code, expected_body) in test_cases {
            let mut server = Server::new_async().await;
            let mock = server
                .mock("GET", "/test")
                .with_status(status_code)
                .with_body(expected_body)
                .create_async()
                .await;

            let client = reqwest::Client::new();
            let response = client
                .get(format!("{}/test", server.url()))
                .send()
                .await
                .unwrap();

            let http_client =
                HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                    .unwrap()
                    .with_test_backoff_policy();
            let result = http_client
                .error_for_response(response)
                .await;

            mock.assert();
            assert!(matches!(result, Err(RPCError::ServerUnreachable(_))));
            if let Err(RPCError::ServerUnreachable(body)) = result {
                assert_eq!(body, expected_body);
            }
        }
    }

    #[tokio::test]
    async fn test_error_for_response_success() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/test")
            .with_status(200)
            .with_body("success")
            .create_async()
            .await;

        let client = reqwest::Client::new();
        let response = client
            .get(format!("{}/test", server.url()))
            .send()
            .await
            .unwrap();

        let http_client =
            HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let result = http_client
            .error_for_response(response)
            .await;

        mock.assert();
        assert!(result.is_ok());

        let response = result.unwrap();
        assert_eq!(response.status(), 200);
    }

    #[tokio::test]
    async fn test_handle_error_for_backoff_server_unreachable() {
        let http_client =
            HttpRPCClient::new("http://localhost:8080", HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let error = RPCError::ServerUnreachable("Service down".to_string());

        let backoff_error = http_client
            .handle_error_for_backoff(error)
            .await;

        match backoff_error {
            backoff::Error::Transient { err: RPCError::ServerUnreachable(msg), retry_after } => {
                assert_eq!(msg, "Service down");
                assert_eq!(retry_after, Some(Duration::from_millis(50))); // Fast test duration
            }
            backoff::Error::Permanent(_) | backoff::Error::Transient { .. } => {
                panic!("Expected transient error for ServerUnreachable")
            }
        }
    }

    #[tokio::test]
    async fn test_handle_error_for_backoff_rate_limited_with_retry_after() {
        let http_client =
            HttpRPCClient::new("http://localhost:8080", HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let future_time = SystemTime::now() + Duration::from_secs(30);
        let error = RPCError::RateLimited(Some(future_time));

        let backoff_error = http_client
            .handle_error_for_backoff(error)
            .await;

        match backoff_error {
            backoff::Error::Transient { err: RPCError::RateLimited(retry_after), .. } => {
                assert_eq!(retry_after, Some(future_time));
            }
            backoff::Error::Permanent(_) | backoff::Error::Transient { .. } => {
                panic!("Expected transient error for RateLimited")
            }
        }

        // Verify that retry_after was stored in the client state
        let stored_retry_after = http_client.retry_after.read().await;
        assert_eq!(*stored_retry_after, Some(future_time));
    }

    #[tokio::test]
    async fn test_handle_error_for_backoff_rate_limited_no_retry_after() {
        let http_client =
            HttpRPCClient::new("http://localhost:8080", HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let error = RPCError::RateLimited(None);

        let backoff_error = http_client
            .handle_error_for_backoff(error)
            .await;

        match backoff_error {
            backoff::Error::Transient { err: RPCError::RateLimited(None), .. } => {
                // This is expected - no retry-after still allows retries with default policy
            }
            backoff::Error::Permanent(_) | backoff::Error::Transient { .. } => {
                panic!("Expected transient error for RateLimited without retry-after")
            }
        }
    }

    #[tokio::test]
    async fn test_handle_error_for_backoff_other_errors() {
        let http_client =
            HttpRPCClient::new("http://localhost:8080", HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let error = RPCError::ParseResponse("Invalid JSON".to_string());

        let backoff_error = http_client
            .handle_error_for_backoff(error)
            .await;

        match backoff_error {
            backoff::Error::Permanent(RPCError::ParseResponse(msg)) => {
                assert_eq!(msg, "Invalid JSON");
            }
            backoff::Error::Permanent(_) | backoff::Error::Transient { .. } => {
                panic!("Expected permanent error for ParseResponse")
            }
        }
    }

    #[tokio::test]
    async fn test_wait_until_retry_after_no_retry_time() {
        let http_client =
            HttpRPCClient::new("http://localhost:8080", HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();

        let start = std::time::Instant::now();
        http_client
            .wait_until_retry_after()
            .await;
        let elapsed = start.elapsed();

        // Should return immediately if no retry time is set
        assert!(elapsed < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn test_wait_until_retry_after_past_time() {
        let http_client =
            HttpRPCClient::new("http://localhost:8080", HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();

        // Set a retry time in the past
        let past_time = SystemTime::now() - Duration::from_secs(10);
        *http_client.retry_after.write().await = Some(past_time);

        let start = std::time::Instant::now();
        http_client
            .wait_until_retry_after()
            .await;
        let elapsed = start.elapsed();

        // Should return immediately if retry time is in the past
        assert!(elapsed < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn test_wait_until_retry_after_future_time() {
        let http_client =
            HttpRPCClient::new("http://localhost:8080", HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();

        // Set a retry time 100ms in the future
        let future_time = SystemTime::now() + Duration::from_millis(100);
        *http_client.retry_after.write().await = Some(future_time);

        let start = std::time::Instant::now();
        http_client
            .wait_until_retry_after()
            .await;
        let elapsed = start.elapsed();

        // Should wait approximately the specified duration
        assert!(elapsed >= Duration::from_millis(80)); // Allow some tolerance
        assert!(elapsed <= Duration::from_millis(200)); // Upper bound for test stability
    }

    #[tokio::test]
    async fn test_make_post_request_success() {
        let mut server = Server::new_async().await;
        let server_resp = r#"{"success": true}"#;

        let mock = server
            .mock("POST", "/test")
            .with_status(200)
            .with_body(server_resp)
            .create_async()
            .await;

        let http_client =
            HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let request_body = serde_json::json!({"test": "data"});
        let uri = format!("{}/test", server.url());

        let result = http_client
            .make_post_request(&request_body, &uri, None)
            .await;

        mock.assert();
        assert!(result.is_ok());

        let response = result.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), server_resp);
    }

    #[tokio::test]
    async fn test_make_post_request_retry_on_server_error() {
        let mut server = Server::new_async().await;
        // First request fails with 503, second succeeds
        let error_mock = server
            .mock("POST", "/test")
            .with_status(503)
            .with_body("Service Unavailable")
            .expect(1)
            .create_async()
            .await;

        let success_mock = server
            .mock("POST", "/test")
            .with_status(200)
            .with_body(r#"{"success": true}"#)
            .expect(1)
            .create_async()
            .await;

        let http_client =
            HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let request_body = serde_json::json!({"test": "data"});
        let uri = format!("{}/test", server.url());

        let result = http_client
            .make_post_request(&request_body, &uri, None)
            .await;

        error_mock.assert();
        success_mock.assert();
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_make_post_request_respect_retry_after_header() {
        let mut server = Server::new_async().await;

        // First request returns 429 with retry-after, second succeeds
        let rate_limit_mock = server
            .mock("POST", "/test")
            .with_status(429)
            .with_header("Retry-After", "1") // 1 second
            .expect(1)
            .create_async()
            .await;

        let success_mock = server
            .mock("POST", "/test")
            .with_status(200)
            .with_body(r#"{"success": true}"#)
            .expect(1)
            .create_async()
            .await;

        let http_client =
            HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let request_body = serde_json::json!({"test": "data"});
        let uri = format!("{}/test", server.url());

        let start = std::time::Instant::now();
        let result = http_client
            .make_post_request(&request_body, &uri, None)
            .await;
        let elapsed = start.elapsed();

        rate_limit_mock.assert();
        success_mock.assert();
        assert!(result.is_ok());

        // Should have waited at least 1 second due to retry-after header
        assert!(elapsed >= Duration::from_millis(900)); // Allow some tolerance
        assert!(elapsed <= Duration::from_millis(2000)); // Upper bound for test stability
    }

    #[rstest]
    #[case::block_before_the_plan_window("version is older than the 5 minute limit on this plan")]
    #[case::block_not_stored("Could not find Block with id `Number((Ethereum, 101))`!")]
    #[case::block_not_received_yet(
        "Could not find Version with id `Block(Number((Ethereum, 101)))`!"
    )]
    #[tokio::test]
    async fn test_answer_without_the_requested_block_asks_for_a_later_one(#[case] body: &str) {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("POST", "/v1/protocol_state")
            .with_status(404)
            .with_body(body)
            .create_async()
            .await;
        let client =
            HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default()).unwrap();

        let result = client
            .get_protocol_states(ProtocolStatesParams::new(Chain::Ethereum, "uniswap_v2"))
            .await;

        assert!(matches!(result, Err(RPCError::StaleBlock(_))), "{result:?}");
    }

    #[tokio::test]
    async fn test_make_post_request_permanent_error() {
        let mut server = Server::new_async().await;

        let mock = server
            .mock("POST", "/test")
            .with_status(400) // Bad Request - should not be retried
            .with_body("Bad Request")
            .expect(1)
            .create_async()
            .await;

        let http_client =
            HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let request_body = serde_json::json!({"test": "data"});
        let uri = format!("{}/test", server.url());

        let result = http_client
            .make_post_request(&request_body, &uri, None)
            .await;

        mock.assert();
        assert!(result.is_ok()); // 400 doesn't trigger retry logic, just returns the response

        let response = result.unwrap();
        assert_eq!(response.status(), 400);
    }

    #[tokio::test]
    async fn test_concurrent_requests_with_different_retry_after() {
        let mut server = Server::new_async().await;

        // First request gets rate limited with 1 second retry-after
        let rate_limit_mock_1 = server
            .mock("POST", "/test1")
            .with_status(429)
            .with_header("Retry-After", "1")
            .expect(1)
            .create_async()
            .await;

        // Second request gets rate limited with 2 second retry-after
        let rate_limit_mock_2 = server
            .mock("POST", "/test2")
            .with_status(429)
            .with_header("Retry-After", "2")
            .expect(1)
            .create_async()
            .await;

        // Success mocks for retries
        let success_mock_1 = server
            .mock("POST", "/test1")
            .with_status(200)
            .with_body(r#"{"result": "success1"}"#)
            .expect(1)
            .create_async()
            .await;

        let success_mock_2 = server
            .mock("POST", "/test2")
            .with_status(200)
            .with_body(r#"{"result": "success2"}"#)
            .expect(1)
            .create_async()
            .await;

        let http_client =
            HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
                .unwrap()
                .with_test_backoff_policy();
        let request_body = serde_json::json!({"test": "data"});

        let uri1 = format!("{}/test1", server.url());
        let uri2 = format!("{}/test2", server.url());

        // Start both requests concurrently
        let start = std::time::Instant::now();
        let (result1, result2) = tokio::join!(
            http_client.make_post_request(&request_body, &uri1, None),
            http_client.make_post_request(&request_body, &uri2, None)
        );
        let elapsed = start.elapsed();

        rate_limit_mock_1.assert();
        rate_limit_mock_2.assert();
        success_mock_1.assert();
        success_mock_2.assert();

        assert!(result1.is_ok());
        assert!(result2.is_ok());

        // Both requests should succeed, but the second should take longer due to the 2s retry-after
        // The total time should be at least 2 seconds since the shared retry_after state
        // gets updated by both requests
        assert!(elapsed >= Duration::from_millis(1800)); // Allow some tolerance
        assert!(elapsed <= Duration::from_millis(3000)); // Upper bound

        // Check the final retry_after state - should be the latest (higher) value
        let final_retry_after = http_client.retry_after.read().await;
        assert!(final_retry_after.is_some());

        // The retry_after should be set to the latest (higher) value from the two requests
        if let Some(retry_time) = *final_retry_after {
            // The retry_after time might be in the past now since we waited,
            // but it should be reasonable (not too far in past/future)
            let now = SystemTime::now();
            let diff = if retry_time > now {
                retry_time.duration_since(now).unwrap()
            } else {
                now.duration_since(retry_time).unwrap()
            };

            // Should be within a reasonable range (the 2s retry-after plus some buffer)
            assert!(diff <= Duration::from_secs(3), "Retry time difference too large: {:?}", diff);
        }
    }

    #[tokio::test]
    async fn test_get_snapshots() {
        let mut server = Server::new_async().await;

        // Mock protocol states response
        let protocol_states_resp = r#"
        {
            "states": [
                {
                    "component_id": "component1",
                    "attributes": {
                        "attribute_1": "0x00000000000003e8"
                    },
                    "balances": {
                        "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2": "0x01f4"
                    }
                }
            ],
            "pagination": {
                "page": 0,
                "page_size": 100,
                "total": 1
            }
        }
        "#;

        // Mock contract state response
        let contract_state_resp = r#"
        {
            "accounts": [
                {
                    "chain": "ethereum",
                    "address": "0x1111111111111111111111111111111111111111",
                    "title": "",
                    "slots": {},
                    "native_balance": "0x01f4",
                    "token_balances": {},
                    "code": "0x00",
                    "code_hash": "0x5c06b7c5b3d910fd33bc2229846f9ddaf91d584d9b196e16636901ac3a77077e",
                    "balance_modify_tx": "0x0000000000000000000000000000000000000000000000000000000000000000",
                    "code_modify_tx": "0x0000000000000000000000000000000000000000000000000000000000000000",
                    "creation_tx": null
                }
            ],
            "pagination": {
                "page": 0,
                "page_size": 100,
                "total": 1
            }
        }
        "#;

        // Mock component TVL response
        let tvl_resp = r#"
        {
            "tvl": {
                "component1": 1000000.0
            },
            "pagination": {
                "page": 0,
                "page_size": 100,
                "total": 1
            }
        }
        "#;

        let protocol_states_mock = server
            .mock("POST", "/v1/protocol_state")
            .expect(1)
            .with_body(protocol_states_resp)
            .create_async()
            .await;

        let contract_state_mock = server
            .mock("POST", "/v1/contract_state")
            .expect(1)
            .with_body(contract_state_resp)
            .create_async()
            .await;

        let tvl_mock = server
            .mock("POST", "/v1/component_tvl")
            .expect(1)
            .with_body(tvl_resp)
            .create_async()
            .await;

        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let component = tycho_common::models::protocol::ProtocolComponent {
            id: "component1".to_string(),
            protocol_system: "test_protocol".to_string(),
            protocol_type_name: "test_type".to_string(),
            chain: Chain::Ethereum,
            tokens: vec![],
            contract_addresses: vec![
                Bytes::from_str("0x1111111111111111111111111111111111111111").unwrap()
            ],
            static_attributes: HashMap::new(),
            change: tycho_common::models::ChangeType::Creation,
            creation_tx: Bytes::from_str(
                "0x0000000000000000000000000000000000000000000000000000000000000000",
            )
            .unwrap(),
            created_at: chrono::Utc::now().naive_utc(),
        };

        let mut components = HashMap::new();
        components.insert("component1".to_string(), component);

        let contract_ids =
            vec![Bytes::from_str("0x1111111111111111111111111111111111111111").unwrap()];

        let request = SnapshotParameters::new(
            Chain::Ethereum,
            "test_protocol",
            &components,
            &contract_ids,
            12345,
        );

        let response = client
            .get_snapshots(&request, None, RPC_CLIENT_CONCURRENCY)
            .await
            .expect("get snapshots");

        // Verify all mocks were called
        protocol_states_mock.assert();
        contract_state_mock.assert();
        tvl_mock.assert();

        // Assert states
        assert_eq!(response.states.len(), 1);
        assert!(response
            .states
            .contains_key("component1"));

        // Check that the state has the expected TVL
        let component_state = response
            .states
            .get("component1")
            .unwrap();
        assert_eq!(component_state.component_tvl, Some(1000000.0));

        // Assert VM storage
        assert_eq!(response.vm_storage.len(), 1);
        let contract_addr = Bytes::from_str("0x1111111111111111111111111111111111111111").unwrap();
        assert!(response
            .vm_storage
            .contains_key(&contract_addr));
    }

    #[tokio::test]
    async fn test_get_snapshots_requests_tvl_of_its_protocol() {
        let mut server = Server::new_async().await;
        let states_mock = server
            .mock("POST", "/v1/protocol_state")
            .expect_at_least(1)
            .with_body(r#"{"states": [], "pagination": {"page": 0, "page_size": 100, "total": 0}}"#)
            .create_async()
            .await;
        // A request without the protocol matches no mock, and the server answers it with 501.
        let tvl_mock = server
            .mock("POST", "/v1/component_tvl")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "protocol_system": "uniswap_v2"
            })))
            .expect(2)
            .with_body(r#"{"tvl": {}, "pagination": {"page": 0, "page_size": 100, "total": 0}}"#)
            .create_async()
            .await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");
        let components: HashMap<_, _> = (0..150)
            .map(|i| {
                let id = format!("component_{i}");
                let component = tycho_common::models::protocol::ProtocolComponent {
                    id: id.clone(),
                    protocol_system: "uniswap_v2".to_string(),
                    chain: Chain::Ethereum,
                    ..Default::default()
                };
                (id, component)
            })
            .collect();
        let request =
            SnapshotParameters::new(Chain::Ethereum, "uniswap_v2", &components, &[], 12345)
                .include_tvl(true);

        client
            .get_snapshots(&request, None, RPC_CLIENT_CONCURRENCY)
            .await
            .expect("get snapshots");

        states_mock.assert_async().await;
        tvl_mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_get_snapshots_empty_components() {
        let server = Server::new_async().await;
        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let components = HashMap::new();
        let contract_ids = vec![];

        let request = SnapshotParameters::new(
            Chain::Ethereum,
            "test_protocol",
            &components,
            &contract_ids,
            12345,
        );

        let response = client
            .get_snapshots(&request, None, RPC_CLIENT_CONCURRENCY)
            .await
            .expect("get snapshots");

        // Should return empty response without making any requests
        assert!(response.states.is_empty());
        assert!(response.vm_storage.is_empty());
    }

    #[tokio::test]
    async fn test_get_snapshots_without_tvl() {
        let mut server = Server::new_async().await;

        let protocol_states_resp = r#"
        {
            "states": [
                {
                    "component_id": "component1",
                    "attributes": {},
                    "balances": {}
                }
            ],
            "pagination": {
                "page": 0,
                "page_size": 100,
                "total": 1
            }
        }
        "#;

        let protocol_states_mock = server
            .mock("POST", "/v1/protocol_state")
            .expect(1)
            .with_body(protocol_states_resp)
            .create_async()
            .await;

        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        // Create test component
        let component = tycho_common::models::protocol::ProtocolComponent {
            id: "component1".to_string(),
            protocol_system: "test_protocol".to_string(),
            protocol_type_name: "test_type".to_string(),
            chain: Chain::Ethereum,
            tokens: vec![],
            contract_addresses: vec![],
            static_attributes: HashMap::new(),
            change: tycho_common::models::ChangeType::Creation,
            creation_tx: Bytes::from_str(
                "0x0000000000000000000000000000000000000000000000000000000000000000",
            )
            .unwrap(),
            created_at: chrono::Utc::now().naive_utc(),
        };

        let mut components = HashMap::new();
        components.insert("component1".to_string(), component);
        let contract_ids = vec![];

        let request = SnapshotParameters::new(
            Chain::Ethereum,
            "test_protocol",
            &components,
            &contract_ids,
            12345,
        )
        .include_balances(false)
        .include_tvl(false);

        let response = client
            .get_snapshots(&request, None, RPC_CLIENT_CONCURRENCY)
            .await
            .expect("get snapshots");

        // Verify only necessary mocks were called
        protocol_states_mock.assert();
        // No contract_state_mock.assert() since contract_ids is empty
        // No tvl_mock.assert() since include_tvl is false

        assert_eq!(response.states.len(), 1);
        // Check that TVL is None since we didn't request it
        let component_state = response
            .states
            .get("component1")
            .unwrap();
        assert_eq!(component_state.component_tvl, None);
    }

    #[tokio::test]
    async fn test_compression_enabled() {
        let mut server = Server::new_async().await;
        let server_resp = GET_CONTRACT_STATE_RESP;

        // Compress the response using zstd
        let compressed_body =
            zstd::encode_all(server_resp.as_bytes(), 0).expect("compression failed");

        let mocked_server = server
            .mock("POST", "/v1/contract_state")
            .expect(1)
            .with_header("Content-Encoding", "zstd")
            .with_body(compressed_body)
            .create_async()
            .await;

        // Create client with compression enabled
        let client = HttpRPCClient::new(
            server.url().as_str(),
            HttpRPCClientOptions::new().with_compression(true),
        )
        .expect("create client");

        let response = client
            .get_contract_state(ContractStateParams::new(Chain::Ethereum, "uniswap_v2"))
            .await
            .expect("get state");
        let accounts = response;

        mocked_server.assert();
        assert_eq!(accounts.data().len(), 1);
        assert_eq!(accounts.data()[0].native_balance, Bytes::from(500u16.to_be_bytes()));
    }

    #[tokio::test]
    async fn test_compression_disabled() {
        let mut server = Server::new_async().await;
        let server_resp = GET_CONTRACT_STATE_RESP;

        // Verify client does NOT send Accept-Encoding: zstd when compression is disabled
        // Instead, server should receive request without compression headers
        let mocked_server = server
            .mock("POST", "/v1/contract_state")
            .expect(1)
            .match_header("Accept-Encoding", mockito::Matcher::Missing)
            .with_status(200)
            .with_body(server_resp)
            .create_async()
            .await;

        // Create client with compression disabled
        let client = HttpRPCClient::new(
            server.url().as_str(),
            HttpRPCClientOptions::new().with_compression(false),
        )
        .expect("create client");

        let response = client
            .get_contract_state(ContractStateParams::new(Chain::Ethereum, "uniswap_v2"))
            .await
            .expect("get state");
        let accounts = response;

        // Verify the mock was called (client sent request without Accept-Encoding header)
        mocked_server.assert();
        assert_eq!(accounts.data().len(), 1);
        assert_eq!(accounts.data()[0].native_balance, Bytes::from(500u16.to_be_bytes()));
    }

    #[rstest]
    #[case::single_page(2, 1000)]
    #[case::multiple_pages_within_concurrency(10, 2)]
    #[case::exceeds_concurrency_limit(60, 2)]
    #[tokio::test]
    async fn test_get_all_tokens_pagination_and_concurrency(
        #[case] total_tokens: usize,
        #[case] page_size: usize,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let allowed_concurrency = 10;

        let concurrent_requests = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));

        let mut server = Server::new_async().await;

        let total_pages = total_tokens.div_ceil(page_size);

        // Mock all required pages
        for page in 0..total_pages {
            let concurrent = concurrent_requests.clone();
            let max_conc = max_concurrent.clone();

            let tokens_in_page = {
                let start_idx = page * page_size;
                let end_idx = ((page + 1) * page_size).min(total_tokens);
                (start_idx..end_idx)
                    .map(|i| {
                        format!(
                            r#"{{
                            "chain": "ethereum",
                            "address": "0x{i:040x}",
                            "symbol": "TOKEN_{i}",
                            "decimals": 18,
                            "tax": 0,
                            "gas": [30000],
                            "quality": 100
                        }}"#
                        )
                    })
                    .collect::<Vec<_>>()
            };

            let tokens_json = tokens_in_page.join(",");
            let response = format!(
                r#"{{
                    "tokens": [{tokens_json}],
                    "pagination": {{
                        "page": {page},
                        "page_size": {page_size},
                        "total": {total_tokens}
                    }}
                }}"#,
            );

            server
                .mock("POST", "/v1/tokens")
                .expect(1)
                .with_chunked_body(move |w| {
                    // Track concurrent requests
                    let current = concurrent.fetch_add(1, Ordering::SeqCst);
                    max_conc.fetch_max(current + 1, Ordering::SeqCst);

                    // Simulate some work to increase likelihood of concurrent requests
                    std::thread::sleep(Duration::from_millis(10));

                    concurrent.fetch_sub(1, Ordering::SeqCst);

                    w.write_all(response.as_bytes())
                })
                .create_async()
                .await;
        }

        let client = HttpRPCClient::new(server.url().as_str(), HttpRPCClientOptions::default())
            .expect("create client");

        let tokens = client
            .get_all_tokens(
                AllTokensParams::new(Chain::Ethereum, allowed_concurrency)
                    .with_chunk_size(page_size),
            )
            .await
            .expect("get all tokens");

        // Verify concurrency was respected
        let max = max_concurrent.load(Ordering::SeqCst);
        let expected_max_concurrency = total_pages
            .saturating_sub(1)
            .min(allowed_concurrency);
        assert!(
            max <= allowed_concurrency,
            "Expected max concurrent requests <= {allowed_concurrency}, got {max}"
        );

        // For cases with multiple pages, verify we actually used concurrency
        if total_pages > 1 && expected_max_concurrency > 1 {
            assert!(
                max > 0,
                "Expected some concurrent requests for multi-page response, got {max}"
            );
        }

        // Verify we got all expected tokens
        assert_eq!(
            tokens.len(),
            total_tokens,
            "Expected {total_tokens} tokens, got {}",
            tokens.len()
        );

        // Verify tokens are in the expected order
        for (i, token) in tokens.iter().enumerate() {
            assert_eq!(token.symbol, format!("TOKEN_{i}"), "Token at index {i} has wrong symbol");
        }
    }
}
