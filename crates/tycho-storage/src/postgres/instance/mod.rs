//! # Per-instance schema
//!
//! Tables of the `tycho` Postgres schema, where each protocol's data lives in an instance: one copy
//! of one protocol's data, made by one extractor version. Current state is list-partitioned by
//! `instance_id`, one leaf per instance (`<table>_i<id>`); history is range-partitioned by day on
//! `valid_to` across all instances.
//!
//! Every key of a per-instance table starts with `instance_id`. Entity ids repeat across
//! instances, and so do external ids, so a query that leaves out `instance_id` returns other
//! instances' rows.
//!
//! An external id is unique across the active instances, and the reads without a protocol system
//! rely on this. It can repeat between an active and an inactive instance: two instances can hold
//! two versions of the same protocol. The database does not guarantee the rule: the extractor must
//! check each new pool, and activation must check each instance it activates.
//!
//! Instance leaves are created with the SQL functions `tycho.create_instance_leaves(id)` and
//! `tycho.attach_instance_leaves(id)` (see the migration `2026-11-09-000000_instance_schema`).
//! Tables in `public` (tokens, blocks, protocol types and names) stay shared; instance tables
//! refer to them by natural key, with no foreign key.
//!
//! `CachedGateway` reads these tables through [`gateway::PostgresGatewayNew`]. A `CachedGateway`
//! bound to an instance also writes its batches into them; an op that fails fails the whole
//! batch.
//!
//! - No transactions are stored. Versioned rows take their block timestamp and tx index from the
//!   batch ([`origins`]), and `UpsertTx` writes nothing.
//! - `public.token.address` is the key of a token (one chain per database), and instance tables
//!   refer to tokens by it. A token has no `account` row.
//! - History days come from `tycho.premake_history_partitions()` (pg_cron), not from pg_partman's
//!   `run_maintenance()`, which makes no day for a partition set without rows.
//!   `drop_expired_partitions()` drops the expired days of the history tables too.
//! - A change that does not start after the version it replaces fails the batch (see the module doc
//!   of `write/versioning.rs`). The old gateway's versioning skips such a change instead, and
//!   applies two changes of one key with the same start.
//! - An extractor runs the instance labelled with its spkg version. Every process checks it with
//!   [`plan_instance`] before it serves; only the database writer creates or activates it, with
//!   [`ensure_instance`] in a transaction fenced on the writer epoch.
//! - When another instance of the protocol is active, [`ensure_instance`] leaves it active and
//!   records the new one in `public.protocol_system.switching_to`. The writer catches the new
//!   instance up and then moves the pointer with [`activate_instance`]. The indexer still refuses
//!   to start such a switch.
//! - Tests make an instance with `db_fixtures::insert_instance` on a connection from
//!   `testing::instance_test_connection()`, which runs the instance tests one at a time.
//!
//! The gateway on the old tables is off (`#[cfg(old_gateway)]`, never set). The cut-over deletes
//! it and renames `PostgresGatewayNew` to `PostgresGateway`.

pub mod active;
pub mod cache;
mod create;
pub mod gateway;
pub mod origins;
pub mod orm;
pub mod read;
pub mod schema;
pub mod write;

use std::fmt;

#[cfg(test)]
pub use create::ACTIVATION_LOCK_KEY;
pub use create::{
    activate_instance, ensure_instance, plan_instance, EnsuredInstance, InstancePlan,
};
use diesel::{
    deserialize::{self, FromSql, FromSqlRow},
    expression::AsExpression,
    pg::{Pg, PgValue},
    serialize::{self, Output, ToSql},
    sql_types::Int4,
};

/// Id of a protocol instance (`tycho.protocol_instance.id`).
///
/// A distinct type so that an instance id can't be passed where another id is expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, AsExpression, FromSqlRow)]
#[diesel(sql_type = Int4)]
pub struct InstanceId(pub i32);

impl fmt::Display for InstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl ToSql<Int4, Pg> for InstanceId {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Pg>) -> serialize::Result {
        <i32 as ToSql<Int4, Pg>>::to_sql(&self.0, &mut out.reborrow())
    }
}

impl FromSql<Int4, Pg> for InstanceId {
    fn from_sql(bytes: PgValue<'_>) -> deserialize::Result<Self> {
        <i32 as FromSql<Int4, Pg>>::from_sql(bytes).map(Self)
    }
}

// Queries that join instance tables with the shared tables they refer to. Each pair needs its own
// invocation: a longer list would also pair the instance tables with each other, which the
// generated schema already does.
mod shared_tables {
    use super::schema::tycho::{
        account_balance, component_balance, component_tvl, extraction_state, protocol_component,
        protocol_component_holds_token, protocol_instance,
    };
    use crate::postgres::schema::{protocol_system, protocol_type, token};

    diesel::joinable!(protocol_instance -> protocol_system (protocol_system_id));

    diesel::allow_tables_to_appear_in_same_query!(protocol_instance, protocol_system);
    diesel::allow_tables_to_appear_in_same_query!(extraction_state, protocol_system);
    diesel::allow_tables_to_appear_in_same_query!(protocol_component, protocol_system);
    diesel::allow_tables_to_appear_in_same_query!(component_tvl, protocol_system);
    diesel::allow_tables_to_appear_in_same_query!(component_balance, protocol_system);
    diesel::allow_tables_to_appear_in_same_query!(protocol_component, protocol_type);
    diesel::allow_tables_to_appear_in_same_query!(protocol_component_holds_token, token);
    diesel::allow_tables_to_appear_in_same_query!(component_balance, token);
    diesel::allow_tables_to_appear_in_same_query!(account_balance, token);
}

#[cfg(test)]
mod tests;
