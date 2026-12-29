use std::collections::{HashMap, HashSet};

use diesel::{
    pg::Pg,
    prelude::*,
    sql_types::{BigInt, Nullable, Text},
};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use tracing::{instrument, warn};
use tycho_common::{
    models::{
        blockchain::{
            self, EntryPointWithTracingParams, RPCTracerParams, TracedEntryPoints, TracingParams,
            TracingResult,
        },
        ComponentId, EntryPointId, PaginationParams,
    },
    storage::{EntryPointFilter, StorageError, WithTotal},
};

use crate::postgres::{
    instance::{
        active::active_instance,
        gateway::PostgresGatewayNew,
        orm::{EntryPoint, EntryPointTracingType},
        schema::tycho::{
            entry_point, entry_point_tracing_params, entry_point_tracing_result,
            protocol_component, protocol_component_has_entry_point_tracing_params,
            protocol_component_uses_entry_point, protocol_instance,
        },
        InstanceId,
    },
    storage_error_from_diesel,
};

/// A component id, an entry point, its tracing type, its tracing params JSON and its tracing
/// result JSON.
pub type TracedEntryPointRow =
    (String, EntryPoint, EntryPointTracingType, Option<String>, Option<String>);

/// Traced entry point rows as loaded from the database, with unparsed JSON.
pub struct TracedEntryPointRows {
    pub total: Option<i64>,
    pub rows: Vec<TracedEntryPointRow>,
}

/// A component id, an entry point, its tracing type and its tracing params JSON.
pub type EntryPointTracingParamsRow = (String, EntryPoint, EntryPointTracingType, Option<String>);

/// Entry point tracing params rows as loaded from the database, with unparsed JSON.
pub struct EntryPointTracingParamsRows {
    pub total: Option<i64>,
    pub rows: Vec<EntryPointTracingParamsRow>,
}

/// An entry point id, the tracing type and tracing params JSON of a result, and the result JSON.
pub type TracingResultRow = (String, EntryPointTracingType, Option<String>, String);

impl PostgresGatewayNew {
    /// Loads the traced entry point rows of the components of the active instance of
    /// `filter.protocol_system`.
    ///
    /// Each row holds a component, an entry point with tracing params linked to the component,
    /// and the tracing result of those params if one exists. The JSON columns are loaded as text:
    /// use [`decode_traced_entry_points`] to parse them, after the connection is back in the
    /// pool.
    ///
    /// - `filter.component_ids`: only these components. The total ignores it.
    /// - `pagination_params`: the page of components to load, ordered by component id. Without it,
    ///   the total is `None`.
    ///
    /// `NotFound` for an unknown protocol system. A protocol system without an active instance has
    /// no rows; the total of a page is then `Some(0)`.
    ///
    /// The pagination applies to components, not to entry points, so a component is never split
    /// between two pages.
    #[instrument(skip_all)]
    pub(crate) async fn load_traced_entry_point_rows(
        &self,
        filter: EntryPointFilter,
        pagination_params: Option<&PaginationParams>,
        conn: &mut AsyncPgConnection,
    ) -> Result<TracedEntryPointRows, StorageError> {
        use entry_point as ep;
        use entry_point_tracing_params as eptp;
        use entry_point_tracing_result as eptr;
        use protocol_component as pc;
        use protocol_component_has_entry_point_tracing_params as pcheptp;

        self.get_protocol_system_id(&filter.protocol_system)?;
        let Some(instance) = active_instance(&filter.protocol_system, conn).await? else {
            return Ok(TracedEntryPointRows {
                total: pagination_params.map(|_| 0),
                rows: Vec::new(),
            });
        };
        let load_error = |err| {
            storage_error_from_diesel(
                err,
                "TracedEntryPoint",
                "None",
                Some(format!("protocol: {:?}", filter.protocol_system)),
            )
        };

        let (component_query, total) =
            component_page(instance, filter.component_ids.as_deref(), pagination_params, conn)
                .await
                .map_err(load_error)?;

        // Start from the component -> params link table, so that only the params of the requested
        // components are loaded. Entry points can be shared by many components (e.g. one hook
        // used by thousands of pools), so loading results by entry point would load the results
        // of all those components too.
        let rows = pcheptp::table
            .inner_join(
                pc::table.on(pcheptp::instance_id
                    .eq(pc::instance_id)
                    .and(pcheptp::protocol_component_id.eq(pc::id))),
            )
            .inner_join(
                eptp::table.on(pcheptp::instance_id
                    .eq(eptp::instance_id)
                    .and(pcheptp::entry_point_tracing_params_id.eq(eptp::id))),
            )
            .inner_join(
                ep::table.on(eptp::instance_id
                    .eq(ep::instance_id)
                    .and(eptp::entry_point_id.eq(ep::id))),
            )
            .left_join(
                eptr::table.on(eptr::instance_id
                    .eq(eptp::instance_id)
                    .and(eptr::entry_point_tracing_params_id.eq(eptp::id))),
            )
            .filter(pcheptp::instance_id.eq(instance))
            .filter(pc::id.eq_any(component_query))
            .select((
                pc::external_id,
                EntryPoint::as_select(),
                eptp::tracing_type,
                eptp::data.cast::<Nullable<Text>>(),
                eptr::detection_data
                    .nullable()
                    .cast::<Nullable<Text>>(),
            ))
            .load::<TracedEntryPointRow>(conn)
            .await
            .map_err(load_error)?;

        Ok(TracedEntryPointRows { total, rows })
    }

    /// Loads the entry points of the components of `instance`, by component.
    ///
    /// - `filter.protocol_system`: the protocol system of `instance`.
    /// - `filter.component_ids`: only these components. The total ignores it.
    /// - `pagination_params`: the page of components to load, ordered by component id. Without it,
    ///   the total is `None`.
    ///
    /// `NotFound` for an unknown protocol system or instance, `Unexpected` when `instance` is not
    /// an instance of `filter.protocol_system`.
    #[instrument(skip_all, fields(%instance))]
    pub(crate) async fn get_entry_points(
        &self,
        instance: InstanceId,
        filter: EntryPointFilter,
        pagination_params: Option<&PaginationParams>,
        conn: &mut AsyncPgConnection,
    ) -> Result<WithTotal<HashMap<ComponentId, HashSet<blockchain::EntryPoint>>>, StorageError>
    {
        use entry_point as ep;
        use protocol_component as pc;
        use protocol_component_uses_entry_point as pcuep;

        self.check_instance_protocol(instance, &filter.protocol_system, conn)
            .await?;
        let load_error = |err| {
            storage_error_from_diesel(
                err,
                "EntryPoint",
                "None",
                Some(format!("protocol: {:?}", filter.protocol_system)),
            )
        };
        let (component_query, total) =
            component_page(instance, filter.component_ids.as_deref(), pagination_params, conn)
                .await
                .map_err(load_error)?;

        let rows = pcuep::table
            .inner_join(
                pc::table.on(pcuep::instance_id
                    .eq(pc::instance_id)
                    .and(pcuep::protocol_component_id.eq(pc::id))),
            )
            .inner_join(
                ep::table.on(pcuep::instance_id
                    .eq(ep::instance_id)
                    .and(pcuep::entry_point_id.eq(ep::id))),
            )
            .filter(pcuep::instance_id.eq(instance))
            .filter(pc::id.eq_any(component_query))
            .select((pc::external_id, EntryPoint::as_select()))
            .load::<(String, EntryPoint)>(conn)
            .await
            .map_err(load_error)?;

        let mut entry_points: HashMap<ComponentId, HashSet<blockchain::EntryPoint>> =
            HashMap::new();
        for (component_id, entry_point) in rows {
            entry_points
                .entry(component_id)
                .or_default()
                .insert(entry_point.into());
        }
        Ok(WithTotal { entity: entry_points, total })
    }

    /// Loads the entry points with their tracing params of the components of `instance`.
    ///
    /// Each row holds a component and an entry point with tracing params linked to the component.
    /// The params JSON is loaded as text: use [`decode_entry_point_tracing_params`] to parse it,
    /// after the connection is back in the pool.
    ///
    /// - `filter.protocol_system`: the protocol system of `instance`.
    /// - `filter.component_ids`: only these components. The total ignores it.
    /// - `pagination_params`: the page of components to load, ordered by component id. Without it,
    ///   the total is `None`.
    ///
    /// `NotFound` for an unknown protocol system or instance, `Unexpected` when `instance` is not
    /// an instance of `filter.protocol_system`.
    #[instrument(skip_all, fields(%instance))]
    pub(crate) async fn load_entry_point_tracing_params_rows(
        &self,
        instance: InstanceId,
        filter: EntryPointFilter,
        pagination_params: Option<&PaginationParams>,
        conn: &mut AsyncPgConnection,
    ) -> Result<EntryPointTracingParamsRows, StorageError> {
        use entry_point as ep;
        use entry_point_tracing_params as eptp;
        use protocol_component as pc;
        use protocol_component_has_entry_point_tracing_params as pcheptp;

        self.check_instance_protocol(instance, &filter.protocol_system, conn)
            .await?;
        let load_error = |err| {
            storage_error_from_diesel(
                err,
                "EntryPointWithTracingParams",
                "None",
                Some(format!("protocol: {:?}", filter.protocol_system)),
            )
        };
        let (component_query, total) =
            component_page(instance, filter.component_ids.as_deref(), pagination_params, conn)
                .await
                .map_err(load_error)?;

        // Start from the component -> params link table: the DCI needs the params each component
        // generated, not every params of an entry point that many components share.
        let rows = pcheptp::table
            .inner_join(
                pc::table.on(pcheptp::instance_id
                    .eq(pc::instance_id)
                    .and(pcheptp::protocol_component_id.eq(pc::id))),
            )
            .inner_join(
                eptp::table.on(pcheptp::instance_id
                    .eq(eptp::instance_id)
                    .and(pcheptp::entry_point_tracing_params_id.eq(eptp::id))),
            )
            .inner_join(
                ep::table.on(eptp::instance_id
                    .eq(ep::instance_id)
                    .and(eptp::entry_point_id.eq(ep::id))),
            )
            .filter(pcheptp::instance_id.eq(instance))
            .filter(pc::id.eq_any(component_query))
            .select((
                pc::external_id,
                EntryPoint::as_select(),
                eptp::tracing_type,
                eptp::data.cast::<Nullable<Text>>(),
            ))
            .load::<EntryPointTracingParamsRow>(conn)
            .await
            .map_err(load_error)?;

        Ok(EntryPointTracingParamsRows { total, rows })
    }

    /// Loads the tracing results of `entry_points` stored in `instance`, one row per traced
    /// params. Params without a result have no row.
    ///
    /// The JSON columns are loaded as text: use [`decode_tracing_results`] to parse them, after
    /// the connection is back in the pool.
    #[instrument(skip_all, fields(%instance))]
    pub(crate) async fn load_tracing_result_rows(
        &self,
        instance: InstanceId,
        entry_points: &HashSet<EntryPointId>,
        conn: &mut AsyncPgConnection,
    ) -> Result<Vec<TracingResultRow>, StorageError> {
        use entry_point as ep;
        use entry_point_tracing_params as eptp;
        use entry_point_tracing_result as eptr;

        let rows = eptr::table
            .inner_join(
                eptp::table.on(eptr::instance_id
                    .eq(eptp::instance_id)
                    .and(eptr::entry_point_tracing_params_id.eq(eptp::id))),
            )
            .inner_join(
                ep::table.on(eptp::instance_id
                    .eq(ep::instance_id)
                    .and(eptp::entry_point_id.eq(ep::id))),
            )
            .filter(eptr::instance_id.eq(instance))
            .filter(ep::external_id.eq_any(entry_points.iter().collect::<Vec<_>>()))
            .select((
                ep::external_id,
                eptp::tracing_type,
                eptp::data.cast::<Nullable<Text>>(),
                eptr::detection_data.cast::<Text>(),
            ))
            .load::<TracingResultRow>(conn)
            .await
            .map_err(|err| storage_error_from_diesel(err, "TracingResult", "None", None))?;
        Ok(rows)
    }

    /// Checks that `instance` is an instance of `protocol_system`.
    ///
    /// `NotFound` for an unknown protocol system or instance, `Unexpected` when `instance` belongs
    /// to another protocol system.
    async fn check_instance_protocol(
        &self,
        instance: InstanceId,
        protocol_system: &str,
        conn: &mut AsyncPgConnection,
    ) -> Result<(), StorageError> {
        let protocol_system_id = self.get_protocol_system_id(protocol_system)?;
        let instance_protocol_system_id = protocol_instance::table
            .find(instance)
            .select(protocol_instance::protocol_system_id)
            .get_result::<i64>(conn)
            .await
            .map_err(|err| {
                storage_error_from_diesel(err, "ProtocolInstance", &instance.to_string(), None)
            })?;
        if instance_protocol_system_id != protocol_system_id {
            return Err(StorageError::Unexpected(format!(
                "instance {instance} is not an instance of protocol system {protocol_system}"
            )));
        }
        Ok(())
    }
}

/// The components of `instance` that an entry point read loads, as a subquery of their ids, and
/// the total number of components of `instance` when paged.
///
/// - `component_ids`: only these components. The total ignores it.
/// - `pagination_params`: the page of components to load, ordered by component id. Without it, the
///   total is `None`.
async fn component_page<'a>(
    instance: InstanceId,
    component_ids: Option<&'a [String]>,
    pagination_params: Option<&PaginationParams>,
    conn: &mut AsyncPgConnection,
) -> Result<(protocol_component::BoxedQuery<'a, Pg, BigInt>, Option<i64>), diesel::result::Error> {
    use protocol_component as pc;

    let mut component_query = pc::table
        .filter(pc::instance_id.eq(instance))
        .select(pc::id)
        .into_boxed();

    if let Some(component_ids) = component_ids {
        component_query = component_query.filter(pc::external_id.eq_any(component_ids));
    }

    let Some(pagination_params) = pagination_params else {
        return Ok((component_query, None));
    };
    component_query = component_query
        .order_by(pc::id)
        .limit(pagination_params.page_size)
        .offset(pagination_params.offset());
    let total = pc::table
        .filter(pc::instance_id.eq(instance))
        .count()
        .get_result::<i64>(conn)
        .await?;
    Ok((component_query, Some(total)))
}

/// Decodes the tracing params of `entry_point` from their type and JSON text.
///
/// `DecodeError` when the JSON is missing or malformed.
fn decode_tracing_params(
    tracing_type: EntryPointTracingType,
    data: Option<String>,
    entry_point: &str,
) -> Result<TracingParams, StorageError> {
    let Some(data) = data else {
        return Err(StorageError::DecodeError(format!(
            "missing tracing params data for entry point {entry_point}"
        )));
    };
    match tracing_type {
        EntryPointTracingType::RpcTracer => serde_json::from_str::<RPCTracerParams>(&data)
            .map(TracingParams::RPCTracer)
            .map_err(|e| {
                StorageError::DecodeError(format!(
                    "Failed to deserialize tracing params for entry point {entry_point}: {e}"
                ))
            }),
    }
}

/// Decodes entry point tracing params rows into the entry points with tracing params of each
/// component.
///
/// Missing or malformed params return `StorageError::DecodeError`.
#[instrument(skip_all)]
pub fn decode_entry_point_tracing_params(
    rows: EntryPointTracingParamsRows,
) -> Result<WithTotal<HashMap<ComponentId, HashSet<EntryPointWithTracingParams>>>, StorageError> {
    let mut entry_points: HashMap<ComponentId, HashSet<EntryPointWithTracingParams>> =
        HashMap::new();
    for (component_id, entry_point, tracing_type, params) in rows.rows {
        let params = decode_tracing_params(tracing_type, params, &entry_point.external_id)?;
        entry_points
            .entry(component_id)
            .or_default()
            .insert(EntryPointWithTracingParams::new(entry_point.into(), params));
    }
    Ok(WithTotal { entity: entry_points, total: rows.total })
}

/// Decodes tracing result rows into the results of each entry point, by tracing params.
///
/// Missing or malformed params, and malformed results, return `StorageError::DecodeError`.
#[instrument(skip_all)]
pub fn decode_tracing_results(
    rows: Vec<TracingResultRow>,
) -> Result<HashMap<EntryPointId, HashMap<TracingParams, TracingResult>>, StorageError> {
    let mut results: HashMap<EntryPointId, HashMap<TracingParams, TracingResult>> = HashMap::new();
    for (entry_point, tracing_type, params, result) in rows {
        let params = decode_tracing_params(tracing_type, params, &entry_point)?;
        let result = serde_json::from_str::<TracingResult>(&result).map_err(|e| {
            StorageError::DecodeError(format!(
                "Failed to deserialize TracingResult for entry point {entry_point}: {e}"
            ))
        })?;
        results
            .entry(entry_point)
            .or_default()
            .insert(params, result);
    }
    Ok(results)
}

/// Decode traced entry point rows into the traced entry points of each component.
///
/// Each component maps to the entry points with the tracing params linked to it, and their
/// tracing results. Params without a tracing result are skipped, so a component with only
/// untraced params maps to an empty list. Missing or malformed params, and malformed results,
/// return `StorageError::DecodeError`.
#[instrument(skip_all)]
pub fn decode_traced_entry_points(
    rows: TracedEntryPointRows,
) -> Result<WithTotal<TracedEntryPoints>, StorageError> {
    let mut traced_entry_points: TracedEntryPoints = HashMap::new();
    for (pc_ext_id, ep, tracing_type, params, detection_data) in rows.rows {
        let component_traces = traced_entry_points
            .entry(pc_ext_id)
            .or_default();
        let params = decode_tracing_params(tracing_type, params, &ep.external_id)?;
        let entry_point_with_params = EntryPointWithTracingParams::new(ep.into(), params);
        let Some(detection_data) = detection_data else {
            warn!(
                entry_point_id = %entry_point_with_params.entry_point.external_id,
                tracing_param = %entry_point_with_params.params,
                "No tracing results found for entry point with params."
            );
            continue;
        };
        let tracing_result =
            serde_json::from_str::<TracingResult>(&detection_data).map_err(|e| {
                StorageError::DecodeError(format!(
                    "Failed to deserialize TracingResult for entry point {}: {e}",
                    entry_point_with_params
                        .entry_point
                        .external_id
                ))
            })?;
        component_traces.push((entry_point_with_params, tracing_result));
    }

    Ok(WithTotal { entity: traced_entry_points, total: rows.total })
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        str::FromStr,
    };

    use chrono::NaiveDateTime;
    use tycho_common::{
        keccak256,
        models::{
            blockchain::{AddressStorageLocation, EntryPoint as ModelEntryPoint},
            StoreKey,
        },
        Bytes,
    };

    use super::*;
    use crate::postgres::{
        db_fixtures,
        instance::{
            orm::{ProtocolComponentHasEntryPointTracingParams, ProtocolComponentUsesEntryPoint},
            InstanceId,
        },
        testing::instance_test_connection,
    };

    const EXTERNAL_ID: &str = "0xEdf63cce4bA70cbE74064b7687882E71ebB0e988:getRate()";

    fn params_json() -> String {
        let params = RPCTracerParams::new(None, Bytes::from(&keccak256("getRate()")[0..4]));
        serde_json::to_string(&params).unwrap()
    }

    fn result_json() -> String {
        let token = Bytes::from_str("0x6B175474E89094C44Da98b954EedeAC495271d0F").unwrap();
        let slot =
            Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000000001")
                .unwrap();
        let result = TracingResult::new(
            vec![(token.clone(), AddressStorageLocation::new(StoreKey::from(slot.clone()), 12))]
                .into_iter()
                .collect(),
            HashMap::from([(token, HashSet::from([slot]))]),
        );
        serde_json::to_string(&result).unwrap()
    }

    fn row(component: &str, params: Option<String>, result: Option<String>) -> TracedEntryPointRow {
        (
            component.to_string(),
            EntryPoint {
                instance_id: InstanceId(1),
                id: 1,
                external_id: EXTERNAL_ID.to_string(),
                target: Bytes::from_str("0xEdf63cce4bA70cbE74064b7687882E71ebB0e988").unwrap(),
                signature: "getRate()".to_string(),
                inserted_ts: NaiveDateTime::default(),
                modified_ts: NaiveDateTime::default(),
            },
            EntryPointTracingType::RpcTracer,
            params,
            result,
        )
    }

    #[test]
    fn decode_keeps_component_with_only_untraced_params() {
        let rows = TracedEntryPointRows {
            total: Some(1),
            rows: vec![row("pc_2", Some(params_json()), None)],
        };
        let decoded = decode_traced_entry_points(rows).unwrap();
        assert_eq!(decoded.total, Some(1));
        assert_eq!(decoded.entity, HashMap::from([("pc_2".to_string(), vec![])]));
    }

    #[test]
    fn decode_rejects_params_without_data() {
        let rows = TracedEntryPointRows {
            total: None,
            rows: vec![row("pc_0", None, Some(result_json()))],
        };
        let err = decode_traced_entry_points(rows).unwrap_err();
        let StorageError::DecodeError(msg) = &err else { panic!("{err:?}") };
        assert!(msg.contains(EXTERNAL_ID), "{msg}");
    }

    #[test]
    fn decode_rejects_malformed_params() {
        let rows = TracedEntryPointRows {
            total: None,
            rows: vec![row("pc_0", Some("{".into()), Some(result_json()))],
        };
        let err = decode_traced_entry_points(rows).unwrap_err();
        let StorageError::DecodeError(msg) = &err else { panic!("{err:?}") };
        assert!(msg.contains(EXTERNAL_ID), "{msg}");
    }

    #[test]
    fn decode_rejects_malformed_result() {
        let rows = TracedEntryPointRows {
            total: None,
            rows: vec![row("pc_0", Some(params_json()), Some("[".into()))],
        };
        let err = decode_traced_entry_points(rows).unwrap_err();
        let StorageError::DecodeError(msg) = &err else { panic!("{err:?}") };
        assert!(msg.contains(EXTERNAL_ID), "{msg}");
    }

    const SYSTEM: &str = "test_protocol";
    /// A protocol system with an instance but no active one.
    const IDLE: &str = "idle_protocol";

    fn entry_point(version: u8) -> ModelEntryPoint {
        match version {
            0 => ModelEntryPoint::new(
                EXTERNAL_ID.to_string(),
                Bytes::from_str("0xEdf63cce4bA70cbE74064b7687882E71ebB0e988").unwrap(),
                "getRate()".to_string(),
            ),
            _ => ModelEntryPoint::new(
                "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2:totalSupply()".to_string(),
                Bytes::from_str("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").unwrap(),
                "totalSupply()".to_string(),
            ),
        }
    }

    fn tracing_params(version: u8) -> TracingParams {
        let signature = if version == 0 { "getRate()" } else { "totalSupply()" };
        TracingParams::RPCTracer(RPCTracerParams::new(
            None,
            Bytes::from(&keccak256(signature)[0..4]),
        ))
    }

    /// A result that reads `slot` of the DAI token.
    fn tracing_result(slot: u8) -> TracingResult {
        let token = Bytes::from_str("0x6B175474E89094C44Da98b954EedeAC495271d0F").unwrap();
        let slot = Bytes::from(vec![slot; 32]);
        TracingResult::new(HashSet::new(), HashMap::from([(token, HashSet::from([slot]))]))
    }

    /// Inserts a component with an explicit id, as an import does.
    async fn insert_component(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        id: i64,
        external_id: &str,
    ) {
        use crate::postgres::instance::schema::tycho::protocol_component;

        diesel::insert_into(protocol_component::table)
            .values((
                protocol_component::instance_id.eq(instance_id),
                protocol_component::id.eq(id),
                protocol_component::external_id.eq(external_id),
                protocol_component::protocol_type.eq("pool"),
                protocol_component::created_at.eq(NaiveDateTime::default()),
                protocol_component::creation_block.eq(1),
                protocol_component::creation_tx_hash.eq(Bytes::from("0x01")),
            ))
            .execute(conn)
            .await
            .unwrap();
    }

    /// Inserts an entry point of the instance with an explicit id.
    async fn insert_entry_point(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        id: i64,
        entry_point: &ModelEntryPoint,
    ) {
        use crate::postgres::instance::schema::tycho::entry_point as table;

        diesel::insert_into(table::table)
            .values((
                table::instance_id.eq(instance_id),
                table::id.eq(id),
                table::external_id.eq(&entry_point.external_id),
                table::target.eq(&entry_point.target),
                table::signature.eq(&entry_point.signature),
            ))
            .execute(conn)
            .await
            .unwrap();
    }

    /// Inserts tracing params of the entry point, links them and the entry point to the
    /// components and stores the result if there is one. The params and their result take the
    /// same explicit id.
    async fn insert_params(
        conn: &mut AsyncPgConnection,
        instance_id: InstanceId,
        id: i64,
        entry_point_id: i64,
        params: &TracingParams,
        components: &[i64],
        result: Option<&TracingResult>,
    ) {
        use crate::postgres::instance::schema::tycho::{
            entry_point_tracing_params as params_table, entry_point_tracing_result as result_table,
            protocol_component_has_entry_point_tracing_params, protocol_component_uses_entry_point,
        };

        let TracingParams::RPCTracer(rpc_params) = params;
        diesel::insert_into(params_table::table)
            .values((
                params_table::instance_id.eq(instance_id),
                params_table::id.eq(id),
                params_table::entry_point_id.eq(entry_point_id),
                params_table::tracing_type.eq(EntryPointTracingType::RpcTracer),
                params_table::data.eq(Some(serde_json::to_value(rpc_params).unwrap())),
            ))
            .execute(conn)
            .await
            .unwrap();
        diesel::insert_into(protocol_component_has_entry_point_tracing_params::table)
            .values(
                components
                    .iter()
                    .map(|&component_id| ProtocolComponentHasEntryPointTracingParams {
                        instance_id,
                        protocol_component_id: component_id,
                        entry_point_tracing_params_id: id,
                    })
                    .collect::<Vec<_>>(),
            )
            .execute(conn)
            .await
            .unwrap();
        diesel::insert_into(protocol_component_uses_entry_point::table)
            .values(
                components
                    .iter()
                    .map(|&component_id| ProtocolComponentUsesEntryPoint {
                        instance_id,
                        protocol_component_id: component_id,
                        entry_point_id,
                    })
                    .collect::<Vec<_>>(),
            )
            .execute(conn)
            .await
            .unwrap();
        if let Some(result) = result {
            diesel::insert_into(result_table::table)
                .values((
                    result_table::instance_id.eq(instance_id),
                    result_table::id.eq(id),
                    result_table::entry_point_tracing_params_id.eq(id),
                    result_table::detection_block_number.eq(1),
                    result_table::detection_block_hash.eq(Bytes::from(vec![1u8; 32])),
                    result_table::detection_data.eq(serde_json::to_value(result).unwrap()),
                ))
                .execute(conn)
                .await
                .unwrap();
        }
    }

    /// The protocol "test_protocol" with an active and an inactive instance, and the protocol
    /// "other_protocol" with an active instance. Every instance has the components "pc_0",
    /// "pc_1" and "pc_2", in this order.
    ///
    /// The instances hold the same ids, as imported instances do: component ids 1 to 3, entry
    /// point ids 1 and 2, params and result ids 1 to 3.
    ///
    /// In the active instance, "pc_0" and "pc_1" share entry point 0 with different params and a
    /// result each (slot 1 and 2). "pc_2" has untraced params of entry point 1, and also uses
    /// entry point 0 without params (in both instances of "test_protocol").
    ///
    /// The inactive instance has the same external ids and ids with other results (slot 7 and 8)
    /// and a fourth component "pc_3" with a result. The other protocol has a result for "pc_0".
    async fn setup(conn: &mut AsyncPgConnection) -> PostgresGatewayNew {
        db_fixtures::insert_chain(conn, "ethereum").await;
        let system_id = db_fixtures::insert_protocol_system(conn, SYSTEM.to_string()).await;
        let other_id =
            db_fixtures::insert_protocol_system(conn, "other_protocol".to_string()).await;
        let idle_id = db_fixtures::insert_protocol_system(conn, IDLE.to_string()).await;
        db_fixtures::insert_instance(conn, idle_id, "0.0.1").await;
        let active = db_fixtures::insert_instance(conn, system_id, "0.0.1").await;
        let inactive = db_fixtures::insert_instance(conn, system_id, "0.0.2").await;
        let other = db_fixtures::insert_instance(conn, other_id, "0.0.1").await;
        db_fixtures::set_active_instance(conn, system_id, Some(active)).await;
        db_fixtures::set_active_instance(conn, other_id, Some(other)).await;

        for (instance, slots, extra) in
            [(inactive, (7, 8), true), (active, (1, 2), false), (other, (3, 3), false)]
        {
            for (id, name) in [(1, "pc_0"), (2, "pc_1"), (3, "pc_2")] {
                insert_component(conn, instance, id, name).await;
            }
            insert_entry_point(conn, instance, 1, &entry_point(0)).await;
            insert_entry_point(conn, instance, 2, &entry_point(1)).await;
            let (r0, r1) = (tracing_result(slots.0), tracing_result(slots.1));
            // "pc_0" and "pc_1" share the entry point with different params.
            insert_params(conn, instance, 1, 1, &tracing_params(0), &[1], Some(&r0)).await;
            if instance != other {
                insert_params(conn, instance, 2, 1, &tracing_params(1), &[2], Some(&r1)).await;
                insert_params(conn, instance, 3, 2, &tracing_params(0), &[3], None).await;
                // "pc_2" also uses entry point 0, without params of its own.
                diesel::insert_into(protocol_component_uses_entry_point::table)
                    .values(ProtocolComponentUsesEntryPoint {
                        instance_id: instance,
                        protocol_component_id: 3,
                        entry_point_id: 1,
                    })
                    .execute(conn)
                    .await
                    .unwrap();
            }
            if extra {
                insert_component(conn, instance, 4, "pc_3").await;
                insert_params(conn, instance, 4, 2, &tracing_params(1), &[4], Some(&r0)).await;
            }
        }
        PostgresGatewayNew::from_connection(conn).await
    }

    async fn load(
        gateway: &PostgresGatewayNew,
        conn: &mut AsyncPgConnection,
        filter: EntryPointFilter,
        pagination: Option<&PaginationParams>,
    ) -> WithTotal<TracedEntryPoints> {
        let rows = gateway
            .load_traced_entry_point_rows(filter, pagination, conn)
            .await
            .unwrap();
        decode_traced_entry_points(rows).unwrap()
    }

    fn traced(version: u8, params: u8, slot: u8) -> (EntryPointWithTracingParams, TracingResult) {
        (
            EntryPointWithTracingParams::new(entry_point(version), tracing_params(params)),
            tracing_result(slot),
        )
    }

    #[tokio::test]
    async fn test_load_traced_entry_points_reads_only_the_active_instance() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let loaded =
            load(&gateway, &mut conn, EntryPointFilter::new(SYSTEM.to_string()), None).await;

        assert_eq!(loaded.total, None);
        assert_eq!(
            loaded.entity,
            HashMap::from([
                ("pc_0".to_string(), vec![traced(0, 0, 1)]),
                ("pc_1".to_string(), vec![traced(0, 1, 2)]),
                ("pc_2".to_string(), vec![]),
            ])
        );
    }

    #[tokio::test]
    async fn test_load_traced_entry_points_filters_components() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let filter = EntryPointFilter::new(SYSTEM.to_string())
            .with_component_ids(vec!["pc_0".to_string(), "pc_2".to_string()]);
        let loaded = load(&gateway, &mut conn, filter, None).await;

        // "pc_0" gets the result of its own params, not the one of "pc_1" on the same entry
        // point.
        assert_eq!(loaded.total, None);
        assert_eq!(
            loaded.entity,
            HashMap::from([
                ("pc_0".to_string(), vec![traced(0, 0, 1)]),
                ("pc_2".to_string(), vec![]),
            ])
        );
    }

    #[tokio::test]
    async fn test_load_traced_entry_points_paginates_components() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let filter = EntryPointFilter::new(SYSTEM.to_string());
        let loaded = load(&gateway, &mut conn, filter, Some(&PaginationParams::new(1, 1))).await;

        // The total counts the three components of the active instance, not the fourth one of
        // the inactive instance.
        assert_eq!(loaded.total, Some(3));
        assert_eq!(loaded.entity, HashMap::from([("pc_1".to_string(), vec![traced(0, 1, 2)])]));
    }

    #[tokio::test]
    async fn test_load_traced_entry_points_returns_untraced_params_as_empty_list() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let filter =
            EntryPointFilter::new(SYSTEM.to_string()).with_component_ids(vec!["pc_2".to_string()]);
        let loaded = load(&gateway, &mut conn, filter, None).await;

        assert_eq!(loaded.entity, HashMap::from([("pc_2".to_string(), vec![])]));
    }

    #[tokio::test]
    async fn test_load_traced_entry_points_without_active_instance_returns_nothing() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let filter = EntryPointFilter::new(IDLE.to_string());
        let loaded = load(&gateway, &mut conn, filter.clone(), None).await;
        assert_eq!((loaded.total, loaded.entity), (None, HashMap::new()));

        let paged = load(&gateway, &mut conn, filter, Some(&PaginationParams::new(0, 10))).await;
        assert_eq!((paged.total, paged.entity), (Some(0), HashMap::new()));
    }

    #[tokio::test]
    async fn test_load_traced_entry_points_of_unknown_protocol_is_not_found() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        for pagination in [None, Some(PaginationParams::new(0, 10))] {
            let result = gateway
                .load_traced_entry_point_rows(
                    EntryPointFilter::new("unknown".to_string()),
                    pagination.as_ref(),
                    &mut conn,
                )
                .await;
            assert!(matches!(result, Err(StorageError::NotFound(..))), "{:?}", result.err());
        }
    }

    /// The active and the inactive instance of "test_protocol", and the instance of
    /// "other_protocol", as [`setup`] creates them.
    async fn instances(conn: &mut AsyncPgConnection) -> (InstanceId, InstanceId, InstanceId) {
        use crate::postgres::instance::schema::tycho::protocol_instance;

        let active = active_instance(SYSTEM, conn)
            .await
            .unwrap()
            .unwrap();
        let other = active_instance("other_protocol", conn)
            .await
            .unwrap()
            .unwrap();
        let inactive = protocol_instance::table
            .filter(protocol_instance::label.eq("0.0.2"))
            .select(protocol_instance::id)
            .get_result::<InstanceId>(conn)
            .await
            .unwrap();
        (active, inactive, other)
    }

    fn entry_points(
        components: &[(&str, &[u8])],
    ) -> HashMap<ComponentId, HashSet<ModelEntryPoint>> {
        components
            .iter()
            .map(|(component, versions)| {
                (
                    component.to_string(),
                    versions
                        .iter()
                        .map(|&v| entry_point(v))
                        .collect(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn test_get_entry_points_reads_only_the_given_instance() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;
        let (active, inactive, _) = instances(&mut conn).await;
        let filter = EntryPointFilter::new(SYSTEM.to_string());

        let of_active = gateway
            .get_entry_points(active, filter.clone(), None, &mut conn)
            .await
            .unwrap();
        let of_inactive = gateway
            .get_entry_points(inactive, filter, None, &mut conn)
            .await
            .unwrap();

        assert_eq!(of_active.total, None);
        // "pc_2" uses entry point 0 without params: the read follows the uses links, not the
        // params links.
        assert_eq!(
            of_active.entity,
            entry_points(&[("pc_0", &[0]), ("pc_1", &[0]), ("pc_2", &[0, 1])])
        );
        // An instance that is not active is read too: the gateway's instance decides, not the
        // active pointer.
        assert_eq!(
            of_inactive.entity,
            entry_points(&[("pc_0", &[0]), ("pc_1", &[0]), ("pc_2", &[0, 1]), ("pc_3", &[1])])
        );
    }

    #[tokio::test]
    async fn test_get_entry_points_filters_and_paginates_components() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;
        let (active, _, _) = instances(&mut conn).await;

        let filter = EntryPointFilter::new(SYSTEM.to_string())
            .with_component_ids(vec!["pc_0".to_string(), "pc_2".to_string()]);
        let filtered = gateway
            .get_entry_points(active, filter, None, &mut conn)
            .await
            .unwrap();
        let paged = gateway
            .get_entry_points(
                active,
                EntryPointFilter::new(SYSTEM.to_string()),
                Some(&PaginationParams::new(1, 1)),
                &mut conn,
            )
            .await
            .unwrap();

        assert_eq!(filtered.entity, entry_points(&[("pc_0", &[0]), ("pc_2", &[0, 1])]));
        // The total counts the components of the instance only.
        assert_eq!(paged.total, Some(3));
        assert_eq!(paged.entity, entry_points(&[("pc_1", &[0])]));
    }

    #[tokio::test]
    async fn test_get_entry_points_rejects_a_protocol_the_instance_does_not_belong_to() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;
        let (active, _, _) = instances(&mut conn).await;

        let unknown = gateway
            .get_entry_points(active, EntryPointFilter::new("unknown".to_string()), None, &mut conn)
            .await;
        let unknown_instance = gateway
            .get_entry_points(
                InstanceId(9999),
                EntryPointFilter::new(SYSTEM.to_string()),
                None,
                &mut conn,
            )
            .await;
        let other = gateway
            .get_entry_points(
                active,
                EntryPointFilter::new("other_protocol".to_string()),
                None,
                &mut conn,
            )
            .await;

        assert!(matches!(unknown, Err(StorageError::NotFound(..))), "{unknown:?}");
        assert!(
            matches!(unknown_instance, Err(StorageError::NotFound(..))),
            "{unknown_instance:?}"
        );
        assert!(matches!(other, Err(StorageError::Unexpected(..))), "{other:?}");
    }

    /// The entry points with params of each component: `(entry point version, params version)`.
    fn with_params(
        components: &[(&str, &[(u8, u8)])],
    ) -> HashMap<ComponentId, HashSet<EntryPointWithTracingParams>> {
        components
            .iter()
            .map(|(component, pairs)| {
                let set = pairs
                    .iter()
                    .map(|&(ep, params)| {
                        EntryPointWithTracingParams::new(entry_point(ep), tracing_params(params))
                    })
                    .collect();
                (component.to_string(), set)
            })
            .collect()
    }

    async fn load_params(
        gateway: &PostgresGatewayNew,
        conn: &mut AsyncPgConnection,
        instance: InstanceId,
        filter: EntryPointFilter,
        pagination: Option<&PaginationParams>,
    ) -> WithTotal<HashMap<ComponentId, HashSet<EntryPointWithTracingParams>>> {
        let rows = gateway
            .load_entry_point_tracing_params_rows(instance, filter, pagination, conn)
            .await
            .unwrap();
        decode_entry_point_tracing_params(rows).unwrap()
    }

    #[tokio::test]
    async fn test_load_entry_point_tracing_params_reads_only_the_given_instance() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;
        let (active, inactive, _) = instances(&mut conn).await;
        let filter = EntryPointFilter::new(SYSTEM.to_string());

        let of_active = load_params(&gateway, &mut conn, active, filter.clone(), None).await;
        let of_inactive = load_params(&gateway, &mut conn, inactive, filter, None).await;

        // Each component gets the params it generated, not every params of a shared entry point.
        assert_eq!(of_active.total, None);
        assert_eq!(
            of_active.entity,
            with_params(&[("pc_0", &[(0, 0)]), ("pc_1", &[(0, 1)]), ("pc_2", &[(1, 0)])])
        );
        assert_eq!(
            of_inactive.entity,
            with_params(&[
                ("pc_0", &[(0, 0)]),
                ("pc_1", &[(0, 1)]),
                ("pc_2", &[(1, 0)]),
                ("pc_3", &[(1, 1)]),
            ])
        );
    }

    #[tokio::test]
    async fn test_load_entry_point_tracing_params_filters_and_paginates_components() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;
        let (active, _, _) = instances(&mut conn).await;

        let filter = EntryPointFilter::new(SYSTEM.to_string())
            .with_component_ids(vec!["pc_1".to_string(), "pc_2".to_string()]);
        let filtered = load_params(&gateway, &mut conn, active, filter, None).await;
        let paged = load_params(
            &gateway,
            &mut conn,
            active,
            EntryPointFilter::new(SYSTEM.to_string()),
            Some(&PaginationParams::new(2, 1)),
        )
        .await;

        assert_eq!(filtered.entity, with_params(&[("pc_1", &[(0, 1)]), ("pc_2", &[(1, 0)])]));
        assert_eq!(paged.total, Some(3));
        assert_eq!(paged.entity, with_params(&[("pc_2", &[(1, 0)])]));
    }

    #[tokio::test]
    async fn test_load_entry_point_tracing_params_rejects_a_protocol_the_instance_does_not_belong_to(
    ) {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;
        let (active, _, _) = instances(&mut conn).await;

        let unknown = gateway
            .load_entry_point_tracing_params_rows(
                active,
                EntryPointFilter::new("unknown".to_string()),
                None,
                &mut conn,
            )
            .await;
        let other = gateway
            .load_entry_point_tracing_params_rows(
                active,
                EntryPointFilter::new("other_protocol".to_string()),
                None,
                &mut conn,
            )
            .await;

        assert!(matches!(unknown, Err(StorageError::NotFound(..))), "{:?}", unknown.err());
        assert!(matches!(other, Err(StorageError::Unexpected(..))), "{:?}", other.err());
    }

    #[test]
    fn decode_entry_point_tracing_params_rejects_malformed_params() {
        let (component, entry_point, tracing_type, _, _) = row("pc_0", None, None);
        let rows = EntryPointTracingParamsRows {
            total: None,
            rows: vec![(component, entry_point, tracing_type, Some("{".into()))],
        };
        let err = decode_entry_point_tracing_params(rows).unwrap_err();
        let StorageError::DecodeError(msg) = &err else { panic!("{err:?}") };
        assert!(msg.contains(EXTERNAL_ID), "{msg}");
    }

    const TOTAL_SUPPLY_ID: &str = "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2:totalSupply()";

    async fn load_results(
        gateway: &PostgresGatewayNew,
        conn: &mut AsyncPgConnection,
        instance: InstanceId,
        entry_points: &[&str],
    ) -> HashMap<EntryPointId, HashMap<TracingParams, TracingResult>> {
        let entry_points = entry_points
            .iter()
            .map(|id| id.to_string())
            .collect();
        let rows = gateway
            .load_tracing_result_rows(instance, &entry_points, conn)
            .await
            .unwrap();
        decode_tracing_results(rows).unwrap()
    }

    /// The results of each entry point: `(params version, result slot)`.
    fn results(
        entry_points: &[(&str, &[(u8, u8)])],
    ) -> HashMap<EntryPointId, HashMap<TracingParams, TracingResult>> {
        entry_points
            .iter()
            .map(|(entry_point, results)| {
                let by_params = results
                    .iter()
                    .map(|&(params, slot)| (tracing_params(params), tracing_result(slot)))
                    .collect();
                (entry_point.to_string(), by_params)
            })
            .collect()
    }

    #[tokio::test]
    async fn test_load_tracing_results_reads_only_the_given_instance() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;
        let (active, inactive, other) = instances(&mut conn).await;
        let both = [EXTERNAL_ID, TOTAL_SUPPLY_ID];

        let of_active = load_results(&gateway, &mut conn, active, &both).await;
        let of_inactive = load_results(&gateway, &mut conn, inactive, &both).await;
        let of_other = load_results(&gateway, &mut conn, other, &both).await;

        // The params of "totalSupply()" in the active instance have no result: no entry.
        assert_eq!(of_active, results(&[(EXTERNAL_ID, &[(0, 1), (1, 2)])]));
        assert_eq!(
            of_inactive,
            results(&[(EXTERNAL_ID, &[(0, 7), (1, 8)]), (TOTAL_SUPPLY_ID, &[(1, 7)])])
        );
        assert_eq!(of_other, results(&[(EXTERNAL_ID, &[(0, 3)])]));
    }

    #[tokio::test]
    async fn test_load_tracing_results_reads_only_the_requested_entry_points() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;
        let (_, inactive, _) = instances(&mut conn).await;

        let requested = load_results(&gateway, &mut conn, inactive, &[TOTAL_SUPPLY_ID]).await;
        let unknown = load_results(&gateway, &mut conn, inactive, &["unknown"]).await;
        let none = load_results(&gateway, &mut conn, inactive, &[]).await;

        assert_eq!(requested, results(&[(TOTAL_SUPPLY_ID, &[(1, 7)])]));
        assert_eq!(unknown, HashMap::new());
        assert_eq!(none, HashMap::new());
    }

    #[test]
    fn decode_tracing_results_rejects_malformed_data() {
        for (params, result) in [(None, result_json()), (Some(params_json()), "[".to_string())] {
            let rows =
                vec![(EXTERNAL_ID.to_string(), EntryPointTracingType::RpcTracer, params, result)];
            let err = decode_tracing_results(rows).unwrap_err();
            let StorageError::DecodeError(msg) = &err else { panic!("{err:?}") };
            assert!(msg.contains(EXTERNAL_ID), "{msg}");
        }
    }
}
