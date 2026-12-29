use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use async_trait::async_trait;
use deepsize::DeepSizeOf;
use mockall::automock;
use prost::DecodeError;
use thiserror::Error;
use tycho_common::{
    models::{
        blockchain::{Block, BlockAggregatedChanges, BlockScoped},
        contract::AccountBalance,
        protocol::ComponentBalance,
        Address, BlockHash, ComponentId, ExtractorIdentity, MergeError,
    },
    storage::StorageError,
    Bytes,
};

use crate::{
    extractor::{
        dynamic_contract_indexer::cache::DCICacheError,
        models::BlockChanges,
        reorg_buffer::{
            AccountStateIdType, AccountStateKeyType, AccountStateValueType, ProtocolStateIdType,
            ProtocolStateKeyType, ProtocolStateValueType, StateUpdateBufferEntry,
        },
    },
    pb::sf::substreams::{
        rpc::v2::{BlockScopedData, BlockUndoSignal, ModulesProgress},
        v1::Clock,
    },
};

pub mod chain_state;
mod dynamic_contract_indexer;
pub mod factory;
pub mod models;
pub mod pause;
pub mod post_processors;
pub mod protocol_cache;
pub mod protocol_extractor;
pub mod reorg_buffer;
pub mod runner;
pub mod supervisor;
pub mod token_analysis_cron;
mod u256_num;
pub mod writer_status;

#[cfg(test)]
mod protobuf_conversion_tests;

#[derive(Error, Debug, PartialEq)]
#[expect(clippy::enum_variant_names, reason = "public API; renaming is a breaking change")]
pub enum ExtractionError {
    #[error("Extractor setup failed: {0}")]
    Setup(String),
    #[error("Failed to decode: {0}")]
    DecodeError(String),
    #[error("Protobuf error: {0}")]
    ProtobufError(#[from] DecodeError),
    #[error("Can't decode an empty message")]
    Empty,
    #[error("Unexpected extraction error: {0}")]
    Unknown(String),
    #[error("Storage failure: {0}")]
    Storage(#[from] StorageError),
    #[error("Stream errored: {0}")]
    SubstreamsError(String),
    #[error("Service error: {0}")]
    ServiceError(String),
    #[error("Merge error: {0}")]
    MergeError(#[from] MergeError),
    #[error("Reorg buffer error: {0}")]
    ReorgBufferError(String),
    #[error("Partial block buffer error: {0}")]
    PartialBlockBufferError(String),
    #[error("Tracing error: {0}")]
    TracingError(String),
    #[error("Account extraction error: {0}")]
    AccountExtractionError(String),
    #[error("DCI cache error: {0}")]
    DCICacheError(#[from] DCICacheError),
    /// The process became the leader, and the extractor's DCI state comes from its own traces,
    /// which can differ from the traces of the former leader. The extractor must be built again
    /// from the database before it commits.
    #[error("Extractor {0} must restart from the database cursor to take over commits")]
    RestartToTakeOver(String),
}

impl ExtractionError {
    /// Returns a static label for each variant, used as a Prometheus metric label.
    pub fn variant_name(&self) -> &'static str {
        match self {
            Self::Setup(_) => "setup",
            Self::DecodeError(_) => "decode",
            Self::ProtobufError(_) => "protobuf",
            Self::Empty => "empty",
            Self::Unknown(_) => "unknown",
            Self::Storage(_) => "storage",
            Self::SubstreamsError(_) => "substreams",
            Self::ServiceError(_) => "service",
            Self::MergeError(_) => "merge",
            Self::ReorgBufferError(_) => "reorg_buffer",
            Self::PartialBlockBufferError(_) => "partial_block_buffer",
            Self::TracingError(_) => "tracing",
            Self::AccountExtractionError(_) => "account_extraction",
            Self::DCICacheError(_) => "dci_cache",
            Self::RestartToTakeOver(_) => "restart_to_take_over",
        }
    }
}

impl From<tycho_protobuf::error::DecodeError> for ExtractionError {
    fn from(e: tycho_protobuf::error::DecodeError) -> Self {
        match e {
            tycho_protobuf::error::DecodeError::Empty => Self::Empty,
            tycho_protobuf::error::DecodeError::Decode(msg) => Self::DecodeError(msg),
        }
    }
}

#[derive(Error, Debug)]
pub enum RPCError {
    #[error("RPC setup error: {0}")]
    SetupError(String),
    #[error("RPC error: {0}")]
    RequestError(String),
}

pub type ExtractorMsg = Arc<BlockAggregatedChanges>;

/// Messages delivered to extractor subscribers over their subscription channel.
///
/// Every subscriber (`PendingDeltas`, WebSocket clients, ...) receives the same commands and
/// decides for itself how to react to a restart. Sending `ExtractorRestarted` on the same
/// channel as `Block` messages gives an ordering guarantee: it always arrives after every
/// `Block` message the runner sent before it stopped.
#[derive(Clone)]
pub enum DeltaCommand {
    Block(ExtractorMsg),
    ExtractorRestarted(String),
}

#[automock]
#[async_trait]
pub trait Extractor: Send + Sync {
    /// Returns the unique identity of this extractor.
    fn get_id(&self) -> ExtractorIdentity;

    /// Ensures all protocol types this extractor needs are registered in
    /// storage. Safe to call multiple times.
    ///
    /// # Errors
    /// Returns an [`ExtractionError`] if the protocol types could not be persisted.
    async fn ensure_protocol_types(&self) -> Result<(), ExtractionError>;

    /// Returns the current stream cursor, or an empty string if no block has
    /// been processed yet. At startup this reflects the last persisted cursor;
    /// during runtime it advances with every incoming block.
    async fn get_cursor(&self) -> String;

    /// Returns the last block processed by this extractor, or `None` if no
    /// block has been processed yet. At startup this reflects the last
    /// persisted block; during runtime it advances with every incoming block.
    async fn get_last_processed_block(&self) -> Option<Block>;

    /// Processes a single block-scoped data message from the source stream.
    async fn handle_tick_scoped_data(
        &self,
        inp: BlockScopedData,
    ) -> Result<Option<ExtractorMsg>, ExtractionError>;

    /// Drains the partial block buffer and processes the accumulated block as a full block.
    /// The runner calls this when it has sent the last partial for a block.
    async fn collect_and_process_full_block(
        &self,
        cursor: String,
        final_block_height: u64,
        clock: Option<Clock>,
    ) -> Result<Option<ExtractorMsg>, ExtractionError>;

    /// Processes a chain reorg signal.
    async fn handle_revert(
        &self,
        inp: BlockUndoSignal,
    ) -> Result<Option<ExtractorMsg>, ExtractionError>;

    /// Processes a progress report from the source stream.
    async fn handle_progress(&self, inp: ModulesProgress) -> Result<(), ExtractionError>;

    /// Waits until the extractor can take another block from the source stream.
    ///
    /// Returns at once unless the extractor keeps blocks in memory for another process to
    /// write and already holds as many as it may.
    async fn wait_for_capacity(&self);

    /// Prepares the extractor to stop.
    ///
    /// Finishes the work that would otherwise be lost, or redone by the next process, and
    /// returns once that work is done. The extractor processes no further blocks afterwards.
    ///
    /// # Errors
    /// Returns an [`ExtractionError`] if part of that work fails. The stream cursor in the
    /// database then still marks where the next process resumes.
    async fn shutdown(&self) -> Result<(), ExtractionError>;

    /// Waits until the last queued commit ended. A failed extractor calls it before the next one
    /// reads the cursor. Writes nothing new.
    ///
    /// # Errors
    /// Returns the [`ExtractionError`] the commit failed with.
    async fn join_queued_commit(&self) -> Result<(), ExtractionError>;

    /// Writes every block the extractor holds, once its stream reached the stop block and sends
    /// no more, and returns once the database holds them. Writes nothing while the extractor
    /// follows a leader, which writes those blocks.
    ///
    /// # Errors
    /// Returns [`ExtractionError::ReorgBufferError`] and writes nothing when a held block is not
    /// final yet, or when the leader has not committed the last block yet. Returns another
    /// [`ExtractionError`] when a write fails.
    async fn finish_at_stop_block(&self) -> Result<(), ExtractionError>;
}

#[automock]
#[async_trait]
pub trait ExtractorExtension: Send + Sync {
    /// Process a block update message and update it in-place.
    async fn process_block_update(
        &mut self,
        block_changes: &mut BlockChanges,
    ) -> Result<(), ExtractionError>;

    /// Process a revert
    async fn process_revert(&mut self, target_block: &BlockHash) -> Result<(), ExtractionError>;

    /// Returns the approximate size of the internal cache used by this extension, in bytes.
    fn cache_size(&self) -> usize;

    /// Emits granular cache metrics (per-sub-cache size, key counts, top tracked contracts).
    fn emit_cache_metrics(&self, _chain: &str, _extractor: &str) {}
}

/// Wrapper to carry a cursor along with another struct.
#[derive(Debug, DeepSizeOf)]
pub(crate) struct BlockUpdateWithCursor<B: std::fmt::Debug> {
    block_update: B,
    cursor: String,
}

impl<B: std::fmt::Debug + DeepSizeOf> BlockUpdateWithCursor<B> {
    pub(crate) fn new(block_update: B, cursor: String) -> Self {
        Self { block_update, cursor }
    }

    pub(crate) fn cursor(&self) -> &String {
        &self.cursor
    }

    pub(crate) fn block_update(&self) -> &B {
        &self.block_update
    }
}

impl<B> BlockScoped for BlockUpdateWithCursor<B>
where
    B: BlockScoped + std::fmt::Debug,
{
    fn block(&self) -> Block {
        self.block_update.block()
    }
}

impl<B> StateUpdateBufferEntry for BlockUpdateWithCursor<B>
where
    B: StateUpdateBufferEntry,
{
    fn get_filtered_component_balance_update(
        &self,
        keys: Vec<(&String, &Bytes)>,
    ) -> HashMap<(String, Bytes), ComponentBalance> {
        self.block_update
            .get_filtered_component_balance_update(keys)
    }

    fn get_filtered_account_balance_update(
        &self,
        keys: Vec<(&Address, &Address)>,
    ) -> HashMap<(Address, Address), AccountBalance> {
        self.block_update
            .get_filtered_account_balance_update(keys)
    }

    fn get_filtered_protocol_state_update(
        &self,
        keys: Vec<(&ProtocolStateIdType, &ProtocolStateKeyType)>,
    ) -> HashMap<(ProtocolStateIdType, ProtocolStateKeyType), ProtocolStateValueType> {
        self.block_update
            .get_filtered_protocol_state_update(keys)
    }

    fn get_filtered_account_state_update(
        &self,
        keys: Vec<(&AccountStateIdType, &AccountStateKeyType)>,
    ) -> HashMap<(AccountStateIdType, AccountStateKeyType), AccountStateValueType> {
        self.block_update
            .get_filtered_account_state_update(keys)
    }

    fn get_filtered_protocol_components(&self, ids: &HashSet<ComponentId>) -> HashSet<ComponentId> {
        self.block_update
            .get_filtered_protocol_components(ids)
    }
}
