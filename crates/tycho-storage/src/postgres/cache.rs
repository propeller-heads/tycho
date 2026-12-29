use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use async_trait::async_trait;
use chrono::NaiveDateTime;
use diesel_async::{
    pooled_connection::deadpool::Pool,
    scoped_futures::{ScopedBoxFuture, ScopedFutureExt},
    AsyncConnection, AsyncPgConnection,
};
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
        token::{Token, TokenOwner},
        Address, Chain, ComponentId, ContractId, EntryPointId, ExtractionState, PaginationParams,
        ProtocolSystem, ProtocolType, TxHash,
    },
    storage::{
        BlockIdentifier, BlockOrTimestamp, CatchUpRead, ChainGateway, CommitWatermark,
        ComponentPauseGateway, ContractStateGateway, EntryPointFilter, EntryPointGateway,
        ExtractionStateGateway, Gateway, ProtocolGateway, StateSnapshot, StateSnapshotGateway,
        StorageError, Version, WithTotal,
    },
    Bytes,
};

use super::{
    instance::{
        active::active_protocols, ensure_instance, gateway::PostgresGatewayNew,
        origins::BatchOrigins, read::entry_point::decode_traced_entry_points,
    },
    is_transaction_conflict,
    pool::{self, EXTRACTION_POOL},
    snapshot::{force_custom_plans, snapshot_transaction},
    writer_epoch, InstanceId, PostgresError,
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
            WriteOp::InsertAccountBalances(_) => 5,
            WriteOp::InsertProtocolComponents(_) => 6,
            WriteOp::InsertComponentBalances(_) => 7,
            WriteOp::UpsertProtocolState(_) => 8,
            WriteOp::InsertEntryPoints(_) => 9,
            WriteOp::InsertEntryPointTracingParams(_) => 10,
            WriteOp::UpsertTracedEntryPoints(_) => 11,
            WriteOp::SaveExtractionState(_) => 12,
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
    /// Instance whose tables the operations go to. `None` writes the shared tables of the old
    /// schema.
    instance: Option<InstanceId>,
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
    pool: Pool<AsyncPgConnection>,
    /// Writes the batches of a gateway bound to an instance.
    instance_gateway: Arc<PostgresGatewayNew>,
    persisted_block: Option<models::blockchain::Block>,
    msg_receiver: mpsc::Receiver<DBCacheMessage>,
    max_retries: u64,
}

impl DBCacheWriteExecutor {
    /// Creates the executor. Every write fails until this process increments the writer epoch
    /// through [`CachedGateway::increment_writer_epoch`].
    pub(crate) async fn new(
        name: String,
        pool: Pool<AsyncPgConnection>,
        instance_gateway: Arc<PostgresGatewayNew>,
        msg_receiver: mpsc::Receiver<DBCacheMessage>,
    ) -> Self {
        Self { name, pool, instance_gateway, persisted_block: None, msg_receiver, max_retries: 3 }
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

        let Some(epoch) = self
            .instance_gateway
            .claimed_epoch
            .get()
        else {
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
                        // The old gateway is off: a batch must write the tables of an instance.
                        let Some(instance) = new_db_tx.instance else {
                            return Err(PostgresError(StorageError::Unsupported(
                                "a batch without an instance".to_owned(),
                            )));
                        };
                        writer_epoch::lock_epoch_row_and_verify(conn, epoch).await?;
                        // Read before any write, so a batch whose transactions don't resolve
                        // writes nothing.
                        let origins = BatchOrigins::from_ops(&new_db_tx.operations)?;
                        for op in new_db_tx.operations.iter() {
                            self.execute_instance_write_op(instance, &origins, op, conn)
                                .await?;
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

    #[cfg(old_gateway)]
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

    /// Executes one op of a batch of `instance` on the instance tables.
    ///
    /// Stores no transactions: a versioned row takes the block and order of its change from
    /// `origins`.
    #[instrument(skip_all, fields(op = operation.variant_name(), %instance))]
    async fn execute_instance_write_op(
        &self,
        instance: InstanceId,
        origins: &BatchOrigins,
        operation: &WriteOp,
        conn: &mut AsyncPgConnection,
    ) -> Result<(), PostgresError> {
        trace!(op=?operation, %instance, name="ExecuteInstanceWriteOp");
        match operation {
            WriteOp::UpsertBlock(blocks) => {
                self.instance_gateway
                    .upsert_block(blocks, conn)
                    .await?
            }
            // Read into the origins before the first op; there is no table to write.
            WriteOp::UpsertTx(_) => {}
            WriteOp::SaveExtractionState(state) => {
                self.instance_gateway
                    .save_state(instance, origins, state, conn)
                    .await?
            }
            WriteOp::InsertTokens(tokens) => {
                self.instance_gateway
                    .insert_tokens(tokens, conn)
                    .await?
            }
            WriteOp::InsertComponentBalances(balances) => {
                self.instance_gateway
                    .insert_component_balances(instance, origins, balances, conn)
                    .await?
            }
            WriteOp::InsertContract(accounts) => {
                self.instance_gateway
                    .insert_contracts(instance, origins, accounts, conn)
                    .await?
            }
            WriteOp::UpdateContracts(deltas) => {
                self.instance_gateway
                    .update_contracts(instance, origins, deltas, conn)
                    .await?
            }
            WriteOp::InsertAccountBalances(balances) => {
                self.instance_gateway
                    .insert_account_balances(instance, origins, balances, conn)
                    .await?
            }
            WriteOp::InsertProtocolComponents(components) => {
                self.instance_gateway
                    .insert_protocol_components(instance, origins, components, conn)
                    .await?
            }
            WriteOp::UpsertProtocolState(deltas) => {
                self.instance_gateway
                    .upsert_protocol_states(instance, origins, deltas, conn)
                    .await?
            }
            WriteOp::InsertEntryPoints(entry_points) => {
                self.instance_gateway
                    .insert_entry_points(instance, entry_points, conn)
                    .await?
            }
            WriteOp::InsertEntryPointTracingParams(params) => {
                self.instance_gateway
                    .insert_entry_point_tracing_params(instance, params, conn)
                    .await?
            }
            WriteOp::UpsertTracedEntryPoints(traced) => {
                self.instance_gateway
                    .upsert_traced_entry_points(instance, origins, traced, conn)
                    .await?
            }
        };
        Ok(())
    }
}

#[cfg(old_gateway)]
#[derive(Hash, Eq, PartialEq, Debug)]
struct RevertParameters {
    start_version: Option<BlockOrTimestamp>,
    end_version: BlockOrTimestamp,
}

#[cfg(old_gateway)]
type DeltasCache = LruCache<
    RevertParameters,
    (
        Vec<models::contract::AccountDelta>,
        Vec<models::protocol::ProtocolComponentStateDelta>,
        Vec<models::protocol::ComponentBalance>,
    ),
>;

type OpenTx = (DBTransaction, oneshot::Receiver<Result<(), StorageError>>);

/// The error of a method that only the old gateway serves. The old gateway is off until the
/// gateway on the instance tables serves the method.
fn old_gateway_off(method: &str) -> StorageError {
    StorageError::Unsupported(format!("{method}: the old gateway is off"))
}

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
    /// Serves the reads and runs the writes that skip the batch. It holds the instance this
    /// gateway is bound to, see [`CachedGateway::for_instance`]. The write executor, when there is
    /// one, holds the unbound gateway, which shares the caches and the writer epoch.
    instance_gateway: Arc<PostgresGatewayNew>,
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
            instance_gateway: self.instance_gateway.clone(),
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
                    instance: self.instance_gateway.bound_instance(),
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
        self.instance_gateway
            .increment_writer_epoch(&mut conn)
            .await
    }

    /// Fails with [`StorageError::Unsupported`] until the committed-block read is ported to the
    /// instance tables. Then it returns the newest block each extractor of `chain` has committed
    /// to the database, keyed by extractor name.
    #[expect(unused_variables, reason = "the old gateway that served this method is off")]
    pub async fn get_committed_blocks(
        &self,
        chain: &Chain,
    ) -> Result<HashMap<String, CommittedBlock>, StorageError> {
        Err(old_gateway_off("get_committed_blocks"))
    }

    /// Does nothing until the cut-over loads a token cache. Then it adds `tokens` to the in-memory
    /// token cache without writing them to the database.
    ///
    /// Tokens already in the cache keep their cached values. Does nothing when the token cache is
    /// disabled. Lets a process that does not write serve tokens it extracted before the database
    /// writer stores them.
    #[expect(
        unused_variables,
        clippy::unused_self,
        reason = "no token cache is loaded until the cut-over"
    )]
    pub fn cache_tokens(&self, tokens: &[Token]) {}

    /// Does nothing until the cut-over loads a token cache. Then it moves the cached `last_traded`
    /// timestamp of each `chain` token in `last_traded` forward, without writing to the database.
    ///
    /// A cached timestamp never moves back, and tokens not in the cache are ignored. Does nothing
    /// when the token cache is disabled. Lets a process that does not write balances keep the
    /// "recently traded" filter of token queries current, because the cache refresh reads only
    /// token rows.
    #[expect(
        unused_variables,
        clippy::unused_self,
        reason = "no token cache is loaded until the cut-over"
    )]
    pub fn cache_last_traded(&self, chain: &Chain, last_traded: &[(Address, NaiveDateTime)]) {}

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

    /// Creates a gateway with no instance. It writes no batch, because the old gateway is off;
    /// the writes that skip the batch work.
    pub(crate) fn new(
        tx: mpsc::Sender<DBCacheMessage>,
        pool: Pool<AsyncPgConnection>,
        instance_gateway: Arc<PostgresGatewayNew>,
    ) -> Self {
        CachedGateway {
            tx,
            open_tx: Arc::new(Mutex::new(None)),
            flushed_block_height: AtomicU64::new(0),
            pool,
            pool_label: EXTRACTION_POOL,
            instance_gateway,
        }
    }

    /// Creates a fresh gateway instance sharing the same write channel and connection pool,
    /// but with its own `open_tx` and `flushed_block_height`.
    ///
    /// Use this instead of `clone()` when the intent is to create an independent writer
    /// (e.g. for a restarted extractor) rather than sharing cache state.
    ///
    /// It keeps the instance set by [`CachedGateway::for_instance`], so a restarted extractor
    /// reads and writes the same instance.
    pub fn new_instance(&self) -> Self {
        CachedGateway {
            tx: self.tx.clone(),
            open_tx: Arc::new(Mutex::new(None)),
            // a fresh writer has not flushed anything yet
            flushed_block_height: AtomicU64::new(0),
            pool: self.pool.clone(),
            pool_label: self.pool_label,
            instance_gateway: self.instance_gateway.clone(),
        }
    }

    /// Creates a fresh gateway, as [`CachedGateway::new_instance`] does, bound to `instance` of
    /// `protocol_system`. The write executor runs its batches on `instance`.
    ///
    /// A read that names `protocol_system` reads `instance`, active or not. A read that names
    /// another known protocol system fails with `Unexpected`, and an unknown one with `NotFound`. A
    /// read that names none (tokens, prices, token owners, all components or TVLs) reads the active
    /// instances, as on an unbound gateway.
    ///
    /// Nothing checks that `instance` belongs to `protocol_system`: pass the name that
    /// `ensure_instance` got.
    ///
    /// `get_state` reads the state of `instance` whatever name it gets: that is an extractor name.
    ///
    /// When an operation of a batch fails, nothing of that batch is written. `upsert_tx` stores
    /// nothing: the write executor reads the transactions of a batch only for the block and order
    /// of each versioned change.
    pub fn for_instance(&self, protocol_system: &str, instance: InstanceId) -> Self {
        let instance_gateway = Arc::new(
            self.instance_gateway
                .bound_to(protocol_system, instance),
        );
        CachedGateway { instance_gateway, ..self.new_instance() }
    }

    /// Runs `instance::create::ensure_instance` on a connection from this gateway's pool. That
    /// function's doc gives what it returns and when it fails.
    pub async fn ensure_instance(
        &self,
        protocol_system: &str,
        label: &str,
    ) -> Result<(InstanceId, bool), StorageError> {
        let mut conn = pool::checkout(&self.pool, self.pool_label).await?;
        ensure_instance(protocol_system, label, &mut conn).await
    }

    /// Runs `instance::active::active_protocols` on a connection from this gateway's pool: each
    /// protocol system that has an active instance, with that instance.
    pub async fn active_protocols(&self) -> Result<Vec<(String, InstanceId)>, StorageError> {
        let mut conn = pool::checkout(&self.pool, self.pool_label).await?;
        active_protocols(&mut conn).await
    }

    /// Creates a gateway that shares this one's write channel and state caches but takes its
    /// connections from `pool`.
    pub(crate) fn with_pool(&self, pool: Pool<AsyncPgConnection>, label: &'static str) -> Self {
        CachedGateway { pool, pool_label: label, ..self.new_instance() }
    }

    #[cfg(old_gateway)]
    async fn checkout(&self) -> Result<PooledConnection, StorageError> {
        pool::checkout(&self.pool, self.pool_label).await
    }

    /// Runs `read` on one connection of this gateway's pool, in one read-only snapshot. On the
    /// extraction pool the transaction plans every statement for its values: that pool keeps
    /// generic plans for the writer, and a generic plan locks every instance leaf.
    async fn read<'b, T, F>(&'b self, read: F) -> Result<T, StorageError>
    where
        T: Send + 'b,
        F: for<'r> FnOnce(
                &'b PostgresGatewayNew,
                &'r mut AsyncPgConnection,
            ) -> ScopedBoxFuture<'b, 'r, Result<T, StorageError>>
            + Send
            + 'b,
    {
        let mut conn = pool::checkout(&self.pool, self.pool_label).await?;
        let custom_plans = self.pool_label == EXTRACTION_POOL;
        snapshot_transaction(&mut conn)
            .run(|conn| {
                async move {
                    if custom_plans {
                        force_custom_plans(conn).await?;
                    }
                    read(&self.instance_gateway, conn)
                        .await
                        .map_err(PostgresError::from)
                }
                .scope_boxed()
            })
            .await
            .map_err(StorageError::from)
    }

    #[cfg(test)]
    pub(crate) fn pool(&self) -> &Pool<AsyncPgConnection> {
        &self.pool
    }

    #[cfg(test)]
    pub(crate) fn pool_label(&self) -> &'static str {
        self.pool_label
    }

    #[expect(unused_variables, reason = "the old gateway that served this method is off")]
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
        Err(old_gateway_off("get_delta"))
    }
}

#[async_trait]
impl ExtractionStateGateway for CachedGateway {
    #[instrument(skip_all)]
    async fn get_state(&self, name: &str, chain: &Chain) -> Result<ExtractionState, StorageError> {
        let Some(instance) = self.instance_gateway.bound_instance() else {
            return Err(StorageError::Unexpected(
                "get_state needs a gateway bound to an instance".into(),
            ));
        };
        self.read(|gw, conn| {
            gw.get_state(instance, name, chain, conn)
                .scope_boxed()
        })
        .await
    }
    #[instrument(skip_all)]
    async fn save_state(&self, new: &ExtractionState) -> Result<(), StorageError> {
        self.add_op(WriteOp::SaveExtractionState(new.clone()))
            .await?;
        Ok(())
    }
}

#[expect(unused_variables, reason = "the old gateway that served these methods is off")]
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
        self.read(|gw, conn| gw.get_block(id, conn).scope_boxed())
            .await
    }

    async fn upsert_tx(&self, new: &[Transaction]) -> Result<(), StorageError> {
        self.add_op(WriteOp::UpsertTx(new.to_vec()))
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn get_tx(&self, hash: &TxHash) -> Result<Transaction, StorageError> {
        Err(old_gateway_off("get_tx"))
    }
}

#[expect(unused_variables, reason = "the old gateway that served these methods is off")]
#[async_trait]
impl ContractStateGateway for CachedGateway {
    #[instrument(skip_all)]
    async fn get_contract(
        &self,
        id: &ContractId,
        protocol_system: &str,
        version: Option<&Version>,
        include_slots: bool,
    ) -> Result<Account, StorageError> {
        self.read(|gw, conn| {
            gw.get_contract(id, protocol_system, version, include_slots, conn)
                .scope_boxed()
        })
        .await
    }

    #[instrument(skip_all)]
    async fn get_contracts(
        &self,
        chain: &Chain,
        protocol_system: &str,
        addresses: Option<&[Address]>,
        version: Option<&Version>,
        include_slots: bool,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<Vec<Account>>, StorageError> {
        self.read(|gw, conn| {
            gw.get_contracts(
                chain,
                protocol_system,
                addresses,
                version,
                include_slots,
                pagination_params,
                conn,
            )
            .scope_boxed()
        })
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
        Err(old_gateway_off("delete_contract"))
    }

    #[instrument(skip_all)]
    async fn get_accounts_delta(
        &self,
        chain: &Chain,
        start_version: Option<&BlockOrTimestamp>,
        end_version: &BlockOrTimestamp,
    ) -> Result<Vec<AccountDelta>, StorageError> {
        Err(old_gateway_off("get_accounts_delta"))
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
        protocol_system: &str,
        addresses: Option<&[Address]>,
        version: Option<&Version>,
    ) -> Result<HashMap<Address, HashMap<Address, AccountBalance>>, StorageError> {
        self.read(|gw, conn| {
            gw.get_account_balances(chain, protocol_system, addresses, version, false, conn)
                .scope_boxed()
        })
        .await
    }
}

#[expect(unused_variables, reason = "the old gateway that served these methods is off")]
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
        self.read(|gw, conn| {
            gw.get_protocol_components(chain, system, ids, min_tvl, pagination_params, conn)
                .scope_boxed()
        })
        .await
    }

    #[instrument(skip_all)]
    async fn get_component_protocol_systems(
        &self,
        chain: &Chain,
        ids: &[&str],
    ) -> Result<HashMap<ComponentId, ProtocolSystem>, StorageError> {
        Err(old_gateway_off("get_component_protocol_systems"))
    }

    #[instrument(skip_all)]
    async fn get_token_owners(
        &self,
        chain: &Chain,
        tokens: &[Address],
        min_balance: Option<f64>,
    ) -> Result<HashMap<Address, TokenOwner>, StorageError> {
        self.read(|gw, conn| {
            gw.get_token_owners(chain, tokens, min_balance, conn)
                .scope_boxed()
        })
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
        Err(old_gateway_off("delete_protocol_components"))
    }

    #[instrument(skip_all)]
    async fn add_protocol_types(
        &self,
        new_protocol_types: &[ProtocolType],
    ) -> Result<(), StorageError> {
        // Not block data, so it skips the batch.
        let mut conn = pool::checkout(&self.pool, self.pool_label).await?;
        self.instance_gateway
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
        self.read(|gw, conn| {
            gw.get_protocol_states(
                chain,
                at,
                system,
                ids,
                retrieve_balances,
                pagination_params,
                conn,
            )
            .scope_boxed()
        })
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
        self.read(|gw, conn| {
            gw.get_tokens(chain, address, quality, traded_n_days_ago, pagination_params, conn)
                .scope_boxed()
        })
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

    /// Updates the tokens at once, in one database transaction, without a batch.
    ///
    /// Tokens are shared by all instances and the method takes no block, so the update skips the
    /// batch and needs no instance.
    #[instrument(skip_all)]
    async fn update_tokens(&self, tokens: &[Token]) -> Result<(), StorageError> {
        let mut conn = pool::checkout(&self.pool, self.pool_label).await?;
        conn.transaction(|conn| {
            async {
                self.instance_gateway
                    .update_tokens(tokens, conn)
                    .await?;
                Result::<(), PostgresError>::Ok(())
            }
            .scope_boxed()
        })
        .await
        .map_err(Into::into)
    }

    #[instrument(skip_all)]
    async fn get_protocol_states_delta(
        &self,
        chain: &Chain,
        start_version: Option<&BlockOrTimestamp>,
        end_version: &BlockOrTimestamp,
    ) -> Result<Vec<ProtocolComponentStateDelta>, StorageError> {
        Err(old_gateway_off("get_protocol_states_delta"))
    }

    #[instrument(skip_all)]
    async fn get_balance_deltas(
        &self,
        chain: &Chain,
        start_version: Option<&BlockOrTimestamp>,
        target_version: &BlockOrTimestamp,
    ) -> Result<Vec<ComponentBalance>, StorageError> {
        Err(old_gateway_off("get_balance_deltas"))
    }

    #[instrument(skip_all)]
    async fn get_component_balances(
        &self,
        chain: &Chain,
        system: &str,
        ids: Option<&[&str]>,
        version: Option<&Version>,
    ) -> Result<HashMap<String, HashMap<Bytes, ComponentBalance>>, StorageError> {
        self.read(|gw, conn| {
            gw.get_component_balances(chain, system, ids, version, conn)
                .scope_boxed()
        })
        .await
    }

    #[instrument(skip_all)]
    async fn get_token_prices(&self, chain: &Chain) -> Result<HashMap<Bytes, f64>, StorageError> {
        self.read(|gw, conn| {
            gw.get_token_prices(chain, conn)
                .scope_boxed()
        })
        .await
    }

    /// TODO: add to transaction instead
    #[instrument(skip_all)]
    async fn upsert_component_tvl(
        &self,
        chain: &Chain,
        tvl_values: &HashMap<String, f64>,
    ) -> Result<(), StorageError> {
        Err(old_gateway_off("upsert_component_tvl"))
    }

    #[instrument(skip_all)]
    async fn get_protocol_systems(
        &self,
        chain: &Chain,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<Vec<String>>, StorageError> {
        self.read(|gw, conn| {
            gw.get_protocol_systems(chain, pagination_params, conn)
                .scope_boxed()
        })
        .await
    }

    #[instrument(skip_all)]
    async fn get_component_tvls(
        &self,
        chain: &Chain,
        system: Option<String>,
        allowed: Option<&HashSet<String>>,
        ids: Option<&[&str]>,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<HashMap<String, f64>>, StorageError> {
        self.read(|gw, conn| {
            gw.get_component_tvls(chain, system, allowed, ids, pagination_params, conn)
                .scope_boxed()
        })
        .await
    }
}

#[expect(unused_variables, reason = "the old gateway that served these methods is off")]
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
        Err(old_gateway_off("pause_components"))
    }

    #[instrument(skip_all)]
    async fn unpause_components(
        &self,
        chain: &Chain,
        system: &str,
        component_ids: &[&str],
        unpause: &UnpauseRecord,
    ) -> Result<Vec<ComponentId>, StorageError> {
        Err(old_gateway_off("unpause_components"))
    }

    #[instrument(skip_all)]
    async fn get_component_pauses(
        &self,
        chain: &Chain,
    ) -> Result<Vec<ComponentPause>, StorageError> {
        self.read(|gw, conn| {
            gw.get_component_pauses(chain, conn)
                .scope_boxed()
        })
        .await
    }
}

#[expect(unused_variables, reason = "the old gateway that served these methods is off")]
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
        Err(old_gateway_off("get_entry_points"))
    }

    #[instrument(skip_all)]
    async fn get_entry_points_tracing_params(
        &self,
        filter: EntryPointFilter,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<HashMap<ComponentId, HashSet<EntryPointWithTracingParams>>>, StorageError>
    {
        Err(old_gateway_off("get_entry_points_tracing_params"))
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
        Err(old_gateway_off("get_traced_entry_points"))
    }

    #[instrument(skip_all)]
    async fn get_traced_entry_points_by_component(
        &self,
        filter: EntryPointFilter,
        pagination_params: Option<&PaginationParams>,
    ) -> Result<WithTotal<TracedEntryPoints>, StorageError> {
        let rows = self
            .read(|gw, conn| {
                gw.load_traced_entry_point_rows(filter, pagination_params, conn)
                    .scope_boxed()
            })
            .await?;
        decode_traced_entry_points(rows)
    }
}

impl Gateway for CachedGateway {}

#[cfg(old_gateway)]
use tycho_common::storage::ExtractorCursor;

#[cfg(old_gateway)]
/// The block number of each extractor cursor, keyed by extractor name.
fn committed_blocks(cursors: &HashMap<String, ExtractorCursor>) -> HashMap<String, u64> {
    let mut blocks = HashMap::with_capacity(cursors.len());
    for (name, cursor) in cursors {
        blocks.insert(name.clone(), cursor.block.number);
    }
    blocks
}

#[expect(unused_variables, reason = "the old gateway that served these methods is off")]
#[async_trait]
impl StateSnapshotGateway for CachedGateway {
    async fn state_snapshot(&self, chain: &Chain) -> Result<StateSnapshot, StorageError> {
        Err(old_gateway_off("state_snapshot"))
    }

    async fn catch_up_read(
        &self,
        chain: &Chain,
        since: CommitWatermark,
        system: &str,
    ) -> Result<CatchUpRead, StorageError> {
        Err(old_gateway_off("catch_up_read"))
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
            instance: None,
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
    #[cfg(old_gateway)]
    use std::collections::HashSet;
    use std::{slice, str::FromStr, time::Duration};

    use diesel::{prelude::*, sql_query, QueryableByName};
    use diesel_async::RunQueryDsl;
    #[cfg(old_gateway)]
    use tycho_common::models::ChangeType;
    use tycho_common::models::{FinancialType, ImplementationType};

    use super::*;
    #[cfg(old_gateway)]
    use crate::postgres::orm;
    use crate::postgres::{
        builder::GatewayBuilder,
        db_fixtures,
        db_fixtures::yesterday_one_am,
        instance::{orm as instance_orm, schema::tycho as instance_schema},
        schema,
        testing::run_against_db,
    };

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    /// Starts a write executor and returns a gateway bound to a new, ready instance.
    /// Like [`setup_unclaimed_instance_gateway`], with the writer epoch claimed, as the election
    /// does before any write.
    async fn setup_instance_gateway(
        connection_pool: &Pool<AsyncPgConnection>,
    ) -> (CachedGateway, InstanceId, JoinHandle<()>) {
        let (cached_gw, instance, handle) = setup_unclaimed_instance_gateway(connection_pool).await;
        cached_gw
            .increment_writer_epoch()
            .await
            .expect("the epoch increment should succeed");
        (cached_gw, instance, handle)
    }

    async fn setup_unclaimed_instance_gateway(
        connection_pool: &Pool<AsyncPgConnection>,
    ) -> (CachedGateway, InstanceId, JoinHandle<()>) {
        let mut connection = connection_pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        db_fixtures::insert_chain(&mut connection, "ethereum").await;
        db_fixtures::insert_token(
            &mut connection,
            "0000000000000000000000000000000000000000",
            "ETH",
            18,
            Some(100),
        )
        .await;
        let protocol_system_id =
            db_fixtures::insert_protocol_system(&mut connection, "vm:test".to_owned()).await;
        let instance = db_fixtures::insert_instance(&mut connection, protocol_system_id, "1").await;
        let gateway = Arc::new(PostgresGatewayNew::from_connection(&mut connection).await);
        let (tx, rx) = mpsc::channel(10);
        let write_executor = DBCacheWriteExecutor::new(
            "ethereum".to_owned(),
            connection_pool.clone(),
            gateway.clone(),
            rx,
        )
        .await;
        let handle = write_executor.run();
        let cached_gw = CachedGateway::new(tx, connection_pool.clone(), gateway)
            .for_instance("vm:test", instance);
        (cached_gw, instance, handle)
    }

    #[test_log::test(tokio::test)]
    async fn test_instance_gateway_writes_instance_tables() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, instance, handle) = setup_instance_gateway(&connection_pool).await;
            let block_1 = get_sample_block(1);
            let tx_1 = get_sample_transaction(1);
            let state = get_sample_extraction(1);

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
                .save_state(&state)
                .await
                .expect("Save state ok");
            cached_gw
                .commit_transaction(0)
                .await
                .expect("committing tx failed");
            handle.abort();

            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            assert_eq!(stored_block_hashes(&mut connection).await, vec![block_1.hash.clone()]);
            let stored_txs: i64 = schema::transaction::table
                .count()
                .get_result(&mut connection)
                .await
                .expect("counting the transactions failed");
            assert_eq!(stored_txs, 0);
            let old_states: i64 = schema::extraction_state::table
                .count()
                .get_result(&mut connection)
                .await
                .expect("counting the old extraction states failed");
            assert_eq!(old_states, 0);
            let (cursor, block_number): (Option<Bytes>, i64) =
                instance_schema::extraction_state::table
                    .filter(instance_schema::extraction_state::instance_id.eq(instance))
                    .select((
                        instance_schema::extraction_state::cursor,
                        instance_schema::extraction_state::block_number,
                    ))
                    .get_result(&mut connection)
                    .await
                    .expect("instance extraction state stored");
            assert_eq!(cursor, Some(Bytes::from(state.cursor.clone())));
            assert_eq!(block_number, 1);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_instance_batch_writes_tokens_and_balances() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, instance, handle) = setup_instance_gateway(&connection_pool).await;
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let component =
                db_fixtures::insert_instance_component(&mut connection, instance, "pool", &[])
                    .await;
            let block_1 = get_sample_block(1);
            let tx_1 = get_sample_transaction(1);
            let token_address = Bytes::from("0x0a");
            let token = models::token::Token::new(
                &token_address,
                "A",
                18,
                0,
                &[],
                models::Chain::Ethereum,
                100,
            );
            let balance = models::protocol::ComponentBalance::new(
                token_address.clone(),
                Bytes::from(7_u64),
                7.0,
                tx_1.hash.clone(),
                "pool",
            );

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
            // Staged before the token: the executor writes tokens first anyway.
            cached_gw
                .add_component_balances(&[balance])
                .await
                .expect("Staging balances ok");
            cached_gw
                .add_tokens(&[token])
                .await
                .expect("Staging tokens ok");
            cached_gw
                .commit_transaction(0)
                .await
                .expect("committing tx failed");
            handle.abort();

            let stored_tokens: i64 = schema::token::table
                .filter(schema::token::address.eq(&token_address))
                .count()
                .get_result(&mut connection)
                .await
                .expect("counting the tokens failed");
            assert_eq!(stored_tokens, 1);
            let stored_balance: (i64, Bytes, Bytes, NaiveDateTime, i32) =
                instance_schema::component_balance::table
                    .filter(instance_schema::component_balance::instance_id.eq(instance))
                    .select((
                        instance_schema::component_balance::protocol_component_id,
                        instance_schema::component_balance::token,
                        instance_schema::component_balance::new_balance,
                        instance_schema::component_balance::valid_from,
                        instance_schema::component_balance::tx_index,
                    ))
                    .get_result(&mut connection)
                    .await
                    .expect("instance balance stored");
            assert_eq!(
                stored_balance,
                (component, token_address, Bytes::from(7_u64), block_1.ts, 1)
            );
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_instance_batch_writes_contracts() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, instance, handle) = setup_instance_gateway(&connection_pool).await;
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let usdc = Bytes::from("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");
            db_fixtures::insert_token(&mut connection, &hex::encode(&usdc), "USDC", 6, Some(100))
                .await;
            let block_1 = get_sample_block(1);
            let tx_1 = get_sample_transaction(1);
            let address = Bytes::from("0x6b175474e89094c44da98b954eedeac495271d0f");
            let creation = AccountDelta::new(
                Chain::Ethereum,
                address.clone(),
                HashMap::from([(Bytes::from("0x01"), Some(Bytes::from("0x0a")))]),
                Some(Bytes::from(7_u64)),
                Some(Bytes::from("0x6080")),
                models::ChangeType::Creation,
            );
            let token_balance = models::contract::AccountBalance::new(
                address.clone(),
                usdc.clone(),
                Bytes::from(5_u64),
                tx_1.hash.clone(),
            );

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
            // Staged before the account: the executor writes accounts first anyway.
            cached_gw
                .update_contracts(&[(tx_1.hash.clone(), creation.clone())])
                .await
                .expect("Staging contract changes ok");
            cached_gw
                .add_account_balances(&[token_balance])
                .await
                .expect("Staging account balances ok");
            cached_gw
                .insert_contract(&creation.ref_into_account(&tx_1))
                .await
                .expect("Staging account ok");
            cached_gw
                .save_state(&get_sample_extraction(1))
                .await
                .expect("Save state ok");
            cached_gw
                .commit_transaction(0)
                .await
                .expect("committing tx failed");
            handle.abort();

            let system: i64 = schema::protocol_system::table
                .filter(schema::protocol_system::name.eq("vm:test"))
                .select(schema::protocol_system::id)
                .get_result(&mut connection)
                .await
                .expect("the protocol system is stored");
            db_fixtures::set_active_instance(&mut connection, system, Some(instance)).await;
            let gateway = PostgresGatewayNew::from_connection(&mut connection).await;
            let contracts = gateway
                .get_contracts(
                    &Chain::Ethereum,
                    "vm:test",
                    Some(slice::from_ref(&address)),
                    None,
                    true,
                    None,
                    &mut connection,
                )
                .await
                .expect("reading the contracts failed")
                .entity;
            assert_eq!(contracts.len(), 1);
            let contract = &contracts[0];
            assert_eq!(contract.code, Bytes::from("0x6080"));
            assert_eq!(contract.code_modify_tx, tx_1.hash);
            assert_eq!(contract.slots, HashMap::from([(Bytes::from("0x01"), Bytes::from("0x0a"))]));
            assert_eq!(contract.native_balance, Bytes::from(7_u64));
            let token_balances = gateway
                .get_account_balances(
                    &Chain::Ethereum,
                    "vm:test",
                    Some(slice::from_ref(&address)),
                    None,
                    false,
                    &mut connection,
                )
                .await
                .expect("reading the account balances failed");
            assert_eq!(token_balances[&address][&usdc].balance, Bytes::from(5_u64));
            // The read leaves out the creation transaction; the account row stores it.
            let creation: (Option<Bytes>, Option<i64>) = instance_schema::account::table
                .filter(instance_schema::account::instance_id.eq(instance))
                .select((
                    instance_schema::account::creation_tx_hash,
                    instance_schema::account::creation_block,
                ))
                .get_result(&mut connection)
                .await
                .expect("the account is stored");
            assert_eq!(creation, (Some(tx_1.hash.clone()), Some(1)));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_instance_batch_writes_components_and_state() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, instance, handle) = setup_instance_gateway(&connection_pool).await;
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let usdc = Bytes::from("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");
            db_fixtures::insert_token(&mut connection, &hex::encode(&usdc), "USDC", 6, Some(100))
                .await;
            db_fixtures::insert_protocol_type(&mut connection, "pool", None, None, None).await;
            let block_1 = get_sample_block(1);
            let tx_1 = get_sample_transaction(1);
            let address = Bytes::from("0x6b175474e89094c44da98b954eedeac495271d0f");
            let creation = AccountDelta::new(
                Chain::Ethereum,
                address.clone(),
                HashMap::new(),
                None,
                Some(Bytes::from("0x6080")),
                models::ChangeType::Creation,
            );
            let component = models::protocol::ProtocolComponent::new(
                "pool",
                "vm:test",
                "pool",
                Chain::Ethereum,
                vec![usdc.clone()],
                vec![address.clone()],
                HashMap::new(),
                models::ChangeType::Creation,
                tx_1.hash.clone(),
                block_1.ts,
            );
            let state = models::protocol::ProtocolComponentStateDelta::new(
                "pool",
                HashMap::from([("reserve".to_string(), Bytes::from(1_u64))]),
                HashSet::new(),
            );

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
            // Staged before the component and the contract: the executor writes contracts, then
            // components, then state.
            cached_gw
                .update_protocol_states(&[(tx_1.hash.clone(), state)])
                .await
                .expect("Staging protocol states ok");
            cached_gw
                .add_protocol_components(slice::from_ref(&component))
                .await
                .expect("Staging components ok");
            cached_gw
                .insert_contract(&creation.ref_into_account(&tx_1))
                .await
                .expect("Staging account ok");
            cached_gw
                .commit_transaction(0)
                .await
                .expect("committing tx failed");
            handle.abort();

            let system: i64 = schema::protocol_system::table
                .filter(schema::protocol_system::name.eq("vm:test"))
                .select(schema::protocol_system::id)
                .get_result(&mut connection)
                .await
                .expect("the protocol system is stored");
            db_fixtures::set_active_instance(&mut connection, system, Some(instance)).await;
            let gateway = PostgresGatewayNew::from_connection(&mut connection).await;
            let components = gateway
                .get_protocol_components(
                    &Chain::Ethereum,
                    Some("vm:test".to_string()),
                    Some(&["pool"]),
                    None,
                    None,
                    &mut connection,
                )
                .await
                .expect("reading the components failed")
                .entity;
            assert_eq!(components.len(), 1);
            assert_eq!(components[0].tokens, vec![usdc.clone()]);
            assert_eq!(components[0].contract_addresses, vec![address.clone()]);
            assert_eq!(components[0].creation_tx, tx_1.hash);
            let states = gateway
                .get_protocol_states(
                    &Chain::Ethereum,
                    None,
                    Some("vm:test".to_string()),
                    Some(&["pool"]),
                    false,
                    None,
                    &mut connection,
                )
                .await
                .expect("reading the state failed")
                .entity;
            assert_eq!(states.len(), 1);
            assert_eq!(
                states[0].attributes,
                HashMap::from([("reserve".to_string(), Bytes::from(1_u64))])
            );
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_instance_batch_writes_entry_points() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, instance, handle) = setup_instance_gateway(&connection_pool).await;
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            db_fixtures::insert_protocol_type(&mut connection, "pool", None, None, None).await;
            let block_1 = get_sample_block(1);
            let tx_1 = get_sample_transaction(1);
            let address = Bytes::from("0x6b175474e89094c44da98b954eedeac495271d0f");
            let creation = AccountDelta::new(
                Chain::Ethereum,
                address.clone(),
                HashMap::new(),
                None,
                Some(Bytes::from("0x6080")),
                models::ChangeType::Creation,
            );
            let component = models::protocol::ProtocolComponent::new(
                "pool",
                "vm:test",
                "pool",
                Chain::Ethereum,
                vec![],
                vec![address.clone()],
                HashMap::new(),
                models::ChangeType::Creation,
                tx_1.hash.clone(),
                block_1.ts,
            );
            let entry_point =
                EntryPoint::new("ep".to_string(), address.clone(), "getRate()".to_string());
            let params = TracingParams::RPCTracer(models::blockchain::RPCTracerParams::new(
                None,
                Bytes::from("0x679aefce"),
            ));
            let traced = TracedEntryPoint::new(
                EntryPointWithTracingParams::new(entry_point.clone(), params.clone()),
                block_1.hash.clone(),
                TracingResult::new(
                    HashSet::new(),
                    HashMap::from([(address.clone(), HashSet::from([Bytes::from(1_u64)]))]),
                ),
            );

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
            // Staged before the component and the contract: the executor writes contracts, then
            // components, then entry points, params and traced results.
            cached_gw
                .upsert_traced_entry_points(slice::from_ref(&traced))
                .await
                .expect("Staging traced entry points ok");
            cached_gw
                .insert_entry_point_tracing_params(&HashMap::from([(
                    "ep".to_string(),
                    HashSet::from([(params, "pool".to_string())]),
                )]))
                .await
                .expect("Staging tracing params ok");
            cached_gw
                .insert_entry_points(&HashMap::from([(
                    "pool".to_string(),
                    HashSet::from([entry_point]),
                )]))
                .await
                .expect("Staging entry points ok");
            cached_gw
                .add_protocol_components(slice::from_ref(&component))
                .await
                .expect("Staging components ok");
            cached_gw
                .insert_contract(&creation.ref_into_account(&tx_1))
                .await
                .expect("Staging account ok");
            cached_gw
                .commit_transaction(0)
                .await
                .expect("committing tx failed");
            handle.abort();

            let entry_points: i64 = instance_schema::entry_point::table
                .filter(instance_schema::entry_point::instance_id.eq(instance))
                .count()
                .get_result(&mut connection)
                .await
                .expect("counting the entry points failed");
            let component_links: i64 = instance_schema::protocol_component_uses_entry_point::table
                .filter(
                    instance_schema::protocol_component_uses_entry_point::instance_id.eq(instance),
                )
                .count()
                .get_result(&mut connection)
                .await
                .expect("counting the entry point links failed");
            let params_links: i64 =
                instance_schema::protocol_component_has_entry_point_tracing_params::table
                    .filter(
                        instance_schema::protocol_component_has_entry_point_tracing_params::instance_id
                            .eq(instance),
                    )
                    .count()
                    .get_result(&mut connection)
                    .await
                    .expect("counting the params links failed");
            let account_links: i64 = instance_schema::entry_point_tracing_params_calls_account::table
                .filter(
                    instance_schema::entry_point_tracing_params_calls_account::instance_id
                        .eq(instance),
                )
                .count()
                .get_result(&mut connection)
                .await
                .expect("counting the account links failed");
            assert_eq!((entry_points, component_links, params_links, account_links), (1, 1, 1, 1));
            let results: Vec<(i64, Bytes)> = instance_schema::entry_point_tracing_result::table
                .filter(instance_schema::entry_point_tracing_result::instance_id.eq(instance))
                .select((
                    instance_schema::entry_point_tracing_result::detection_block_number,
                    instance_schema::entry_point_tracing_result::detection_block_hash,
                ))
                .load(&mut connection)
                .await
                .expect("loading the traced results failed");
            assert_eq!(results, vec![(1, block_1.hash.clone())]);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_fresh_gateway_keeps_instance() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, instance, handle) = setup_instance_gateway(&connection_pool).await;
            handle.abort();

            assert_eq!(
                cached_gw
                    .new_instance()
                    .instance_gateway
                    .bound_instance(),
                Some(instance)
            );
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_active_protocols_reads_the_pointers() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, instance, handle) = setup_instance_gateway(&connection_pool).await;
            handle.abort();
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let system: i64 = schema::protocol_system::table
                .filter(schema::protocol_system::name.eq("vm:test"))
                .select(schema::protocol_system::id)
                .get_result(&mut connection)
                .await
                .expect("the protocol system is stored");

            let before = cached_gw
                .active_protocols()
                .await
                .expect("reading the pointers failed");
            db_fixtures::set_active_instance(&mut connection, system, Some(instance)).await;
            let after = cached_gw
                .active_protocols()
                .await
                .expect("reading the pointers failed");

            assert_eq!(before, Vec::new());
            assert_eq!(after, vec![("vm:test".to_string(), instance)]);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_add_protocol_types_writes_without_a_batch() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, _instance, handle) = setup_instance_gateway(&connection_pool).await;

            cached_gw
                .add_protocol_types(&[ProtocolType::new(
                    "test_pool".to_string(),
                    FinancialType::Swap,
                    None,
                    ImplementationType::Vm,
                )])
                .await
                .expect("Adding protocol types ok");
            handle.abort();

            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let names: Vec<String> = schema::protocol_type::table
                .select(schema::protocol_type::name)
                .load(&mut connection)
                .await
                .expect("reading the protocol types failed");
            assert_eq!(names, vec!["test_pool".to_string()]);
        })
        .await;
    }

    /// Stores `addresses` as tokens of quality 100 and returns a gateway with no instance.
    async fn setup_token_gateway(
        connection_pool: &Pool<AsyncPgConnection>,
        addresses: &[&str],
    ) -> CachedGateway {
        let mut connection = connection_pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        db_fixtures::insert_chain(&mut connection, "ethereum").await;
        for address in addresses {
            db_fixtures::insert_token(&mut connection, address, "TKN", 18, Some(100)).await;
        }
        let gateway = Arc::new(PostgresGatewayNew::from_connection(&mut connection).await);
        let (tx, _rx) = mpsc::channel(1);
        CachedGateway::new(tx, connection_pool.clone(), gateway)
    }

    async fn stored_quality(conn: &mut AsyncPgConnection, address: &Bytes) -> i32 {
        schema::token::table
            .filter(schema::token::address.eq(address))
            .select(schema::token::quality)
            .first(conn)
            .await
            .expect("reading the token failed")
    }

    #[test_log::test(tokio::test)]
    async fn test_update_tokens_writes_without_an_instance() {
        run_against_db(|connection_pool| async move {
            let address = "0000000000000000000000000000000000000000";
            let cached_gw = setup_token_gateway(&connection_pool, &[address]).await;
            let address = Bytes::from_str(address).expect("valid address");

            cached_gw
                .update_tokens(&[Token::new(
                    &address,
                    "TKN",
                    18,
                    0,
                    &[Some(21_000)],
                    Chain::Ethereum,
                    51,
                )])
                .await
                .expect("Updating tokens ok");

            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            assert_eq!(stored_quality(&mut connection, &address).await, 51);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_failed_token_update_writes_nothing() {
        run_against_db(|connection_pool| async move {
            let first = "0000000000000000000000000000000000000001";
            let second = "0000000000000000000000000000000000000002";
            let cached_gw = setup_token_gateway(&connection_pool, &[first, second]).await;
            let first = Bytes::from_str(first).expect("valid address");
            let second = Bytes::from_str(second).expect("valid address");
            let valid = Token::new(&first, "TKN", 18, 0, &[], Chain::Ethereum, 51);
            // A tax that does not fit the column fails after the first token is updated.
            let invalid = Token::new(&second, "TKN", 18, u64::MAX, &[], Chain::Ethereum, 51);

            let res = cached_gw
                .update_tokens(&[valid, invalid])
                .await;

            assert!(matches!(res, Err(StorageError::DecodeError(_))), "{res:?}");
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            assert_eq!(stored_quality(&mut connection, &first).await, 100);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_instance_batch_with_failing_op_writes_nothing() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, _instance, handle) = setup_instance_gateway(&connection_pool).await;
            let block_1 = get_sample_block(1);
            let block_2 = get_sample_block(2);
            // The state names block 2, which is neither in the batch nor stored.
            let state =
                ExtractionState { block_hash: block_2.hash.clone(), ..get_sample_extraction(1) };

            cached_gw
                .start_transaction(&block_1, None)
                .await;
            cached_gw
                .upsert_block(slice::from_ref(&block_1))
                .await
                .expect("Upsert block 1 ok");
            cached_gw
                .save_state(&state)
                .await
                .expect("Staging the state ok");
            let res = cached_gw.commit_transaction(0).await;
            handle.abort();

            assert!(matches!(res, Err(StorageError::NoRelatedEntity(_, _, _))), "{res:?}");
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            assert!(stored_block_hashes(&mut connection)
                .await
                .is_empty());
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_batch_without_instance_writes_nothing() {
        run_against_db(|connection_pool| async move {
            let (instance_gw, _instance, handle) = setup_instance_gateway(&connection_pool).await;
            let unbound = {
                let mut connection = connection_pool
                    .get()
                    .await
                    .expect("Failed to get a connection from the pool");
                Arc::new(PostgresGatewayNew::from_connection(&mut connection).await)
            };
            let cached_gw =
                CachedGateway { instance_gateway: unbound, ..instance_gw.new_instance() };
            let block_1 = get_sample_block(1);

            cached_gw
                .start_transaction(&block_1, None)
                .await;
            cached_gw
                .upsert_block(slice::from_ref(&block_1))
                .await
                .expect("Upsert block 1 ok");
            let res = cached_gw.commit_transaction(0).await;
            handle.abort();

            assert!(matches!(res, Err(StorageError::Unsupported(_))), "{res:?}");
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            assert!(stored_block_hashes(&mut connection)
                .await
                .is_empty());
        })
        .await;
    }

    /// Writes block 1 in one batch of `cached_gw` and returns the result of the commit.
    async fn write_block_1(cached_gw: &CachedGateway) -> Result<(), StorageError> {
        let block_1 = get_sample_block(1);
        cached_gw
            .start_transaction(&block_1, None)
            .await;
        cached_gw
            .upsert_block(slice::from_ref(&block_1))
            .await
            .expect("Upsert block 1 ok");
        cached_gw.commit_transaction(0).await
    }

    #[test_log::test(tokio::test)]
    async fn test_instance_writes_fail_until_the_writer_epoch_is_incremented() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, _instance, handle) =
                setup_unclaimed_instance_gateway(&connection_pool).await;

            let before_claim = write_block_1(&cached_gw).await;
            let epoch = cached_gw
                .increment_writer_epoch()
                .await
                .expect("the epoch increment should succeed");
            let after_claim = write_block_1(&cached_gw).await;
            handle.abort();

            assert!(
                matches!(before_claim, Err(StorageError::Unexpected(ref msg)) if msg.contains("not claimed")),
                "unexpected result before the claim: {before_claim:?}"
            );
            assert!(epoch > 0);
            assert_eq!(after_claim, Ok(()));
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            assert_eq!(stored_block_hashes(&mut connection).await, vec![get_sample_block(1).hash]);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_instance_write_is_fenced_after_another_writer_claims() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, _instance, handle) = setup_instance_gateway(&connection_pool).await;
            let claimed = cached_gw
                .instance_gateway
                .claimed_epoch
                .get()
                .expect("the setup claims an epoch");
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let newer_epoch = writer_epoch::ClaimedEpoch::default()
                .increment_writer_epoch(&mut connection)
                .await
                .expect("second writer should claim");

            let res = write_block_1(&cached_gw).await;
            handle.abort();

            assert_eq!(res, Err(StorageError::Fenced { claimed, current: newer_epoch }));
            assert!(
                stored_block_hashes(&mut connection)
                    .await
                    .is_empty(),
                "a fenced write must not reach the database"
            );
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_instance_write_waiting_on_a_concurrent_claim_is_fenced() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, _instance, handle) = setup_instance_gateway(&connection_pool).await;
            let claimed = cached_gw
                .instance_gateway
                .claimed_epoch
                .get()
                .expect("the setup claims an epoch");
            let db_url =
                std::env::var("DATABASE_URL").expect("Database URL must be set for testing");
            // A dedicated connection: when the test panics before the commit, dropping it closes
            // the socket and Postgres rolls the claim back. A pooled connection would return to
            // the pool with the epoch row still locked.
            let mut claimer = AsyncPgConnection::establish(&db_url)
                .await
                .expect("Failed to connect to the database");
            sql_query("BEGIN")
                .execute(&mut claimer)
                .await
                .expect("Failed to begin the claim");
            let newer_epoch = writer_epoch::ClaimedEpoch::default()
                .increment_writer_epoch(&mut claimer)
                .await
                .expect("second writer should claim");
            let mut connection = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");

            let (res, ()) = tokio::join!(write_block_1(&cached_gw), async {
                // The write blocks on the epoch row until the claim commits.
                await_lock_waiter(&mut connection).await;
                sql_query("COMMIT")
                    .execute(&mut claimer)
                    .await
                    .expect("Failed to commit the claim");
            });
            handle.abort();

            assert_eq!(res, Err(StorageError::Fenced { claimed, current: newer_epoch }));
            assert!(
                stored_block_hashes(&mut connection)
                    .await
                    .is_empty(),
                "a fenced write must not reach the database"
            );
        })
        .await;
    }

    #[derive(diesel::QueryableByName)]
    struct Setting {
        #[diesel(sql_type = diesel::sql_types::Text)]
        value: String,
    }

    /// Value of the Postgres setting `name` on `conn`.
    async fn setting(conn: &mut AsyncPgConnection, name: &str) -> Result<String, StorageError> {
        diesel::sql_query("SELECT current_setting($1) AS value")
            .bind::<diesel::sql_types::Text, _>(name)
            .get_result::<Setting>(conn)
            .await
            .map(|row| row.value)
            .map_err(|e| StorageError::Unexpected(e.to_string()))
    }

    async fn backend_pid(conn: &mut AsyncPgConnection) -> Result<String, StorageError> {
        diesel::sql_query("SELECT pg_backend_pid()::text AS value")
            .get_result::<Setting>(conn)
            .await
            .map(|row| row.value)
            .map_err(|e| StorageError::Unexpected(e.to_string()))
    }

    /// Plan mode, read-only flag, isolation level and backend pid that a read of `gw` sees.
    async fn read_settings(gw: &CachedGateway) -> (String, String, String, String) {
        gw.read(|_, conn| {
            async move {
                Ok((
                    setting(conn, "plan_cache_mode").await?,
                    setting(conn, "transaction_read_only").await?,
                    setting(conn, "transaction_isolation").await?,
                    backend_pid(conn).await?,
                ))
            }
            .scope_boxed()
        })
        .await
        .expect("the read failed")
    }

    #[test_log::test(tokio::test)]
    async fn test_read_on_extraction_pool_forces_custom_plans_in_a_read_only_snapshot() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, _instance, handle) = setup_instance_gateway(&connection_pool).await;
            // One connection, so the read and the later query share it.
            cached_gw.pool().resize(1);

            let (plan_mode, read_only, isolation, read_pid) = read_settings(&cached_gw).await;
            let mut conn = cached_gw
                .pool()
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let after = setting(&mut conn, "plan_cache_mode")
                .await
                .expect("reading the setting failed");
            let later_pid = backend_pid(&mut conn)
                .await
                .expect("reading the backend pid failed");
            handle.abort();

            assert_eq!(plan_mode, "force_custom_plan");
            assert_eq!(read_only, "on");
            assert_eq!(isolation, "repeatable read");
            assert_eq!(read_pid, later_pid);
            assert_eq!(after, "auto");
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_read_on_rpc_pool_forces_custom_plans_from_the_pool() {
        run_against_db(|_| async move {
            let db_url = std::env::var("DATABASE_URL").expect("Database URL must be set");
            let (_extraction_gw, rpc_gw, handle) = GatewayBuilder::new(&db_url)
                .set_chains(&[Chain::Ethereum])
                .build_with_rpc_gateway()
                .await
                .expect("gateways should build");

            let (plan_mode, read_only, isolation, _) = read_settings(&rpc_gw).await;
            handle.abort();

            assert_eq!(plan_mode, "force_custom_plan");
            assert_eq!(read_only, "on");
            assert_eq!(isolation, "repeatable read");
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_read_cannot_write() {
        run_against_db(|connection_pool| async move {
            let (cached_gw, _instance, handle) = setup_instance_gateway(&connection_pool).await;

            let res = cached_gw
                .read(|_, conn| {
                    async move {
                        diesel::sql_query("UPDATE chain SET name = name")
                            .execute(conn)
                            .await
                            .map_err(|e| StorageError::Unexpected(e.to_string()))
                    }
                    .scope_boxed()
                })
                .await;
            handle.abort();

            let err = res.expect_err("the write inside a read must fail");
            assert!(
                err.to_string()
                    .contains("read-only transaction"),
                "{err}"
            );
        })
        .await;
    }

    struct ReadSetup {
        gateway: CachedGateway,
        chain_id: i64,
        curve: InstanceId,
        curve_inactive: InstanceId,
        uniswap_v4: InstanceId,
    }

    /// A gateway on "vm:curve" and "uniswap_v4", each with an active instance, and a second,
    /// inactive instance of "vm:curve". Its write executor does not run.
    async fn setup_read_gateway(connection_pool: &Pool<AsyncPgConnection>) -> ReadSetup {
        let mut conn = connection_pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        let chain_id = db_fixtures::insert_chain(&mut conn, "ethereum").await;
        let curve_system_id =
            db_fixtures::insert_protocol_system(&mut conn, "vm:curve".to_owned()).await;
        let uniswap_v4_system_id =
            db_fixtures::insert_protocol_system(&mut conn, "uniswap_v4".to_owned()).await;
        let curve = db_fixtures::insert_instance(&mut conn, curve_system_id, "1").await;
        let curve_inactive = db_fixtures::insert_instance(&mut conn, curve_system_id, "2").await;
        let uniswap_v4 = db_fixtures::insert_instance(&mut conn, uniswap_v4_system_id, "1").await;
        db_fixtures::set_active_instance(&mut conn, curve_system_id, Some(curve)).await;
        db_fixtures::set_active_instance(&mut conn, uniswap_v4_system_id, Some(uniswap_v4)).await;
        let instance_gw = Arc::new(PostgresGatewayNew::from_connection(&mut conn).await);
        let (tx, _rx) = mpsc::channel(10);
        let gateway = CachedGateway::new(tx, connection_pool.clone(), instance_gw);
        ReadSetup { gateway, chain_id, curve, curve_inactive, uniswap_v4 }
    }

    /// Inserts a component with a token and a TVL. Returns the component id.
    async fn insert_component_with_tvl(
        pool: &Pool<AsyncPgConnection>,
        instance: InstanceId,
        external_id: &str,
        tvl: f64,
    ) -> i64 {
        let mut conn = pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        let id = db_fixtures::insert_instance_component(
            &mut conn,
            instance,
            external_id,
            &[Bytes::from("0x01")],
        )
        .await;
        db_fixtures::insert_instance_tvl(&mut conn, instance, id, tvl).await;
        id
    }

    #[test_log::test(tokio::test)]
    async fn test_get_protocol_components_reads_the_active_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_component_with_tvl(&connection_pool, s.curve, "a", 1.0).await;
            insert_component_with_tvl(&connection_pool, s.curve_inactive, "b", 2.0).await;
            insert_component_with_tvl(&connection_pool, s.uniswap_v4, "u", 3.0).await;

            let of_curve = s
                .gateway
                .get_protocol_components(
                    &Chain::Ethereum,
                    Some("vm:curve".to_owned()),
                    None,
                    None,
                    None,
                )
                .await
                .expect("reading the components of a protocol failed");
            let all = s
                .gateway
                .get_protocol_components(&Chain::Ethereum, None, None, None, None)
                .await
                .expect("reading all components failed");

            let ids_of_curve: Vec<_> = of_curve
                .entity
                .iter()
                .map(|c| c.id.as_str())
                .collect();
            let mut all_ids: Vec<_> = all
                .entity
                .iter()
                .map(|c| c.id.as_str())
                .collect();
            all_ids.sort_unstable();
            assert_eq!(ids_of_curve, ["a"]);
            assert_eq!(of_curve.total, Some(1));
            assert_eq!(all_ids, ["a", "u"]);
            assert_eq!(all.total, Some(2));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_protocol_systems_lists_protocols_with_an_active_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;

            let systems = s
                .gateway
                .get_protocol_systems(&Chain::Ethereum, None)
                .await
                .expect("reading the protocol systems failed");

            assert_eq!(systems.entity, ["uniswap_v4", "vm:curve"]);
            assert_eq!(systems.total, Some(2));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_component_pauses_returns_the_open_pauses() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            let mut conn = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let system_id =
                db_fixtures::insert_protocol_system(&mut conn, "ambient".to_owned()).await;
            let paused_at = chrono::DateTime::from_timestamp(1_000, 0)
                .expect("a valid timestamp")
                .naive_utc();
            for (component_id, unpaused_at) in [("open", None), ("closed", Some(paused_at))] {
                diesel::insert_into(schema::component_pause::table)
                    .values((
                        schema::component_pause::chain_id.eq(s.chain_id),
                        schema::component_pause::protocol_system_id.eq(system_id),
                        schema::component_pause::component_id.eq(component_id),
                        schema::component_pause::reason.eq("a reason"),
                        schema::component_pause::actor.eq("operator"),
                        schema::component_pause::paused_at.eq(paused_at),
                        schema::component_pause::unpaused_at.eq(unpaused_at),
                    ))
                    .execute(&mut conn)
                    .await
                    .expect("inserting a pause row failed");
            }
            drop(conn);

            let pauses = s
                .gateway
                .get_component_pauses(&Chain::Ethereum)
                .await
                .expect("reading the component pauses failed");

            assert_eq!(pauses.len(), 1);
            assert_eq!(pauses[0].protocol_system, "ambient");
            assert_eq!(pauses[0].record.component_id, "open");
            assert_eq!(pauses[0].paused_at, paused_at);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_traced_entry_points_by_component_reads_the_read_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            let mut conn = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let target = Bytes::from("0xEdf63cce4bA70cbE74064b7687882E71ebB0e988");
            let inactive_target = Bytes::from("0x7bc3485026Ac48b6cf9BaF0A377477Fff5703Af8");
            let params = models::blockchain::RPCTracerParams::new(None, Bytes::from("0x679aefce"));
            let result = TracingResult::new(HashSet::new(), HashMap::new());
            for (instance, target) in [(s.curve, &target), (s.curve_inactive, &inactive_target)] {
                let component_id = db_fixtures::insert_instance_component(
                    &mut conn,
                    instance,
                    "pool",
                    &[Bytes::from("0x01")],
                )
                .await;
                let entry_point_id: i64 = diesel::insert_into(instance_schema::entry_point::table)
                    .values(instance_orm::NewEntryPoint {
                        instance_id: instance,
                        external_id: "ep".to_owned(),
                        target: target.clone(),
                        signature: "getRate()".to_owned(),
                    })
                    .returning(instance_schema::entry_point::id)
                    .get_result(&mut conn)
                    .await
                    .expect("inserting the entry point failed");
                let params_id: i64 =
                    diesel::insert_into(instance_schema::entry_point_tracing_params::table)
                        .values(instance_orm::NewEntryPointTracingParams {
                            instance_id: instance,
                            entry_point_id,
                            tracing_type: instance_orm::EntryPointTracingType::RpcTracer,
                            data: Some(serde_json::to_value(&params).expect("params are JSON")),
                        })
                        .returning(instance_schema::entry_point_tracing_params::id)
                        .get_result(&mut conn)
                        .await
                        .expect("inserting the tracing params failed");
                diesel::insert_into(
                    instance_schema::protocol_component_has_entry_point_tracing_params::table,
                )
                .values(instance_orm::ProtocolComponentHasEntryPointTracingParams {
                    instance_id: instance,
                    protocol_component_id: component_id,
                    entry_point_tracing_params_id: params_id,
                })
                .execute(&mut conn)
                .await
                .expect("linking the tracing params failed");
                diesel::insert_into(instance_schema::entry_point_tracing_result::table)
                    .values(instance_orm::NewEntryPointTracingResult {
                        instance_id: instance,
                        entry_point_tracing_params_id: params_id,
                        detection_block_number: 1,
                        detection_block_hash: Bytes::from(vec![1u8; 32]),
                        detection_data: serde_json::to_value(&result).expect("a result is JSON"),
                    })
                    .execute(&mut conn)
                    .await
                    .expect("inserting the tracing result failed");
            }
            drop(conn);

            let traced = s
                .gateway
                .get_traced_entry_points_by_component(
                    EntryPointFilter::new("vm:curve".to_owned()),
                    None,
                )
                .await
                .expect("reading the traced entry points failed");
            let traced_of_inactive = s
                .gateway
                .for_instance("vm:curve", s.curve_inactive)
                .get_traced_entry_points_by_component(
                    EntryPointFilter::new("vm:curve".to_owned()),
                    None,
                )
                .await
                .expect("reading the traced entry points of the bound instance failed");

            let expected = |target: Bytes| {
                let entry_point = EntryPointWithTracingParams::new(
                    EntryPoint::new("ep".to_owned(), target, "getRate()".to_owned()),
                    TracingParams::RPCTracer(params.clone()),
                );
                HashMap::from([("pool".to_owned(), vec![(entry_point, result.clone())])])
            };
            assert_eq!(traced.entity, expected(target));
            assert_eq!(traced.total, None);
            assert_eq!(traced_of_inactive.entity, expected(inactive_target));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_component_tvls_reads_the_active_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_component_with_tvl(&connection_pool, s.curve, "a", 1.0).await;
            insert_component_with_tvl(&connection_pool, s.curve_inactive, "b", 2.0).await;
            insert_component_with_tvl(&connection_pool, s.uniswap_v4, "u", 3.0).await;

            let of_curve = s
                .gateway
                .get_component_tvls(&Chain::Ethereum, Some("vm:curve".to_owned()), None, None, None)
                .await
                .expect("reading the TVLs of a protocol failed");
            let all = s
                .gateway
                .get_component_tvls(&Chain::Ethereum, None, None, None, None)
                .await
                .expect("reading all TVLs failed");

            assert_eq!(of_curve.entity, HashMap::from([("a".to_owned(), 1.0)]));
            assert_eq!(of_curve.total, Some(1));
            assert_eq!(all.entity, HashMap::from([("a".to_owned(), 1.0), ("u".to_owned(), 3.0)]));
            assert_eq!(all.total, Some(2));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_component_tvls_without_a_protocol_keep_to_the_allowed_protocols() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_component_with_tvl(&connection_pool, s.curve, "a", 1.0).await;
            insert_component_with_tvl(&connection_pool, s.uniswap_v4, "u", 3.0).await;
            let allowed = HashSet::from(["uniswap_v4".to_owned()]);

            let tvls = s
                .gateway
                .get_component_tvls(&Chain::Ethereum, None, Some(&allowed), None, None)
                .await
                .expect("reading the allowed TVLs failed");

            assert_eq!(tvls.entity, HashMap::from([("u".to_owned(), 3.0)]));
            assert_eq!(tvls.total, Some(1));
        })
        .await;
    }

    /// Inserts a component with the state attribute "reserve" and a balance of its token.
    async fn insert_component_with_state_and_balance(
        pool: &Pool<AsyncPgConnection>,
        instance: InstanceId,
        external_id: &str,
        value: &str,
    ) {
        let mut conn = pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        let id = db_fixtures::insert_instance_component(
            &mut conn,
            instance,
            external_id,
            &[Bytes::from("0x01")],
        )
        .await;
        db_fixtures::insert_instance_state(&mut conn, instance, id, "reserve", Bytes::from(value))
            .await;
        db_fixtures::insert_instance_component_balance(
            &mut conn,
            instance,
            id,
            Bytes::from("0x01"),
            Bytes::from(value),
            1.0,
        )
        .await;
    }

    /// Sets the head of the instance to 2020-01-02 and returns a version of 2020-01-01, which is
    /// before the head.
    async fn version_before_head(pool: &Pool<AsyncPgConnection>, instance: InstanceId) -> Version {
        let mut conn = pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        let day = |d| {
            chrono::NaiveDate::from_ymd_opt(2020, 1, d)
                .and_then(|date| date.and_hms_opt(0, 0, 0))
                .expect("a valid date")
        };
        db_fixtures::set_instance_head(&mut conn, instance, day(2)).await;
        Version(BlockOrTimestamp::Timestamp(day(1)), tycho_common::storage::VersionKind::Last)
    }

    /// The error of a past read that reached the instance gateway: the version is before the
    /// history horizon. The stub of the old gateway returns another message.
    fn assert_history_horizon_error<T: std::fmt::Debug>(result: Result<T, StorageError>) {
        match result {
            Err(StorageError::Unsupported(message)) => {
                assert!(message.contains("history horizon"), "{message}")
            }
            other => panic!("expected the history horizon error, got {other:?}"),
        }
    }

    #[test_log::test(tokio::test)]
    async fn test_get_protocol_states_reads_the_active_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_component_with_state_and_balance(&connection_pool, s.curve, "a", "0x0a").await;
            insert_component_with_state_and_balance(
                &connection_pool,
                s.curve_inactive,
                "b",
                "0x0b",
            )
            .await;
            insert_component_with_state_and_balance(&connection_pool, s.uniswap_v4, "u", "0x0c")
                .await;

            let states = s
                .gateway
                .get_protocol_states(
                    &Chain::Ethereum,
                    None,
                    Some("vm:curve".to_owned()),
                    None,
                    true,
                    None,
                )
                .await
                .expect("reading the states of a protocol failed");

            let expected = ProtocolComponentState::new(
                "a",
                HashMap::from([("reserve".to_owned(), Bytes::from("0x0a"))]),
                HashMap::from([(Bytes::from("0x01"), Bytes::from("0x0a"))]),
            );
            assert_eq!(states.entity, [expected]);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_component_balances_reads_the_active_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_component_with_state_and_balance(&connection_pool, s.curve, "a", "0x0a").await;
            insert_component_with_state_and_balance(
                &connection_pool,
                s.curve_inactive,
                "b",
                "0x0b",
            )
            .await;
            insert_component_with_state_and_balance(&connection_pool, s.uniswap_v4, "u", "0x0c")
                .await;

            let balances = s
                .gateway
                .get_component_balances(&Chain::Ethereum, "vm:curve", None, None)
                .await
                .expect("reading the balances of a protocol failed");

            let balance_of = |component: &str| {
                balances.get(component).map(|by_token| {
                    by_token[&Bytes::from("0x01")]
                        .balance
                        .clone()
                })
            };
            assert_eq!(balances.len(), 1);
            assert_eq!(balance_of("a"), Some(Bytes::from("0x0a")));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_protocol_states_with_a_version_reaches_the_new_gateway() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_component_with_state_and_balance(&connection_pool, s.curve, "a", "0x0a").await;
            let before_head = version_before_head(&connection_pool, s.curve).await;

            let result = s
                .gateway
                .get_protocol_states(
                    &Chain::Ethereum,
                    Some(before_head),
                    Some("vm:curve".to_owned()),
                    None,
                    true,
                    None,
                )
                .await;

            assert_history_horizon_error(result);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_component_balances_with_a_version_reaches_the_new_gateway() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_component_with_state_and_balance(&connection_pool, s.curve, "a", "0x0a").await;
            let before_head = version_before_head(&connection_pool, s.curve).await;

            let result = s
                .gateway
                .get_component_balances(&Chain::Ethereum, "vm:curve", None, Some(&before_head))
                .await;

            assert_history_horizon_error(result);
        })
        .await;
    }

    /// Inserts an account with code, a native balance of 0x01 and a balance of `token_balance` in
    /// the token 0x02.
    async fn insert_contract_with_balances(
        pool: &Pool<AsyncPgConnection>,
        instance: InstanceId,
        address: &str,
        token_balance: &str,
    ) {
        let mut conn = pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        let native = Chain::Ethereum.native_token().address;
        let id =
            db_fixtures::insert_instance_account(&mut conn, instance, Bytes::from(address)).await;
        db_fixtures::insert_instance_account_balance(
            &mut conn,
            instance,
            id,
            native,
            Bytes::from("0x01"),
        )
        .await;
        db_fixtures::insert_instance_account_balance(
            &mut conn,
            instance,
            id,
            Bytes::from("0x02"),
            Bytes::from(token_balance),
        )
        .await;
        db_fixtures::insert_instance_code(
            &mut conn,
            instance,
            id,
            Bytes::from("0xc0de"),
            Bytes::from("0xc1"),
            Bytes::from("0xc2"),
        )
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_contracts_reads_the_active_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_contract_with_balances(&connection_pool, s.curve, "0xaa", "0x0a").await;
            insert_contract_with_balances(&connection_pool, s.curve_inactive, "0xbb", "0x0b").await;
            insert_contract_with_balances(&connection_pool, s.uniswap_v4, "0xcc", "0x0c").await;

            let contracts = s
                .gateway
                .get_contracts(&Chain::Ethereum, "vm:curve", None, None, false, None)
                .await
                .expect("reading the contracts of a protocol failed");

            let addresses: Vec<_> = contracts
                .entity
                .iter()
                .map(|account| account.address.clone())
                .collect();
            assert_eq!(addresses, [Bytes::from("0xaa")]);
            assert_eq!(contracts.total, Some(1));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_contract_reads_the_active_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_contract_with_balances(&connection_pool, s.curve, "0xaa", "0x0a").await;
            insert_contract_with_balances(&connection_pool, s.curve_inactive, "0xbb", "0x0b").await;
            let found = ContractId::new(Chain::Ethereum, Bytes::from("0xaa"));
            let other_instance = ContractId::new(Chain::Ethereum, Bytes::from("0xbb"));

            let account = s
                .gateway
                .get_contract(&found, "vm:curve", None, false)
                .await
                .expect("reading a contract failed");
            let missing = s
                .gateway
                .get_contract(&other_instance, "vm:curve", None, false)
                .await;

            assert_eq!(account.address, Bytes::from("0xaa"));
            assert_eq!(account.code, Bytes::from("0xc0de"));
            assert!(matches!(missing, Err(StorageError::NotFound(_, _))), "{missing:?}");
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_account_balances_reads_the_active_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_contract_with_balances(&connection_pool, s.curve, "0xaa", "0x0a").await;
            insert_contract_with_balances(&connection_pool, s.curve_inactive, "0xbb", "0x0b").await;
            insert_contract_with_balances(&connection_pool, s.uniswap_v4, "0xcc", "0x0c").await;

            let balances = s
                .gateway
                .get_account_balances(&Chain::Ethereum, "vm:curve", None, None)
                .await
                .expect("reading the account balances of a protocol failed");

            let token_balance = &balances[&Bytes::from("0xaa")][&Bytes::from("0x02")];
            assert_eq!(balances.len(), 1);
            assert_eq!(token_balance.balance, Bytes::from("0x0a"));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_account_balances_leaves_out_the_native_balance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_contract_with_balances(&connection_pool, s.curve, "0xaa", "0x0a").await;

            let balances = s
                .gateway
                .get_account_balances(&Chain::Ethereum, "vm:curve", None, None)
                .await
                .expect("reading the account balances of a protocol failed");

            let tokens: Vec<_> = balances[&Bytes::from("0xaa")]
                .keys()
                .cloned()
                .collect();
            assert_eq!(tokens, [Bytes::from("0x02")]);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_contracts_with_a_version_reaches_the_new_gateway() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_contract_with_balances(&connection_pool, s.curve, "0xaa", "0x0a").await;
            let before_head = version_before_head(&connection_pool, s.curve).await;

            let result = s
                .gateway
                .get_contracts(&Chain::Ethereum, "vm:curve", None, Some(&before_head), false, None)
                .await;

            assert_history_horizon_error(result);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_contract_with_a_version_reaches_the_new_gateway() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_contract_with_balances(&connection_pool, s.curve, "0xaa", "0x0a").await;
            let before_head = version_before_head(&connection_pool, s.curve).await;
            let id = ContractId::new(Chain::Ethereum, Bytes::from("0xaa"));

            let result = s
                .gateway
                .get_contract(&id, "vm:curve", Some(&before_head), false)
                .await;

            assert_history_horizon_error(result);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_account_balances_with_a_version_reaches_the_new_gateway() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_contract_with_balances(&connection_pool, s.curve, "0xaa", "0x0a").await;
            let before_head = version_before_head(&connection_pool, s.curve).await;

            let result = s
                .gateway
                .get_account_balances(&Chain::Ethereum, "vm:curve", None, Some(&before_head))
                .await;

            assert_history_horizon_error(result);
        })
        .await;
    }

    /// Inserts a token without a hex prefix in `address`. Returns its id.
    async fn insert_token(pool: &Pool<AsyncPgConnection>, address: &str, symbol: &str) -> i64 {
        let mut conn = pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        db_fixtures::insert_token(&mut conn, address, symbol, 18, Some(100)).await
    }

    /// Inserts a component of the instance with a balance of `token`, a hex string with a prefix.
    async fn insert_component_with_token_balance(
        pool: &Pool<AsyncPgConnection>,
        instance: InstanceId,
        external_id: &str,
        token: &str,
        balance: &str,
    ) {
        let mut conn = pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");
        let id = db_fixtures::insert_instance_component(
            &mut conn,
            instance,
            external_id,
            &[Bytes::from(token)],
        )
        .await;
        db_fixtures::insert_instance_component_balance(
            &mut conn,
            instance,
            id,
            Bytes::from(token),
            Bytes::from(balance),
            1.0,
        )
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_tokens_reads_the_token_rows() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_token(&connection_pool, "a1", "A").await;
            insert_token(&connection_pool, "b1", "B").await;
            let wanted = Bytes::from("0xb1");

            let all = s
                .gateway
                .get_tokens(Chain::Ethereum, None, QualityRange::None(), None, None)
                .await
                .expect("reading all tokens failed");
            let by_address = s
                .gateway
                .get_tokens(Chain::Ethereum, Some(&[&wanted]), QualityRange::None(), None, None)
                .await
                .expect("reading a token by address failed");

            assert_eq!(all.entity.len(), 2);
            assert_eq!(all.total, Some(2));
            assert_eq!(by_address.entity.len(), 1);
            assert_eq!(by_address.entity[0].address, wanted);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_tokens_traded_filter_reads_the_active_instances() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_token(&connection_pool, "a1", "A").await;
            insert_token(&connection_pool, "b1", "B").await;
            insert_component_with_token_balance(&connection_pool, s.curve, "a", "0xa1", "0x01")
                .await;
            insert_component_with_token_balance(
                &connection_pool,
                s.curve_inactive,
                "b",
                "0xb1",
                "0x01",
            )
            .await;
            let before_balances = chrono::NaiveDate::from_ymd_opt(2019, 12, 31)
                .and_then(|date| date.and_hms_opt(0, 0, 0))
                .expect("a valid date");

            let traded = s
                .gateway
                .get_tokens(
                    Chain::Ethereum,
                    None,
                    QualityRange::None(),
                    Some(before_balances),
                    None,
                )
                .await
                .expect("reading the traded tokens failed");

            let addresses: Vec<_> = traded
                .entity
                .iter()
                .map(|token| token.address.clone())
                .collect();
            assert_eq!(addresses, [Bytes::from("0xa1")]);
            assert_eq!(traded.total, Some(1));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_token_prices_reads_the_price_rows() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            let a = insert_token(&connection_pool, "a1", "A").await;
            insert_token(&connection_pool, "b1", "B").await;
            let mut conn = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            db_fixtures::insert_token_prices(&[(a, 1.5)], &mut conn).await;

            let prices = s
                .gateway
                .get_token_prices(&Chain::Ethereum)
                .await
                .expect("reading the token prices failed");

            assert_eq!(prices, HashMap::from([(Bytes::from("0xa1"), 1.5)]));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_token_owners_reads_the_active_instances() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_component_with_token_balance(&connection_pool, s.curve, "a", "0xa1", "0x01")
                .await;
            insert_component_with_token_balance(
                &connection_pool,
                s.curve_inactive,
                "b",
                "0xa1",
                "0xff",
            )
            .await;
            insert_component_with_token_balance(
                &connection_pool,
                s.uniswap_v4,
                "u",
                "0xb1",
                "0x02",
            )
            .await;

            let owners = s
                .gateway
                .get_token_owners(
                    &Chain::Ethereum,
                    &[Bytes::from("0xa1"), Bytes::from("0xb1")],
                    None,
                )
                .await
                .expect("reading the token owners failed");

            let owner = |system: &str, component: &str, balance: &str| TokenOwner {
                protocol_system: system.to_owned(),
                component_id: component.to_owned(),
                balance: Bytes::from(balance),
            };
            assert_eq!(
                owners,
                HashMap::from([
                    (Bytes::from("0xa1"), owner("vm:curve", "a", "0x01")),
                    (Bytes::from("0xb1"), owner("uniswap_v4", "u", "0x02")),
                ])
            );
        })
        .await;
    }

    const BLOCK_1_HASH: &str = "0x88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6";
    const BLOCK_1_PARENT: &str =
        "0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3";

    #[test_log::test(tokio::test)]
    async fn test_get_block_reads_a_stored_block() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            let mut conn = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            db_fixtures::insert_blocks(&mut conn, s.chain_id).await;

            let block = s
                .gateway
                .get_block(&BlockIdentifier::Number((Chain::Ethereum, 1)))
                .await
                .expect("reading the block failed");

            assert_eq!(
                block,
                Block::new(
                    1,
                    Chain::Ethereum,
                    Bytes::from(BLOCK_1_HASH),
                    Bytes::from(BLOCK_1_PARENT),
                    db_fixtures::yesterday_midnight(),
                )
            );
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_state_reads_the_state_of_the_bound_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            let mut conn = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            db_fixtures::insert_blocks(&mut conn, s.chain_id).await;
            // An extractor name, not the protocol system: the gateway does not compare the two.
            let saved = ExtractionState::new(
                "curve_extractor".to_owned(),
                Chain::Ethereum,
                Some(serde_json::json!({"key": "c1"})),
                b"c1",
                Bytes::from(BLOCK_1_HASH),
            );
            PostgresGatewayNew::from_connection(&mut conn)
                .await
                .save_state(s.curve, &BatchOrigins::default(), &saved, &mut conn)
                .await
                .expect("saving the state failed");

            let read = s
                .gateway
                .for_instance("vm:curve", s.curve)
                .get_state("curve_extractor", &Chain::Ethereum)
                .await
                .expect("reading the state failed");

            assert_eq!(read, saved);
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_state_of_a_bound_gateway_without_a_row_is_not_found() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;

            let result = s
                .gateway
                .for_instance("vm:curve", s.curve)
                .get_state("vm:curve", &Chain::Ethereum)
                .await;

            assert!(matches!(result, Err(StorageError::NotFound(..))), "{result:?}");
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_get_state_of_an_unbound_gateway_is_unexpected() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;

            let result = s
                .gateway
                .get_state("vm:curve", &Chain::Ethereum)
                .await;

            assert!(matches!(result, Err(StorageError::Unexpected(_))), "{result:?}");
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_bound_gateway_reads_the_components_of_its_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            insert_component_with_tvl(&connection_pool, s.curve, "a", 1.0).await;
            insert_component_with_tvl(&connection_pool, s.curve_inactive, "a", 2.0).await;
            insert_component_with_tvl(&connection_pool, s.curve_inactive, "b", 3.0).await;
            insert_component_with_tvl(&connection_pool, s.uniswap_v4, "u", 4.0).await;
            let bound = s
                .gateway
                .for_instance("vm:curve", s.curve_inactive);

            // The TVL of each component of `system`, after a check that the read of the components
            // finds the same ones.
            let read = |gateway: CachedGateway, system: Option<String>| async move {
                let components = gateway
                    .get_protocol_components(&Chain::Ethereum, system.clone(), None, None, None)
                    .await
                    .expect("reading the components failed")
                    .entity;
                let tvls = gateway
                    .get_component_tvls(&Chain::Ethereum, system, None, None, None)
                    .await
                    .expect("reading the TVLs failed")
                    .entity;
                let ids: HashSet<_> = components
                    .into_iter()
                    .map(|component| component.id)
                    .collect();
                assert_eq!(ids, tvls.keys().cloned().collect());
                tvls
            };
            let curve = || Some("vm:curve".to_owned());
            let tvl = |id: &str, tvl: f64| (id.to_owned(), tvl);

            assert_eq!(
                read(bound.clone(), curve()).await,
                HashMap::from([tvl("a", 2.0), tvl("b", 3.0)])
            );
            assert_eq!(read(s.gateway.clone(), curve()).await, HashMap::from([tvl("a", 1.0)]));
            // Without a protocol, a bound gateway reads the active instances too.
            assert_eq!(read(bound, None).await, HashMap::from([tvl("a", 1.0), tvl("u", 4.0)]));
        })
        .await;
    }

    /// The hours of yesterday, which is inside the default retention. The day is read once, so a
    /// test that runs over midnight does not mix two days.
    fn hours_of_yesterday() -> impl Fn(i64) -> NaiveDateTime {
        let midnight = db_fixtures::yesterday_midnight();
        move |hour| midnight + chrono::Duration::hours(hour)
    }

    /// Inserts the component "p" and the contract 0xaa. The state "reserve", the component
    /// balance, the code and the balance of the token 0x02 are all `old` from `created_at` and
    /// `new` from `changed_at` on. The head of the instance is `head`.
    async fn insert_two_versions(
        conn: &mut AsyncPgConnection,
        instance: InstanceId,
        (old, new): (&str, &str),
        [created_at, changed_at, head]: [NaiveDateTime; 3],
    ) {
        let token = Bytes::from("0x01");
        let component =
            db_fixtures::insert_instance_component(conn, instance, "p", slice::from_ref(&token))
                .await;
        let account =
            db_fixtures::insert_instance_account(conn, instance, Bytes::from("0xaa")).await;
        db_fixtures::insert_instance_account_balance(
            conn,
            instance,
            account,
            Chain::Ethereum.native_token().address,
            Bytes::from("0xee"),
        )
        .await;
        for (value, from, to) in [(old, created_at, Some(changed_at)), (new, changed_at, None)] {
            let value = Bytes::from(value);
            db_fixtures::insert_instance_state_version(
                conn,
                instance,
                component,
                "reserve",
                value.clone(),
                from,
                to,
            )
            .await;
            db_fixtures::insert_instance_component_balance_version(
                conn,
                instance,
                component,
                token.clone(),
                value.clone(),
                from,
                to,
            )
            .await;
            db_fixtures::insert_instance_code_version(
                conn,
                instance,
                account,
                value.clone(),
                from,
                to,
            )
            .await;
            db_fixtures::insert_instance_account_balance_version(
                conn,
                instance,
                account,
                Bytes::from("0x02"),
                value,
                from,
                to,
            )
            .await;
        }
        db_fixtures::set_instance_head(conn, instance, head).await;
    }

    /// Reads the rows of [`insert_two_versions`] of "vm:curve" at `at`, through every read that
    /// takes a version: the state, the balance next to the state, the component balance, the code,
    /// the balance of the contract and the account balance.
    async fn read_versioned(gateway: &CachedGateway, at: Option<&Version>) -> [Bytes; 6] {
        let chain = Chain::Ethereum;
        let (token, other_token) = (Bytes::from("0x01"), Bytes::from("0x02"));
        let address = Bytes::from("0xaa");
        let state = gateway
            .get_protocol_states(&chain, at.cloned(), Some("vm:curve".into()), None, true, None)
            .await
            .expect("reading the states failed")
            .entity
            .pop()
            .expect("one component has a state");
        let component_balances = gateway
            .get_component_balances(&chain, "vm:curve", None, at)
            .await
            .expect("reading the component balances failed");
        let contract = gateway
            .get_contract(&ContractId::new(chain, address.clone()), "vm:curve", at, false)
            .await
            .expect("reading the contract failed");
        let account_balances = gateway
            .get_account_balances(&chain, "vm:curve", None, at)
            .await
            .expect("reading the account balances failed");
        [
            state.attributes["reserve"].clone(),
            state.balances[&token].clone(),
            component_balances["p"][&token]
                .balance
                .clone(),
            contract.code,
            contract.token_balances[&other_token]
                .balance
                .clone(),
            account_balances[&address][&other_token]
                .balance
                .clone(),
        ]
    }

    #[test_log::test(tokio::test)]
    async fn test_bound_gateway_reads_the_versions_of_its_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            let hour = hours_of_yesterday();
            let mut conn = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            insert_two_versions(&mut conn, s.curve, ("0x01", "0x02"), [1, 3, 4].map(&hour)).await;
            insert_two_versions(
                &mut conn,
                s.curve_inactive,
                ("0x11", "0x12"),
                [1, 6, 8].map(&hour),
            )
            .await;
            drop(conn);
            let bound = s
                .gateway
                .for_instance("vm:curve", s.curve_inactive);

            // 05:00 is after the head of the active instance and before the head of the bound one,
            // so the bound read finds the old value only with the head of its own instance.
            for (at, of_bound, of_active) in [
                (None, "0x12", "0x02"),
                (Some(hour(2)), "0x11", "0x01"),
                (Some(hour(5)), "0x11", "0x02"),
            ] {
                let at = at.map(|ts| {
                    Version(
                        BlockOrTimestamp::Timestamp(ts),
                        tycho_common::storage::VersionKind::Last,
                    )
                });
                let read_bound = read_versioned(&bound, at.as_ref()).await;
                let read_active = read_versioned(&s.gateway, at.as_ref()).await;

                assert_eq!(read_bound, [(); 6].map(|()| Bytes::from(of_bound)), "{at:?}");
                assert_eq!(read_active, [(); 6].map(|()| Bytes::from(of_active)), "{at:?}");
            }
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_bound_gateway_keeps_the_history_limits_of_its_instance() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            let hour = hours_of_yesterday();
            let mut conn = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            insert_two_versions(&mut conn, s.curve, ("0x01", "0x02"), [1, 3, 4].map(&hour)).await;
            insert_two_versions(
                &mut conn,
                s.curve_inactive,
                ("0x11", "0x12"),
                [1, 6, 8].map(&hour),
            )
            .await;
            diesel::update(instance_schema::protocol_instance::table.find(s.curve_inactive))
                .set(instance_schema::protocol_instance::base_block_ts.eq(hour(3)))
                .execute(&mut conn)
                .await
                .expect("setting the base block failed");
            drop(conn);
            let at = Version(
                BlockOrTimestamp::Timestamp(hour(2)),
                tycho_common::storage::VersionKind::Last,
            );

            let of_bound = s
                .gateway
                .for_instance("vm:curve", s.curve_inactive)
                .get_component_balances(&Chain::Ethereum, "vm:curve", None, Some(&at))
                .await;
            let of_active = read_versioned(&s.gateway, Some(&at)).await;

            let Err(StorageError::Unsupported(message)) = of_bound else {
                panic!("expected Unsupported, got {of_bound:?}");
            };
            assert!(message.contains("base block"), "{message}");
            assert_eq!(of_active, [(); 6].map(|()| Bytes::from("0x01")));
        })
        .await;
    }

    #[test_log::test(tokio::test)]
    async fn test_bound_gateway_fails_reads_of_another_protocol() {
        run_against_db(|connection_pool| async move {
            let s = setup_read_gateway(&connection_pool).await;
            let bound = s
                .gateway
                .for_instance("vm:curve", s.curve);
            let chain = Chain::Ethereum;
            let system = "uniswap_v4";
            let named = || Some(system.to_owned());

            let errors = [
                bound
                    .get_protocol_components(&chain, named(), None, None, None)
                    .await
                    .err(),
                bound
                    .get_component_tvls(&chain, named(), None, None, None)
                    .await
                    .err(),
                bound
                    .get_protocol_states(&chain, None, named(), None, false, None)
                    .await
                    .err(),
                bound
                    .get_component_balances(&chain, system, None, None)
                    .await
                    .err(),
                bound
                    .get_contracts(&chain, system, None, None, false, None)
                    .await
                    .err(),
                bound
                    .get_account_balances(&chain, system, None, None)
                    .await
                    .err(),
                bound
                    .get_traced_entry_points_by_component(
                        EntryPointFilter::new(system.to_owned()),
                        None,
                    )
                    .await
                    .err(),
            ];

            for (read, error) in errors.into_iter().enumerate() {
                assert!(matches!(error, Some(StorageError::Unexpected(_))), "{read}: {error:?}");
            }
        })
        .await;
    }

    /// Hashes of the stored blocks.
    async fn stored_block_hashes(conn: &mut AsyncPgConnection) -> Vec<Bytes> {
        schema::block::table
            .select(schema::block::hash)
            .load(conn)
            .await
            .expect("reading the blocks failed")
    }

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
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

    #[cfg(old_gateway)]
    async fn send_write_message(
        tx: &mpsc::Sender<DBCacheMessage>,
        block: models::blockchain::Block,
        operations: Vec<WriteOp>,
    ) -> oneshot::Receiver<Result<(), StorageError>> {
        send_prioritized_write(tx, block, operations, WritePriority::Head).await
    }

    #[cfg(old_gateway)]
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
            instance: None,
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

    #[cfg(old_gateway)]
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
