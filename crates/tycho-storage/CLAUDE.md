# tycho-storage

PostgreSQL backend implementing the storage traits defined in `tycho-common`.

## Module Map

```
postgres/
├── mod.rs              — PostgresGateway (internal); shared enum caches; DB init helpers
├── pool.rs             — checkout helper (span, wait histogram) and `db_pool_*` status gauges
├── builder.rs          — GatewayBuilder: configures + constructs public gateways
├── cache.rs            — CachedGateway + DBCacheWriteExecutor: buffered write path
├── direct.rs           — DirectGateway: unbuffered read/write path (testing, auditing)
├── chain.rs            — block & transaction persistence
├── contract.rs         — account, code, storage slot, and native-balance persistence
├── protocol.rs         — protocol component, attribute, and token-balance persistence
├── component_pause.rs  — admin pause persistence (ComponentPauseGateway)
├── token_cache.rs      — in-memory token store answering get_tokens without SQL (opt-in)
├── component_index.rs  — in-memory id/TVL index counting and paging get_protocol_components
├── entry_point.rs      — entry point + tracing param/result persistence
├── extraction_state.rs — extractor checkpoint (cursor, block hash) persistence; committed block and cursor per extractor
├── leader_lock.rs      — LeaderLock: session advisory lock electing the single database writer
├── snapshot.rs         — one-transaction reads for the entity cache (StateSnapshotGateway). `state_snapshot` reads all live state; `catch_up_read` reads the account rows written since a commit watermark (`xmin`, narrowed through the `modify_tx` index by `transaction_floor`) and every live component of one system. Both return each extractor's cursor
├── versioning.rs       — VersionedRow / StoredVersionedRow + apply_versioning(); PartitionedVersionedRow + apply_partitioned_versioning()
├── writer_epoch.rs     — single-writer fencing: increment / verify the `writer_epoch` row
├── orm.rs              — Diesel Queryable/Insertable structs for every table
└── schema.rs           — auto-generated Diesel table! macros
```

## Architecture

All public DB operations go through one of two gateway structs:

- **`CachedGateway`** (normal path): sends `WriteOp` messages over an async channel to
  `DBCacheWriteExecutor`, which batches by block and flushes in a fixed order when the next
  block arrives. Most reads hit the DB directly; the exceptions are `get_tokens` (served from
  `token_cache` when enabled), `get_protocol_components` (counted and paged by `component_index`
  when enabled) and `get_delta` (small LRU). The executor runs a batch up to
  three times when Postgres reports a transaction conflict (deadlock or serialization
  failure); each attempt re-runs from scratch with a fresh snapshot. Admin pause writes
  (`pause_components`, `unpause_components`) skip the executor and run on their own connection,
  because they are not block data.
- **Write priority**: each transaction is `WritePriority::Head` (`start_transaction`) or
  `Backfill` (`start_backfill_transaction`). The caller picks it; the indexer uses `Backfill` while
  the extractor's newest received block is more than 10 minutes old. A `Head` start on an open
  `Backfill` transaction raises it to `Head`. The executor moves everything already sent into a
  `WriteQueue` and always runs the oldest head transaction before any backfill one, so a syncing
  extractor's large batches delay only itself. A head write waits at most for the one
  transaction already running. The `DBTransactionCommitted` debug event carries its `priority`.
- **Writer fencing**: to *fence* a writer is to make the database refuse all its writes from
  the moment a different process becomes the writer. A former leader can still run after it lost
  the lock (a long pause, a network failure), and the lock alone cannot stop it from writing.
  The writer calls `CachedGateway::increment_writer_epoch`, which increments the one-row
  `writer_epoch` table, and every executor transaction first reads that row `FOR SHARE`. When
  another process has incremented it since, the transaction fails with `StorageError::Fenced` and
  writes nothing. An increment that commits while a write waits on the row makes the write fail
  with a serialization error; the retry then sees the new epoch. Writes that bypass the executor
  (migrations, `ensure_*` at startup, `add_protocol_types`, `update_tokens`, admin pauses) are
  not fenced. Any process may write admin pauses, so a follower can serve the admin endpoints.
  An increment waits for every open write transaction (it logs a warning every 10s). So that a
  vanished writer cannot block it for long, every pool session sets server-side TCP timeouts
  (`SESSION_TCP_TIMEOUTS`): keepalives drop an idle session of a dead peer after about 25s, and
  `tcp_user_timeout` drops a session that waits for the peer to acknowledge sent data after 30s.
  Postgres then releases its lock. `tcp_user_timeout` needs Postgres 12 or later on a server that
  supports `TCP_USER_TIMEOUT` (Linux).
  The executor of `GatewayBuilder::build` rejects every write until the process increments the
  epoch. The epoch lives on `PostgresGateway` (`ClaimedEpoch`), so the executor and every
  `CachedGateway` clone share it.
- **Leader election**: `LeaderLock` holds a session advisory lock on a dedicated, non-pooled
  connection with the same server-side TCP timeouts, so Postgres frees the lock within about 30s
  after a leader's host disappears. The lock elects the writer. The epoch fences it.
- **Non-writer support**: `CachedGateway::get_committed_blocks` returns the number and timestamp
  of the block each extractor's `extraction_state` points to (the newest block committed for it),
  `cache_tokens` adds tokens to the token cache without writing them, and `cache_last_traded`
  moves their `last_traded` timestamps forward without writing balances.
- **`DirectGateway`** (testing / low-throughput): same trait surface, no buffering.

`GatewayBuilder::build` requires **exactly one** chain (`ensure_chain`) — an instance is
single-chain; it hard-fails otherwise.

Every gateway build runs the embedded migrations first, under a Postgres advisory lock
(`MIGRATION_LOCK_KEY`), so processes starting together against one database migrate one at a time.

Both delegate every actual SQL call to `PostgresGateway` (unexported). Domain logic lives in
`chain`, `contract`, `protocol`, `component_pause`, `entry_point`, `extraction_state`, and
`snapshot`—each adding methods to `PostgresGateway` via `impl` blocks in their own file.

The `component_pause` table keeps one row per admin pause. An unpause sets `unpaused_at` and keeps
the row as history. A partial unique index allows one open pause per chain and component id.
`component_id` is the component's external id, with no foreign key, so a pause can name a
component that is not indexed yet.

`versioning` is the only module without a DB table of its own; it provides the shared traits
and utilities consumed by `contract` and `protocol`. Two paths: `apply_versioning()` for plain
versioned tables, and `apply_partitioned_versioning()` for the partitioned ones — protocol state,
component balances, and contract storage.

`token_cache` holds an in-memory copy of the token tables so `get_tokens` never touches SQL.
Opt-in via `GatewayBuilder::enable_token_cache()` (the `index` and `rpc` commands enable it;
the token-analysis job does not). Kept fresh by write-through on token/balance writes plus a
periodic `modified_ts` delta poll for out-of-process writers. See the module docs for design.

`component_index` holds the id and TVL of every component, per protocol system, so
`get_protocol_components` requests with a protocol system and no ids skip the SQL `COUNT` and
`OFFSET` scan; Postgres only loads the components on the page, by primary key. Enabled via
`GatewayBuilder::set_component_index` (the `--component-index` flag / `COMPONENT_INDEX` env var of
the `index` and `rpc` commands, on by default). Kept fresh by a 1 s poll of new component ids and
of `component_tvl` rows with a newer `modified_ts` (`idx_component_tvl_modified_ts`), and a full
reload every hour. See the module docs for design and for the unexpected cases only the full
reload corrects.

Every gateway checkout and the DB writer checkout go through `pool::checkout`. It opens a
`db_pool_checkout` span and records the wait in `db_pool_checkout_duration_seconds{pool}`. The
`pool` label is `extraction`, `rpc` or `direct`. A 1 s sampler sets
`db_pool_connections{pool,state}`, `db_pool_waiting{pool}` and `db_pool_max_size{pool}`. Traced
entry point reads load rows with a connection (`load_traced_entry_point_rows`) and return the
connection before they decode the JSON (`decode_traced_entry_points`). Do not hold a connection
during a decode.

## Write Order

`DBCacheWriteExecutor` flushes ops in this fixed sequence to satisfy FK constraints:

1. `UpsertBlock` → `UpsertTx` → `InsertContract` → `UpdateContracts`
2. `InsertTokens` → `UpdateTokens` → `InsertAccountBalances`
3. `InsertProtocolComponents` → `InsertComponentBalances` → `UpsertProtocolState`
4. `InsertEntryPoints` → `InsertEntryPointTracingParams` → `UpsertTracedEntryPoints`
5. `SaveExtractionState`

## Temporal Model

Every mutable entity except `component_pause` carries `valid_from` / `valid_to` timestamps enabling time-travel
queries. `versioning::apply_versioning()` sets `valid_to` on the previous row when a new
version is inserted. Historical rows are never mutated.

History is bounded, though: pg_cron jobs prune it outside the Rust code. `drop_expired_partitions()`
drops expired partitions of `protocol_state`, `component_balance` and `contract_storage`, and
`cleanup_orphaned_transactions()` deletes transaction rows nothing references any more (tracked via
`transaction_cleanup_progress`). Both read the horizon from the `partition_retention_config` table
(default 1 month). See `scripts/prune_transaction_table.md`.
