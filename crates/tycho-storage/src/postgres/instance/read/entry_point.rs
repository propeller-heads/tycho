use std::collections::HashMap;

use diesel::{
    prelude::*,
    sql_types::{Nullable, Text},
};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use tracing::{instrument, warn};
use tycho_common::{
    models::{
        blockchain::{
            EntryPointWithTracingParams, RPCTracerParams, TracedEntryPoints, TracingParams,
            TracingResult,
        },
        PaginationParams,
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
        },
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

        let mut component_query = pc::table
            .filter(pc::instance_id.eq(instance))
            .select(pc::id)
            .into_boxed();

        if let Some(component_ids) = &filter.component_ids {
            component_query = component_query.filter(pc::external_id.eq_any(component_ids));
        }

        let total = match pagination_params {
            Some(pagination_params) => {
                component_query = component_query
                    .order_by(pc::id)
                    .limit(pagination_params.page_size)
                    .offset(pagination_params.offset());

                Some(
                    pc::table
                        .filter(pc::instance_id.eq(instance))
                        .count()
                        .get_result::<i64>(conn)
                        .await
                        .map_err(load_error)?,
                )
            }
            None => None,
        };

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
        let Some(data) = params else {
            return Err(StorageError::DecodeError(format!(
                "missing tracing params data for entry point {}",
                ep.external_id
            )));
        };
        let params = match tracing_type {
            EntryPointTracingType::RpcTracer => TracingParams::RPCTracer(
                serde_json::from_str::<RPCTracerParams>(&data).map_err(|e| {
                    StorageError::DecodeError(format!(
                        "Failed to deserialize tracing params for entry point {}: {e}",
                        ep.external_id
                    ))
                })?,
            ),
        };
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
        models::{blockchain::AddressStorageLocation, StoreKey},
        Bytes,
    };

    use super::*;
    use crate::postgres::instance::InstanceId;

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
}
