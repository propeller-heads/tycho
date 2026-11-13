use std::{
    collections::{HashMap, HashSet, VecDeque},
    num::NonZeroUsize,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use async_trait::async_trait;
use chrono::NaiveDateTime;
use diesel_async::{
    pooled_connection::deadpool::Pool, scoped_futures::ScopedFutureExt, AsyncConnection,
    AsyncPgConnection,
};
use lru::LruCache;
use tokio::{
    sync::{mpsc, oneshot, Mutex},
    task::JoinHandle,
};
use tracing::{debug, error, info, info_span, instrument, trace, warn, Instrument};
use tycho_common::{
    models::{
        self,
        blockchain::{
            Block, EntryPoint, EntryPointWithTracingParams, TracedEntryPoint, TracedEntryPoints,
            TracingParams, TracingResult, Transaction,
        },
        contract::{Account, AccountBalance, AccountDelta},
        protocol::{
            ComponentBalance, ComponentPause, PauseRecord, ProtocolComponent,
            ProtocolComponentState, ProtocolComponentStateDelta, QualityRange, UnpauseRecord,
        },
        token::Token,
        Address, Chain, ComponentId, ContractId, EntryPointId, ExtractionState, PaginationParams,
        ProtocolSystem, ProtocolType, TxHash,
    },
    storage::{
        BlockIdentifier, BlockOrTimestamp, CatchUpRead, ChainGateway, CommitWatermark,
        ComponentPauseGateway, ContractStateGateway, EntryPointFilter, EntryPointGateway,
        ExtractionStateGateway, ExtractorCursor, Gateway, ProtocolGateway, StateSnapshot,
        StateSnapshotGateway, StorageError, Version, WithTotal,
    },
    Bytes,
};

use super::{
    is_transaction_conflict,
    pool::{self, PooledConnection, EXTRACTION_POOL},
    snapshot::{bound_snapshot_reads, snapshot_transaction},
    writer_epoch, PostgresError, PostgresGateway,
};

/// Represents different types of database write operations.
#[derive(PartialEq, Clone, Debug)]
pub(crate) enum WriteOp {
    // Simply merge
    UpsertBlock(Vec<models::blockchain::Block>),
    // Simply merge
    UpsertTx(Vec<models::blockchain::Transaction>),
    // Simply keep last
    SaveExtractionState(ExtractionState),
    // Support saving a batch
    InsertContract(Vec<models::contract::Account>),
    // Simply merge
    UpdateContracts(Vec<(TxHash, models::contract::AccountDelta)>),
    // Simply merge
    InsertAccountBalances(Vec<models::contract::AccountBalance>),
    // Simply merge
    InsertProtocolComponents(Vec<models::protocol::ProtocolComponent>),
    // Simply merge
    InsertTokens(Vec<models::token::Token>),
    // Currently unused but supported, please see `CacheGateway.update_tokens` docs.
    #[expect(
        dead_code,
        reason = "handled by the cache writer but never constructed by the gateway"
    )]
    UpdateTokens(Vec<models::token::Token>),
    // Simply merge; after the tokens they belong to
    UpsertTokenAnalyses(Vec<(Address, models::token::TokenAnalysis)>),
    // Simply merge
    InsertComponentBalances(Vec<models::protocol::ComponentBalance>),
    // Simply merge
    UpsertProtocolState(Vec<(TxHash, models::protocol::ProtocolComponentStateDelta)>),
    // Simply merge
    InsertEntryPoints(HashMap<models::ComponentId, HashSet<models::blockchain::EntryPoint>>),
    // Simply merge
    InsertEntryPointTracingParams(
        HashMap<models::EntryPointId, HashSet<(TracingParams, ComponentId)>>,
    ),
    // Simply merge
    UpsertTracedEntryPoints(Vec<models::blockchain::TracedEntryPoint>),
}

impl WriteOp {
    fn variant_name(&self) -> &'static str {
        match self {
            WriteOp::UpsertBlock(_) => "UpsertBlock",
            WriteOp::UpsertTx(_) => "UpsertTx",
            WriteOp::SaveExtractionState(_) => "SaveExtractionState",
            WriteOp::InsertContract(_) => "InsertContract",
            WriteOp::UpdateContracts(_) => "UpdateContracts",
            WriteOp::InsertAccountBalances(_) => "InsertAccountBalances",
            WriteOp::InsertProtocolComponents(_) => "InsertProtocolComponents",
            WriteOp::InsertTokens(_) => "InsertTokens",
            WriteOp::UpdateTokens(_) => "UpdateTokens",
            WriteOp::UpsertTokenAnalyses(_) => "UpsertTokenAnalyses",
            WriteOp::InsertComponentBalances(_) => "InsertComponentBalances",
            WriteOp::UpsertProtocolState(_) => "UpsertProtocolState",
            WriteOp::InsertEntryPoints(_) => "InsertEntryPoints",
            WriteOp::InsertEntryPointTracingParams(_) => "InsertEntryPointTracingParams",
            WriteOp::UpsertTracedEntryPoints(_) => "UpsertTracedEntryPoints",
        }
    }

    /// Position of the op in a flushed transaction. Each op runs after the ops whose rows its
    /// foreign keys reference.
    fn order_key(&self) -> usize {
        match self {
            WriteOp::UpsertBlock(_) => 0,
            WriteOp::UpsertTx(_) => 1,
            WriteOp::InsertContract(_) => 2,
            WriteOp::UpdateContracts(_) => 3,
            WriteOp::InsertTokens(_) => 4,
            WriteOp::UpdateTokens(_) => 5,
            WriteOp::UpsertTokenAnalyses(_) => 6,
            WriteOp::InsertAccountBalances(_) => 7,
            WriteOp::InsertProtocolComponents(_) => 8,
            WriteOp::InsertComponentBalances(_) => 9,
            WriteOp::UpsertProtocolState(_) => 10,
            WriteOp::InsertEntryPoints(_) => 11,
            WriteOp::InsertEntryPointTracingParams(_) => 12,
            WriteOp::UpsertTracedEntryPoints(_) => 13,
            WriteOp::SaveExtractionState(_) => 14,
        }
    }
}

#[derive(Debug)]
struct BlockRange {
    start: models::blockchain::Block,
    end: models::blockchain::Block,
}

impl BlockRange {
    fn new(start: &models::blockchain::Block, end: &models::blockchain::Block) -> Self {
        Self { start: start.clone(), end: end.clone() }
    }
}

impl std::fmt::Display for BlockRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{}, {}] - [{:#x}, {:#x}]",
            self.start.number, self.end.number, self.start.hash, self.end.hash
        )
    }
}

/// Which writes the executor runs first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritePriority {
    /// Blocks of an extractor at the chain head. Runs before any waiting backfill.
    Head,
    /// Blocks of an extractor that is still syncing historical blocks.
    Backfill,
}

/// Represents a transaction in the database, including the block information,
/// a list of operations to be performed, and a channel to send the result.
pub struct DBTransaction {
    block_range: BlockRange,
    priority: WritePriority,
    size: usize,
    operations: Vec<WriteOp>,
    tx: oneshot::Sender<Result<(), StorageError>>,
    /// Purely used to add an attribute to the span when the transaction is commited
    owner: Option<String>,
    /// Span of the caller that created this transaction, used to link the db_write span
    /// back to the originating trace across the channel boundary.
    caller_span: tracing::Span,
}

impl DBTransaction {
    /// Batch changes of the same kind.
    ///
    /// The final insertion order is determined via `WriteOp::order_key` and is fixed for all
    /// transaction.
    ///
    /// PERF: Use an array instead of a vec since the order is static.
    fn add_operation(&mut self, op: WriteOp) {
        for existing_op in self.operations.iter_mut() {
            match (existing_op, &op) {
                (WriteOp::UpsertBlock(l), WriteOp::UpsertBlock(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::UpsertTx(l), WriteOp::UpsertTx(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::SaveExtractionState(l), WriteOp::SaveExtractionState(r)) => {
                    l.clone_from(r);
                    return;
                }
                (WriteOp::InsertContract(l), WriteOp::InsertContract(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::UpdateContracts(l), WriteOp::UpdateContracts(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::InsertAccountBalances(l), WriteOp::InsertAccountBalances(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::InsertProtocolComponents(l), WriteOp::InsertProtocolComponents(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::InsertTokens(l), WriteOp::InsertTokens(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::UpdateTokens(l), WriteOp::InsertTokens(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::UpsertTokenAnalyses(l), WriteOp::UpsertTokenAnalyses(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::InsertComponentBalances(l), WriteOp::InsertComponentBalances(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::UpsertProtocolState(l), WriteOp::UpsertProtocolState(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                (WriteOp::InsertEntryPoints(l), WriteOp::InsertEntryPoints(r)) => {
                    for (component_id, entry_points) in r.iter() {
                        let entry = l
                            .entry(component_id.clone())
                            .or_insert_with(HashSet::new);
                        let len_before = entry.len();
                        entry.extend(entry_points.iter().cloned());
                        self.size += entry.len() - len_before;
                    }
                    return;
                }
                (
                    WriteOp::InsertEntryPointTracingParams(l),
                    WriteOp::InsertEntryPointTracingParams(r),
                ) => {
                    for (entry_point_id, params) in r.iter() {
                        let entry = l
                            .entry(entry_point_id.clone())
                            .or_insert_with(HashSet::new);
                        let len_before = entry.len();
                        entry.extend(params.iter().cloned());
                        self.size += entry.len() - len_before;
                    }
                    return;
                }
                (WriteOp::UpsertTracedEntryPoints(l), WriteOp::UpsertTracedEntryPoints(r)) => {
                    self.size += r.len();
                    l.extend(r.iter().cloned());
                    return;
                }
                _ => {}
            }
        }
        // not quite accurate but currently all WriteOps are created with a single entry.
        self.size += 1;
        self.operations.push(op);
    }
}

/// Represents different types of messages that can be sent to the DBCacheWriteExecutor.
pub enum DBCacheMessage {
    Write(DBTransaction),
}

/// Transactions waiting for the write executor. [`WritePriority::Head`] transactions leave first,
/// each priority in arrival order.
///
/// Unbounded, but each gateway instance waits for the result of its transaction before it sends
/// the next one, so the queue holds at most one transaction per instance.
#[derive(Default)]
struct WriteQueue {
    head: VecDeque<DBTransaction>,
    backfill: VecDeque<DBTransaction>,
}

impl WriteQueue {
    fn push(&mut self, transaction: DBTransaction) {
        match transaction.priority {
            WritePriority::Head => self.head.push_back(transaction),
            WritePriority::Backfill => self.backfill.push_back(transaction),
        }
    }

    fn pop(&mut self) -> Option<DBTransaction> {
        self.head
            .pop_front()
            .or_else(|| self.backfill.pop_front())
    }
}

/// Extractors can start transaction.
/// This will guarantee that a group of changes they provide is executed atomically.
///
/// The gateway keeps track of the blockchains progress.
/// A new transaction group finishes. This group has a block attached to it.
/// - If the block is old, we execute the transaction immediately.
/// - If the block is pending, we group the transaction with other transactions that finish before
///   we observe the next block.
///
/// # Write Cache
///
/// This struct handles writes in a centralised and sequential manner. It
/// provides a write-through cache through message passing. This means multiple
/// "writers" can send transactions of write operations simultaneously. Each of
/// those transactions is supposed to relate to a block. As soon as a new block
/// is observed, the currently pending changes are flushed to the database.
///
/// In case a new transaction with an older block comes in, the transaction is
/// immediately applied to the database.
///
/// In case the incoming transactions block is too far ahead / does not
/// connect with the last persisted block, an error is raised.
///
/// Transactions operations are deduplicated, but are executed as separate
/// database transactions therefore in case a transaction fails, it should not
/// affect any other pending transactions.
///
/// ## Deduplication
/// Block, transaction and revert operations are deduplicated. Meaning that if
/// they happen within a batch, they will only be sent once to the actual
/// database.
///
/// ## Design Decisions
/// The current design is bound to evm and diesel models. The bound is
/// purposefully kept somewhat decoupled but not entirely. The reason is to
/// ensure fast development but also have a path that shows how we could
/// decouple especially from evm bounds models, as most likely we will soon have
/// additional chains to deal with.
///
/// Read Operations
/// The class does provide read operations for completeness, but it will not consider any
/// cached changes while reading. Any reads are direct pass through to the database.
pub(crate) struct DBCacheWriteExecutor {
    name: String,
    chain: Chain,
    pool: Pool<AsyncPgConnection>,
    state_gateway: PostgresGateway,
    persisted_block: Option<models::blockchain::Block>,
    msg_receiver: mpsc::Receiver<DBCacheMessage>,
    max_retries: u64,
}

impl DBCacheWriteExecutor {
    /// Creates the executor. Every write fails until this process increments the writer epoch
    /// through [`CachedGateway::increment_writer_epoch`].
    pub(crate) async fn new(
        name: String,
        chain: Chain,
        pool: Pool<AsyncPgConnection>,
        state_gateway: PostgresGateway,
        msg_receiver: mpsc::Receiver<DBCacheMessage>,
    ) -> Self {
        let mut conn = pool
            .get()
            .await
            .expect("pool should be connected");

        let persisted_block = state_gateway
            .get_block(&BlockIdentifier::Latest(chain), &mut conn)
            .await
            .ok();

        debug!("Persisted block: {:?}", persisted_block);

        Self { name, chain, pool, state_gateway, persisted_block, msg_receiver, max_retries: 3 }
    }

    /// Spawns a task to process incoming database messages (write requests or flush commands).
    pub fn run(mut self) -> JoinHandle<()> {
        info!(name = self.name, "DBCacheWriteExecutor started!");
        tokio::spawn(async move {
            let mut queue = WriteQueue::default();
            loop {
                // Take everything already sent, so a head transaction that arrived after a
                // backfill one still runs first.
                while let Ok(DBCacheMessage::Write(db_tx)) = self.msg_receiver.try_recv() {
                    queue.push(db_tx);
                }
                if let Some(db_tx) = queue.pop() {
                    self.write(db_tx).await;
                    continue;
                }
                let Some(DBCacheMessage::Write(db_tx)) = self.msg_receiver.recv().await else {
                    break;
                };
                queue.push(db_tx);
            }
        })
    }

    #[instrument(name="db_write", skip_all, fields(block_range = %new_db_tx.block_range, extractor_id = tracing::field::Empty))]
    async fn write(&mut self, new_db_tx: DBTransaction) {
        tracing::Span::current().follows_from(new_db_tx.caller_span.id());
        debug!("NewDBTransactionStart");
        if let Some(extractor_id) = new_db_tx.owner.as_ref() {
            tracing::Span::current().record("extractor_id", extractor_id);
        }

        let Some(epoch) = self.state_gateway.claimed_epoch.get() else {
            error!("DBTransactionRejected: this process has not claimed the writer epoch");
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the caller may have stopped waiting for the result; nothing was written"
            )]
            let _ = new_db_tx
                .tx
                .send(Err(StorageError::Unexpected(
                    "Write rejected: this process has not claimed the database writer epoch"
                        .to_string(),
                )));
            return;
        };

        let mut conn = pool::checkout(&self.pool, EXTRACTION_POOL)
            .await
            .expect("pool should be connected");

        let mut retry_count = 0;
        let max_retries = self.max_retries;
        let mut res =
            Err(PostgresError(StorageError::Unexpected("default response error".to_string())));

        while retry_count < max_retries {
            res = conn
                .build_transaction()
                .repeatable_read()
                .run(|conn| {
                    async {
                        writer_epoch::lock_epoch_row_and_verify(conn, epoch).await?;
                        for op in new_db_tx.operations.iter() {
                            match self.execute_write_op(op, conn).await {
                                Err(PostgresError(StorageError::DuplicateEntry(entity, id))) => {
                                    // As this db transaction is old. It can contain
                                    // already stored txs, we log the duplicate entry
                                    // error and continue
                                    debug!(
                                        "Ignoring duplicate entry for {} with id {}",
                                        entity, id
                                    );
                                }
                                Err(e) => {
                                    return Err(e);
                                }
                                _ => {}
                            }
                        }
                        Result::<(), PostgresError>::Ok(())
                    }
                    .scope_boxed()
                })
                .await;

            // A deadlock or serialization failure aborts the whole transaction. The next attempt
            // runs it again from the start, with a fresh snapshot.
            match res {
                Ok(_) => break,
                Err(PostgresError(StorageError::Unexpected(ref e)))
                    if is_transaction_conflict(e) =>
                {
                    retry_count += 1;
                    if retry_count < max_retries {
                        let delay = std::time::Duration::from_secs(retry_count);
                        warn!(
                            "Transaction conflict, retrying in {:?} (attempt {}/{}): {}",
                            delay,
                            retry_count + 1,
                            max_retries,
                            e
                        );
                        tokio::time::sleep(delay).await;
                    }
                }
                _ => break,
            }
        }

        if res.is_ok() {
            debug!(priority = ?new_db_tx.priority, "DBTransactionCommitted");
        }

        if let Err(e) = &res {
            error!(error = ?e, "DBTransactionFailed");
        }

        match self.persisted_block.as_ref() {
            None => {
                self.persisted_block = Some(new_db_tx.block_range.end);
            }
            Some(db_block) if db_block.number < new_db_tx.block_range.start.number => {
                self.persisted_block = Some(new_db_tx.block_range.end);
            }
            _ => {}
        }

        // Forward the result to the sender
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the caller may have stopped waiting for the result; the write has been executed either way"
        )]
        let _ = new_db_tx
            .tx
            .send(res.map_err(Into::into));
    }

    /// Executes an operation.
    ///
    /// This function handles different types of write operations such as
    /// upserts, updates, and reverts, ensuring data consistency in the database.
    #[instrument(skip_all, fields(op=operation.variant_name()))]
    async fn execute_write_op(
        &self,
        operation: &WriteOp,
        conn: &mut AsyncPgConnection,
    ) -> Result<(), PostgresError> {
        trace!(op=?operation, name="ExecuteWriteOp");
        match operation {
            WriteOp::UpsertBlock(block) => {
                self.state_gateway
                    .upsert_block(block, conn)
                    .await?
            }
            WriteOp::UpsertTx(transaction) => {
                self.state_gateway
                    .upsert_tx(transaction, conn)
                    .await?
            }
            WriteOp::SaveExtractionState(state) => {
                self.state_gateway
                    .save_state(state, conn)
                    .await?
            }
            WriteOp::InsertContract(contracts) => {
                for contract in contracts.iter() {
                    self.state_gateway
                        .insert_contract(contract, conn)
                        .await?
                }
            }
            WriteOp::UpdateContracts(contracts) => {
                let collected_changes: Vec<(TxHash, &models::contract::AccountDelta)> = contracts
                    .iter()
                    .map(|(tx, update)| (tx.clone(), update))
                    .collect();
                let changes_slice = collected_changes.as_slice();
                self.state_gateway
                    .update_contracts(&self.chain, changes_slice, conn)
                    .await?
            }
            WriteOp::InsertAccountBalances(balances) => {
                self.state_gateway
                    .add_account_balances(balances.as_slice(), &self.chain, conn)
                    .await?
            }
            WriteOp::InsertProtocolComponents(components) => {
                self.state_gateway
                    .add_protocol_components(components.as_slice(), conn)
                    .await?
            }
            WriteOp::InsertTokens(tokens) => {
                self.state_gateway
                    .add_tokens(tokens.as_slice(), conn)
                    .await?
            }
            WriteOp::UpdateTokens(tokens) => {
                self.state_gateway
                    .update_tokens(tokens.as_slice(), conn)
                    .await?
            }
            WriteOp::UpsertTokenAnalyses(analyses) => {
                self.state_gateway
                    .upsert_token_analyses(analyses.as_slice(), conn)
                    .await?
            }
            WriteOp::InsertComponentBalances(balances) => {
                self.state_gateway
                    .add_component_balances(balances.as_slice(), &self.chain, conn)
                    .await?
            }
            WriteOp::UpsertProtocolState(deltas) => {
                let collected_changes: Vec<(
                    TxHash,
                    &models::protocol::ProtocolComponentStateDelta,
                )> = deltas
                    .iter()
                    .map(|(tx, update)| (tx.clone(), update))
                    .collect();
                let changes_slice = collected_changes.as_slice();
                self.state_gateway
                    .update_protocol_states(&self.chain, changes_slice, conn)
                    .await?
            }
            WriteOp::UpsertTracedEntryPoints(traced_entry_points) => {
                self.state_gateway
                    .upsert_traced_entry_points(traced_entry_points.as_slice(), conn)
                    .await?
            }
            WriteOp::InsertEntryPoints(new_entry_points) => {
                self.state_gateway
                    .insert_entry_points(new_entry_points, &self.chain, conn)
                    .await?
            }
            WriteOp::InsertEntryPointTracingParams(new_entry_point_tracing_params) => {
                self.state_gateway
                    .insert_entry_point_tracing_params(
                        new_entry_point_tracing_params,
                        &self.chain,
                        conn,
                    )
                    .await?
            }
        };
        Ok(())
    }
}

#[derive(Hash, Eq, PartialEq, Debug)]
struct RevertParameters {
    start_version: Option<BlockOrTimestamp>,
    end_version: BlockOrTimestamp,
}

type DeltasCache = LruCache<
    RevertParameters,
    (
        Vec<models::contract::AccountDelta>,
        Vec<models::protocol::ProtocolComponentStateDelta>,
        Vec<models::protocol::ComponentBalance>,
    ),
>;

type OpenTx = (DBTransaction, oneshot::Receiver<Result<(), StorageError>>);

/// The newest block an extractor has committed to the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommittedBlock {
    pub number: u64,
    /// Chain timestamp of the block.
    pub ts: NaiveDateTime,
}

pub struct CachedGateway {
    // Can we batch multiple block in here without breaking things?
    // Assuming we are still syncing?

    // TODO: Remove Mutex. It is not needed but avoids changing the Extractor trait.
    open_tx: Arc<Mutex<Option<OpenTx>>>,
    /// Height of the newest block whose staged writes reached the store. `0` means
    /// nothing flushed yet, so a real flushed height of 0 reads as `None`.
    flushed_block_height: AtomicU64,
    tx: mpsc::Sender<DBCacheMessage>,
    pool: Pool<AsyncPgConnection>,
    pool_label: &'static str,
    state_gateway: PostgresGateway,
    lru_cache: Arc<Mutex<DeltasCache>>,
}

impl Clone for CachedGateway {
    fn clone(&self) -> Self {
        Self {
            // create a separate open tx state for new instances
            open_tx: Arc::new(Mutex::new(None)),
            // each instance tracks the flush progress of its own transactions
            flushed_block_height: AtomicU64::new(0),
            tx: self.tx.clone(),
            pool: self.pool.clone(),
            pool_label: self.pool_label,
            state_gateway: self.state_gateway.clone(),
            lru_cache: self.lru_cache.clone(),
        }
    }
}

impl CachedGateway {
    // Accumulating transactions does not drop previous data nor are transactions nested.
    pub async fn start_transaction(&self, block: &models::blockchain::Block, owner: Option<&str>) {
        self.open_transaction(block, owner, WritePriority::Head)
            .await;
    }

    /// Like [`CachedGateway::start_transaction`], but the write runs after every waiting
    /// [`WritePriority::Head`] write. For blocks of an extractor that is still syncing.
    pub async fn start_backfill_transaction(
        &self,
        block: &models::blockchain::Block,
        owner: Option<&str>,
    ) {
        self.open_transaction(block, owner, WritePriority::Backfill)
            .await;
    }

    /// Opens a transaction with `priority`, or extends the open one to `block`. Extending with
    /// [`WritePriority::Head`] raises the open transaction to head priority, because its owner has
    /// caught up with the chain head.
    async fn open_transaction(
        &self,
        block: &models::blockchain::Block,
        owner: Option<&str>,
        priority: WritePriority,
    ) {
        let mut open_tx = self.open_tx.lock().await;

        if let Some(tx) = open_tx.as_mut() {
            tx.0.block_range.end = block.clone();
            if priority == WritePriority::Head {
                tx.0.priority = WritePriority::Head;
            }
        } else {
            let (tx, rx) = oneshot::channel();
            *open_tx = Some((
                DBTransaction {
                    block_range: BlockRange::new(block, block),
                    priority,
                    size: 0,
                    operations: vec![],
                    tx,
                    owner: owner.map(String::from),
                    caller_span: tracing::Span::none(),
                },
                rx,
            ));
        }
    }

    async fn add_op(&self, op: WriteOp) -> Result<(), StorageError> {
        let mut open_tx = self.open_tx.lock().await;
        match open_tx.as_mut() {
            None => {
                Err(StorageError::Unexpected("Usage error: No transaction started".to_string()))
            }
            Some((tx, _)) => {
                tx.add_operation(op);
                Ok(())
            }
        }
    }

    /// Increments the database writer epoch, makes this process the writer, and returns the new
    /// epoch.
    ///
    /// From then on this process's writes go through, and every write of a process that
    /// incremented the epoch earlier fails with [`StorageError::Fenced`]. Waits while a write
    /// transaction of a former writer is still open.
    pub async fn increment_writer_epoch(&self) -> Result<i64, StorageError> {
        let mut conn = self
            .pool
            .get()
            .await
            .map_err(|err| StorageError::Unexpected(err.to_string()))?;
        self.state_gateway
            .increment_writer_epoch(&mut conn)
            .await
    }

    /// Returns the newest block each extractor of `chain` has committed to the database, keyed
    /// by extractor name.
    pub async fn get_committed_blocks(
        &self,
        chain: &Chain,
    ) -> Result<HashMap<String, CommittedBlock>, StorageError> {
        let mut conn = self
            .pool
            .get()
            .await
            .map_err(|err| StorageError::Unexpected(err.to_string()))?;
        self.state_gateway
            .get_committed_blocks(chain, &mut conn)
            .await
    }

    /// Adds `tokens` to the in-memory token cache without writing them to the database.
    ///
    /// Tokens already in the cache keep their cached values. Does nothing when the token cache is
    /// disabled. Lets a process that does not write serve tokens it extracted before the database
    /// writer stores them.
    pub fn cache_tokens(&self, tokens: &[Token]) {
        if let Some(token_cache) = &self.state_gateway.token_cache {
            if let Err(err) = token_cache.add_tokens(tokens) {
                error!(%err, "Failed to add tokens to the token cache");
            }
        }
    }

    /// Moves the cached `last_traded` timestamp of each `chain` token in `last_traded` forward,
    /// without writing to the database.
    ///
    /// A cached timestamp never moves back, and tokens not in the cache are ignored. Does nothing
    /// when the token cache is disabled. Lets a process that does not write balances keep the
    /// "recently traded" filter of token queries current, because the cache refresh reads only
    /// token rows.
    pub fn cache_last_traded(&self, chain: &Chain, last_traded: &[(Address, NaiveDateTime)]) {
        if let Some(token_cache) = &self.state_gateway.token_cache {
            token_cache.update_last_traded(
                chain,
                last_traded
                    .iter()
                    .map(|(address, ts)| (address, *ts)),
            );
        }
    }

    /// Returns the height of the newest block whose staged writes reached the store, or
    /// `None` when this instance has not flushed anything yet.
    pub fn flushed_block_height(&self) -> Option<u64> {
        match self
            .flushed_block_height
            .load(Ordering::Acquire)
        {
            0 => None,
            height => Some(height),
        }
    }

    /// Sends the open transaction to the database, whatever its size, and waits for the write.
    /// Returns at once when no transaction is open.
    pub async fn commit_open_transaction(&self) -> Result<(), StorageError> {
        if self.open_tx.lock().await.is_none() {
            return Ok(());
        }
        self.commit_transaction(0).await
    }

    pub async fn commit_transaction(&self, min_ops_batch_size: usize) -> Result<(), StorageError> {
        let mut open_tx = self.open_tx.lock().await;
        match open_tx.take() {
            None => {
                Err(StorageError::Unexpected("Usage error: Commit without transaction".to_string()))
            }
            Some((mut db_txn, rx)) => {
                if db_txn.size > min_ops_batch_size {
                    let flushed_block_height = db_txn.block_range.end.number;
                    let span = info_span!("DatabaseCommit", size = db_txn.size);
                    db_txn.caller_span = tracing::Span::current();
                    async move {
                        db_txn
                            .operations
                            .sort_by_key(|e| e.order_key());
                        debug!(
                            size = db_txn.size,
                            ops = ?db_txn
                                .operations
                                .iter()
                                .map(WriteOp::variant_name)
                                .collect::<Vec<_>>(),
                            "Submitting db operation batch!"
                        );
                        self.tx
                            .send(DBCacheMessage::Write(db_txn))
                            .await
                            .expect("Send message to receiver ok");
                        rx.await.map_err(|_closed| {
                            error!("Write cache dropped the result channel");
                            StorageError::WriteCacheGoneAway()
                        })??;

                        Ok::<(), StorageError>(())
                    }
                    .instrument(span)
                    .await?;
                    self.flushed_block_height
                        .store(flushed_block_height, Ordering::Release);
                } else {
                    // if we are not ready to commit, give the OpenTx struct back.
                    *open_tx = Some((db_txn, rx));
                }
                Ok(())
            }
        }
    }

    pub(crate) fn new(
        tx: mpsc::Sender<DBCacheMessage>,
        pool: Pool<AsyncPgConnection>,
        state_gateway: PostgresGateway,
    ) -> Self {
        CachedGateway {
            tx,
            open_tx: Arc::new(Mutex::new(None)),
            flushed_block_height: AtomicU64::new(0),
            pool,
            pool_label: EXTRACTION_POOL,
            state_gateway,
            lru_cache: Arc::new(Mutex::new(LruCache::new(NonZeroUsize::new(5).unwrap()))),
        }
    }

    /// Creates a fresh gateway instance sharing the same write channel and connection pool,
    /// but with its own `open_tx`, `flushed_block_height` and `lru_cache`.
    ///
    /// Use this instead of `clone()` when the intent is to create an independent writer
    /// (e.g. for a restarted extractor) rather than sharing cache state.
    pub fn new_instance(&self) -> Self {
        CachedGateway {
            tx: self.tx.clone(),
            open_tx: Arc::new(Mutex::new(None)),
            // a fresh writer has not flushed anything yet
            flushed_block_height: AtomicU64::new(0),
            pool: self.pool.clone(),
            pool_label: self.pool_label,
            state_gateway: self.state_gateway.clone(),
            lru_cache: Arc::new(Mutex::new(LruCache::new(NonZeroUsize::new(5).unwrap()))),
        }
    }

    /// Creates a gateway that shares this one's write channel and state caches but takes its
    /// connections from `pool`.
    pub(crate) fn with_pool(&self, pool: Pool<AsyncPgConnection>, label: &'static str) -> Self {
        CachedGateway { pool, pool_label: label, ..self.new_instance() }
    }

    async fn checkout(&self) -> Result<PooledConnection, StorageError> {
        pool::checkout(&self.pool, self.pool_label).await
    }

    #[cfg(test)]
    pub(crate) fn pool(&self) -> &Pool<AsyncPgConnection> {
        &self.pool
    }

    pub async fn get_delta(
        &self,
        chain: &Chain,
        start_version: Option<&BlockOrTimestamp>,
        end_version: &BlockOrTimestamp,
    ) -> Result<
        (
            Vec<models::contract::AccountDelta>,
            Vec<models::protocol::ProtocolComponentStateDelta>,
            Vec<models::protocol::ComponentBalance>,
        ),
        StorageError,
    > {
        let mut lru_cache = self.lru_cache.lock().await;

        if start_version.is_none() {
            tracing::warn!("Get delta called with start_version = None, this might be a bug in one of the extractors")
        }

        // Construct a key for the LRU cache
        let key = RevertParameters {
            start_version: start_version.cloned(),
            end_version: end_version.clone(),
        };

        // Check if the delta is already in the LRU cache
        if let Some(delta) = lru_cache.get(&key) {
            tracing::debug!("Cached delta hit for {:?}", key);
            return Ok(delta.clone());
        }

        tracing::debug!("Cache didn't hit delta. Getting delta for {:?}", key);

        // Fetch the delta from the database
        let mut db = self.checkout().await.unwrap();
        let accounts_delta = self
            .state_gateway
            .get_accounts_delta(chain, start_version, end_version, &mut db)
            .await?;
        let protocol_delta = self
            .state_gateway
            .get_protocol_states_delta(chain, start_version, end_version, &mut db)
            .await?;
        let balance_deltas = self
            .state_gateway
            .get_balance_deltas(chain, start_version, end_version, &mut db)
            .await?;

        // Insert the new delta into the LRU cache
        lru_cache
            .put(key, (accounts_delta.clone(), protocol_delta.clone(), balance_deltas.clone()));

        Ok((accounts_delta, protocol_delta, balance_deltas))
    }
}

#[async_trait]
impl ExtractionStateGateway for CachedGateway {
    #[instrument(skip_all)]
    async fn get_state(&self, name: &str, chain: &Chain) -> Result<ExtractionState, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_state(name, chain, &mut conn)
            .await
    }
    #[instrument(skip_all)]
    async fn save_state(&self, new: &ExtractionState) -> Result<(), StorageError> {
        self.add_op(WriteOp::SaveExtractionState(new.clone()))
            .await?;
        Ok(())
    }
}

#[async_trait]
impl ChainGateway for CachedGateway {
    #[instrument(skip_all)]
    async fn upsert_block(&self, new: &[Block]) -> Result<(), StorageError> {
        self.add_op(WriteOp::UpsertBlock(new.to_vec()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn get_block(&self, id: &BlockIdentifier) -> Result<Block, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_block(id, &mut conn)
            .await
    }

    async fn upsert_tx(&self, new: &[Transaction]) -> Result<(), StorageError> {
        self.add_op(WriteOp::UpsertTx(new.to_vec()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn get_tx(&self, hash: &TxHash) -> Result<Transaction, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_tx(hash, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn revert_state(&self, to: &BlockIdentifier) -> Result<(), StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .revert_state(to, &mut conn)
            .await
    }
}

#[async_trait]
impl ContractStateGateway for CachedGateway {
    #[instrument(skip_all)]
    async fn get_contract(
        &self,
        id: &ContractId,
        version: Option<&Version>,
        include_slots: bool,
    ) -> Result<Account, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_contract(id, version, include_slots, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_contracts(
        &self,
        chain: &Chain,
        addresses: Option<&[Address]>,
        version: Option<&Version>,
        include_slots: bool,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<Vec<Account>>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_contracts(chain, addresses, version, include_slots, pagination_params, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn insert_contract(&self, new: &Account) -> Result<(), StorageError> {
        self.add_op(WriteOp::InsertContract(vec![new.clone()]))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn update_contracts(&self, new: &[(TxHash, AccountDelta)]) -> Result<(), StorageError> {
        self.add_op(WriteOp::UpdateContracts(new.to_vec()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn delete_contract(&self, id: &ContractId, at_tx: &TxHash) -> Result<(), StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .delete_contract(id, at_tx, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_accounts_delta(
        &self,
        chain: &Chain,
        start_version: Option<&BlockOrTimestamp>,
        end_version: &BlockOrTimestamp,
    ) -> Result<Vec<AccountDelta>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_accounts_delta(chain, start_version, end_version, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn add_account_balances(
        &self,
        account_balances: &[AccountBalance],
    ) -> Result<(), StorageError> {
        self.add_op(WriteOp::InsertAccountBalances(account_balances.to_vec()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn get_account_balances(
        &self,
        chain: &Chain,
        addresses: Option<&[Address]>,
        version: Option<&Version>,
    ) -> Result<HashMap<Address, HashMap<Address, AccountBalance>>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_account_balances(chain, addresses, version, false, &mut conn)
            .await
    }
}

#[async_trait]
impl ProtocolGateway for CachedGateway {
    #[instrument(skip_all)]
    async fn get_protocol_components(
        &self,
        chain: &Chain,
        system: Option<String>,
        ids: Option<&[&str]>,
        min_tvl: Option<f64>,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<Vec<ProtocolComponent>>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_protocol_components(chain, system, ids, min_tvl, pagination_params, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_component_protocol_systems(
        &self,
        chain: &Chain,
        ids: &[&str],
    ) -> Result<HashMap<ComponentId, ProtocolSystem>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_component_protocol_systems(chain, ids, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_token_owners(
        &self,
        chain: &Chain,
        tokens: &[Address],
        min_balance: Option<f64>,
    ) -> Result<HashMap<Address, (ComponentId, Bytes)>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_token_owners(chain, tokens, min_balance, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn add_protocol_components(&self, new: &[ProtocolComponent]) -> Result<(), StorageError> {
        self.add_op(WriteOp::InsertProtocolComponents(new.to_vec()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn delete_protocol_components(
        &self,
        to_delete: &[ProtocolComponent],
        block_ts: NaiveDateTime,
    ) -> Result<(), StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .delete_protocol_components(to_delete, block_ts, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn add_protocol_types(
        &self,
        new_protocol_types: &[ProtocolType],
    ) -> Result<(), StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .add_protocol_types(new_protocol_types, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_protocol_states(
        &self,
        chain: &Chain,
        at: Option<Version>,
        system: Option<String>,
        ids: Option<&[&str]>,
        retrieve_balances: bool,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<Vec<ProtocolComponentState>>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_protocol_states(
                chain,
                at,
                system,
                ids,
                retrieve_balances,
                pagination_params,
                &mut conn,
            )
            .await
    }

    #[instrument(skip_all)]
    async fn update_protocol_states(
        &self,
        new: &[(TxHash, ProtocolComponentStateDelta)],
    ) -> Result<(), StorageError> {
        self.add_op(WriteOp::UpsertProtocolState(new.to_vec()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn get_tokens(
        &self,
        chain: Chain,
        address: Option<&[&Address]>,
        quality: QualityRange,
        traded_n_days_ago: Option<NaiveDateTime>,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<Vec<Token>>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_tokens(chain, address, quality, traded_n_days_ago, pagination_params, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn add_component_balances(
        &self,
        component_balances: &[ComponentBalance],
    ) -> Result<(), StorageError> {
        self.add_op(WriteOp::InsertComponentBalances(component_balances.to_vec()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn add_tokens(&self, tokens: &[Token]) -> Result<(), StorageError> {
        self.add_op(WriteOp::InsertTokens(tokens.to_vec()))
            .await?;
        Ok(())
    }

    /// Inside a block transaction, buffers the analyses with that block so they are written
    /// after its tokens. Outside one, writes them immediately in their
    /// own database transaction, like `update_tokens`.
    #[instrument(skip_all)]
    async fn upsert_token_analyses(
        &self,
        analyses: &[(Address, models::token::TokenAnalysis)],
    ) -> Result<(), StorageError> {
        {
            let mut open_tx = self.open_tx.lock().await;
            if let Some((tx, _)) = open_tx.as_mut() {
                tx.add_operation(WriteOp::UpsertTokenAnalyses(analyses.to_vec()));
                return Ok(());
            }
        }
        let mut conn = self.checkout().await?;
        conn.transaction(|conn| {
            async {
                self.state_gateway
                    .upsert_token_analyses(analyses, conn)
                    .await?;
                Result::<(), PostgresError>::Ok(())
            }
            .scope_boxed()
        })
        .await
        .map_err(|e| StorageError::Unexpected(format!("Failed to store token analyses: {}", e.0)))
    }

    /// Updates tokens without using the write cache.
    ///
    /// This method is currently only used by the tycho-ethereum job and therefore does
    /// not use the write cache. It creates a single transaction and executes all
    /// updates immediately.
    ///
    /// ## Note
    /// This is a short term solution. Ideally we should have a simple gateway version
    /// for these use cases that creates a single transactions and emits them immediately.
    #[instrument(skip_all)]
    async fn update_tokens(&self, tokens: &[Token]) -> Result<(), StorageError> {
        let mut conn = self.checkout().await?;

        conn.transaction(|conn| {
            async {
                self.state_gateway
                    .update_tokens(tokens, conn)
                    .await?;
                Result::<(), PostgresError>::Ok(())
            }
            .scope_boxed()
        })
        .await
        .map_err(|e| StorageError::Unexpected(format!("Failed to update tokens: {}", e.0)))
    }

    #[instrument(skip_all)]
    async fn get_protocol_states_delta(
        &self,
        chain: &Chain,
        start_version: Option<&BlockOrTimestamp>,
        end_version: &BlockOrTimestamp,
    ) -> Result<Vec<ProtocolComponentStateDelta>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_protocol_states_delta(chain, start_version, end_version, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_balance_deltas(
        &self,
        chain: &Chain,
        start_version: Option<&BlockOrTimestamp>,
        target_version: &BlockOrTimestamp,
    ) -> Result<Vec<ComponentBalance>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_balance_deltas(chain, start_version, target_version, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_component_balances(
        &self,
        chain: &Chain,
        ids: Option<&[&str]>,
        version: Option<&Version>,
    ) -> Result<HashMap<String, HashMap<Bytes, ComponentBalance>>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_component_balances(chain, ids, version, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_token_prices(&self, chain: &Chain) -> Result<HashMap<Bytes, f64>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_token_prices(chain, &mut conn)
            .await
    }

    /// TODO: add to transaction instead
    #[instrument(skip_all)]
    async fn upsert_component_tvl(
        &self,
        chain: &Chain,
        tvl_values: &HashMap<String, f64>,
    ) -> Result<(), StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .upsert_component_tvl(chain, tvl_values, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_protocol_systems(
        &self,
        chain: &Chain,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<Vec<String>>, StorageError> {
        self.state_gateway
            .get_protocol_systems(chain, pagination_params)
            .await
    }

    #[instrument(skip_all)]
    async fn get_component_tvls(
        &self,
        chain: &Chain,
        system: Option<String>,
        ids: Option<&[&str]>,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<HashMap<String, f64>>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_component_tvls(chain, system, ids, pagination_params, &mut conn)
            .await
    }
}

#[async_trait]
impl ComponentPauseGateway for CachedGateway {
    // Pause writes skip `DBCacheWriteExecutor` and use their own connection, because they are
    // not block data. The writer epoch does not fence them, so a follower can serve the admin
    // endpoints too.
    #[instrument(skip_all)]
    async fn pause_components(
        &self,
        chain: &Chain,
        system: &str,
        pauses: &[PauseRecord],
    ) -> Result<Vec<ComponentId>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .pause_components(chain, system, pauses, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn unpause_components(
        &self,
        chain: &Chain,
        system: &str,
        component_ids: &[&str],
        unpause: &UnpauseRecord,
    ) -> Result<Vec<ComponentId>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .unpause_components(chain, system, component_ids, unpause, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_component_pauses(
        &self,
        chain: &Chain,
    ) -> Result<Vec<ComponentPause>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_component_pauses(chain, &mut conn)
            .await
    }
}

#[async_trait]
impl EntryPointGateway for CachedGateway {
    #[instrument(skip_all)]
    async fn insert_entry_points(
        &self,
        entry_points: &HashMap<models::ComponentId, HashSet<models::blockchain::EntryPoint>>,
    ) -> Result<(), StorageError> {
        self.add_op(WriteOp::InsertEntryPoints(entry_points.clone()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn insert_entry_point_tracing_params(
        &self,
        entry_points_params: &HashMap<EntryPointId, HashSet<(TracingParams, ComponentId)>>,
    ) -> Result<(), StorageError> {
        self.add_op(WriteOp::InsertEntryPointTracingParams(entry_points_params.clone()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn get_entry_points(
        &self,
        filter: EntryPointFilter,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<HashMap<ComponentId, HashSet<EntryPoint>>>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_entry_points(filter, pagination_params, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_entry_points_tracing_params(
        &self,
        filter: EntryPointFilter,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<HashMap<ComponentId, HashSet<EntryPointWithTracingParams>>>, StorageError>
    {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_entry_points_tracing_params(filter, pagination_params, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn upsert_traced_entry_points(
        &self,
        traced_entry_points: &[TracedEntryPoint],
    ) -> Result<(), StorageError> {
        self.add_op(WriteOp::UpsertTracedEntryPoints(traced_entry_points.to_vec()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn get_traced_entry_points(
        &self,
        entry_points: &HashSet<EntryPointId>,
    ) -> Result<HashMap<EntryPointId, HashMap<TracingParams, TracingResult>>, StorageError> {
        let mut conn = self.checkout().await?;
        self.state_gateway
            .get_tracing_results(entry_points, &mut conn)
            .await
    }

    #[instrument(skip_all)]
    async fn get_traced_entry_points_by_component(
        &self,
        filter: EntryPointFilter,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<TracedEntryPoints>, StorageError> {
        let rows = {
            let mut conn = self.checkout().await?;
            self.state_gateway
                .load_traced_entry_point_rows(filter, pagination_params, &mut conn)
                .await?
        };
        PostgresGateway::decode_traced_entry_points(rows)
    }
}

impl Gateway for CachedGateway {}

/// The block number of each extractor cursor, keyed by extractor name.
fn committed_blocks(cursors: &HashMap<String, ExtractorCursor>) -> HashMap<String, u64> {
    let mut blocks = HashMap::with_capacity(cursors.len());
    for (name, cursor) in cursors {
        blocks.insert(name.clone(), cursor.block.number);
    }
    blocks
}

#[async_trait]
impl StateSnapshotGateway for CachedGateway {
    /// Reads on one pooled connection in one [`snapshot_transaction`], so every part of the
    /// result comes from the same transaction snapshot. The reads are bounded by
    /// [`bound_snapshot_reads`]: a read that runs too long, or outlives its client, is cancelled
    /// by Postgres.
    async fn state_snapshot(&self, chain: &Chain) -> Result<StateSnapshot, StorageError> {
        let mut conn = self.checkout().await?;
        snapshot_transaction(&mut conn)
            .run(|conn| {
                async move {
                    bound_snapshot_reads(conn).await?;
                    let watermark = self
                        .state_gateway
                        .snapshot_watermark(conn)
                        .await?;
                    let accounts = self
                        .state_gateway
                        .account_snapshots(chain, conn)
                        .await?;
                    let components = self
                        .state_gateway
                        .component_snapshots(chain, None, conn)
                        .await?;
                    let cursors = self
                        .state_gateway
                        .get_extractor_cursors(chain, conn)
                        .await?;
                    let watermark = watermark.with_committed_blocks(committed_blocks(&cursors));
                    Result::<_, PostgresError>::Ok(StateSnapshot {
                        accounts,
                        components,
                        cursors,
                        watermark,
                    })
                }
                .scope_boxed()
            })
            .await
            .map_err(StorageError::from)
    }

    /// Reads on one pooled connection in one [`snapshot_transaction`], bounded as
    /// [`Self::state_snapshot`].
    async fn catch_up_read(
        &self,
        chain: &Chain,
        since: CommitWatermark,
        system: &str,
    ) -> Result<CatchUpRead, StorageError> {
        let mut conn = self.checkout().await?;
        snapshot_transaction(&mut conn)
            .run(|conn| {
                async move {
                    bound_snapshot_reads(conn).await?;
                    let watermark = self
                        .state_gateway
                        .snapshot_watermark(conn)
                        .await?;
                    let accounts = self
                        .state_gateway
                        .account_snapshots_written_since(chain, &since, conn)
                        .await?;
                    let changes = self
                        .state_gateway
                        .account_changes_since(chain, &since, conn)
                        .await?;
                    let components = self
                        .state_gateway
                        .component_snapshots(chain, Some(system), conn)
                        .await?;
                    let cursors = self
                        .state_gateway
                        .get_extractor_cursors(chain, conn)
                        .await?;
                    let watermark = watermark.with_committed_blocks(committed_blocks(&cursors));
                    Result::<_, PostgresError>::Ok(CatchUpRead {
                        accounts,
                        changes,
                        components,
                        cursors,
                        watermark,
                    })
                }
                .scope_boxed()
            })
            .await
            .map_err(StorageError::from)
    }
}

#[cfg(test)]
mod test_write_queue {
    use super::*;

    fn transaction(number: u64, priority: WritePriority) -> DBTransaction {
        let block = models::blockchain::Block { number, ..Default::default() };
        DBTransaction {
            block_range: BlockRange::new(&block, &block),
            priority,
            size: 0,
            operations: vec![],
            tx: oneshot::channel().0,
            owner: None,
            caller_span: tracing::Span::none(),
        }
    }

    #[test]
    fn head_transactions_leave_before_backfill_ones_in_arrival_order() {
        let mut queue = WriteQueue::default();
        queue.push(transaction(1, WritePriority::Backfill));
        queue.push(transaction(2, WritePriority::Head));
        queue.push(transaction(3, WritePriority::Backfill));
        queue.push(transaction(4, WritePriority::Head));

        let order: Vec<u64> = std::iter::from_fn(|| queue.pop())
            .map(|tx| tx.block_range.start.number)
            .collect();

        assert_eq!(order, vec![2, 4, 1, 3]);
    }

    #[test]
    fn empty_queue_has_nothing_to_pop() {
        assert!(WriteQueue::default().pop().is_none());
    }
}

#[cfg(test)]
mod test_serial_db {
    use std::{collections::HashSet, slice, str::FromStr, time::Duration};

    use diesel::{sql_query, ExpressionMethods, QueryDsl, QueryableByName};
    use diesel_async::RunQueryDsl;
    use tycho_common::models::ChangeType;

    use super::*;
    use crate::postgres::{
        builder::GatewayBuilder, db_fixtures, db_fixtures::yesterday_one_am, orm, schema,
        testing::run_against_db,
    };

    /// Makes `gateway`'s process the database writer, as the election does before any write.
    async fn increment_writer_epoch(
        gateway: &PostgresGateway,
        connection_pool: &Pool<AsyncPgConnection>,
    ) -> i64 {
        let mut connection = connection_pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        gateway
            .increment_writer_epoch(&mut connection)
            .await
            .expect("the epoch increment should succeed")
    }

    #[tokio::test]
    async fn test_update_tokens_writes_without_a_write_executor() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            db_fixtures::insert_token(
                &mut connection,
                chain_id,
                "0000000000000000000000000000000000000000",
                "ETH",
                18,
                Some(100),
            )
            .await;
            let dai = "6b175474e89094c44da98b954eedeac495271d0f";
            db_fixtures::insert_token(&mut connection, chain_id, dai, "DAI", 18, Some(10)).await;
            let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
            let cached_gw = GatewayBuilder::new(&db_url)
                .set_chains(&[Chain::Ethereum])
                .build_gw()
                .await
                .expect("gateway should build");
            let address = Bytes::from_str(dai).unwrap();
            let mut token = cached_gw
                .get_tokens(Chain::Ethereum, Some(&[&address]), QualityRange::None(), None, None)
                .await
                .expect("the token should be read")
                .entity
                .pop()
                .expect("the token should exist");
            token.quality = 100;

            cached_gw
                .update_tokens(slice::from_ref(&token))
                .await
                .expect("the update should be written without a write executor");

            let stored = cached_gw
                .get_tokens(Chain::Ethereum, Some(&[&address]), QualityRange::None(), None, None)
                .await
                .expect("the token should be read")
                .entity;
            assert_eq!(stored, vec![token]);
        })
        .await;
    }

    #[tokio::test]
    async fn test_write_and_flush() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            db_fixtures::insert_token(
                &mut connection,
                chain_id,
                "0000000000000000000000000000000000000000",
                "ETH",
                18,
                Some(100),
            )
            .await;
            let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
            let (tx, rx) = mpsc::channel(10);
            let write_executor = DBCacheWriteExecutor::new(
                "ethereum".to_owned(),
                Chain::Ethereum,
                connection_pool.clone(),
                gateway.clone(),
                rx,
            )
            .await;
            increment_writer_epoch(&gateway, &connection_pool).await;

            let handle = write_executor.run();

            // Send write block message
            let block = get_sample_block(1);
            let os_rx = send_write_message(
                &tx,
                block.clone(),
                vec![WriteOp::UpsertBlock(vec![block.clone()])],
            )
            .await;
            os_rx
                .await
                .expect("Response from channel ok")
                .expect("Transaction cached");

            handle.abort();

            let block_id = BlockIdentifier::Number((Chain::Ethereum, 1));
            let fetched_block = gateway
                .get_block(&block_id, &mut connection)
                .await
                .expect("Failed to fetch extraction state");

            assert_eq!(fetched_block, block);
        })
        .await;
    }

    async fn setup_write_executor(
        connection_pool: &Pool<AsyncPgConnection>,
    ) -> (PostgresGateway, mpsc::Sender<DBCacheMessage>, i64, JoinHandle<()>) {
        let mut connection = connection_pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
        db_fixtures::insert_token(
            &mut connection,
            chain_id,
            "0000000000000000000000000000000000000000",
            "ETH",
            18,
            Some(100),
        )
        .await;
        let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
        let (tx, rx) = mpsc::channel(10);
        let write_executor = DBCacheWriteExecutor::new(
            "ethereum".to_owned(),
            Chain::Ethereum,
            connection_pool.clone(),
            gateway.clone(),
            rx,
        )
        .await;
        let epoch = increment_writer_epoch(&gateway, connection_pool).await;
        (gateway, tx, epoch, write_executor.run())
    }

    #[tokio::test]
    async fn test_write_is_fenced_after_another_writer_claims() {
        run_against_db(|connection_pool| async move {
            let (gateway, tx, epoch, handle) = setup_write_executor(&connection_pool).await;
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let newer_epoch = writer_epoch::ClaimedEpoch::default()
                .increment_writer_epoch(&mut connection)
                .await
                .expect("second writer should claim");

            let block = get_sample_block(1);
            let res =
                send_write_message(&tx, block.clone(), vec![WriteOp::UpsertBlock(vec![block])])
                    .await
                    .await
                    .expect("executor should answer");
            handle.abort();

            assert_eq!(res, Err(StorageError::Fenced { claimed: epoch, current: newer_epoch }));
            let stored = gateway
                .get_block(&BlockIdentifier::Number((Chain::Ethereum, 1)), &mut connection)
                .await;
            assert!(stored.is_err(), "a fenced write must not reach the database");
        })
        .await;
    }

    #[tokio::test]
    async fn test_writes_fail_until_the_writer_epoch_is_incremented() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            db_fixtures::insert_token(
                &mut connection,
                chain_id,
                "0000000000000000000000000000000000000000",
                "ETH",
                18,
                Some(100),
            )
            .await;
            let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
            let (tx, rx) = mpsc::channel(10);
            let handle = DBCacheWriteExecutor::new(
                "ethereum".to_owned(),
                Chain::Ethereum,
                connection_pool.clone(),
                gateway.clone(),
                rx,
            )
            .await
            .run();
            let cached_gw = CachedGateway::new(tx.clone(), connection_pool.clone(), gateway.clone());
            let block = get_sample_block(1);

            let before_claim =
                send_write_message(&tx, block.clone(), vec![WriteOp::UpsertBlock(vec![block.clone()])])
                    .await
                    .await
                    .expect("executor should answer");
            let epoch = cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");
            let after_claim =
                send_write_message(&tx, block.clone(), vec![WriteOp::UpsertBlock(vec![block.clone()])])
                    .await
                    .await
                    .expect("executor should answer");
            handle.abort();

            assert!(
                matches!(before_claim, Err(StorageError::Unexpected(ref msg)) if msg.contains("not claimed")),
                "unexpected result before the claim: {before_claim:?}"
            );
            assert!(epoch > 0);
            assert_eq!(after_claim, Ok(()));
            let stored = gateway
                .get_block(&BlockIdentifier::Number((Chain::Ethereum, 1)), &mut connection)
                .await
                .expect("the block written after the claim should be stored");
            assert_eq!(stored, block);
        })
        .await;
    }

    #[tokio::test]
    async fn test_cache_tokens_serves_tokens_without_writing_them() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            db_fixtures::insert_token(
                &mut connection,
                chain_id,
                "0000000000000000000000000000000000000000",
                "ETH",
                18,
                Some(100),
            )
            .await;
            let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
            let cached_gw = GatewayBuilder::new(&db_url)
                .set_chains(&[Chain::Ethereum])
                .enable_token_cache()
                .build_gw()
                .await
                .expect("gateway should build");
            let address = Bytes::from_str("6b175474e89094c44da98b954eedeac495271d0f").unwrap();
            let token = models::token::Token::new(
                &address,
                "DAI",
                18,
                0,
                &[Some(100)],
                Chain::Ethereum,
                100,
            );

            cached_gw.cache_tokens(slice::from_ref(&token));

            let served = cached_gw
                .get_tokens(Chain::Ethereum, Some(&[&address]), QualityRange::None(), None, None)
                .await
                .expect("tokens should be served")
                .entity;
            assert_eq!(served, vec![token]);
            let stored: i64 = schema::token::table
                .inner_join(schema::account::table)
                .filter(schema::account::address.eq(&address))
                .count()
                .get_result(&mut connection)
                .await
                .unwrap();
            assert_eq!(stored, 0, "cached tokens must not be written to the database");
        })
        .await;
    }

    #[tokio::test]
    async fn test_head_block_raises_an_open_backfill_transaction_to_head() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            db_fixtures::insert_token(
                &mut connection,
                chain_id,
                "0000000000000000000000000000000000000000",
                "ETH",
                18,
                Some(100),
            )
            .await;
            let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
            let (tx, mut rx) = mpsc::channel(10);
            let cached_gw = CachedGateway::new(tx, connection_pool.clone(), gateway);
            let (block_1, block_2) = (get_sample_block(1), get_sample_block(2));
            cached_gw
                .start_backfill_transaction(&block_1, None)
                .await;
            cached_gw
                .start_transaction(&block_2, None)
                .await;
            cached_gw
                .upsert_block(&[block_1, block_2])
                .await
                .expect("Upsert blocks ok");

            let executor = async {
                let Some(DBCacheMessage::Write(db_tx)) = rx.recv().await else {
                    panic!("expected a write");
                };
                let priority = db_tx.priority;
                db_tx.tx.send(Ok(())).unwrap();
                priority
            };
            let (committed, priority) = tokio::join!(cached_gw.commit_transaction(0), executor);

            committed.expect("commit should succeed");
            assert_eq!(priority, WritePriority::Head);
        })
        .await;
    }

    #[tokio::test]
    async fn test_head_write_runs_before_an_earlier_backfill_write() {
        run_against_db(|connection_pool| async move {
            let (_gateway, tx, _epoch, handle) = setup_write_executor(&connection_pool).await;
            let mut holder = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            // Every write first reads the epoch row FOR SHARE, so this holds up the executor.
            sql_query("BEGIN")
                .execute(&mut holder)
                .await
                .unwrap();
            sql_query("SELECT epoch FROM writer_epoch FOR UPDATE")
                .execute(&mut holder)
                .await
                .unwrap();

            let block_1 = get_sample_block(1);
            let busy =
                send_write_message(&tx, block_1.clone(), vec![WriteOp::UpsertBlock(vec![block_1])])
                    .await;
            // Give the executor time to start the first write and wait on the epoch row.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let block_2 = get_sample_block(2);
            let backfill = send_prioritized_write(
                &tx,
                block_2.clone(),
                vec![WriteOp::UpsertBlock(vec![block_2])],
                WritePriority::Backfill,
            )
            .await;
            let block_3 = get_sample_block(3);
            let head = send_prioritized_write(
                &tx,
                block_3.clone(),
                vec![WriteOp::UpsertBlock(vec![block_3])],
                WritePriority::Head,
            )
            .await;
            sql_query("ROLLBACK")
                .execute(&mut holder)
                .await
                .unwrap();
            for response in [busy, backfill, head] {
                response
                    .await
                    .expect("executor should answer")
                    .expect("write should succeed");
            }
            handle.abort();

            let written: Vec<(i64, NaiveDateTime)> = schema::block::table
                .select((schema::block::number, schema::block::inserted_ts))
                .filter(schema::block::number.eq_any([2_i64, 3]))
                .load(&mut holder)
                .await
                .unwrap();
            let inserted = |number| {
                written
                    .iter()
                    .find(|(n, _)| *n == number)
                    .map(|(_, ts)| *ts)
                    .expect("block should be written")
            };
            assert!(
                inserted(3) < inserted(2),
                "the head write must run before the backfill write sent earlier"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn test_write_waiting_on_a_concurrent_claim_is_fenced() {
        run_against_db(|connection_pool| async move {
            let (gateway, tx, epoch, handle) = setup_write_executor(&connection_pool).await;
            let mut claimer = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            sql_query("BEGIN")
                .execute(&mut claimer)
                .await
                .unwrap();
            let newer_epoch = writer_epoch::ClaimedEpoch::default()
                .increment_writer_epoch(&mut claimer)
                .await
                .expect("second writer should claim");

            let block = get_sample_block(1);
            let response =
                send_write_message(&tx, block.clone(), vec![WriteOp::UpsertBlock(vec![block])])
                    .await;
            // Give the write time to block on the epoch row held by the uncommitted claim.
            tokio::time::sleep(Duration::from_millis(300)).await;
            sql_query("COMMIT")
                .execute(&mut claimer)
                .await
                .unwrap();

            let res = response
                .await
                .expect("executor should answer");
            handle.abort();

            assert_eq!(res, Err(StorageError::Fenced { claimed: epoch, current: newer_epoch }));
            let stored = gateway
                .get_block(&BlockIdentifier::Number((Chain::Ethereum, 1)), &mut claimer)
                .await;
            assert!(stored.is_err(), "a fenced write must not reach the database");
        })
        .await;
    }

    #[tokio::test]
    async fn test_write_retries_serialization_failure() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            let eth_address = "0000000000000000000000000000000000000000";
            db_fixtures::insert_token(&mut connection, chain_id, eth_address, "ETH", 18, Some(100))
                .await;
            let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
            let (tx, rx) = mpsc::channel(10);
            let write_executor = DBCacheWriteExecutor::new(
                "ethereum".to_owned(),
                Chain::Ethereum,
                connection_pool.clone(),
                gateway.clone(),
                rx,
            )
            .await;
            increment_writer_epoch(&gateway, &connection_pool).await;

            let handle = write_executor.run();

            let mut blocker = start_blocking_token_update().await;

            let block = get_sample_block(1);
            let token = models::token::Token::new(
                &Bytes::from_str(eth_address).expect("Invalid address"),
                "ETH",
                18,
                0,
                &[Some(100)],
                Chain::Ethereum,
                100,
            );
            let next_block_id = sql_query("SELECT nextval('block_id_seq') AS value")
                .get_result::<BigIntRow>(&mut connection)
                .await
                .expect("Failed to read the block id sequence")
                .value;

            let os_rx = send_write_message(
                &tx,
                block.clone(),
                vec![WriteOp::UpsertBlock(vec![block.clone()]), WriteOp::InsertTokens(vec![token])],
            )
            .await;

            // The block upsert takes the REPEATABLE READ snapshot, then the token insert waits on
            // the row the blocker updated. After the commit below that row is newer than the
            // snapshot, so Postgres raises 40001 and the executor re-runs the batch; the re-run
            // sees the committed row and the insert is a no-op.
            await_lock_waiter(&mut connection).await;
            sql_query("COMMIT")
                .execute(&mut blocker)
                .await
                .expect("Failed to commit the blocking transaction");

            os_rx
                .await
                .expect("Response from channel ok")
                .expect("Transaction cached");

            handle.abort();

            // The sequence does not roll back: the aborted first attempt consumed one value and
            // the successful re-run the next one.
            let stored_block = orm::Block::by_hash(&block.hash, &mut connection)
                .await
                .expect("Failed to fetch the block");
            assert_eq!(stored_block.id, next_block_id + 2, "the batch must run exactly twice");

            let stored_token =
                db_fixtures::get_token_by_symbol(&mut connection, "ETH".to_string()).await;
            assert_eq!(
                stored_token.quality, 50,
                "the re-run must not overwrite the concurrent update"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn test_write_fails_after_exhausted_conflict_retries() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            let eth_address = "0000000000000000000000000000000000000000";
            db_fixtures::insert_token(&mut connection, chain_id, eth_address, "ETH", 18, Some(100))
                .await;
            let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
            let (tx, rx) = mpsc::channel(10);
            let mut write_executor = DBCacheWriteExecutor::new(
                "ethereum".to_owned(),
                Chain::Ethereum,
                connection_pool.clone(),
                gateway.clone(),
                rx,
            )
            .await;
            increment_writer_epoch(&gateway, &connection_pool).await;
            write_executor.max_retries = 1;

            let handle = write_executor.run();

            let mut blocker = start_blocking_token_update().await;

            let block = get_sample_block(1);
            let token = models::token::Token::new(
                &Bytes::from_str(eth_address).expect("Invalid address"),
                "ETH",
                18,
                0,
                &[Some(100)],
                Chain::Ethereum,
                100,
            );
            let os_rx = send_write_message(
                &tx,
                block.clone(),
                vec![WriteOp::UpsertBlock(vec![block.clone()]), WriteOp::InsertTokens(vec![token])],
            )
            .await;

            await_lock_waiter(&mut connection).await;
            sql_query("COMMIT")
                .execute(&mut blocker)
                .await
                .expect("Failed to commit the blocking transaction");

            let err = os_rx
                .await
                .expect("Response from channel ok")
                .expect_err("The single attempt must fail on the conflict");

            handle.abort();

            let StorageError::Unexpected(message) = err else {
                panic!("Expected the conflict as Unexpected, got {err:?}");
            };
            assert!(is_transaction_conflict(&message), "{message}");

            let block_id = BlockIdentifier::Number((Chain::Ethereum, 1));
            assert!(
                matches!(
                    gateway
                        .get_block(&block_id, &mut connection)
                        .await,
                    Err(StorageError::NotFound(_, _))
                ),
                "the failed batch must not persist the block"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn test_writes_and_new_blocks() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            db_fixtures::insert_token(
                &mut connection,
                chain_id,
                "0000000000000000000000000000000000000000",
                "ETH",
                18,
                Some(100),
            )
            .await;
            db_fixtures::insert_protocol_system(&mut connection, "ambient".to_owned()).await;
            db_fixtures::insert_protocol_type(&mut connection, "ambient_pool", None, None, None)
                .await;
            let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
            let (tx, rx) = mpsc::channel(10);

            let write_executor = DBCacheWriteExecutor::new(
                "ethereum".to_owned(),
                Chain::Ethereum,
                connection_pool.clone(),
                gateway.clone(),
                rx,
            )
            .await;

            increment_writer_epoch(&gateway, &connection_pool).await;

            let handle = write_executor.run();

            // Send first block messages
            let block_1 = get_sample_block(1);
            let tx_1 = get_sample_transaction(1);
            let extraction_state_1 = get_sample_extraction(1);
            let usdc_address = Bytes::from("0xdAC17F958D2ee523a2206206994597C13D831ec7");
            let token = models::token::Token::new(
                &usdc_address,
                "USDT",
                6,
                0,
                &[Some(64), None],
                Chain::Ethereum,
                100,
            );
            let protocol_component_id = "ambient_USDT-USDC".to_owned();
            let protocol_component = models::protocol::ProtocolComponent {
                id: protocol_component_id.clone(),
                protocol_system: "ambient".to_string(),
                protocol_type_name: "ambient_pool".to_string(),
                chain: Default::default(),
                tokens: vec![usdc_address.clone()],
                contract_addresses: vec![],
                change: ChangeType::Creation,
                creation_tx: tx_1.hash.clone(),
                static_attributes: Default::default(),
                created_at: Default::default(),
            };
            let component_balance = models::protocol::ComponentBalance {
                token: usdc_address.clone(),
                balance_float: 0.0,
                balance: Bytes::from(&[0u8]),
                modify_tx: tx_1.hash.clone(),
                component_id: protocol_component_id.clone(),
            };
            let os_rx_1 = send_write_message(
                &tx,
                block_1.clone(),
                vec![
                    WriteOp::UpsertBlock(vec![block_1.clone()]),
                    WriteOp::UpsertTx(vec![tx_1.clone()]),
                    WriteOp::SaveExtractionState(extraction_state_1.clone()),
                    WriteOp::InsertTokens(vec![token]),
                    WriteOp::InsertProtocolComponents(vec![protocol_component]),
                    WriteOp::InsertComponentBalances(vec![component_balance]),
                ],
            )
            .await;
            os_rx_1
                .await
                .expect("Response from channel ok")
                .expect("Transaction cached");

            // Send second block messages
            let block_2 = get_sample_block(2);
            let attributes: HashMap<String, Bytes> =
                vec![("reserve1".to_owned(), Bytes::from(1000u64).lpad(32, 0))]
                    .into_iter()
                    .collect();
            let protocol_state_delta = models::protocol::ProtocolComponentStateDelta::new(
                protocol_component_id.as_str(),
                attributes,
                HashSet::new(),
            );
            let os_rx_2 = send_write_message(
                &tx,
                block_2.clone(),
                vec![
                    WriteOp::UpsertBlock(vec![block_2.clone()]),
                    WriteOp::UpsertProtocolState(vec![(tx_1.hash.clone(), protocol_state_delta)]),
                ],
            )
            .await;
            os_rx_2
                .await
                .expect("Response from channel ok")
                .expect("Transaction cached");

            // Send third block messages
            let block_3 = get_sample_block(3);
            let os_rx_3 =
                send_write_message(&tx, block_3.clone(), vec![WriteOp::UpsertBlock(vec![block_3])])
                    .await;
            os_rx_3
                .await
                .expect("Response from channel ok")
                .expect("Transaction cached");

            handle.abort();

            // Assert that transactions have been flushed
            let block_id_1 = BlockIdentifier::Number((Chain::Ethereum, 1));
            let fetched_block_1 = gateway
                .get_block(&block_id_1, &mut connection)
                .await
                .expect("Failed to fetch block");

            let fetched_tx = gateway
                .get_tx(&tx_1.hash.clone(), &mut connection)
                .await
                .expect("Failed to fetch tx");

            let fetched_extraction_state = gateway
                .get_state("vm:test", &Chain::Ethereum, &mut connection)
                .await
                .expect("Failed to fetch extraction state");

            let block_id_2 = BlockIdentifier::Number((Chain::Ethereum, 2));
            let fetched_block_2 = gateway
                .get_block(&block_id_2, &mut connection)
                .await
                .expect("Failed to fetch block");

            let block_id_3 = BlockIdentifier::Number((Chain::Ethereum, 3));
            let block_3 = get_sample_block(3);
            let fetched_block_3 = gateway
                .get_block(&block_id_3, &mut connection)
                .await
                .expect("Failed to fetch block");

            // Assert block 1 messages have been flushed
            assert_eq!(fetched_block_1, block_1);
            assert_eq!(fetched_tx, tx_1);
            assert_eq!(fetched_extraction_state, extraction_state_1);
            // Assert block 2 messages have been flushed
            assert_eq!(fetched_block_2, block_2);
            // Assert block 3 messages have been flushed
            assert_eq!(fetched_block_3, block_3);
        })
        .await
    }

    #[test_log::test(tokio::test)]
    async fn test_cached_gateway() {
        // Setup
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            db_fixtures::insert_token(
                &mut connection,
                chain_id,
                "0000000000000000000000000000000000000000",
                "ETH",
                18,
                Some(100),
            )
            .await;
            let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
            let (tx, rx) = mpsc::channel(10);

            let write_executor = DBCacheWriteExecutor::new(
                "ethereum".to_owned(),
                Chain::Ethereum,
                connection_pool.clone(),
                gateway.clone(),
                rx,
            )
            .await;

            increment_writer_epoch(&gateway, &connection_pool).await;

            let handle = write_executor.run();
            let cached_gw = CachedGateway::new(tx, connection_pool.clone(), gateway);

            // Send first block messages
            let block_1 = get_sample_block(1);
            let tx_1 = get_sample_transaction(1);
            cached_gw
                .start_transaction(&block_1, None)
                .await;
            cached_gw
                .upsert_block(slice::from_ref(&block_1))
                .await
                .expect("Upsert block 1 ok");
            cached_gw
                .upsert_tx(slice::from_ref(&tx_1))
                .await
                .expect("Upsert tx 1 ok");
            cached_gw
                .commit_transaction(0)
                .await
                .expect("committing tx failed");

            // Send second block messages
            let block_2 = get_sample_block(2);
            cached_gw
                .start_transaction(&block_2, None)
                .await;
            cached_gw
                .upsert_block(slice::from_ref(&block_2))
                .await
                .expect("Upsert block 2 ok");
            cached_gw
                .commit_transaction(0)
                .await
                .expect("committing tx failed");

            // Send third block messages
            let block_3 = get_sample_block(3);
            cached_gw
                .start_transaction(&block_3, None)
                .await;
            cached_gw
                .upsert_block(slice::from_ref(&block_3))
                .await
                .expect("Upsert block 3 ok");
            cached_gw
                .commit_transaction(0)
                .await
                .expect("committing tx failed");

            handle.abort();

            // Assert that messages from block 1,2 and 3 have been commited to the db.
            let block_id_1 = BlockIdentifier::Number((Chain::Ethereum, 1));
            let fetched_block_1 = cached_gw
                .get_block(&block_id_1)
                .await
                .expect("Failed to fetch block");

            let fetched_tx = cached_gw
                .get_tx(&tx_1.hash.clone())
                .await
                .expect("Failed to fetch tx");

            let block_id_2 = BlockIdentifier::Number((Chain::Ethereum, 2));
            let fetched_block_2 = cached_gw
                .get_block(&block_id_2)
                .await
                .expect("Failed to fetch block");

            let block_id_3 = BlockIdentifier::Number((Chain::Ethereum, 3));
            let fetched_block_3 = cached_gw
                .get_block(&block_id_3)
                .await
                .expect("Failed to fetch block");

            // Assert block 1 messages have been flushed
            assert_eq!(fetched_block_1, block_1);
            assert_eq!(fetched_tx, tx_1);
            // Assert block 2 messages have been flushed
            assert_eq!(fetched_block_2, block_2);
            // Assert block 3 is still pending in cache
            assert_eq!(fetched_block_3, block_3);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_cached_gateway_flushed_block_height() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            // `from_connection` builds the native-token cache and panics without this row.
            db_fixtures::insert_token(
                &mut connection,
                chain_id,
                "0000000000000000000000000000000000000000",
                "ETH",
                18,
                Some(100),
            )
            .await;
            let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
            let (tx, rx) = mpsc::channel(10);

            let write_executor = DBCacheWriteExecutor::new(
                "ethereum".to_owned(),
                Chain::Ethereum,
                connection_pool.clone(),
                gateway.clone(),
                rx,
            )
            .await;

            increment_writer_epoch(&gateway, &connection_pool).await;

            let handle = write_executor.run();
            let cached_gw = CachedGateway::new(tx, connection_pool.clone(), gateway.clone());
            assert_eq!(cached_gw.flushed_block_height(), None);

            let block_1 = get_sample_block(1);
            cached_gw
                .start_transaction(&block_1, None)
                .await;
            cached_gw
                .upsert_block(slice::from_ref(&block_1))
                .await
                .expect("Upsert block 1 ok");

            // Below the batch threshold: the op stays staged and the height stays unset.
            cached_gw
                .commit_transaction(100)
                .await
                .expect("committing tx failed");
            assert_eq!(cached_gw.flushed_block_height(), None);

            // Stage a second block so the open transaction spans blocks 1–2: the
            // recorded height must be the range end, not its start.
            let block_2 = get_sample_block(2);
            cached_gw
                .start_transaction(&block_2, None)
                .await;
            cached_gw
                .upsert_block(slice::from_ref(&block_2))
                .await
                .expect("Upsert block 2 ok");

            // Forcing the commit flushes the staged ops and records the range-end height.
            cached_gw
                .commit_transaction(0)
                .await
                .expect("committing tx failed");
            assert_eq!(cached_gw.flushed_block_height(), Some(block_2.number));

            let fetched_block = gateway
                .get_block(&BlockIdentifier::Number((Chain::Ethereum, 1)), &mut connection)
                .await
                .expect("Failed to fetch block");
            assert_eq!(fetched_block, block_1);

            handle.abort();
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_commit_open_transaction_writes_a_transaction_below_the_batch_size() {
        run_against_db(|connection_pool| async move {
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut connection, "ethereum").await;
            // `from_connection` builds the native-token cache and panics without this row.
            db_fixtures::insert_token(
                &mut connection,
                chain_id,
                "0000000000000000000000000000000000000000",
                "ETH",
                18,
                Some(100),
            )
            .await;
            let gateway: PostgresGateway = PostgresGateway::from_connection(&mut connection).await;
            let (tx, rx) = mpsc::channel(10);
            let write_executor = DBCacheWriteExecutor::new(
                "ethereum".to_owned(),
                Chain::Ethereum,
                connection_pool.clone(),
                gateway.clone(),
                rx,
            )
            .await;
            increment_writer_epoch(&gateway, &connection_pool).await;
            let handle = write_executor.run();
            let cached_gw = CachedGateway::new(tx, connection_pool.clone(), gateway.clone());

            cached_gw
                .commit_open_transaction()
                .await
                .expect("without an open transaction there is nothing to write");

            let block_1 = get_sample_block(1);
            cached_gw
                .start_transaction(&block_1, None)
                .await;
            cached_gw
                .upsert_block(slice::from_ref(&block_1))
                .await
                .expect("Upsert block 1 ok");
            cached_gw
                .commit_transaction(100)
                .await
                .expect("staging below the batch size should succeed");
            assert_eq!(cached_gw.flushed_block_height(), None);

            cached_gw
                .commit_open_transaction()
                .await
                .expect("the staged transaction should commit");

            assert_eq!(cached_gw.flushed_block_height(), Some(block_1.number));
            let fetched_block = gateway
                .get_block(&BlockIdentifier::Number((Chain::Ethereum, 1)), &mut connection)
                .await
                .expect("block 1 should be in the database");
            assert_eq!(fetched_block, block_1);
            cached_gw
                .commit_open_transaction()
                .await
                .expect("the transaction is closed, so there is nothing to write");
            handle.abort();
        })
        .await;
    }

    fn get_sample_block(version: usize) -> models::blockchain::Block {
        let ts1 = yesterday_one_am();
        let ts2 = ts1 + Duration::from_secs(3600);
        let ts3 = ts2 + Duration::from_secs(3600);
        match version {
            1 => models::blockchain::Block::new(
                1,
                Chain::Ethereum,
                "0x88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6"
                    .parse()
                    .expect("Invalid hash"),
                Bytes::default(),
                ts1,
            ),
            2 => models::blockchain::Block::new(
                2,
                Chain::Ethereum,
                "0xb495a1d7e6663152ae92708da4843337b958146015a2802f4193a410044698c9"
                    .parse()
                    .expect("Invalid hash"),
                "0x88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6"
                    .parse()
                    .expect("Invalid hash"),
                ts2,
            ),
            3 => models::blockchain::Block::new(
                3,
                Chain::Ethereum,
                "0x3d6122660cc824376f11ee842f83addc3525e2dd6756b9bcf0affa6aa88cf741"
                    .parse()
                    .expect("Invalid hash"),
                "0xb495a1d7e6663152ae92708da4843337b958146015a2802f4193a410044698c9"
                    .parse()
                    .expect("Invalid hash"),
                ts3,
            ),
            _ => panic!("Block version not found"),
        }
    }

    fn get_sample_transaction(version: usize) -> models::blockchain::Transaction {
        match version {
            1 => models::blockchain::Transaction {
                hash: Bytes::from(
                    "0xbb7e16d797a9e2fbc537e30f91ed3d27a254dd9578aa4c3af3e5f0d3e8130945",
                ),
                block_hash: Bytes::from(
                    "0x88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6",
                ),
                from: Bytes::from("0x4648451b5F87FF8F0F7D622bD40574bb97E25980"),
                to: Some(Bytes::from("0x6B175474E89094C44Da98b954EedeAC495271d0F")),
                index: 1,
            },
            _ => panic!("Block version not found"),
        }
    }

    fn get_sample_extraction(version: usize) -> ExtractionState {
        match version {
            1 => ExtractionState::new(
                "vm:test".to_string(),
                Chain::Ethereum,
                None,
                "cursor@420".as_bytes(),
                Bytes::from_str("88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6")
                    .unwrap(),
            ),
            _ => panic!("Block version not found"),
        }
    }

    async fn send_write_message(
        tx: &mpsc::Sender<DBCacheMessage>,
        block: models::blockchain::Block,
        operations: Vec<WriteOp>,
    ) -> oneshot::Receiver<Result<(), StorageError>> {
        send_prioritized_write(tx, block, operations, WritePriority::Head).await
    }

    async fn send_prioritized_write(
        tx: &mpsc::Sender<DBCacheMessage>,
        block: models::blockchain::Block,
        operations: Vec<WriteOp>,
        priority: WritePriority,
    ) -> oneshot::Receiver<Result<(), StorageError>> {
        let (os_tx, os_rx) = oneshot::channel();
        let db_transaction = DBTransaction {
            block_range: BlockRange::new(&block, &block),
            priority,
            size: operations.len(),
            operations,
            tx: os_tx,
            owner: None,
            caller_span: tracing::Span::none(),
        };

        tx.send(DBCacheMessage::Write(db_transaction))
            .await
            .expect("Failed to send write message through mpsc channel");
        os_rx
    }

    #[derive(QueryableByName)]
    struct BigIntRow {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        value: i64,
    }

    /// Waits until a backend of this database blocks on another transaction's row lock.
    async fn await_lock_waiter(conn: &mut AsyncPgConnection) {
        const TIMEOUT: Duration = Duration::from_secs(10);
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let waiters = sql_query(
                "SELECT count(*) AS value FROM pg_stat_activity
                 WHERE wait_event_type = 'Lock' AND wait_event = 'transactionid'
                 AND datname = current_database()",
            )
            .get_result::<BigIntRow>(conn)
            .await
            .expect("Failed to query lock waiters");
            if waiters.value >= 1 {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "No backend blocked on a row lock within {TIMEOUT:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Opens a transaction that updates the ETH token row and leaves it uncommitted. The caller
    /// releases the row lock with `COMMIT` on the returned connection.
    async fn start_blocking_token_update() -> AsyncPgConnection {
        let db_url = std::env::var("DATABASE_URL").expect("Database URL must be set for testing");
        // A dedicated connection: when the test panics before the commit, dropping it closes the
        // socket and Postgres rolls the transaction back. A pooled connection would return to the
        // pool with the transaction open and block the teardown on the row lock.
        let mut conn = AsyncPgConnection::establish(&db_url)
            .await
            .expect("Failed to connect to the database");
        sql_query("BEGIN")
            .execute(&mut conn)
            .await
            .expect("Failed to begin the blocking transaction");
        sql_query("UPDATE token SET quality = 50 WHERE symbol = 'ETH'")
            .execute(&mut conn)
            .await
            .expect("Failed to update the token quality");
        conn
    }
}
