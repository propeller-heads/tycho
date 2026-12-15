use std::collections::HashMap;

use lunarbase_v2_math::{
    AssetState, CurveConfig, LBLaneBuilder, LaneOracle, LaneSnapshot, LpLiability, PartnerState,
    U256,
};
use serde::{Deserialize, Serialize};
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use super::state::LunarBaseV2State;
use crate::protocol::{
    errors::InvalidSnapshotError as Error,
    models::{DecoderContext, TryFromWithBlock},
};

type Attributes = HashMap<String, Bytes>;

/// Serialized form of a component. The validated SDK snapshot is derived once
/// at decode/delta time, never deserialized separately from its wire fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Wire {
    pub core: [u8; 20],
    pub base: [u8; 20],
    pub cash: [u8; 20],
    pub lane_id: u64,
    pub block_number: u64,
    pub timestamp: u64,
    pub attributes: Attributes,
}

fn bytes<const N: usize>(attrs: &Attributes, name: &str) -> Result<[u8; N], Error> {
    attrs
        .get(name)
        .ok_or_else(|| Error::MissingAttribute(name.into()))?
        .as_ref()
        .try_into()
        .map_err(|_wrong_length| Error::ValueError(format!("{name} requires {N} bytes")))
}

fn flag(attrs: &Attributes, name: &str) -> Result<bool, Error> {
    match bytes(attrs, name)? {
        [0] => Ok(false),
        [1] => Ok(true),
        _ => Err(Error::ValueError(format!("invalid flag {name}"))),
    }
}

fn ledger(attrs: &Attributes, prefix: &str) -> Result<(AssetState, PartnerState), Error> {
    let key = |name: &str| format!("{prefix}_{name}");
    let read_u32 = |s: &str| bytes(attrs, &key(s)).map(u32::from_be_bytes);
    let read_u128 = |s: &str| bytes(attrs, &key(s)).map(u128::from_be_bytes);
    let read_u256 = |s: &str| bytes::<32>(attrs, &key(s)).map(U256::from_be_bytes);
    Ok((
        AssetState {
            balance: read_u256("balance")?,
            treasury_fees: read_u128("treasury_fees")?,
            partner_fees: read_u128("partner_fees")?,
            escrowed_assets: read_u128("escrowed_assets")?,
            lp: LpLiability {
                claim_liability: read_u256("claim_liability")?,
                claim_liability_remainder: read_u256("claim_liability_remainder")?,
                weighted_yield_rate_bps: read_u256("weighted_yield_rate_bps")?,
                last_accrued_at: bytes::<5>(attrs, &key("last_accrued_at"))?
                    .iter()
                    .fold(0u64, |n, b| (n << 8) | u64::from(*b)),
            },
        },
        PartnerState {
            active: flag(attrs, &key("partner_active"))?,
            share_ppm: read_u32("partner_share_ppm")?,
            markup_ppm: read_u32("partner_markup_ppm")?,
            remainder: read_u32("partner_remainder")?,
            cumulative_fees: read_u128("partner_cumulative_fees")?,
        },
    ))
}

impl Wire {
    pub fn write_fill(&mut self, prefix: &str, asset: AssetState, partner: PartnerState) {
        let mut set = |name: &str, value: &[u8]| {
            self.attributes
                .insert(format!("{prefix}_{name}"), Bytes::from(value.to_vec()));
        };
        set("balance", &asset.balance.to_be_bytes::<32>());
        set("treasury_fees", &asset.treasury_fees.to_be_bytes());
        set("partner_fees", &asset.partner_fees.to_be_bytes());
        set("partner_cumulative_fees", &partner.cumulative_fees.to_be_bytes());
        set("partner_remainder", &partner.remainder.to_be_bytes());
    }
}

impl TryFrom<Wire> for LunarBaseV2State {
    type Error = Error;

    fn try_from(wire: Wire) -> Result<Self, Error> {
        if wire.base == wire.cash || wire.core == [0; 20] || wire.cash == [0; 20] {
            return Err(Error::ValueError("invalid V2 component addresses".into()));
        }
        let attrs = &wire.attributes;
        let read_u32 = |name: &str| bytes(attrs, name).map(u32::from_be_bytes);
        let curve = CurveConfig {
            g_eq_ppm: read_u32("g_eq_ppm")?,
            g_imb_ppm: read_u32("g_imb_ppm")?,
            q_max_bps: read_u32("q_max_bps")?,
            s_max_bps: read_u32("s_max_bps")?,
            d_min_bps: read_u32("d_min_bps")?,
            d_max_bps: i32::from_be_bytes(bytes(attrs, "d_max_bps")?),
        };
        let (base, base_partner) = ledger(attrs, "base")?;
        let (cash, cash_partner) = ledger(attrs, "cash")?;
        let delay = bytes::<1>(attrs, "block_delay")?[0];
        if delay == u8::MAX {
            return Err(Error::ValueError("invalid block delay".into()));
        }
        let pair = U256::from_be_bytes(bytes::<32>(attrs, "quote_pair")?);
        let mut oracle = LaneOracle::from_pair(
            pair,
            wire.lane_id,
            i16::from_be_bytes(bytes(attrs, "price_exponent")?),
            delay,
        )
        .map_err(|err| Error::ValueError(err.to_string()))?;
        if (pair & U256::from((1u64 << 40) - 1)).is_zero() {
            oracle.valid_through_block = None;
        }
        let snapshot = LaneSnapshot {
            curve: (curve != CurveConfig::default()).then_some(curve),
            oracle,
            principal_cash: u128::from_be_bytes(bytes(attrs, "principal_cash")?),
            principal_target_bps: read_u32("principal_target_bps")?,
            base,
            base_partner,
            cash,
            cash_partner,
            lane_paused: flag(attrs, "lane_paused")?,
            core_paused: flag(attrs, "core_paused")?,
            fee_multiplier: U256::from_be_bytes(bytes::<32>(attrs, "fee_multiplier")?),
        };
        LBLaneBuilder::new()
            .build(snapshot.clone())
            .map_err(|err| Error::ValueError(err.to_string()))?;
        Ok(Self {
            router_registered: flag(attrs, "router_registered")?,
            unsupported_policy: flag(attrs, "unsupported_policy")?,
            wire,
            snapshot,
        })
    }
}

impl From<LunarBaseV2State> for Wire {
    fn from(value: LunarBaseV2State) -> Self {
        value.wire
    }
}

impl TryFromWithBlock<ComponentWithState, BlockHeader> for LunarBaseV2State {
    type Error = Error;

    async fn try_from_with_header(
        snapshot: ComponentWithState,
        block: BlockHeader,
        _accounts: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        _tokens: &HashMap<Bytes, Token>,
        _decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let component = snapshot.component;
        let statics = &component.static_attributes;
        let core = bytes::<20>(statics, "core")?;
        let base = bytes::<20>(statics, "base")?;
        let cash = bytes::<20>(statics, "cash")?;
        let lane_id = u64::from_be_bytes(bytes(statics, "lane_id")?);
        if component.id != format!("0x{}{:016x}", hex::encode(core), lane_id) ||
            component.tokens.len() != 2 ||
            ![base, cash].iter().all(|asset| {
                component
                    .tokens
                    .iter()
                    .any(|token| token.as_ref() == asset)
            })
        {
            return Err(Error::ValueError("V2 Core, lane ID or tokens do not match".into()));
        }
        Wire {
            core,
            base,
            cash,
            lane_id,
            block_number: block.number,
            timestamp: block.timestamp,
            attributes: snapshot.state.attributes,
        }
        .try_into()
    }
}
