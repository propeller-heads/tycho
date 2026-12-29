//! # Postgres based storage backend
//!
//! This postgres-based storage backend provides implementations for the
//! traits defined in the storage module.
//!
//! ## Design Decisions
//!
//! ### Representation of Enums as Tables
//!
//! Certain enums such as 'Chain' are modelled as tables in our implementation.
//! This decision stems from an understanding that while extending the Rust
//! codebase to include more enums is a straightforward task, modifying the type
//! of a SQL column can be an intricate process. By representing enums as
//! tables, we circumvent unnecessary migrations when modifying, for example the Chain enum.
//!
//! With this representation, it's important to synchronize them whenever the
//! enums members changed. This can be done automatically once at system
//! startup.
//!
//!
//! Note: A removed enum can be ignored safely even though it might instigate a
//! panic if an associated entity still exists in the database and retrieved
//! with a codebase which no longer presents the enum value.
//!
//! ### Timestamps
//!
//! We use naive timestamps throughout the code as it is assumed that the server
//! that will be running the application will always use UTC as it's local time.
//! Thus all naive timestamps on the application are implcitly in UTC. Be aware
//! that especially tests might run on machines that violate this assumption so
//! in tests make sure to create a timestamp aware timestamp and convert it to
//! UTC before using the naive value.
//!
//! #### Timestamp fields
//!
//! As the are multiple different timestamp columns below is a short summary how
//! these are used:
//!
//! * `inserted` and `modified_ts`: These are pure "book-keeping" values, used to track when the
//!   record was inserted or updated. They are not used in any business logic. These values are
//!   automatically set via Postgres triggers, so they don't need to be manually set.
//!
//! * `valid_from` and `valid_to`: These timestamps enable data versioning aka time-travel
//!   functionality. Hence, these should always be set correctly. `valid_from` must be set to the
//!   timestamp at which the entity was created - most often that will be the value of the
//!   corresponding `block.ts`. Same applies for `valid_to`. There are triggers in place to
//!   automatically set `valid_to` if you insert a new entity with the same identity (not primary
//!   key). But to delete a record, `valid_to` needs to be manually set as no automatic trigger
//!   exists for deletes yet.
//!
//! * `created_ts`: For entities that are immutable, this timestamp records when the entity was
//!   created and is used for time-travel functionality. For example, for contracts, this timestamp
//!   will be the block timestamp of its deployment.
//!
//! * `deleted_ts`: This serves a similar purpose to `created_ts`, but in reverse. It indicates when
//!   an entity was deleted.
//!
//! * `block.ts`: This is the timestamp attached to the block. Ideally, it should coincide with the
//!   validation/mining start time.
//!
//! ### Versioning
//!
//! This implementation utilizes temporal tables for recording the changes in
//! entities over time. In this model, `valid_from` and `valid_to` determine the
//! timeframe during which the facts provided by the record are regarded as
//! accurate (validity period). Typically, in temporal tables, a valid version
//! for a specific timestamp is found using the following predicate:
//!
//! ```sql
//! valid_from < version_ts AND (version_ts <= valid_to)
//! ```
//!
//! The `valid_to` can be set to a max timestamp (262142-12-31T23:59:59.9999Z), signifying that the
//! version remains valid. However, as all alterations within a block happen simultaneously,
//! this predicate might yield multiple valid versions for a single entity.
//!
//! To further assign a temporal sequence to these entities, the transaction
//! index within the block is recorded, usually through a `modify_tx` foreign
//! key.
//!
//! ```sql
//! SELECT * FROM table
//! JOIN transaction
//! WHERE valid_from < version_ts
//!     AND (version_ts <= valid_to)
//! ORDER BY entity_id, transaction.index DESC
//! DISTINCT ON entity_id
//! ```
//!
//! Here we select a set of versions by timestamp, then arrange rows by their
//! transaction index (descending) and choose the first row, thus obtaining the
//! latest version within the block (aka version at end of block).
//!
//! #### Contract Storage Table
//!
//! Special attention must be given to the contract_storage table, which also
//! records the previous value with each modification. This simplifies the
//! generation of a delta change structure utilized during reorgs for informing
//! clients about the necessary updates. Deletions in this table are modeled
//! as simple updates; in the case of deletion, it's value is updated to null.
//! This technique simplifies querying for delta changes while maintaining
//! efficiency at the cost of requiring additional storage space. As
//! `valid_from` and `valid_to` are not entirely sufficient to find a single
//! valid state within blockchain systems, the contract_storage table
//! additionally maintains an `ordinal` column. This column is redundant with
//! the transaction's index that produced the respective changes. This
//! redundancy is to avoid additional joins and further optimize query
//! performance.
//!
//! ### Reverts
//! If a reorg is observed, we will be asked by the stream to revert to a previous
//! block number. This is handled using the `ON DELETE CASCADE` feature provided by
//! postgres. Each state change is tracked by a creation or modification transaction
//! if the parent transaction is deleted, postgres will delete the corresponding
//! entry in the child table for us.
//! Now all we have to do is to unset valid_to columns that point directly to our
//! last reverted block.
//!
//! ### Atomic Transactions
//!
//! In our design, direct connection to the database and consequently beginning,
//! committing, or rolling back transactions isn't handled within these
//! common-purpose implementations. Rather, each operation receives a connection
//! reference which can either be a simple DB connection, or a DB connection
//! within a transactional context.
//!
//! This approach enables us to chain multiple common-purpose CRUD operations
//! into a single transaction. This guarantees preservation of valid state
//! throughout the application lifetime, even if the process panics during
//! database operations.
//!
//! ### History Retention
//!
//! This crate only ever writes history; the database bounds it. pg_cron jobs, scheduled by the
//! migrations, run `drop_expired_partitions()`, which drops expired partitions of
//! `protocol_state`, `component_balance` and `contract_storage` and of the `tycho.*_history`
//! tables, and `cleanup_orphaned_transactions()`, which deletes transaction rows nothing
//! references any more (progress in `transaction_cleanup_progress`). Both jobs take their horizon
//! from the `partition_retention_config` table. Returning the freed disk space to the OS is a
//! manual step: `crates/tycho-storage/scripts/prune_transaction_table.md`.
use std::{cmp::Ordering, collections::HashMap, hash::Hash, str::FromStr, time::Duration};

use chrono::NaiveDateTime;
use diesel::prelude::*;
use diesel_async::{
    pooled_connection::{deadpool::Pool, AsyncDieselConnectionManager, ManagerConfig},
    AsyncConnection, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection,
};
use diesel_migrations::{embed_migrations, EmbeddedMigrations, MigrationHarness};
use num_bigint::BigUint;
use tracing::{debug, info};
use tycho_common::{
    models::{token::Token, Chain, PaginationParams},
    storage::{BlockIdentifier, BlockOrTimestamp, StorageError, Version, VersionKind},
    Bytes,
};
use unicode_segmentation::UnicodeSegmentation;

pub mod builder;
pub mod cache;
// The old gateway is off on this branch: the instance tables replace its tables, and the cut-over
// deletes it. `old_gateway` is never set, so nothing marked with it is compiled.
#[cfg(old_gateway)]
mod chain;
#[cfg(old_gateway)]
mod component_index;
#[cfg(old_gateway)]
mod component_pause;
#[cfg(old_gateway)]
mod contract;
#[cfg(old_gateway)]
pub mod direct;
#[cfg(old_gateway)]
mod entry_point;
#[cfg(old_gateway)]
mod extraction_state;
mod instance;
pub mod leader_lock;
mod orm;
mod pool;
#[cfg(old_gateway)]
mod protocol;
mod schema;
mod snapshot;
#[cfg(old_gateway)]
pub mod token_cache;
#[cfg(old_gateway)]
mod versioning;
mod writer_epoch;

pub use instance::{EnsuredInstance, InstanceId, InstancePlan};

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("./migrations/");

// +262142-12-31T23:59:59.999999999
const MAX_TS: NaiveDateTime = NaiveDateTime::MAX;

/// Server-side TCP timeouts of every database session.
///
/// The keepalives make Postgres drop an idle session about 25 seconds (10 + 3 * 5) after its peer
/// stops answering. Keepalives do not apply while Postgres waits for the peer to acknowledge data
/// it sent. Without `tcp_user_timeout`, that session and its locks stay for the TCP
/// retransmission timeout, about 15 minutes on Linux. `tcp_user_timeout` (milliseconds) drops it
/// after 30 seconds. It needs Postgres 12 or later on a server platform that supports
/// `TCP_USER_TIMEOUT`, such as Linux.
const SESSION_TCP_TIMEOUTS: &str =
    "SET tcp_keepalives_idle = 10; SET tcp_keepalives_interval = 5; \
     SET tcp_keepalives_count = 3; SET tcp_user_timeout = 30000;";

lazy_static! {
    /// Simplifies querying current and historical versions by introducing a special marker version.
    ///
    /// By setting `valid_to` to `MAX_TS = max_version_ts + 1s` for the latest versions, this approach
    /// collapses the query predicates from
    /// `valid_from <= target_version < valid_to or valid_to is "latest"`
    /// to a more streamlined
    /// `valid_from <= target_version < valid_to`.
    /// This enables `max_version_ts` queries to include `MAX_TS` entries (current versions),
    /// while excluding them from other version queries, effectively differentiating between
    /// current and historical data without additional predicates.
    static ref MAX_VERSION_TS: NaiveDateTime = NaiveDateTime::MAX - Duration::from_secs(1);
}

pub(crate) struct ValueIdTableCache<E> {
    map_id: HashMap<E, i64>,
    map_enum: HashMap<i64, E>,
}

/// Provides caching for enum and its database ID relationships.
///
/// Uses a double sided hash map to provide quick lookups in both directions.
impl<E> ValueIdTableCache<E>
where
    E: Eq + Hash + Clone + FromStr + std::fmt::Debug + std::fmt::Display,
    <E as FromStr>::Err: std::fmt::Debug,
{
    /// Creates a new cache from a slice of tuples.
    ///
    /// # Arguments
    ///
    /// * `entries` - A slice of tuples ideally obtained from a database query.
    pub fn from_tuples(entries: Vec<(i64, String)>) -> Self {
        let mut cache = Self { map_id: HashMap::new(), map_enum: HashMap::new() };
        for (id_, name_) in entries {
            let val = E::from_str(&name_).expect("valid enum value");
            cache.map_id.insert(val.clone(), id_);
            cache.map_enum.insert(id_, val);
        }
        cache
    }

    /// Fetches the associated database ID for an enum variant. Returns a StorageError
    /// if the enum variant is not found in the cache.
    ///
    /// # Arguments
    ///
    /// * `val` - The enum variant to lookup.
    fn try_get_id(&self, val: &E) -> Result<i64, StorageError> {
        self.map_id
            .get(val)
            .copied()
            .ok_or_else(|| StorageError::NotFound(val.to_string(), "id".to_string()))
    }

    /// Retrieves the corresponding enum variant for a database ID. Returns a StorageError
    /// if the database ID is not found in the cache.
    ///
    /// # Arguments
    ///
    /// * `id` - The database ID to lookup.
    fn try_get_value(&self, id: &i64) -> Result<E, StorageError> {
        self.map_enum
            .get(id)
            .cloned()
            .ok_or_else(|| StorageError::NotFound(id.to_string(), "enum".to_string()))
    }

    /// Checks if an enum variant exists in the cache. Returns `true` if the variant is found,
    /// otherwise returns `false`.
    ///
    /// # Arguments
    ///
    /// * `val` - The enum variant to check for existence.
    fn value_exists(&self, val: &E) -> bool {
        self.map_id.contains_key(val)
    }
}

type ChainEnumCache = ValueIdTableCache<Chain>;
// Maps the chain to the DB id of the native token
#[cfg(old_gateway)]
type NativeTokenEnumCache = ValueIdTableCache<Chain>;
/// ProtocolSystem is not handled as an Enum, because that would require us to restart the whole
/// application every time we want to add another System. Hence, to diverge from the implementation
/// of the Chain enum was a conscious decision.
type ProtocolSystemEnumCache = ValueIdTableCache<String>;

trait FromConnection<T> {
    async fn from_pool(pool: Pool<AsyncPgConnection>) -> Result<T, StorageError>;
    async fn from_connection(conn: &mut AsyncPgConnection) -> Result<T, StorageError>;
}

impl FromConnection<ChainEnumCache> for ChainEnumCache {
    async fn from_pool(pool: Pool<AsyncPgConnection>) -> Result<ChainEnumCache, StorageError> {
        let mut conn = pool
            .get()
            .await
            .map_err(|err| StorageError::Unexpected(err.to_string()))?;

        Self::from_connection(&mut conn).await
    }

    async fn from_connection(
        mut conn: &mut AsyncPgConnection,
    ) -> Result<ChainEnumCache, StorageError> {
        let results = async {
            use schema::chain::dsl::*;
            chain
                .select((id, name))
                .load(&mut conn)
                .await
                .expect("Failed to load chain ids!")
        }
        .await;
        Ok(Self::from_tuples(results))
    }
}

impl FromConnection<ProtocolSystemEnumCache> for ProtocolSystemEnumCache {
    async fn from_pool(
        pool: Pool<AsyncPgConnection>,
    ) -> Result<ProtocolSystemEnumCache, StorageError> {
        let mut conn = pool
            .get()
            .await
            .map_err(|err| StorageError::Unexpected(err.to_string()))?;

        Self::from_connection(&mut conn).await
    }

    async fn from_connection(
        mut conn: &mut AsyncPgConnection,
    ) -> Result<ProtocolSystemEnumCache, StorageError> {
        let results = async {
            use schema::protocol_system::dsl::*;
            protocol_system
                .select((id, name))
                .load(&mut conn)
                .await
                .expect("Failed to load protocol system ids!")
        }
        .await;
        Ok(Self::from_tuples(results))
    }
}

// Helper type to retrieve entities with their associated tx hashes.
#[derive(Debug)]
#[cfg(old_gateway)]
struct WithTxHash<T> {
    entity: T,
    tx: Option<TxHash>,
}

#[cfg(old_gateway)]
impl<T> Deref for WithTxHash<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.entity
    }
}

// Helper type to wrap entities with their associated ordinal.
#[derive(Debug)]
#[cfg(old_gateway)]
struct WithOrdinal<T, O> {
    entity: T,
    ordinal: O,
}

#[cfg(old_gateway)]
impl<T, O> WithOrdinal<T, O> {
    pub fn new(entity: T, ordinal: O) -> Self {
        Self { entity, ordinal }
    }
}

#[derive(Debug)]
struct PostgresError(StorageError);

impl From<diesel::result::Error> for PostgresError {
    fn from(value: diesel::result::Error) -> Self {
        PostgresError(StorageError::Unexpected(format!("DieselError: {value}")))
    }
}

impl From<PostgresError> for StorageError {
    fn from(value: PostgresError) -> Self {
        value.0
    }
}

impl From<StorageError> for PostgresError {
    fn from(value: StorageError) -> Self {
        PostgresError(value)
    }
}

/// True if `message` is the Postgres error of a transaction that aborted because it conflicted
/// with a concurrent one: a serialization failure (SQLSTATE 40001) or a deadlock (40P01). Every
/// 40001 message starts with "could not serialize access"; the check is a `contains` because one
/// conversion path prefixes the message with `DieselError: `.
fn is_transaction_conflict(message: &str) -> bool {
    message.contains("deadlock detected") || message.contains("could not serialize access")
}

/// Cuts `input` to at most `limit` bytes, at a boundary between graphemes.
fn truncate_to_byte_limit(input: &str, limit: usize) -> String {
    let mut result = String::new();
    let mut byte_count = 0;

    for grapheme in input.graphemes(true) {
        let grapheme_len = grapheme.len(); // UTF-8 byte length of the grapheme
        if byte_count + grapheme_len > limit {
            break;
        }
        result.push_str(grapheme);
        byte_count += grapheme_len;
    }

    result
}

/// Converts an integer between its domain type and its database column type.
///
/// Fails with [`StorageError::DecodeError`] naming `field` when the value does not fit the target
/// type, e.g. a block number above `i64::MAX` on write or a negative column value on read.
fn convert_int<T, U>(value: T, field: &str) -> Result<U, StorageError>
where
    T: Copy + std::fmt::Display,
    U: TryFrom<T>,
{
    U::try_from(value).map_err(|_overflow| {
        StorageError::DecodeError(format!(
            "{field} value {value} is out of range for {}",
            std::any::type_name::<U>()
        ))
    })
}

/// Compares two balances by numeric value. Balances are big-endian unsigned integers stored with
/// varying lengths and leading zeros, so a plain byte comparison would rank `0xfe` above `0x00ff`.
pub(crate) fn compare_balances(a: &Bytes, b: &Bytes) -> Ordering {
    BigUint::from_bytes_be(a).cmp(&BigUint::from_bytes_be(b))
}

/// Converts a collection length to the `i64` of a database count.
pub fn count_to_i64(count: usize) -> i64 {
    i64::try_from(count).expect("a collection length is below isize::MAX and fits in i64")
}

/// The `(offset, limit)` item window of a page.
///
/// Fails with [`StorageError::DecodeError`] when the offset or the page size is negative or does
/// not fit `usize`.
pub fn page_window(params: &PaginationParams) -> Result<(usize, usize), StorageError> {
    Ok((convert_int(params.offset(), "page offset")?, convert_int(params.page_size, "page size")?))
}

fn storage_error_from_diesel(
    err: diesel::result::Error,
    entity: &str,
    id: &str,
    fetch_args: Option<String>,
) -> PostgresError {
    use diesel::result::{DatabaseErrorKind, Error};

    let err_string = err.to_string();
    match err {
        Error::DatabaseError(DatabaseErrorKind::UniqueViolation, details) => {
            if let Some(col) = details.column_name() {
                if col == "id" {
                    return PostgresError(StorageError::DuplicateEntry(
                        entity.to_owned(),
                        id.to_owned(),
                    ));
                }
            }
            PostgresError(StorageError::Unexpected(err_string))
        }
        Error::NotFound => {
            if let Some(related_entitiy) = fetch_args {
                return PostgresError(StorageError::NoRelatedEntity(
                    entity.to_owned(),
                    id.to_owned(),
                    related_entitiy,
                ));
            }
            PostgresError(StorageError::NotFound(entity.to_owned(), id.to_owned()))
        }
        Error::InvalidCString(_) |
        Error::DatabaseError(..) |
        Error::QueryBuilderError(_) |
        Error::DeserializationError(_) |
        Error::SerializationError(_) |
        Error::RollbackErrorOnCommit { .. } |
        Error::RollbackTransaction |
        Error::AlreadyInTransaction |
        Error::NotInTransaction |
        Error::BrokenTransactionManager |
        _ => PostgresError(StorageError::Unexpected(err_string)),
    }
}

async fn maybe_lookup_block_ts(
    block: &BlockOrTimestamp,
    conn: &mut AsyncPgConnection,
) -> Result<NaiveDateTime, StorageError> {
    match block {
        BlockOrTimestamp::Block(BlockIdentifier::Hash(h)) => Ok(orm::Block::by_hash(h, conn)
            .await
            .map_err(|err| storage_error_from_diesel(err, "Block", &hex::encode(h), None))?
            .ts),
        BlockOrTimestamp::Block(BlockIdentifier::Number((chain, no))) => {
            Ok(orm::Block::by_number(*chain, *no, conn)
                .await
                .map_err(|err| storage_error_from_diesel(err, "Block", &format!("{no}"), None))?
                .ts)
        }
        BlockOrTimestamp::Block(BlockIdentifier::Latest(chain)) => {
            Ok(orm::Block::most_recent(*chain, conn)
                .await
                .map_err(|err| storage_error_from_diesel(err, "Block", "latest", None))?
                .ts)
        }
        BlockOrTimestamp::Timestamp(ts) => Ok(*ts),
    }
}

async fn maybe_lookup_version_ts(
    version: &Version,
    conn: &mut AsyncPgConnection,
) -> Result<NaiveDateTime, StorageError> {
    if !matches!(version.1, VersionKind::Last) {
        return Err(StorageError::Unsupported(format!("Unsupported version kind: {:?}", version.1)));
    }
    maybe_lookup_block_ts(&version.0, conn).await
}

#[cfg(old_gateway)]
#[derive(Clone)]
pub(crate) struct PostgresGateway {
    protocol_system_id_cache: Arc<ProtocolSystemEnumCache>,
    chain_id_cache: Arc<ChainEnumCache>,
    native_token_id_cache: Arc<NativeTokenEnumCache>,
    /// In-memory token store serving `get_tokens` without DB access. `None` means
    /// token queries fall back to SQL (e.g. in the token analysis job).
    pub(crate) token_cache: Option<Arc<token_cache::TokenCache>>,
    /// In-memory index counting and paging `get_protocol_components` requests by protocol system.
    /// `None` means those requests run entirely in SQL.
    pub(crate) component_index: Option<Arc<component_index::ComponentIndex>>,
    /// Any versions dated before this date, as per their `valid_to` column, will be
    /// discarded and never be inserted into the db. We supply this as an absolute date
    /// since updating it must be done carefully. To avoid gaps in versions this can't
    /// be updated once an extractor has crossed it, but has not yet crossed the new
    /// horizon (aka it should never move faster than an extractor).
    retention_horizon: NaiveDateTime,
    /// Writer epoch claimed by this process. Every clone of this gateway shares it.
    pub(crate) claimed_epoch: writer_epoch::ClaimedEpoch,
}

#[cfg(old_gateway)]
impl PostgresGateway {
    pub fn with_cache(
        chain_cache: Arc<ChainEnumCache>,
        native_token_cache: Arc<NativeTokenEnumCache>,
        protocol_system_cache: Arc<ProtocolSystemEnumCache>,
        token_cache: Option<Arc<token_cache::TokenCache>>,
        component_index: Option<Arc<component_index::ComponentIndex>>,
        retention_horizon: NaiveDateTime,
    ) -> Self {
        Self {
            protocol_system_id_cache: protocol_system_cache,
            chain_id_cache: chain_cache,
            native_token_id_cache: native_token_cache,
            token_cache,
            component_index,
            retention_horizon,
            claimed_epoch: writer_epoch::ClaimedEpoch::default(),
        }
    }

    /// Increments the writer epoch in the database and fences this process's writes on the new
    /// value. See [`writer_epoch::ClaimedEpoch::increment_writer_epoch`].
    pub(crate) async fn increment_writer_epoch(
        &self,
        conn: &mut AsyncPgConnection,
    ) -> Result<i64, StorageError> {
        self.claimed_epoch
            .increment_writer_epoch(conn)
            .await
    }

    #[cfg(test)]
    pub async fn from_connection(conn: &mut AsyncPgConnection) -> Self {
        let chain_cache = ChainEnumCache::from_connection(conn)
            .await
            .expect("Failed ot load chain enum cache");
        let protocol_system_cache = ProtocolSystemEnumCache::from_connection(conn)
            .await
            .expect("Failed to load protocol system cache");
        let native_token_cache = Self::native_token_cache_from_connection(conn, &chain_cache)
            .await
            .expect("Failed to load native token cache");

        Self::with_cache(
            Arc::new(chain_cache),
            Arc::new(native_token_cache),
            Arc::new(protocol_system_cache),
            None,
            None,
            NaiveDateTime::default(),
        )
    }

    fn get_chain_id(&self, chain: &Chain) -> Result<i64, StorageError> {
        self.chain_id_cache.try_get_id(chain)
    }

    fn get_chain(&self, id: &i64) -> Result<Chain, StorageError> {
        self.chain_id_cache.try_get_value(id)
    }

    fn get_native_token_id(&self, chain: &Chain) -> Result<i64, StorageError> {
        self.native_token_id_cache
            .try_get_id(chain)
    }

    fn get_protocol_system_id(&self, protocol_system: &String) -> Result<i64, StorageError> {
        self.protocol_system_id_cache
            .try_get_id(protocol_system)
    }

    fn get_protocol_system(&self, id: &i64) -> Result<String, StorageError> {
        self.protocol_system_id_cache
            .try_get_value(id)
    }

    pub async fn new(
        pool: Pool<AsyncPgConnection>,
        retention_horizon: NaiveDateTime,
        token_cache_chains: Option<&[Chain]>,
        component_index_chain: Option<Chain>,
    ) -> Result<Self, StorageError> {
        let chain_cache = ChainEnumCache::from_pool(pool.clone()).await?;
        let native_token_cache = Self::native_cache_from_pool(pool.clone(), &chain_cache).await?;
        let protocol_system_cache: ValueIdTableCache<String> =
            ProtocolSystemEnumCache::from_pool(pool.clone()).await?;
        let token_cache = match token_cache_chains {
            Some(chains) => {
                Some(Arc::new(token_cache::TokenCache::from_pool(pool.clone(), chains).await?))
            }
            None => None,
        };
        let component_index = match component_index_chain {
            Some(chain) => {
                let chain_db_id = chain_cache.try_get_id(&chain)?;
                Some(Arc::new(
                    component_index::ComponentIndex::from_pool(pool.clone(), chain, chain_db_id)
                        .await?,
                ))
            }
            None => None,
        };
        let gw = PostgresGateway::with_cache(
            Arc::new(chain_cache),
            Arc::new(native_token_cache),
            Arc::new(protocol_system_cache),
            token_cache,
            component_index,
            retention_horizon,
        );

        Ok(gw)
    }

    // Could not use FromConnection trait as it is already implemented for a Chain->id map type.
    // Also this custom 'from connection' fn signature allows us to reuse the already fetched
    // chain cache.
    async fn native_token_cache_from_connection(
        mut conn: &mut AsyncPgConnection,
        chain_cache: &ChainEnumCache,
    ) -> Result<NativeTokenEnumCache, StorageError> {
        let mut native_tokens = Vec::new();

        // loop through cached chains and fetch their native token ids
        for chain in chain_cache.map_enum.values() {
            let chain_id = chain_cache.try_get_id(chain)?;
            let native_token = chain.native_token();
            let token_id = async {
                schema::token::table
                    .inner_join(
                        schema::account::table
                            .on(schema::token::account_id.eq(schema::account::id)),
                    )
                    .select(schema::token::id)
                    .filter(schema::account::chain_id.eq(chain_id))
                    .filter(schema::account::address.eq(native_token.address))
                    .first(&mut conn)
                    .await
                    .expect("Failed to load native token id!")
            }
            .await;
            native_tokens.push((token_id, chain.to_string()));
        }
        Ok(NativeTokenEnumCache::from_tuples(native_tokens))
    }

    // Could not use FromConnection trait as it is already implemented for a Chain->id map type.
    // Also this custom 'from connection' fn signature allows us to reuse the already fetched
    // chain cache.
    async fn native_cache_from_pool(
        pool: Pool<AsyncPgConnection>,
        chain_cache: &ChainEnumCache,
    ) -> Result<NativeTokenEnumCache, StorageError> {
        let mut conn = pool
            .get()
            .await
            .map_err(|err| StorageError::Unexpected(err.to_string()))?;

        Self::native_token_cache_from_connection(&mut conn, chain_cache).await
    }
}

/// Establishes a connection to the database and creates a connection pool.
///
/// This function takes in the URL of the database as an argument and returns a pool
/// of connections that the application can use to interact with the database. If there's
/// any error during the creation of this pool, it is converted into a `StorageError` for
/// uniform error handling across the application.
///
/// # Arguments
///
/// - `db_url`: A string slice that holds the URL of the database to connect to.
///
/// # Returns
///
/// A Result which is either:
///
/// - `Ok`: Contains a `Pool` of `AsyncPgConnection`s if the connection was established
///   successfully.
/// - `Err`: Contains a `StorageError` if there was an issue creating the connection pool.
async fn connect(db_url: &str) -> Result<Pool<AsyncPgConnection>, StorageError> {
    let pool = new_pool(db_url)?;
    run_migrations(db_url);
    Ok(pool)
}

/// Creates a connection pool without running migrations.
///
/// Every session of the pool sets [`SESSION_TCP_TIMEOUTS`]. A write transaction holds a share lock
/// on the writer epoch row until it ends. If the writer's host disappears with a transaction
/// open, Postgres keeps that session and its lock until it notices that the peer is gone, and no
/// new writer can increment the epoch until then. With the operating system defaults that can
/// take hours. With these settings Postgres drops the session within about 30 seconds after the
/// peer stops answering.
fn new_pool(db_url: &str) -> Result<Pool<AsyncPgConnection>, StorageError> {
    let mut manager_config = ManagerConfig::default();
    manager_config.custom_setup =
        Box::new(|url| Box::pin(establish_with_tcp_timeouts(url.to_string())));
    let config =
        AsyncDieselConnectionManager::<AsyncPgConnection>::new_with_config(db_url, manager_config);
    Pool::builder(config)
        .build()
        .map_err(|err| StorageError::Unexpected(err.to_string()))
}

/// Creates a connection pool whose connections always plan a prepared statement for its actual
/// values (`plan_cache_mode = force_custom_plan`). Its sessions also set
/// [`SESSION_TCP_TIMEOUTS`], like every pool of [`new_pool`].
///
/// A generic plan locks every partition of an instance table before it skips the ones it does
/// not read. Under concurrent reads, those locks queue in Postgres' shared lock table.
fn new_rpc_pool(db_url: &str) -> Result<Pool<AsyncPgConnection>, StorageError> {
    let mut config = ManagerConfig::<AsyncPgConnection>::default();
    config.custom_setup = Box::new(|url| {
        let url = url.to_string();
        Box::pin(async move {
            let mut conn = establish_with_tcp_timeouts(url).await?;
            conn.batch_execute("SET plan_cache_mode = force_custom_plan")
                .await
                .map_err(ConnectionError::CouldntSetupConfiguration)?;
            Ok(conn)
        })
    });
    let manager =
        AsyncDieselConnectionManager::<AsyncPgConnection>::new_with_config(db_url, config);
    Pool::builder(manager)
        .build()
        .map_err(|err| StorageError::Unexpected(err.to_string()))
}

async fn establish_with_tcp_timeouts(url: String) -> ConnectionResult<AsyncPgConnection> {
    let mut conn = AsyncPgConnection::establish(&url).await?;
    conn.batch_execute(SESSION_TCP_TIMEOUTS)
        .await
        .map_err(ConnectionError::CouldntSetupConfiguration)?;
    Ok(conn)
}

/// Ensures the given chain is present in the database, inserting it if absent.
///
/// Inserts the chain into the `chain` table. If the chain already exists, does nothing.
/// Also ensures every representation of the chain's native asset is present.
///
/// # Arguments
///
/// - `chain`: The chain to ensure.
/// - `conn`: An open database connection.
///
/// # Errors
///
/// - If the database already contains a different chain.
/// - If any database operation fails.
async fn ensure_chain(chain: Chain, conn: &mut AsyncPgConnection) -> Result<(), StorageError> {
    // Guard: each database instance must be dedicated to a single chain. Reject initialization if
    // the database already belongs to a different chain to prevent silent data corruption
    // (e.g. Ethereum native tokens leaking into a Base database).
    let existing: Vec<String> = schema::chain::table
        .select(schema::chain::name)
        .load(conn)
        .await
        .map_err(|e| StorageError::Unexpected(e.to_string()))?;
    let chain_name = chain.to_string();
    for existing_name in &existing {
        if *existing_name != chain_name {
            return Err(StorageError::Unexpected(format!(
                "Chain table already contains '{}' but attempting to initialize with '{}'. \
                Each database instance must be dedicated to a single chain.",
                existing_name, chain_name
            )));
        }
    }

    diesel::insert_into(schema::chain::table)
        .values(schema::chain::name.eq(&chain_name))
        .on_conflict_do_nothing()
        .execute(conn)
        .await
        .map_err(|e| StorageError::Unexpected(e.to_string()))?;

    let native_asset = chain.native_asset();
    for token in native_asset.representations() {
        ensure_token_with_price(token, conn).await;
    }

    debug!("Ensured chain enum and native token presence for: {:?}", chain);
    Ok(())
}

/// Stores the token, found by its address, and sets its price to one unit of the token.
pub(crate) async fn ensure_token_with_price(token: &Token, conn: &mut AsyncPgConnection) {
    diesel::insert_into(schema::token::table)
        .values((
            schema::token::address.eq(token.address.as_ref()),
            schema::token::symbol.eq(&token.symbol),
            schema::token::decimals.eq(i32::try_from(token.decimals).unwrap()),
            schema::token::gas.eq(Vec::<Option<i64>>::new()),
            schema::token::quality.eq(100),
        ))
        .on_conflict(schema::token::address)
        .do_nothing()
        .execute(conn)
        .await
        .expect("Could not ensure token in database");

    let token_id: i64 = schema::token::table
        .select(schema::token::id)
        .filter(schema::token::address.eq(token.address.as_ref()))
        .first(conn)
        .await
        .expect("Token must exist after insert");

    let price = 10.0_f64.powi(i32::try_from(token.decimals).unwrap());
    diesel::insert_into(schema::token_price::table)
        .values((schema::token_price::token_id.eq(token_id), schema::token_price::price.eq(price)))
        .on_conflict(schema::token_price::token_id)
        .do_update()
        .set(schema::token_price::price.eq(price))
        .execute(conn)
        .await
        .expect("Could not ensure token price in database");
}

async fn ensure_protocol_systems(protocol_systems: &[String], conn: &mut AsyncPgConnection) {
    diesel::insert_into(schema::protocol_system::table)
        .values(
            protocol_systems
                .iter()
                .map(|ps| schema::protocol_system::name.eq(ps))
                .collect::<Vec<_>>(),
        )
        .on_conflict_do_nothing()
        .execute(conn)
        .await
        .expect("Could not ensure protocol system enum's in database");

    debug!("Ensured protocol system enum presence for: {:?}", protocol_systems);
}

/// Postgres advisory lock key held while migrations run.
const MIGRATION_LOCK_KEY: i64 = 0x7479_6368_6f5f_6d67;

/// Applies pending migrations, waiting for any other process that is migrating the same database.
///
/// Several instances can start against one database at the same time, such as during a rolling
/// deploy. Without the lock both would apply the same migration concurrently.
fn run_migrations(db_url: &str) {
    info!("Upgrading database...");
    let mut conn = PgConnection::establish(db_url).expect("Connection to database should succeed");
    // Session-scoped lock: closing `conn` at the end of this function releases it, also when a
    // migration panics.
    diesel::RunQueryDsl::execute(
        diesel::sql_query("SELECT pg_advisory_lock($1)")
            .bind::<diesel::sql_types::BigInt, _>(MIGRATION_LOCK_KEY),
        &mut conn,
    )
    .expect("Acquiring the migration lock should succeed");
    conn.run_pending_migrations(MIGRATIONS)
        .expect("migrations should execute without errors");
}

// TODO: add cfg(test) once we have better mocks to be used in indexer crate
pub mod testing {
    //! # Reusable components to write tests against the DB.
    use std::future::Future;

    use diesel::{sql_query, sql_types::BigInt};
    use diesel_async::{
        pooled_connection::{deadpool::Pool, AsyncDieselConnectionManager},
        AsyncConnection, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection,
    };

    const INSTANCE_TESTS_LOCK: i64 = 0x1a57_a9ce;

    async fn setup_pool() -> Pool<AsyncPgConnection> {
        let database_url =
            std::env::var("DATABASE_URL").expect("Database URL must be set for testing");
        let config = AsyncDieselConnectionManager::<AsyncPgConnection>::new(database_url);
        Pool::builder(config).build().unwrap()
    }

    async fn teardown(conn: &mut AsyncPgConnection) {
        // Instances first: protocol_system points at them, and their leaves are real tables.
        conn.batch_execute(
            "UPDATE protocol_system SET active_instance_id = NULL, switching_to = NULL;
             DO $$
             DECLARE
                 v_leaf text;
             BEGIN
                 FOR v_leaf IN
                     SELECT tablename FROM pg_tables
                     WHERE schemaname = 'tycho' AND tablename ~ '_i[0-9]+$'
                 LOOP
                     EXECUTE format('DROP TABLE IF EXISTS tycho.%I CASCADE', v_leaf);
                 END LOOP;
             END;
             $$;",
        )
        .await
        .unwrap_or_else(|e| panic!("Error dropping instance leaves: {e}"));
        let instance_tables = [
            "tycho.protocol_state_history",
            "tycho.component_balance_history",
            "tycho.contract_code_history",
            "tycho.contract_storage_history",
            "tycho.account_balance_history",
            "tycho.extraction_state",
            "tycho.protocol_instance",
        ];
        for t in instance_tables {
            sql_query(format!("DELETE FROM {t};"))
                .execute(conn)
                .await
                .unwrap_or_else(|e| panic!("Error truncating {t} table: {e}"));
        }

        let tables = vec![
            // put block early so most FKs cascade, it would
            // be better to find the correct order tough.
            "transaction_cleanup_progress",
            "component_pause",
            "extraction_state",
            "block",
            "contract_storage",
            "contract_code",
            "account_balance",
            "protocol_component_holds_token",
            "protocol_component_holds_contract",
            "component_balance",
            "token",
            "account",
            "protocol_state",
            "protocol_component",
            "protocol_type",
            "protocol_system",
            "transaction",
            "chain",
        ];
        for t in tables.iter() {
            sql_query(format!("DELETE FROM {t};"))
                .execute(conn)
                .await
                .unwrap_or_else(|e| panic!("Error truncating {t} table: {e}"));
        }
        dbg!("Teardown completed");
    }

    /// A connection in a test transaction that holds the instance-test lock. Tests that create
    /// instances wait for each other: `ATTACH PARTITION` takes a lock on each parent that
    /// conflicts with itself, and in a different order two tests deadlock.
    pub async fn instance_test_connection() -> AsyncPgConnection {
        let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for DB tests");
        let mut conn = AsyncPgConnection::establish(&db_url)
            .await
            .expect("connecting to the test database failed");
        conn.begin_test_transaction()
            .await
            .expect("starting the test transaction failed");
        sql_query("SELECT pg_advisory_xact_lock($1)")
            .bind::<BigInt, _>(INSTANCE_TESTS_LOCK)
            .execute(&mut conn)
            .await
            .expect("taking the instance-test lock failed");
        conn
    }

    /// Run tests that require committing data to the db.
    ///
    /// This function will run tests that are expected to commit data into the database, e.g.
    /// because the test setups are too complex for using `begin_test_transaction`. Please only use
    /// this as a last resort as these tests are slow and have to be run serially. Using a test
    /// transaction is preferred where possible.  
    ///
    /// The method will pass a connection pool to the actual test function, catch any panics and
    /// then purge all data in the tables so that the next test can run from a clean slate.
    ///
    /// ## Interference with other tests
    /// While this function runs, the db will actually contain data.
    ///
    /// This is likely to interfere with other tests using this same function. To mitigate this, the
    /// test name or the package should contain the string `serial_db`, this way nextest will
    /// automatically put these test into a separate group.
    /// Other tests that rely on a empty db (most tests unsing test_transactions) will likely
    /// be affected if run in parrallel with tests using this function. CI will automatically
    /// partition the serial and parallel tests into two separate groups.
    ///
    /// ## Example
    /// ```
    /// use tycho_indexer::storage::postgres::testing::run_against_db;
    ///
    /// #[tokio::test]
    /// async fn test_serial_db_mytest_name() {
    ///     run_against_db(|connection_pool| async move {
    ///         println!("here goes actual test code")
    ///     }).await;
    /// }
    /// ```
    ///
    /// ## Future
    /// We should consider moving these test to their own database. That would require running
    /// migrations on these databases though. For now tests run fast enough though.
    pub async fn run_against_db<F, Fut>(test_f: F)
    where
        F: FnOnce(Pool<AsyncPgConnection>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let connection_pool = setup_pool().await;
        let inner_pool = connection_pool.clone();
        let res = tokio::spawn(async move {
            test_f(inner_pool).await;
        })
        .await;

        let mut connection = connection_pool
            .get()
            .await
            .expect("Failed to get a connection from the pool");

        teardown(&mut connection).await;
        res.unwrap();
    }
}

// TODO: add cfg(test) once we have better mocks to be used in indexer crate
pub mod db_fixtures {
    //! # General Purpose Fixtures for Database State Modification
    //!
    //! The module contains fixtures that are designed to alter the database state
    //! for testing purposes.
    //!
    //! This module doesn't rely on any locally specific code from the Postgres
    //! packages, except for the autogenerated `schema` module. Given that `schema`
    //! is generated by examining our table schema, it's reasonable to assert that
    //! this module belongs to the `schema` and not the package itself.
    //!
    //! A key goal of these fixtures is to prevent reliance on application code when
    //! setting up test data, thereby avoiding cyclical dependencies. For example,
    //! if you're modifying how an entity is inserted, and this change affects the
    //! data setup for other tests, these tests would start failing – a situation we
    //! want to avoid. This could lead to complex, hard-to-resolve issues,
    //! particularly if you're using the insertion method to validate that a second
    //! insertion fails, while simultaneously working on the insertion method. In
    //! such cases, running your tests becomes impossible if the insertion method
    //! encounters bugs.
    //!
    //! # Heads Up
    //! We advise adding only general-purpose methods to this module, such as those
    //! for adding or removing a single row/entry, or maximum entries along with
    //! their child entities. More intricate setups should be localized where they
    //! are explicitly used.
    //!
    //! If you need to share more complex setups and decide to include them here,
    //! please think through whether this is the suitable location, or whether a
    //! local copy might serve your needs better. For instance, if the complete
    //! shared setup isn't necessary for your test case, copy it and keep only
    //! the entries that are crucial to your test case.
    use std::str::FromStr;

    use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};
    use diesel::{prelude::*, sql_query};
    use diesel_async::{AsyncPgConnection, RunQueryDsl};
    use serde_json::Value;
    use tycho_common::{
        keccak256,
        models::{Balance, Code, FinancialType, ImplementationType},
        Bytes,
    };

    use super::{schema, InstanceId, MAX_TS};
    use crate::postgres::{instance, orm};

    // Insert a new chain
    pub async fn insert_chain(conn: &mut AsyncPgConnection, name: &str) -> i64 {
        diesel::insert_into(schema::chain::table)
            .values(schema::chain::name.eq(name))
            .returning(schema::chain::id)
            .get_result(conn)
            .await
            .unwrap()
    }

    pub fn yesterday_midnight() -> NaiveDateTime {
        let ts = chrono::Local::now().naive_utc() - chrono::Duration::days(1);
        NaiveDateTime::new(
            NaiveDate::from_ymd_opt(ts.year(), ts.month(), ts.day()).unwrap(),
            NaiveTime::from_hms_opt(0, 0, 0).unwrap(),
        )
    }

    pub fn yesterday_half_past_midnight() -> NaiveDateTime {
        let ts = chrono::Local::now().naive_utc() - chrono::Duration::days(1);
        NaiveDateTime::new(
            NaiveDate::from_ymd_opt(ts.year(), ts.month(), ts.day()).unwrap(),
            NaiveTime::from_hms_opt(0, 30, 0).unwrap(),
        )
    }

    pub fn yesterday_one_am() -> NaiveDateTime {
        let ts = chrono::Local::now().naive_utc() - chrono::Duration::days(1);
        NaiveDateTime::new(
            NaiveDate::from_ymd_opt(ts.year(), ts.month(), ts.day()).unwrap(),
            NaiveTime::from_hms_opt(1, 0, 0).unwrap(),
        )
    }

    /// Inserts two sequential blocks
    pub async fn insert_blocks(conn: &mut AsyncPgConnection, chain_id: i64) -> Vec<i64> {
        let block_records = vec![
            (
                schema::block::hash.eq(Vec::from(
                    Bytes::from_str(
                        "88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6",
                    )
                    .unwrap(),
                )),
                schema::block::parent_hash.eq(Vec::from(
                    Bytes::from_str(
                        "d4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3",
                    )
                    .unwrap(),
                )),
                schema::block::number.eq(1),
                schema::block::ts.eq(yesterday_midnight()),
                schema::block::chain_id.eq(chain_id),
            ),
            (
                schema::block::hash.eq(Vec::from(
                    Bytes::from_str(
                        "b495a1d7e6663152ae92708da4843337b958146015a2802f4193a410044698c9",
                    )
                    .unwrap(),
                )),
                schema::block::parent_hash.eq(Vec::from(
                    Bytes::from_str(
                        "88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6",
                    )
                    .unwrap(),
                )),
                schema::block::number.eq(2),
                schema::block::ts.eq(yesterday_half_past_midnight()),
                schema::block::chain_id.eq(chain_id),
            ),
        ];
        diesel::insert_into(schema::block::table)
            .values(&block_records)
            .returning(schema::block::id)
            .get_results(conn)
            .await
            .unwrap()
    }

    /// Insert a bunch of transactions using (block_id, index, hash)
    pub async fn insert_txns(conn: &mut AsyncPgConnection, txns: &[(i64, i64, &str)]) -> Vec<i64> {
        let from_val = Bytes::from_str("4648451b5F87FF8F0F7D622bD40574bb97E25980").unwrap();
        let to_val = Bytes::from_str("6B175474E89094C44Da98b954EedeAC495271d0F").unwrap();
        let data: Vec<_> = txns
            .iter()
            .map(|(b, i, h)| {
                use schema::transaction::dsl::*;
                (
                    block_id.eq(b),
                    index.eq(i),
                    hash.eq(Bytes::from_str(h).expect("valid txhash")),
                    from.eq(from_val.clone()),
                    to.eq(to_val.clone()),
                )
            })
            .collect();
        diesel::insert_into(schema::transaction::table)
            .values(&data)
            .returning(schema::transaction::id)
            .get_results(conn)
            .await
            .unwrap()
    }

    pub async fn insert_account(
        conn: &mut AsyncPgConnection,
        address: &str,
        title: &str,
        chain_id: i64,
        tx_id: Option<i64>,
    ) -> i64 {
        let ts: Option<NaiveDateTime> = if let Some(id) = tx_id {
            Some(
                schema::transaction::table
                    .inner_join(schema::block::table)
                    .filter(schema::transaction::id.eq(id))
                    .select(schema::block::ts)
                    .first::<NaiveDateTime>(conn)
                    .await
                    .expect("setup tx id not found"),
            )
        } else {
            None
        };

        let query = diesel::insert_into(schema::account::table).values((
            schema::account::title.eq(title),
            schema::account::chain_id.eq(chain_id),
            schema::account::creation_tx.eq(tx_id),
            schema::account::created_at.eq(ts),
            schema::account::address.eq(hex::decode(address).unwrap()),
        ));
        query
            .returning(schema::account::id)
            .get_result(conn)
            .await
            .unwrap()
    }

    pub async fn insert_slots(
        conn: &mut AsyncPgConnection,
        contract_id: i64,
        modify_tx: i64,
        valid_from: &NaiveDateTime,
        valid_to: Option<&NaiveDateTime>,
        slots: &[(u64, u64, Option<u64>)],
    ) {
        let data = slots
            .iter()
            .enumerate()
            .map(|(idx, (k, v, pv))| {
                let previous_value = pv.map(|pv| hex::decode(format!("{pv:064x}")).unwrap());
                (
                    schema::contract_storage::slot.eq(hex::decode(format!("{k:064x}")).unwrap()),
                    schema::contract_storage::value.eq(hex::decode(format!("{v:064x}")).unwrap()),
                    schema::contract_storage::previous_value.eq(previous_value),
                    schema::contract_storage::account_id.eq(contract_id),
                    schema::contract_storage::modify_tx.eq(modify_tx),
                    schema::contract_storage::valid_from.eq(valid_from),
                    schema::contract_storage::valid_to.eq(valid_to.unwrap_or(&MAX_TS)),
                    schema::contract_storage::ordinal.eq(i64::try_from(idx).unwrap()),
                )
            })
            .collect::<Vec<_>>();

        diesel::insert_into(schema::contract_storage::table)
            .values(&data)
            .execute(conn)
            .await
            .unwrap();
    }

    pub async fn insert_account_balance(
        conn: &mut AsyncPgConnection,
        new_balance: u64,
        token_id: i64,
        tx_id: i64,
        end_ts: Option<&NaiveDateTime>,
        account: i64,
    ) {
        let ts = schema::transaction::table
            .inner_join(schema::block::table)
            .filter(schema::transaction::id.eq(tx_id))
            .select(schema::block::ts)
            .first::<NaiveDateTime>(conn)
            .await
            .expect("setup tx id not found");

        let mut b0 = [0; 32];
        let new_balance_bytes = new_balance.to_be_bytes();
        b0[24..].copy_from_slice(&new_balance_bytes);

        {
            diesel::insert_into(schema::account_balance::table)
                .values((
                    schema::account_balance::account_id.eq(account),
                    schema::account_balance::balance.eq(b0.as_slice()),
                    schema::account_balance::token_id.eq(token_id),
                    schema::account_balance::modify_tx.eq(tx_id),
                    schema::account_balance::valid_from.eq(ts),
                    schema::account_balance::valid_to.eq(end_ts),
                ))
                .execute(conn)
                .await
                .expect("balance insert ok");
        }
    }

    pub async fn insert_contract_code(
        conn: &mut AsyncPgConnection,
        account_id: i64,
        modify_tx: i64,
        code: Code,
    ) -> i64 {
        let ts = schema::transaction::table
            .inner_join(schema::block::table)
            .filter(schema::transaction::id.eq(modify_tx))
            .select(schema::block::ts)
            .first::<NaiveDateTime>(conn)
            .await
            .expect("setup tx id not found");

        let data = (
            schema::contract_code::code.eq(&code),
            schema::contract_code::hash.eq(Bytes::from(&keccak256(&code))),
            schema::contract_code::account_id.eq(account_id),
            schema::contract_code::modify_tx.eq(modify_tx),
            schema::contract_code::valid_from.eq(ts),
        );

        diesel::insert_into(schema::contract_code::table)
            .values(data)
            .returning(schema::contract_code::id)
            .get_result(conn)
            .await
            .unwrap()
    }

    pub async fn delete_account(conn: &mut AsyncPgConnection, target_id: i64, ts: &NaiveDateTime) {
        {
            use schema::account::dsl::*;
            diesel::update(account.filter(id.eq(target_id)))
                .set(deleted_at.eq(ts))
                .execute(conn)
                .await
                .expect("delete account table ok");
        }
        {
            use schema::account_balance::dsl::*;
            diesel::update(account_balance.filter(account_id.eq(target_id)))
                .set(valid_to.eq(ts))
                .execute(conn)
                .await
                .expect("delete balance table ok");
        }
        {
            use schema::contract_code::dsl::*;
            diesel::update(contract_code.filter(account_id.eq(target_id)))
                .set(valid_to.eq(ts))
                .execute(conn)
                .await
                .expect("delete code table ok");
        }
        {
            use schema::contract_storage::dsl::*;
            diesel::update(contract_storage.filter(account_id.eq(target_id)))
                .set(valid_to.eq(ts))
                .execute(conn)
                .await
                .expect("delete storage table ok");
        }
    }

    // Insert a new Component Balance
    #[expect(clippy::too_many_arguments, reason = "one argument per column of the inserted row")]
    pub async fn insert_component_balance(
        conn: &mut AsyncPgConnection,
        balance: Balance,
        previous_balance: Balance,
        balance_float: f64,
        token_id: i64,
        tx_id: i64,
        protocol_component_id: i64,
        valid_to_tx: Option<i64>,
    ) {
        let ts: NaiveDateTime = schema::transaction::table
            .inner_join(schema::block::table)
            .filter(schema::transaction::id.eq(tx_id))
            .select(schema::block::ts)
            .first::<NaiveDateTime>(conn)
            .await
            .expect("setup tx id not found");
        let valid_to_ts = match &valid_to_tx {
            Some(tx) => schema::transaction::table
                .inner_join(schema::block::table)
                .filter(schema::transaction::id.eq(tx))
                .select(schema::block::ts)
                .first::<NaiveDateTime>(conn)
                .await
                .expect("setup tx id not found"),
            None => MAX_TS,
        };
        diesel::insert_into(schema::component_balance::table)
            .values((
                schema::component_balance::protocol_component_id.eq(protocol_component_id),
                schema::component_balance::token_id.eq(token_id),
                schema::component_balance::modify_tx.eq(tx_id),
                schema::component_balance::new_balance.eq(balance),
                schema::component_balance::balance_float.eq(balance_float),
                schema::component_balance::previous_value.eq(previous_balance),
                schema::component_balance::valid_from.eq(ts),
                schema::component_balance::valid_to.eq(valid_to_ts),
            ))
            .execute(conn)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "component balance insert failed {token_id} {protocol_component_id} {balance_float}"
                )
            });
    }

    // Insert a new Protocol System
    pub async fn insert_protocol_system(conn: &mut AsyncPgConnection, name: String) -> i64 {
        diesel::insert_into(schema::protocol_system::table)
            .values(schema::protocol_system::name.eq(name))
            .returning(schema::protocol_system::id)
            .get_result(conn)
            .await
            .unwrap()
    }

    /// Creates an instance of a protocol system with all of its leaves attached, and returns its
    /// id. The instance is `ready` but not active.
    pub async fn insert_instance(
        conn: &mut AsyncPgConnection,
        protocol_system_id: i64,
        label: &str,
    ) -> InstanceId {
        use instance::{orm::InstanceStatus, schema::tycho::protocol_instance};

        let id: InstanceId = diesel::insert_into(protocol_instance::table)
            .values(instance::orm::NewProtocolInstance {
                protocol_system_id,
                label: label.to_string(),
                status: InstanceStatus::Loading,
                base_block_number: None,
                base_block_hash: None,
                base_block_ts: None,
                source: "extractor".to_string(),
            })
            .returning(protocol_instance::id)
            .get_result(conn)
            .await
            .expect("inserting the instance failed");
        for function in ["tycho.create_instance_leaves", "tycho.attach_instance_leaves"] {
            sql_query(format!("SELECT {function}($1)"))
                .bind::<diesel::sql_types::Int4, _>(id)
                .execute(conn)
                .await
                .unwrap_or_else(|e| panic!("{function}({id}) failed: {e}"));
        }
        diesel::update(protocol_instance::table.find(id))
            .set(protocol_instance::status.eq(InstanceStatus::Ready))
            .execute(conn)
            .await
            .expect("marking the instance ready failed");
        id
    }

    /// Points the protocol system at `instance_id`, or clears its pointer for `None`.
    pub async fn set_active_instance(
        conn: &mut AsyncPgConnection,
        protocol_system_id: i64,
        instance_id: Option<InstanceId>,
    ) {
        diesel::update(schema::protocol_system::table.find(protocol_system_id))
            .set(schema::protocol_system::active_instance_id.eq(instance_id))
            .execute(conn)
            .await
            .expect("setting the active instance failed");
    }

    /// Inserts a component of the instance, of protocol type "pool", created at 2020-01-01 00:00
    /// in block 1 by the transaction `0x01`. Its tokens get `token_index` 0..n in the given order.
    /// Returns the component id.
    pub async fn insert_instance_component(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        external_id: &str,
        tokens: &[Bytes],
    ) -> i64 {
        use instance::schema::tycho::{protocol_component, protocol_component_holds_token};

        let created_at = NaiveDate::from_ymd_opt(2020, 1, 1)
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .expect("a valid date");
        let component_id: i64 = diesel::insert_into(protocol_component::table)
            .values(instance::orm::NewProtocolComponent {
                instance_id,
                external_id: external_id.to_string(),
                protocol_type: "pool".to_string(),
                attributes: None,
                created_at,
                creation_block: 1,
                creation_tx_hash: Bytes::from("0x01"),
                deleted_at: None,
                deletion_tx_hash: None,
            })
            .returning(protocol_component::id)
            .get_result(conn)
            .await
            .expect("inserting the instance component failed");
        let links: Vec<_> = tokens
            .iter()
            .enumerate()
            .map(|(index, token)| instance::orm::NewProtocolComponentHoldsToken {
                instance_id,
                protocol_component_id: component_id,
                token: token.clone(),
                token_index: i16::try_from(index).expect("fewer than 2^15 tokens"),
            })
            .collect();
        diesel::insert_into(protocol_component_holds_token::table)
            .values(links)
            .execute(conn)
            .await
            .expect("inserting the component tokens failed");
        component_id
    }

    /// Inserts an account of the instance at `address` and links it to the component as a
    /// contract. Returns the account id.
    pub async fn insert_instance_contract_link(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        component_id: i64,
        address: Bytes,
    ) -> i64 {
        use instance::schema::tycho::{account, protocol_component_holds_contract};

        let account_id: i64 = diesel::insert_into(account::table)
            .values(instance::orm::NewAccount {
                instance_id,
                address,
                title: String::new(),
                created_at: None,
                creation_block: None,
                creation_tx_hash: None,
                deleted_at: None,
                deletion_tx_hash: None,
            })
            .returning(account::id)
            .get_result(conn)
            .await
            .expect("inserting the instance account failed");
        diesel::insert_into(protocol_component_holds_contract::table)
            .values(instance::orm::NewProtocolComponentHoldsContract {
                instance_id,
                protocol_component_id: component_id,
                account_id,
            })
            .execute(conn)
            .await
            .expect("inserting the contract link failed");
        account_id
    }

    /// Inserts an account of the instance at `address`, with an empty title and no creation or
    /// deletion data. Returns the account id.
    pub async fn insert_instance_account(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        address: Bytes,
    ) -> i64 {
        use instance::schema::tycho::account;

        diesel::insert_into(account::table)
            .values(instance::orm::NewAccount {
                instance_id,
                address,
                title: String::new(),
                created_at: None,
                creation_block: None,
                creation_tx_hash: None,
                deleted_at: None,
                deletion_tx_hash: None,
            })
            .returning(account::id)
            .get_result(conn)
            .await
            .expect("inserting the instance account failed")
    }

    /// Inserts the balance of `token` in an account of the instance, valid from
    /// [`INSTANCE_VALID_FROM`] at transaction index 0.
    pub async fn insert_instance_account_balance(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        account_id: i64,
        token: Bytes,
        balance: Bytes,
    ) {
        diesel::insert_into(instance::schema::tycho::account_balance::table)
            .values(instance::orm::NewAccountBalance {
                instance_id,
                account_id,
                token,
                balance,
                valid_from: INSTANCE_VALID_FROM,
                tx_index: 0,
            })
            .execute(conn)
            .await
            .expect("inserting the account balance failed");
    }

    /// Inserts the code of an account of the instance, valid from [`INSTANCE_VALID_FROM`] at
    /// transaction index 0.
    pub async fn insert_instance_code(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        account_id: i64,
        code: Bytes,
        hash: Bytes,
        modify_tx_hash: Bytes,
    ) {
        diesel::insert_into(instance::schema::tycho::contract_code::table)
            .values(instance::orm::NewContractCode {
                instance_id,
                account_id,
                code,
                hash,
                modify_tx_hash,
                valid_from: INSTANCE_VALID_FROM,
                tx_index: 0,
            })
            .execute(conn)
            .await
            .expect("inserting the contract code failed");
    }

    /// Inserts storage slots of an account of the instance, as `(slot, value)` pairs, valid from
    /// [`INSTANCE_VALID_FROM`] at transaction index 0, with no previous value.
    pub async fn insert_instance_slots(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        account_id: i64,
        slots: &[(Bytes, Bytes)],
    ) {
        let rows: Vec<_> = slots
            .iter()
            .map(|(slot, value)| instance::orm::NewContractStorage {
                instance_id,
                account_id,
                slot: slot.clone(),
                value: Some(value.clone()),
                previous_value: None,
                valid_from: INSTANCE_VALID_FROM,
                tx_index: 0,
            })
            .collect();
        diesel::insert_into(instance::schema::tycho::contract_storage::table)
            .values(rows)
            .execute(conn)
            .await
            .expect("inserting the contract slots failed");
    }

    /// Inserts the extraction state of the instance at block 1, hash `0x01`, with the given block
    /// timestamp, no cursor and no attributes.
    pub async fn set_instance_head(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        block_ts: NaiveDateTime,
    ) {
        diesel::insert_into(instance::schema::tycho::extraction_state::table)
            .values(instance::orm::NewExtractionState {
                instance_id,
                cursor: None,
                block_number: 1,
                block_hash: Bytes::from("0x01"),
                block_ts,
                attributes: None,
            })
            .execute(conn)
            .await
            .expect("inserting the extraction state failed");
    }

    /// Inserts the balance of `token` in a component of the instance, valid from
    /// [`INSTANCE_VALID_FROM`] at transaction index 0, with previous value `0x00`.
    pub async fn insert_instance_component_balance(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        component_id: i64,
        token: Bytes,
        balance: Bytes,
        balance_float: f64,
    ) {
        diesel::insert_into(instance::schema::tycho::component_balance::table)
            .values(instance::orm::NewComponentBalance {
                instance_id,
                protocol_component_id: component_id,
                token,
                new_balance: balance,
                previous_value: Bytes::from("0x00"),
                balance_float,
                valid_from: INSTANCE_VALID_FROM,
                tx_index: 0,
            })
            .execute(conn)
            .await
            .expect("inserting the component balance failed");
    }

    /// Creates the day of `day` in the history table `table` of the `tycho` schema. Binds `day` as
    /// UTC, so the day does not depend on the session TimeZone.
    pub async fn create_history_day(conn: &mut AsyncPgConnection, table: &str, day: NaiveDateTime) {
        sql_query(format!("SELECT partman.create_partition_time('tycho.{table}', ARRAY[$1])"))
            .bind::<diesel::sql_types::Timestamptz, _>(day)
            .execute(conn)
            .await
            .expect("creating the history day failed");
    }

    /// Inserts a version of the balance of `token` in a component of the instance, with balance
    /// float 1.0, previous value `0x00` and transaction index 0. `valid_to` `None`: the current
    /// row. `Some`: a history row, after the creation of the history partition of that day.
    pub async fn insert_instance_component_balance_version(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        component_id: i64,
        token: Bytes,
        balance: Bytes,
        valid_from: NaiveDateTime,
        valid_to: Option<NaiveDateTime>,
    ) {
        let Some(valid_to) = valid_to else {
            diesel::insert_into(instance::schema::tycho::component_balance::table)
                .values(instance::orm::NewComponentBalance {
                    instance_id,
                    protocol_component_id: component_id,
                    token,
                    new_balance: balance,
                    previous_value: Bytes::from("0x00"),
                    balance_float: 1.0,
                    valid_from,
                    tx_index: 0,
                })
                .execute(conn)
                .await
                .expect("inserting the component balance failed");
            return;
        };
        create_history_day(conn, "component_balance_history", valid_to).await;
        diesel::insert_into(instance::schema::tycho::component_balance_history::table)
            .values(instance::orm::NewComponentBalanceHistory {
                instance_id,
                protocol_component_id: component_id,
                token,
                new_balance: balance,
                previous_value: Bytes::from("0x00"),
                balance_float: 1.0,
                valid_from,
                valid_to,
                tx_index: 0,
            })
            .execute(conn)
            .await
            .expect("inserting the component balance history failed");
    }

    /// A time `minutes` before now, in whole seconds, so it compares equal after a round trip.
    pub fn minutes_ago(minutes: i64) -> NaiveDateTime {
        let ts = Utc::now().naive_utc() - chrono::Duration::minutes(minutes);
        ts.with_nanosecond(0)
            .expect("zero nanoseconds is valid")
    }

    /// A fixed time on 2026-11-26, `second` seconds after 12:00.
    pub fn ts(second: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 26)
            .and_then(|date| date.and_hms_opt(12, 0, second))
            .expect("a valid timestamp")
    }

    /// The origins of a batch with the `blocks` as (number, timestamp) and the `txs` as (hash
    /// byte, block number, index). The hash of a block is its number.
    #[cfg(test)]
    pub(crate) fn batch_origins(
        blocks: &[(u64, NaiveDateTime)],
        txs: &[(u8, u64, u64)],
    ) -> instance::origins::BatchOrigins {
        use tycho_common::models::{
            blockchain::{Block, Transaction},
            Chain,
        };

        use crate::postgres::cache::WriteOp;

        let blocks = blocks
            .iter()
            .map(|(number, ts)| {
                Block::new(*number, Chain::Ethereum, Bytes::from(*number), Bytes::default(), *ts)
            })
            .collect();
        let txs = txs
            .iter()
            .map(|(hash, block, index)| {
                Transaction::new(
                    Bytes::from(vec![*hash]),
                    Bytes::from(*block),
                    Bytes::default(),
                    None,
                    *index,
                )
            })
            .collect();
        let ops = [WriteOp::UpsertBlock(blocks), WriteOp::UpsertTx(txs)];
        instance::origins::BatchOrigins::from_ops(&ops).expect("a valid batch")
    }

    /// The `valid_from` of the versioned rows that the instance fixtures insert: 2020-01-01 00:00.
    pub const INSTANCE_VALID_FROM: NaiveDateTime = NaiveDate::from_ymd_opt(2020, 1, 1)
        .expect("a valid date")
        .and_hms_opt(0, 0, 0)
        .expect("a valid time");

    /// Inserts the state attribute `attribute_name` of a component of the instance, valid from
    /// [`INSTANCE_VALID_FROM`] at transaction index 0, with no previous value.
    pub async fn insert_instance_state(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        component_id: i64,
        attribute_name: &str,
        value: Bytes,
    ) {
        diesel::insert_into(instance::schema::tycho::protocol_state::table)
            .values(instance::orm::NewProtocolState {
                instance_id,
                protocol_component_id: component_id,
                attribute_name: attribute_name.to_string(),
                attribute_value: value,
                previous_value: None,
                valid_from: INSTANCE_VALID_FROM,
                tx_index: 0,
            })
            .execute(conn)
            .await
            .expect("inserting the protocol state failed");
    }

    /// Inserts a version of the state attribute `attribute_name` of a component of the instance,
    /// with no previous value and transaction index 0. `valid_to` `None`: the current row. `Some`:
    /// a history row, after the creation of the history partition of that day.
    pub async fn insert_instance_state_version(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        component_id: i64,
        attribute_name: &str,
        value: Bytes,
        valid_from: NaiveDateTime,
        valid_to: Option<NaiveDateTime>,
    ) {
        let Some(valid_to) = valid_to else {
            diesel::insert_into(instance::schema::tycho::protocol_state::table)
                .values(instance::orm::NewProtocolState {
                    instance_id,
                    protocol_component_id: component_id,
                    attribute_name: attribute_name.to_string(),
                    attribute_value: value,
                    previous_value: None,
                    valid_from,
                    tx_index: 0,
                })
                .execute(conn)
                .await
                .expect("inserting the protocol state failed");
            return;
        };
        create_history_day(conn, "protocol_state_history", valid_to).await;
        diesel::insert_into(instance::schema::tycho::protocol_state_history::table)
            .values(instance::orm::NewProtocolStateHistory {
                instance_id,
                protocol_component_id: component_id,
                attribute_name: attribute_name.to_string(),
                attribute_value: value,
                previous_value: None,
                valid_from,
                valid_to,
                tx_index: 0,
            })
            .execute(conn)
            .await
            .expect("inserting the protocol state history failed");
    }

    /// Inserts a version of the balance of `token` in an account of the instance, with transaction
    /// index 0. `valid_to` `None`: the current row. `Some`: a history row, after the creation of
    /// the history partition of that day.
    pub async fn insert_instance_account_balance_version(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        account_id: i64,
        token: Bytes,
        balance: Bytes,
        valid_from: NaiveDateTime,
        valid_to: Option<NaiveDateTime>,
    ) {
        let Some(valid_to) = valid_to else {
            diesel::insert_into(instance::schema::tycho::account_balance::table)
                .values(instance::orm::NewAccountBalance {
                    instance_id,
                    account_id,
                    token,
                    balance,
                    valid_from,
                    tx_index: 0,
                })
                .execute(conn)
                .await
                .expect("inserting the account balance failed");
            return;
        };
        create_history_day(conn, "account_balance_history", valid_to).await;
        diesel::insert_into(instance::schema::tycho::account_balance_history::table)
            .values(instance::orm::AccountBalanceHistory {
                instance_id,
                account_id,
                token,
                balance,
                valid_from,
                valid_to,
                tx_index: 0,
                inserted_ts: valid_from,
                modified_ts: valid_from,
            })
            .execute(conn)
            .await
            .expect("inserting the account balance history failed");
    }

    /// Inserts a version of the code of an account of the instance, with code hash `0xc1`, code
    /// transaction `0xc2` and transaction index 0. `valid_to` `None`: the current row. `Some`: a
    /// history row, after the creation of the history partition of that day.
    pub async fn insert_instance_code_version(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        account_id: i64,
        code: Bytes,
        valid_from: NaiveDateTime,
        valid_to: Option<NaiveDateTime>,
    ) {
        let Some(valid_to) = valid_to else {
            diesel::insert_into(instance::schema::tycho::contract_code::table)
                .values(instance::orm::NewContractCode {
                    instance_id,
                    account_id,
                    code,
                    hash: Bytes::from("0xc1"),
                    modify_tx_hash: Bytes::from("0xc2"),
                    valid_from,
                    tx_index: 0,
                })
                .execute(conn)
                .await
                .expect("inserting the contract code failed");
            return;
        };
        create_history_day(conn, "contract_code_history", valid_to).await;
        diesel::insert_into(instance::schema::tycho::contract_code_history::table)
            .values(instance::orm::ContractCodeHistory {
                instance_id,
                account_id,
                code,
                hash: Bytes::from("0xc1"),
                modify_tx_hash: Bytes::from("0xc2"),
                valid_from,
                valid_to,
                tx_index: 0,
                inserted_ts: valid_from,
                modified_ts: valid_from,
            })
            .execute(conn)
            .await
            .expect("inserting the contract code history failed");
    }

    /// Inserts a version of a storage slot of an account of the instance, with no previous value
    /// and transaction index 0. `value` `None`: a deleted slot. `valid_to` `None`: the current
    /// row. `Some`: a history row, after the creation of the history partition of that day.
    pub async fn insert_instance_slot_version(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        account_id: i64,
        slot: Bytes,
        value: Option<Bytes>,
        valid_from: NaiveDateTime,
        valid_to: Option<NaiveDateTime>,
    ) {
        let Some(valid_to) = valid_to else {
            diesel::insert_into(instance::schema::tycho::contract_storage::table)
                .values(instance::orm::NewContractStorage {
                    instance_id,
                    account_id,
                    slot,
                    value,
                    previous_value: None,
                    valid_from,
                    tx_index: 0,
                })
                .execute(conn)
                .await
                .expect("inserting the contract slot failed");
            return;
        };
        create_history_day(conn, "contract_storage_history", valid_to).await;
        diesel::insert_into(instance::schema::tycho::contract_storage_history::table)
            .values(instance::orm::ContractStorageHistory {
                instance_id,
                account_id,
                slot,
                value,
                previous_value: None,
                valid_from,
                valid_to,
                tx_index: 0,
                inserted_ts: valid_from,
                modified_ts: valid_from,
            })
            .execute(conn)
            .await
            .expect("inserting the contract slot history failed");
    }

    /// Inserts the TVL of a component of the instance.
    pub async fn insert_instance_tvl(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        component_id: i64,
        tvl: f64,
    ) {
        diesel::insert_into(instance::schema::tycho::component_tvl::table)
            .values(instance::orm::NewComponentTvl {
                instance_id,
                protocol_component_id: component_id,
                tvl,
            })
            .execute(conn)
            .await
            .expect("inserting the component TVL failed");
    }

    // Insert a new Protocol Type
    pub async fn insert_protocol_type(
        conn: &mut AsyncPgConnection,
        name: &str,
        financial_type: Option<FinancialType>,
        attribute: Option<Value>,
        implementation_type: Option<ImplementationType>,
    ) -> i64 {
        let financial_type: orm::FinancialType = financial_type
            .unwrap_or(FinancialType::Swap)
            .into();
        let implementation_type: orm::ImplementationType = implementation_type
            .unwrap_or(ImplementationType::Custom)
            .into();
        let query = diesel::insert_into(schema::protocol_type::table).values((
            schema::protocol_type::name.eq(name),
            schema::protocol_type::financial_type.eq(financial_type),
            schema::protocol_type::attribute_schema.eq(attribute),
            schema::protocol_type::implementation.eq(implementation_type),
        ));
        query
            .returning(schema::protocol_type::id)
            .get_result(conn)
            .await
            .unwrap()
    }

    #[expect(clippy::too_many_arguments, reason = "one argument per column of the inserted row")]
    // Insert a new Protocol Component
    pub async fn insert_protocol_component(
        conn: &mut AsyncPgConnection,
        id: &str,
        chain_id: i64,
        system_id: i64,
        type_id: i64,
        tx_id: i64,
        token_ids: Option<Vec<i64>>,
        contract_code_ids: Option<Vec<i64>>,
    ) -> i64 {
        let ts: NaiveDateTime = schema::transaction::table
            .inner_join(schema::block::table)
            .filter(schema::transaction::id.eq(tx_id))
            .select(schema::block::ts)
            .first::<NaiveDateTime>(conn)
            .await
            .expect("setup tx id not found");

        let query = diesel::insert_into(schema::protocol_component::table).values((
            schema::protocol_component::external_id.eq(id),
            schema::protocol_component::chain_id.eq(chain_id),
            schema::protocol_component::protocol_type_id.eq(type_id),
            schema::protocol_component::protocol_system_id.eq(system_id),
            schema::protocol_component::creation_tx.eq(tx_id),
            schema::protocol_component::created_at.eq(ts),
        ));
        let component_id = query
            .returning(schema::protocol_component::id)
            .get_result(conn)
            .await
            .unwrap();

        if let Some(t_ids) = token_ids {
            diesel::insert_into(schema::protocol_component_holds_token::table)
                .values(
                    t_ids
                        .iter()
                        .enumerate()
                        .map(|(t_idx, t_id)| {
                            (
                                schema::protocol_component_holds_token::protocol_component_id
                                    .eq(component_id),
                                schema::protocol_component_holds_token::token_id.eq(t_id),
                                schema::protocol_component_holds_token::token_index
                                    .eq(i16::try_from(t_idx).unwrap()),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
                .execute(conn)
                .await
                .expect("protocol component holds token insert ok");
        }

        if let Some(cc_ids) = contract_code_ids {
            diesel::insert_into(schema::protocol_component_holds_contract::table)
                .values(
                    cc_ids
                        .iter()
                        .map(|cc_id| {
                            (
                                schema::protocol_component_holds_contract::protocol_component_id
                                    .eq(component_id),
                                schema::protocol_component_holds_contract::contract_code_id
                                    .eq(cc_id),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
                .execute(conn)
                .await
                .expect("protocol component holds contract code insert ok");
        }
        component_id
    }

    // Insert a new Protocol State
    pub async fn insert_protocol_state(
        conn: &mut AsyncPgConnection,
        component_id: i64,
        tx_id: i64,
        attribute_name: String,
        attribute_value: Bytes,
        previous_value: Option<Bytes>,
        valid_to_tx: Option<i64>,
    ) {
        let ts: NaiveDateTime = schema::transaction::table
            .inner_join(schema::block::table)
            .filter(schema::transaction::id.eq(tx_id))
            .select(schema::block::ts)
            .first::<NaiveDateTime>(conn)
            .await
            .expect("setup tx id not found");
        let valid_to_ts: Option<NaiveDateTime> = match &valid_to_tx {
            Some(tx) => Some(
                schema::transaction::table
                    .inner_join(schema::block::table)
                    .filter(schema::transaction::id.eq(tx))
                    .select(schema::block::ts)
                    .first::<NaiveDateTime>(conn)
                    .await
                    .expect("setup tx id not found"),
            ),
            None => None,
        };

        let query = diesel::insert_into(schema::protocol_state::table).values((
            schema::protocol_state::protocol_component_id.eq(component_id),
            schema::protocol_state::modify_tx.eq(tx_id),
            schema::protocol_state::modified_ts.eq(ts),
            schema::protocol_state::valid_from.eq(ts),
            schema::protocol_state::valid_to.eq(valid_to_ts.unwrap_or(MAX_TS)),
            schema::protocol_state::attribute_name.eq(attribute_name),
            schema::protocol_state::attribute_value.eq(attribute_value),
            schema::protocol_state::previous_value.eq(previous_value),
        ));
        query
            .execute(conn)
            .await
            .expect("protocol state insert ok");
    }

    /// Inserts a token with tax 10 and gas `[10]`, and returns its id.
    pub async fn insert_token(
        conn: &mut AsyncPgConnection,
        address: &str,
        symbol: &str,
        decimals: i32,
        quality: Option<i32>,
    ) -> i64 {
        diesel::insert_into(schema::token::table)
            .values((
                schema::token::address.eq(hex::decode(address).unwrap()),
                schema::token::symbol.eq(symbol),
                schema::token::decimals.eq(decimals),
                schema::token::tax.eq(10),
                schema::token::gas.eq(vec![10]),
                schema::token::quality.eq(quality.unwrap_or(0)),
            ))
            .returning(schema::token::id)
            .get_result(conn)
            .await
            .unwrap()
    }

    pub async fn get_token_by_symbol(conn: &mut AsyncPgConnection, symbol: String) -> orm::Token {
        schema::token::table
            .filter(schema::token::symbol.eq(symbol.clone()))
            .select(schema::token::all_columns)
            .first::<orm::Token>(conn)
            .await
            .unwrap()
    }

    pub async fn insert_token_prices(data: &[(i64, f64)], conn: &mut AsyncPgConnection) {
        diesel::insert_into(schema::token_price::table)
            .values(
                data.iter()
                    .map(|(tid, price)| {
                        (
                            schema::token_price::token_id.eq(tid),
                            schema::token_price::price.eq(price),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
            .execute(conn)
            .await
            .expect("Inserting token prices fixture failed");
    }

    pub async fn calculate_component_tvl(conn: &mut AsyncPgConnection) {
        sql_query(
            r#"
        INSERT INTO component_tvl (protocol_component_id, tvl)
        SELECT 
            bal.protocol_component_id as protocol_component_id,
            SUM(bal.balance_float * token_price.price / POWER(10.0, token.decimals)) as tvl
        FROM 
            component_balance AS bal 
        INNER JOIN 
            token_price ON bal.token_id = token_price.token_id 
        INNER JOIN
            token ON bal.token_id = token.id
        WHERE 
            bal.valid_to = '262142-12-31 23:59:59.999999'
        GROUP BY 
            bal.protocol_component_id
        ON CONFLICT (protocol_component_id) 
        DO UPDATE SET 
            tvl = EXCLUDED.tvl;
        "#,
        )
        .execute(conn)
        .await
        .expect("calculating fixture component tvl failed");
    }
}

#[cfg(test)]
mod tests_transaction_conflict {
    use super::is_transaction_conflict;

    #[test]
    fn test_is_transaction_conflict() {
        let cases = [
            ("deadlock detected", true),
            ("DieselError: deadlock detected", true),
            ("could not serialize access due to concurrent update", true),
            ("DieselError: could not serialize access due to concurrent update", true),
            ("could not serialize access due to read/write dependencies among transactions", true),
            ("duplicate key value violates unique constraint \"token_pkey\"", false),
            ("Failed to update tokens: connection reset", false),
        ];
        for (message, expected) in cases {
            assert_eq!(is_transaction_conflict(message), expected, "{message}");
        }
    }
}

#[cfg(test)]
mod test_serial_db_pool {
    use diesel::{sql_types::Text, QueryableByName};

    use super::*;

    #[derive(QueryableByName)]
    struct Setting {
        #[diesel(sql_type = Text)]
        value: String,
    }

    #[tokio::test]
    async fn test_pool_sessions_set_server_side_tcp_timeouts() {
        let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
        let pool = connect(&db_url).await.unwrap();
        let mut conn = pool.get().await.unwrap();

        let mut settings = Vec::new();
        for name in [
            "tcp_keepalives_idle",
            "tcp_keepalives_interval",
            "tcp_keepalives_count",
            "tcp_user_timeout",
        ] {
            let setting: Setting =
                diesel::sql_query(format!("SELECT current_setting('{name}') AS value"))
                    .get_result(&mut conn)
                    .await
                    .unwrap();
            settings.push(setting.value);
        }

        assert_eq!(settings, ["10", "5", "3", "30000"]);
    }
}

#[cfg(test)]
mod tests_migration_lock {
    use std::{sync::mpsc, thread, time::Duration};

    use diesel::{sql_query, sql_types::BigInt, Connection, PgConnection, RunQueryDsl};

    use super::{run_migrations, MIGRATION_LOCK_KEY};

    fn call_on_migration_lock(conn: &mut PgConnection, function: &str) {
        sql_query(format!("SELECT {function}($1)"))
            .bind::<BigInt, _>(MIGRATION_LOCK_KEY)
            .execute(conn)
            .unwrap_or_else(|e| panic!("{function} on the migration lock failed: {e}"));
    }

    #[test]
    fn test_serial_db_run_migrations_waits_for_migration_lock() {
        let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
        let mut holder = PgConnection::establish(&db_url).expect("holder should connect");
        call_on_migration_lock(&mut holder, "pg_advisory_lock");

        let (done_tx, done_rx) = mpsc::channel();
        let migrator = thread::spawn(move || {
            run_migrations(&db_url);
            done_tx.send(()).unwrap();
        });

        assert!(
            done_rx
                .recv_timeout(Duration::from_millis(500))
                .is_err(),
            "migrations must wait while another session holds the migration lock"
        );

        call_on_migration_lock(&mut holder, "pg_advisory_unlock");
        done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("migrations should finish once the lock is released");
        migrator.join().unwrap();
    }
}

#[cfg(test)]
mod tests_ensure_chain {
    use diesel::prelude::*;
    use diesel_async::{AsyncConnection, RunQueryDsl};
    use tycho_common::{models::Chain, Bytes};

    use super::{ensure_chain, ensure_token_with_price, schema};

    async fn setup_conn() -> diesel_async::AsyncPgConnection {
        let db_url = std::env::var("DATABASE_URL").unwrap();
        let mut conn = diesel_async::AsyncPgConnection::establish(&db_url)
            .await
            .unwrap();
        conn.begin_test_transaction()
            .await
            .unwrap();
        conn
    }

    #[tokio::test]
    async fn test_succeeds_on_empty_table() {
        let mut conn = setup_conn().await;
        ensure_chain(Chain::Ethereum, &mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn test_idempotent_same_chain() {
        let mut conn = setup_conn().await;
        ensure_chain(Chain::Ethereum, &mut conn)
            .await
            .unwrap();
        ensure_chain(Chain::Ethereum, &mut conn)
            .await
            .unwrap();
    }

    /// The id, decimals and price of the token stored with this address.
    async fn stored_token_with_price(
        conn: &mut diesel_async::AsyncPgConnection,
        address: &Bytes,
    ) -> Vec<(i64, i32, f64)> {
        schema::token::table
            .inner_join(schema::token_price::table)
            .filter(schema::token::address.eq(address.as_ref()))
            .select((schema::token::id, schema::token::decimals, schema::token_price::price))
            .load(conn)
            .await
            .unwrap()
    }

    async fn account_count(conn: &mut diesel_async::AsyncPgConnection) -> i64 {
        schema::account::table
            .count()
            .get_result(conn)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn test_ensure_token_with_price_stores_token_by_address() {
        let mut conn = setup_conn().await;
        let native = Chain::Ethereum.native_token();

        ensure_chain(Chain::Ethereum, &mut conn)
            .await
            .unwrap();

        let stored = stored_token_with_price(&mut conn, &native.address).await;
        assert_eq!(stored.len(), 1);
        assert_eq!((stored[0].1, stored[0].2), (18, 1e18));
        let quality: i32 = schema::token::table
            .filter(schema::token::address.eq(native.address.as_ref()))
            .select(schema::token::quality)
            .first(&mut conn)
            .await
            .unwrap();
        assert_eq!(quality, 100);
        assert_eq!(account_count(&mut conn).await, 0, "a token needs no account row");
    }

    #[tokio::test]
    async fn test_ensure_token_with_price_is_idempotent() {
        let mut conn = setup_conn().await;
        let native = Chain::Ethereum.native_token();

        ensure_token_with_price(&native, &mut conn).await;
        ensure_token_with_price(&native, &mut conn).await;

        assert_eq!(
            stored_token_with_price(&mut conn, &native.address)
                .await
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn test_arc_native_asset_bootstrap_is_idempotent_and_prices_both_representations() {
        let mut conn = setup_conn().await;
        ensure_chain(Chain::Arc, &mut conn)
            .await
            .unwrap();
        ensure_chain(Chain::Arc, &mut conn)
            .await
            .unwrap();

        let mut routable_address = vec![0u8; 20];
        routable_address[0] = 0x36;
        let native = stored_token_with_price(&mut conn, &Bytes::from(vec![0u8; 20])).await;
        let routable = stored_token_with_price(&mut conn, &Bytes::from(routable_address)).await;
        assert_eq!(
            native
                .iter()
                .map(|row| (row.1, row.2))
                .collect::<Vec<_>>(),
            vec![(18, 1e18)]
        );
        assert_eq!(
            routable
                .iter()
                .map(|row| (row.1, row.2))
                .collect::<Vec<_>>(),
            vec![(6, 1e6)]
        );
        assert_eq!(account_count(&mut conn).await, 0);
    }

    #[tokio::test]
    async fn test_rejects_different_chain() {
        let mut conn = setup_conn().await;
        ensure_chain(Chain::Ethereum, &mut conn)
            .await
            .unwrap();
        let result = ensure_chain(Chain::Base, &mut conn).await;
        assert!(result.is_err(), "expected error when inserting a different chain");
    }
}

#[cfg(test)]
mod tests_transaction_cleanup {
    use std::str::FromStr;

    use diesel::prelude::*;
    use diesel_async::{RunQueryDsl, SimpleAsyncConnection};
    use tycho_common::Bytes;

    use super::{db_fixtures, schema, testing::run_against_db};

    #[tokio::test]
    async fn test_cleanup_orphaned_transactions_serial_db() {
        run_against_db(|connection_pool| async move {
            let mut conn = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");
            let chain_id = db_fixtures::insert_chain(&mut conn, "ethereum").await;
            let block_ids = db_fixtures::insert_blocks(&mut conn, chain_id).await;
            let tx_ids = db_fixtures::insert_txns(
                &mut conn,
                &[
                    (
                        block_ids[0],
                        1,
                        "0xbb7e16d797a9e2fbc537e30f91ed3d9a656b25c8d720c28866fbb242b1b0824d",
                    ),
                    (
                        block_ids[0],
                        2,
                        "0x794f7df7a3fe973f1583fbb92536f9a8def3a89902439289315326c04068de54",
                    ),
                    (
                        block_ids[1],
                        1,
                        "0x3108322284d0a89a7accb288d1a94384d499504fe7e04441b0706c7628dee7b7",
                    ),
                    (
                        block_ids[1],
                        2,
                        "0x50449de1973d86f21bfafa7c72011854a7e33a226709dc3e2e4edcca34188388",
                    ),
                ],
            )
            .await;
            // tx0 is referenced via account.creation_tx, tx1 via contract_code.modify_tx;
            // tx2 and tx3 are orphans.
            let account_id = db_fixtures::insert_account(
                &mut conn,
                "6B175474E89094C44Da98b954EedeAC495271d0F",
                "cleanup_test_account",
                chain_id,
                Some(tx_ids[0]),
            )
            .await;
            db_fixtures::insert_contract_code(
                &mut conn,
                account_id,
                tx_ids[1],
                Bytes::from_str("C0C0").unwrap(),
            )
            .await;

            // The procedure commits internally, so it must run as a single autocommit
            // statement rather than inside a transaction. p_min_age is zeroed because the
            // fixtures were inserted just now, far inside the production horizon.
            conn.batch_execute(
                "CALL cleanup_orphaned_transactions(
                    p_batch_size => 1000,
                    p_time_budget => interval '1 minute',
                    p_min_age => interval '0 seconds'
                );",
            )
            .await
            .expect("cleanup procedure should run");

            let mut remaining: Vec<i64> = schema::transaction::table
                .select(schema::transaction::id)
                .load(&mut conn)
                .await
                .expect("querying remaining transactions failed");
            remaining.sort();
            let mut expected = vec![tx_ids[0], tx_ids[1]];
            expected.sort();
            assert_eq!(
                remaining, expected,
                "referenced transactions must survive, orphans must be deleted"
            );
        })
        .await;
    }
}

#[cfg(test)]
mod tests_partition_retention {
    use diesel::prelude::*;
    use diesel_async::{AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};

    use super::testing::run_against_db;

    #[derive(QueryableByName)]
    struct Presence {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        present: bool,
    }

    /// Whether the daily component_balance partition covering now() - 3 months exists.
    async fn expired_partition_exists(conn: &mut AsyncPgConnection) -> bool {
        diesel::sql_query(
            "SELECT to_regclass('public.component_balance_p' ||
                 to_char(now() - interval '3 months', 'YYYYMMDD')) IS NOT NULL AS present",
        )
        .get_result::<Presence>(conn)
        .await
        .expect("querying partition existence failed")
        .present
    }

    #[tokio::test]
    async fn test_drop_expired_partitions_serial_db() {
        run_against_db(|connection_pool| async move {
            let mut conn = connection_pool
                .get()
                .await
                .expect("Failed to get a connection from the pool");

            // Plant a partition well past the 1-month retention in partition_retention_config.
            conn.batch_execute(
                "SELECT partman.create_partition_time(
                     'public.component_balance',
                     ARRAY[now() - interval '3 months']);",
            )
            .await
            .expect("creating expired partition failed");
            assert!(expired_partition_exists(&mut conn).await, "planted partition must exist");

            // The procedure commits internally, so it must run as a single autocommit
            // statement rather than inside a transaction. p_retention is left at its default
            // to cover the resolution from partition_retention_config; p_max_attempts is 1 so
            // a real failure surfaces immediately instead of after 30s retry backoffs (there
            // is no concurrent lock holder to retry past here).
            conn.batch_execute("CALL drop_expired_partitions(p_max_attempts => 1);")
                .await
                .expect("drop procedure should run");
            assert!(
                !expired_partition_exists(&mut conn).await,
                "expired partition must be dropped"
            );

            // A run with nothing to drop must succeed as a no-op.
            conn.batch_execute("CALL drop_expired_partitions(p_max_attempts => 1);")
                .await
                .expect("no-work run should succeed");
        })
        .await;
    }
}

#[cfg(test)]
mod tests_rpc_pool {
    use diesel::{sql_query, sql_types::Text, QueryableByName};
    use diesel_async::RunQueryDsl;

    use super::{new_pool, new_rpc_pool};

    #[derive(QueryableByName)]
    struct PlanCacheMode {
        #[diesel(sql_type = Text)]
        plan_cache_mode: String,
    }

    async fn plan_cache_mode(pool: super::Pool<super::AsyncPgConnection>) -> String {
        let mut conn = pool.get().await.unwrap();
        sql_query("SHOW plan_cache_mode")
            .get_result::<PlanCacheMode>(&mut conn)
            .await
            .unwrap()
            .plan_cache_mode
    }

    #[tokio::test]
    async fn test_rpc_pool_forces_custom_plans() {
        let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for DB tests");
        let mode = plan_cache_mode(new_rpc_pool(&db_url).unwrap()).await;
        assert_eq!(mode, "force_custom_plan");
    }

    #[tokio::test]
    async fn test_default_pool_keeps_auto_plans() {
        let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for DB tests");
        let mode = plan_cache_mode(new_pool(&db_url).unwrap()).await;
        assert_eq!(mode, "auto");
    }
}
