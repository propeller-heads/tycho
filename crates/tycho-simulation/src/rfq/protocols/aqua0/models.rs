//! Aqua0's Tycho RFQ API, as it answers on the wire.

use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::book::wire::SkipInvalidEntries;

/// `GET /markets`: every pool on one chain where Aqua0 quotes, with its strategy id.
#[serde_as]
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Aqua0MarketsResponse {
    /// A malformed entry is skipped; a list where every entry is malformed fails to parse.
    #[serde_as(deserialize_as = "SkipInvalidEntries")]
    pub markets: Vec<Aqua0Market>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Aqua0Market {
    pub chain_id: u64,
    pub pool_id: String,
    pub class_id: String,
    pub tokens: [String; 2],
}

/// One sampled exact-input fill. `amount_in` is what the binding quote for that size signs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Aqua0Level {
    pub amount_in: String,
    pub amount_out: String,
    pub fully_supported: bool,
    /// Gas of the swap at this size, the backend's estimate. It leaves out the router's own
    /// transfers, which Tycho's gas estimator adds.
    pub gas_estimate: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Aqua0Directions {
    pub zero_for_one: Vec<Aqua0Level>,
    pub one_for_zero: Vec<Aqua0Level>,
}

/// `GET /state`: indicative levels for one pool, plus the V4 pool key the fill goes through.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Aqua0StateResponse {
    pub schema_version: String,
    pub component_id: String,
    pub protocol_system: String,
    pub protocol_type_name: String,
    pub chain_id: u64,
    pub pool_id: String,
    pub class_id: String,
    pub pool_manager: String,
    pub tokens: [String; 2],
    pub fee: u32,
    pub tick_spacing: i32,
    pub hooks: String,
    /// False when the market has nothing to fill right now.
    pub quotable: bool,
    pub directions: Aqua0Directions,
    pub generated_at: u64,
    pub expires_at: u64,
    pub state_version: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Aqua0QuoteRequest {
    pub request_id: String,
    pub component_id: String,
    pub chain_id: u64,
    pub pool_id: String,
    pub class_id: String,
    pub token_in: String,
    pub token_out: String,
    pub amount_in: String,
    pub expected_router: String,
}

/// `POST /quote`: a binding approval, signed V4 hook data for one exact-input fill.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Aqua0QuoteResponse {
    pub schema_version: String,
    pub request_id: String,
    pub component_id: String,
    pub chain_id: u64,
    pub token_in: String,
    pub token_out: String,
    pub amount_in: String,
    pub amount_out: String,
    pub router: String,
    pub executor: String,
    pub hook_data: String,
    pub deadline: String,
}
