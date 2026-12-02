use std::collections::HashMap;

use tracing::{instrument, warn};
use tycho_common::{
    models::blockchain::{
        EntryPointWithTracingParams, RPCTracerParams, TracedEntryPoints, TracingParams,
        TracingResult,
    },
    storage::{StorageError, WithTotal},
};

use crate::postgres::instance::orm::{EntryPoint, EntryPointTracingType};

/// A component id, an entry point, its tracing type, its tracing params JSON and its tracing
/// result JSON.
pub type TracedEntryPointRow =
    (String, EntryPoint, EntryPointTracingType, Option<String>, Option<String>);

/// Traced entry point rows as loaded from the database, with unparsed JSON.
pub struct TracedEntryPointRows {
    pub total: Option<i64>,
    pub rows: Vec<TracedEntryPointRow>,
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
