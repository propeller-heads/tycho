# tycho-storage

PostgreSQL backend implementing the storage traits defined in `tycho-common`.

## Old gateway: off

The gateway on the old tables is off. The modules `chain`, `contract`, `protocol`,
`component_pause`, `token_cache`, `component_index`, `entry_point`, `extraction_state`,
`versioning` and `direct`, the `PostgresGateway` type, the entity-cache reads in `snapshot`, and
their tests are marked `#[cfg(old_gateway)]`. That cfg is never set, so this code is not compiled.
The cut-over deletes it.

`CachedGateway` keeps the buffered write path and sends every batch to
`execute_instance_write_op`. Two writes skip the batch and run at once on a connection of the
gateway's pool, with its `PostgresGatewayNew` (`GatewayBuilder::build` gives the write executor
the same one): `add_protocol_types` (extractor start) and `update_tokens` (token analysis job, one
database transaction per call). Neither needs an instance.
`CachedGateway` reads through the same `instance_gateway` (one `Arc` shared with the writer;
`build_gw` and `build_direct_gw` build their own).
Every connected read runs through the private `CachedGateway::read`. It checks out one connection
from the gateway's own pool (`extraction`, `rpc` or `direct`) and opens one read-only
`snapshot_transaction`. On the `extraction` pool, it first calls `force_custom_plans`, which sets
`plan_cache_mode = force_custom_plan` for that transaction. The `rpc` and `direct` pools set it on
each connection.

These reads use the instance tables: `get_protocol_components`, `get_component_tvls`,
`get_protocol_states`, `get_component_balances`, `get_contract`, `get_contracts`,
`get_account_balances` (no native balance), `get_tokens`, `get_token_prices`, `get_token_owners`,
`get_block` (the shared `public.block` table), `get_state` (the extraction state of the bound
instance; an unbound gateway returns `StorageError::Unexpected`), `get_protocol_systems` (the names
of the protocols with an active instance), `get_component_pauses` (the open pauses of the chain,
from the shared `public.component_pause` table; the pause writes stay off) and
`get_traced_entry_points_by_component` (the traced entry points of the active instance of the
protocol, paged by component).

These calls still fail with `StorageError::Unsupported` (`old_gateway_off`), and so does a batch
without an instance:

| Calls | Owner |
|---|---|
| `delete_contract`, `delete_protocol_components`, `pause_components`, `unpause_components`, `upsert_component_tvl` | write path (WS1) |
| `get_entry_points`, `get_entry_points_tracing_params`, `get_traced_entry_points` | DCI startup reads: a later read path PR (WS2, PR 9d) |
| `state_snapshot` | entity cache startup snapshot (WS3) |
| `get_delta`, `get_accounts_delta`, `get_protocol_states_delta`, `get_balance_deltas`, `get_tx` | none: no plan to port |

`GatewayBuilder::enable_token_cache` and `set_component_index` still set their flags, but nothing
reads them until the token cache and the component index are ported. The module map
and the Architecture section below still describe the old gateway.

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
├── extraction_state.rs — extractor checkpoint (cursor, block hash) persistence
├── snapshot.rs         — one-transaction read of all live contracts and components for the entity cache (StateSnapshotGateway)
├── versioning.rs       — VersionedRow / StoredVersionedRow + apply_versioning(); PartitionedVersionedRow + apply_partitioned_versioning()
├── orm.rs              — Diesel Queryable/Insertable structs for every table
├── schema.rs           — auto-generated Diesel table! macros
└── instance/           — per-instance `tycho` schema; read by `CachedGateway` through `PostgresGatewayNew`, one `snapshot_transaction` per read; written by gateways bound to an instance
    ├── mod.rs          — `InstanceId` newtype; joins with the shared `public` tables
    ├── active.rs       — the active instance of one protocol and of all protocols, looked up once per read from `protocol_system.active_instance_id`
    ├── create.rs       — `ensure_instance`: find or create an active instance by label, called through `CachedGateway::ensure_instance`; for initialized accounts until extractors create theirs
    ├── gateway.rs      — PostgresGatewayNew, inner gateway on the instance tables (renamed to PostgresGateway at cut-over)
    ├── origins.rs      — BatchOrigins: block number, timestamp and tx index of each change in a batch
    ├── cache/          — read caches of PostgresGatewayNew, one unit per active instance; nothing loads them before cut-over
    │   ├── token_store.rs — token list, address map and quality bitmaps; also used by `postgres/token_cache.rs`
    │   ├── token.rs    — token cache; trade times per instance unit
    │   ├── component_page.rs — ids, TVL and pages of one protocol's components; also used by `postgres/component_index.rs`
    │   └── component_index.rs — component index with one unit per instance
    ├── read/           — its read methods, one file per domain
    │   ├── block.rs    — blocks from the shared `public.block` table
    │   ├── component.rs — protocol components and their TVL from the active instance of each protocol
    │   ├── contract.rs — contracts, slots and account balances of a protocol's active instance at a version within the history retention and not before the base block of the instance
    │   ├── entry_point.rs — traced entry points of a protocol's active instance, paged by component
    │   ├── extraction_state.rs — cursor, block hash and attributes of one instance
    │   ├── pause.rs    — open component pauses of a chain, from the shared `public.component_pause` table
    │   ├── protocol_system.rs — names of the protocols with an active instance
    │   ├── state.rs    — protocol state and component balances of the active instance at a version within the history retention and not before the base block of the instance
    │   ├── token.rs    — tokens, prices and token owners; tokens by `token.address`, owners and the traded filter from the active instances
    │   └── version.rs  — `resolve_version`: which rows answer a version (`ReadAt`: current, or current and history); the one-row-per-key rule (`unique_by_key`, `unique_by_key_nested`)
    ├── write/          — its write methods, one file per domain
    │   ├── account_balance.rs — account balances (native and token): their key, history row and table writes for versioning
    │   ├── balance.rs  — component balances of a batch, and their key, history row and table writes for versioning
    │   ├── block.rs    — blocks, in the shared `public.block` table; the old gateway calls its SQL too
    │   ├── component.rs — components of a batch with their token and contract links (a re-sent component is skipped with its links; one with another creation tx is logged and counted); the component id of each external id, in one instance; the protocol type and protocol system checks; protocol types in the shared `public.protocol_type` table
    │   ├── contract.rs — accounts of a batch (the first creation wins), account deltas and token balances; the account id of each address, in one instance
    │   ├── contract_code.rs — contract code rows: their key, history row and table writes for versioning; the same hash adds no version
    │   ├── contract_storage.rs — contract storage rows: their key, history row and table writes for versioning
    │   ├── entry_point.rs — entry points, tracing params and traced results of a batch, with their component and account links; traced results merge with the stored one and keep their detection block inline; one external id with two entry points fails
    │   ├── extraction_state.rs — cursor and last block of each instance
    │   ├── state.rs    — state deltas of a batch, and protocol state rows: their key, history row and table writes for versioning
    │   ├── token.rs    — tokens in the shared `public.token` table, by address; the first writer of a token wins; token updates by address; the stored-token check of balance writes
    │   └── versioning.rs — VersionedRowNew (renamed to VersionedRow at cut-over) + write_versions(): latest version in the current table, replaced versions in history
    ├── orm.rs          — Diesel row and insert structs for every `tycho` table
    ├── schema.rs       — auto-generated (`[print_schema.instance]` in diesel.toml)
    └── tests.rs        — schema behaviour: leaves, FKs, partition routing, history days
```

## Instance schema (`tycho`)

The protocol-isolation schema lives next to the tables above until the data migration moves each
protocol into an instance. Every per-instance table is list-partitioned by `instance_id`, one leaf
per instance (`<table>_i<id>`), and every key starts with `instance_id`. History of the five
versioned entities is in `*_history` tables, partitioned by day on `valid_to` across all
instances. No table has a DEFAULT partition.

- Create an instance's leaves with `tycho.create_instance_leaves(id)` then
  `tycho.attach_instance_leaves(id)`; an import loads between the two. Foreign keys exist only
  between the leaves of one instance. Tests use `db_fixtures::insert_instance` on a connection from
  `testing::instance_test_connection()`, which runs instance tests one at a time.
- History days come from `tycho.premake_history_partitions()` (pg_cron, 00:15), not from
  pg_partman's `run_maintenance()`, which makes no day for a partition set without rows.
  `drop_expired_partitions()` drops expired days of both the old partitioned tables and the
  history tables.
- `public.protocol_system.active_instance_id` records which instance readers see.
  `public.token.address` is the key of a token (NOT NULL, UNIQUE; one chain per database), and
  instance tables refer to tokens by it. A token has no `account` row.
- `CachedGateway::for_instance(id)` makes a gateway whose batches the write executor runs through
  `execute_instance_write_op` on `PostgresGatewayNew`. No transactions are stored: versioned rows
  take their block timestamp and tx index from the batch (`instance::origins`), and `UpsertTx`
  writes nothing. It writes blocks, tokens, components, protocol state, component balances,
  accounts, contract code, storage, account balances, entry points, tracing params, traced
  results and `tycho.extraction_state`. Every write op is served; an op that fails fails the
  whole batch. At cut-over, the old gateway is deleted and `PostgresGatewayNew` is renamed.
- `PostgresGatewayNew::write_versions` versions the rows of an entity that implements
  `instance::write::versioning::VersionedRowNew` (protocol state, component balances, contract
  code, contract storage and account balances). The module doc of `write/versioning.rs` has the
  rules, repeats included. A change that does not start after the version it replaces fails the
  batch. The old versioning (`postgres/versioning.rs`) compares a change only with the stored
  row. It skips a change that is not after that row. It does not compare the changes of one key
  inside a batch, so it applies two changes with the same start.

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
- **`DirectGateway`** (testing / low-throughput): same trait surface, no buffering.

`GatewayBuilder::build` requires **exactly one** chain (`ensure_chain`) — an instance is
single-chain; it hard-fails otherwise.

Both delegate every actual SQL call to `PostgresGateway` (unexported). Domain logic lives in
`chain`, `contract`, `protocol`, `component_pause`, `entry_point`, `extraction_state`, and
`snapshot`—each adding methods to `PostgresGateway` via `impl` blocks in their own file.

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

The new token cache (`instance/cache/token.rs`) loads in one `snapshot_transaction` with bounded
reads and `force_custom_plans`: `active_protocols` and the token rows come from one snapshot.
`PostgresGatewayNew::with_token_cache` gives it to the gateway, and `get_tokens` then answers from
it. The write-through (`add_tokens`, `upsert_tokens`, `update_last_traded`) updates the cache. Only
`update_last_traded` takes the instance.
`refresh` polls `public.token` for out-of-process writers.

The new component index (`instance/cache/component_index.rs`) has one unit per active instance. It
loads in one `snapshot_transaction` with bounded reads and `force_custom_plans`. Each poll reads
only its units: one statement per unit for new components, and one tick runs in its own snapshot
with the same settings. A full reload also re-reads the active pointers.
`PostgresGatewayNew::with_component_index` gives the index to the gateway. For one protocol without
ids, `get_protocol_components` pages from the index when it has a unit for the instance of the
read. Otherwise it uses SQL.

Every gateway checkout and the DB writer checkout go through `pool::checkout`. It opens a
`db_pool_checkout` span and records the wait in `db_pool_checkout_duration_seconds{pool}`. The
`pool` label is `extraction`, `rpc` or `direct`. The `rpc` and `direct` pools serve requests and set
`plan_cache_mode = force_custom_plan` on each connection: a generic plan locks every
instance-table partition. The `extraction` pool keeps `auto`. A 1 s sampler sets
`db_pool_connections{pool,state}`, `db_pool_waiting{pool}` and `db_pool_max_size{pool}`. Traced
entry point reads load rows with a connection (`load_traced_entry_point_rows`) and return the
connection before they decode the JSON (`decode_traced_entry_points`). Do not hold a connection
during a decode.

## Write Order

`DBCacheWriteExecutor` flushes ops in this fixed sequence to satisfy FK constraints:

1. `UpsertBlock` → `UpsertTx` → `InsertContract` → `UpdateContracts`
2. `InsertTokens` → `InsertAccountBalances`
3. `InsertProtocolComponents` → `InsertComponentBalances` → `UpsertProtocolState`
4. `InsertEntryPoints` → `InsertEntryPointTracingParams` → `UpsertTracedEntryPoints`
5. `SaveExtractionState`

## Temporal Model

Every mutable entity carries `valid_from` / `valid_to` timestamps enabling time-travel
queries. `versioning::apply_versioning()` sets `valid_to` on the previous row when a new
version is inserted. Historical rows are never mutated.

History is bounded, though: pg_cron jobs prune it outside the Rust code. `drop_expired_partitions()`
drops expired partitions of `protocol_state`, `component_balance` and `contract_storage` (and of
the `tycho.*_history` tables), and
`cleanup_orphaned_transactions()` deletes transaction rows nothing references any more (tracked via
`transaction_cleanup_progress`). Both read the horizon from the `partition_retention_config` table
(default 1 month). See `scripts/prune_transaction_table.md`.
