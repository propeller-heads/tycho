//! The policy contract of a Twocrypto pool, as the indexer reports it in state attributes.
use std::collections::HashMap;

use alloy::primitives::U256;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tycho_common::Bytes;

use crate::evm::protocol::curve::math::swap::twocrypto_ng::ScaledSwap;

/// Name of the state attribute that holds the pool's policy contract.
pub const POLICY_ATTRIBUTE: &str = "policy";
/// Name of the state attribute that holds the version of the policy's grant rules.
pub const POLICY_VERSION_ATTRIBUTE: &str = "policy_version";
/// Name of the state attribute that holds the key that signs the policy's grants.
pub const POLICY_CONTROLLER_ATTRIBUTE: &str = "policy_controller";
/// Name of the state attribute that holds the only caller that can submit a grant.
pub const POLICY_ROUTER_ATTRIBUTE: &str = "policy_router";
/// Name of the state attribute that is `1` while the policy refuses grants.
pub const POLICY_KILLED_ATTRIBUTE: &str = "policy_killed";
/// Name of the state attribute that holds the lowest fee of a granted swap, in units of 1e-10.
pub const POLICY_MIN_FEE_ATTRIBUTE: &str = "policy_min_fee";
/// Name of the state attribute that holds the share of a toxic swap's edge that the swap pays as
/// fee, in units of 1e-10.
pub const POLICY_GAIN_SHARE_ATTRIBUTE: &str = "policy_gain_share";
/// Name of the state attribute that holds the loss of the LPs at the report above which a granted
/// swap is toxic, in units of 1e-10.
pub const POLICY_TOXIC_MARGIN_ATTRIBUTE: &str = "policy_toxic_margin";
/// Name of the state attribute that holds the age, in seconds, of the oldest report that the
/// policy checks a granted swap against.
pub const POLICY_MAX_REPORT_AGE_ATTRIBUTE: &str = "policy_max_report_age";

/// Denominator of the policy's fees, gain share, toxic margin and edge: `10^10` is 100%.
const FEE_PRECISION: u64 = 10_000_000_000;

/// A policy attribute whose value is malformed.
#[derive(Debug, Error)]
#[error("curve `{name}` attribute is {value}, expected {expected}")]
pub struct PolicyDecodeError {
    name: String,
    value: Bytes,
    expected: &'static str,
}

impl PolicyDecodeError {
    fn new(name: &str, value: &Bytes, expected: &'static str) -> Self {
        Self { name: name.to_string(), value: value.clone(), expected }
    }
}

/// The fee that a policy which checks grants against a Pyth report (version 2) charges a granted
/// swap, in units of 1e-10, before the pool bounds it by its own `MIN_FEE` and `MAX_FEE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantFee {
    /// The LPs lose at most the toxic margin at the report: the granted fee, at least `min_fee`.
    Granted(U256),
    /// The LPs would lose more than the toxic margin at the report: the larger of the granted fee
    /// and the gain share of the swap's edge.
    Toxic(U256),
}

impl GrantFee {
    /// The fee, in units of 1e-10.
    pub fn value(self) -> U256 {
        match self {
            Self::Granted(fee) | Self::Toxic(fee) => fee,
        }
    }
}

/// The policy contract of a pool and the terms of its grants. A zero attribute value means unset:
/// a pool without a grant policy has version 0. A value absent from a serialized policy is unset
/// too, as an absent attribute is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CurvePolicy {
    address: Option<Bytes>,
    version: U256,
    controller: Option<Bytes>,
    router: Option<Bytes>,
    is_killed: bool,
    min_fee: U256,
    gain_share: U256,
    toxic_margin: U256,
    max_report_age: U256,
}

impl CurvePolicy {
    /// Decodes the policy from a pool's state attributes. Absent attributes stay unset.
    pub fn from_attributes(attributes: &HashMap<String, Bytes>) -> Result<Self, PolicyDecodeError> {
        let mut policy = Self::default();
        for (name, value) in attributes {
            policy.update(name, value)?;
        }
        Ok(policy)
    }

    /// Sets the value of a policy attribute. Ignores other attributes.
    pub fn update(&mut self, name: &str, value: &Bytes) -> Result<(), PolicyDecodeError> {
        match name {
            POLICY_ATTRIBUTE => self.address = decode_address(name, value)?,
            POLICY_VERSION_ATTRIBUTE => self.version = decode_uint(name, value)?,
            POLICY_CONTROLLER_ATTRIBUTE => self.controller = decode_address(name, value)?,
            POLICY_ROUTER_ATTRIBUTE => self.router = decode_address(name, value)?,
            POLICY_KILLED_ATTRIBUTE => self.is_killed = !decode_uint(name, value)?.is_zero(),
            POLICY_MIN_FEE_ATTRIBUTE => self.min_fee = decode_uint(name, value)?,
            POLICY_GAIN_SHARE_ATTRIBUTE => self.gain_share = decode_uint(name, value)?,
            POLICY_TOXIC_MARGIN_ATTRIBUTE => self.toxic_margin = decode_uint(name, value)?,
            POLICY_MAX_REPORT_AGE_ATTRIBUTE => self.max_report_age = decode_uint(name, value)?,
            _ => {}
        }
        Ok(())
    }

    /// Unsets a deleted policy attribute. Ignores other attributes.
    pub fn delete(&mut self, name: &str) {
        match name {
            POLICY_ATTRIBUTE => self.address = None,
            POLICY_VERSION_ATTRIBUTE => self.version = U256::ZERO,
            POLICY_CONTROLLER_ATTRIBUTE => self.controller = None,
            POLICY_ROUTER_ATTRIBUTE => self.router = None,
            POLICY_KILLED_ATTRIBUTE => self.is_killed = false,
            POLICY_MIN_FEE_ATTRIBUTE => self.min_fee = U256::ZERO,
            POLICY_GAIN_SHARE_ATTRIBUTE => self.gain_share = U256::ZERO,
            POLICY_TOXIC_MARGIN_ATTRIBUTE => self.toxic_margin = U256::ZERO,
            POLICY_MAX_REPORT_AGE_ATTRIBUTE => self.max_report_age = U256::ZERO,
            _ => {}
        }
    }

    /// The policy contract. `None` if the pool has no policy.
    pub fn address(&self) -> Option<&Bytes> {
        self.address.as_ref()
    }

    /// The version of the grant rules. 0 if the policy has no grants.
    pub fn version(&self) -> U256 {
        self.version
    }

    /// The key that signs the policy's grants. `None` if unset.
    pub fn controller(&self) -> Option<&Bytes> {
        self.controller.as_ref()
    }

    /// The only caller that can submit a grant. `None` if unset.
    pub fn router(&self) -> Option<&Bytes> {
        self.router.as_ref()
    }

    /// Whether the policy refuses grants.
    pub fn is_killed(&self) -> bool {
        self.is_killed
    }

    /// The lowest fee of a granted swap, in units of 1e-10.
    pub fn min_fee(&self) -> U256 {
        self.min_fee
    }

    /// The share of a toxic swap's edge that the swap pays as fee, in units of 1e-10.
    pub fn gain_share(&self) -> U256 {
        self.gain_share
    }

    /// The loss of the LPs at the report above which a granted swap is toxic, in units of 1e-10.
    pub fn toxic_margin(&self) -> U256 {
        self.toxic_margin
    }

    /// The age, in seconds, of the oldest report that the policy checks a granted swap against.
    /// The policy reverts a granted swap whose report is older.
    pub fn max_report_age(&self) -> U256 {
        self.max_report_age
    }

    /// The fee of a granted swap with grant fee `granted` and edge `edge` at the report, both in
    /// units of 1e-10, as `FyndPolicy.get_fee` of version 2 computes it.
    pub fn reported_fee(&self, granted: U256, edge: U256) -> GrantFee {
        let fee = granted.max(self.min_fee);
        // The fee comes out of the output: the LPs lose `edge - fee` at the report.
        if edge > fee.saturating_add(self.toxic_margin) {
            let gain_fee = self.gain_share.saturating_mul(edge) / U256::from(FEE_PRECISION);
            GrantFee::Toxic(fee.max(gain_fee))
        } else {
            GrantFee::Granted(fee)
        }
    }
}

/// The edge of a swap at a report, as `FyndPolicy._reported_edge` computes it: 1 - input value /
/// output value, both before the fee and valued in coin 0, in units of 1e-10 rounded up. 0 when the
/// input is worth at least the output. `report_price` is the price of coin 1 in coin 0 with 18
/// decimals, and `coin_in` the index of the input coin.
///
/// `None` for a coin index other than 0 or 1, a zero price scale, balances that do not move as a
/// swap from `coin_in` moves them, or an overflow.
pub(super) fn reported_edge(swap: &ScaledSwap, report_price: U256, coin_in: usize) -> Option<U256> {
    let coin_out = match coin_in {
        0 => 1,
        1 => 0,
        _ => return None,
    };
    let mut input_value = swap.after[coin_in].checked_sub(swap.before[coin_in])?;
    let mut output_value = swap.before[coin_out].checked_sub(swap.after[coin_out])?;
    // A scaled amount of coin 1 times `report_price / price_scale` is its value at the report.
    let value_at_report = |amount: U256| {
        amount
            .checked_mul(report_price)?
            .checked_div(swap.price_scale)
    };
    if coin_in == 1 {
        input_value = value_at_report(input_value)?;
    } else {
        output_value = value_at_report(output_value)?;
    }
    if input_value >= output_value {
        return Some(U256::ZERO);
    }
    let precision = U256::from(FEE_PRECISION);
    Some(precision - input_value.checked_mul(precision)? / output_value)
}

/// Decodes an address attribute. The zero address means unset.
fn decode_address(name: &str, value: &Bytes) -> Result<Option<Bytes>, PolicyDecodeError> {
    if value.len() != 20 {
        return Err(PolicyDecodeError::new(name, value, "a 20-byte address"));
    }
    if value.iter().all(|byte| *byte == 0) {
        return Ok(None);
    }
    Ok(Some(value.clone()))
}

/// Decodes a big-endian unsigned integer attribute.
fn decode_uint(name: &str, value: &Bytes) -> Result<U256, PolicyDecodeError> {
    U256::try_from_be_slice(value)
        .ok_or_else(|| PolicyDecodeError::new(name, value, "at most 32 bytes"))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn attributes(entries: &[(&str, Vec<u8>)]) -> HashMap<String, Bytes> {
        entries
            .iter()
            .map(|(name, value)| (name.to_string(), Bytes::from(value.clone())))
            .collect()
    }

    #[test]
    fn test_from_attributes() {
        let policy = CurvePolicy::from_attributes(&attributes(&[
            (POLICY_ATTRIBUTE, vec![1; 20]),
            (POLICY_VERSION_ATTRIBUTE, vec![1]),
            (POLICY_CONTROLLER_ATTRIBUTE, vec![2; 20]),
            (POLICY_ROUTER_ATTRIBUTE, vec![3; 20]),
            (POLICY_KILLED_ATTRIBUTE, vec![1]),
            (POLICY_MIN_FEE_ATTRIBUTE, vec![0x01, 0x86, 0xa0]),
            (POLICY_GAIN_SHARE_ATTRIBUTE, 9_500_000_000u64.to_be_bytes().to_vec()),
            (POLICY_TOXIC_MARGIN_ATTRIBUTE, 10_000_000u64.to_be_bytes().to_vec()),
            (POLICY_MAX_REPORT_AGE_ATTRIBUTE, vec![60]),
            ("balances", vec![9; 64]),
        ]))
        .expect("decode");

        let expected = CurvePolicy {
            address: Some(Bytes::from(vec![1; 20])),
            version: U256::from(1),
            controller: Some(Bytes::from(vec![2; 20])),
            router: Some(Bytes::from(vec![3; 20])),
            is_killed: true,
            min_fee: U256::from(100_000),
            gain_share: U256::from(9_500_000_000u64),
            toxic_margin: U256::from(10_000_000),
            max_report_age: U256::from(60),
        };
        assert_eq!(policy, expected);
    }

    #[test]
    fn test_deserialize_without_report_terms() {
        let serialized = serde_json::json!({
            "address": null,
            "version": "0x1",
            "controller": null,
            "router": null,
            "is_killed": false,
            "min_fee": "0x5",
        });

        let policy: CurvePolicy = serde_json::from_value(serialized).expect("deserialize");

        assert_eq!(policy.min_fee(), U256::from(5));
        assert_eq!(policy.gain_share(), U256::ZERO);
        assert_eq!(policy.toxic_margin(), U256::ZERO);
        assert_eq!(policy.max_report_age(), U256::ZERO);
    }

    #[test]
    fn test_from_attributes_zero_values() {
        let policy = CurvePolicy::from_attributes(&attributes(&[
            (POLICY_ATTRIBUTE, vec![0; 20]),
            (POLICY_VERSION_ATTRIBUTE, vec![0]),
            (POLICY_CONTROLLER_ATTRIBUTE, vec![0; 20]),
            (POLICY_ROUTER_ATTRIBUTE, vec![0; 20]),
            (POLICY_KILLED_ATTRIBUTE, vec![0]),
            (POLICY_MIN_FEE_ATTRIBUTE, vec![]),
        ]))
        .expect("decode");

        assert_eq!(policy, CurvePolicy::default());
    }

    #[rstest]
    #[case::short_address(POLICY_ATTRIBUTE, vec![7; 19])]
    #[case::empty_address(POLICY_CONTROLLER_ATTRIBUTE, vec![])]
    #[case::wide_uint(POLICY_MIN_FEE_ATTRIBUTE, vec![1; 33])]
    fn test_update_malformed_value(#[case] name: &str, #[case] value: Vec<u8>) {
        let mut policy = CurvePolicy::default();

        assert!(policy
            .update(name, &Bytes::from(value))
            .is_err());
    }

    #[test]
    fn test_delete() {
        let mut policy = CurvePolicy::from_attributes(&attributes(&[
            (POLICY_ATTRIBUTE, vec![1; 20]),
            (POLICY_MIN_FEE_ATTRIBUTE, vec![5]),
        ]))
        .expect("decode");

        policy.delete(POLICY_ATTRIBUTE);
        policy.delete(POLICY_MIN_FEE_ATTRIBUTE);

        assert_eq!(policy, CurvePolicy::default());
    }

    #[test]
    fn test_delete_report_terms() {
        let mut policy = CurvePolicy::from_attributes(&attributes(&[
            (POLICY_GAIN_SHARE_ATTRIBUTE, vec![1]),
            (POLICY_TOXIC_MARGIN_ATTRIBUTE, vec![2]),
            (POLICY_MAX_REPORT_AGE_ATTRIBUTE, vec![3]),
        ]))
        .expect("decode");

        policy.delete(POLICY_GAIN_SHARE_ATTRIBUTE);
        policy.delete(POLICY_TOXIC_MARGIN_ATTRIBUTE);
        policy.delete(POLICY_MAX_REPORT_AGE_ATTRIBUTE);

        assert_eq!(policy, CurvePolicy::default());
    }

    /// A version-2 policy with a 1 bp `min_fee`, a 95% gain share and a 10 bp toxic margin.
    fn report_policy() -> CurvePolicy {
        CurvePolicy::from_attributes(&attributes(&[
            (POLICY_VERSION_ATTRIBUTE, vec![2]),
            (POLICY_MIN_FEE_ATTRIBUTE, 1_000_000u64.to_be_bytes().to_vec()),
            (POLICY_GAIN_SHARE_ATTRIBUTE, 9_500_000_000u64.to_be_bytes().to_vec()),
            (POLICY_TOXIC_MARGIN_ATTRIBUTE, 10_000_000u64.to_be_bytes().to_vec()),
        ]))
        .expect("decode")
    }

    #[rstest]
    #[case::below_margin(5_000_000, 14_000_000, GrantFee::Granted(U256::from(5_000_000)))]
    #[case::at_margin(5_000_000, 15_000_000, GrantFee::Granted(U256::from(5_000_000)))]
    #[case::above_margin(5_000_000, 15_000_001, GrantFee::Toxic(U256::from(14_250_000)))]
    #[case::below_min_fee(0, 0, GrantFee::Granted(U256::from(1_000_000)))]
    #[case::margin_above_min_fee(0, 11_000_001, GrantFee::Toxic(U256::from(10_450_000)))]
    #[case::gain_share_below_grant(
        1_000_000_000,
        1_020_000_000,
        GrantFee::Toxic(U256::from(1_000_000_000))
    )]
    fn test_reported_fee(#[case] granted: u64, #[case] edge: u64, #[case] expected: GrantFee) {
        let fee = report_policy().reported_fee(U256::from(granted), U256::from(edge));

        assert_eq!(fee, expected);
    }

    fn wad(numerator: u64, denominator: u64) -> U256 {
        U256::from(10u64).pow(U256::from(18)) * U256::from(numerator) / U256::from(denominator)
    }

    fn scaled_swap(before: [u64; 2], after: [u64; 2], price_scale: U256) -> ScaledSwap {
        ScaledSwap { before: before.map(U256::from), after: after.map(U256::from), price_scale }
    }

    #[rstest]
    // Output 100 of coin 1 worth 120: 1 - 100 / 120, rounded up.
    #[case::coin0_in(scaled_swap([1000, 1000], [1100, 900], wad(1, 1)), wad(6, 5), 0, 1_666_666_667)]
    // Input 100 of coin 1 worth 80, for 100: 1 - 80 / 100.
    #[case::coin1_in(scaled_swap([1000, 1000], [900, 1100], wad(1, 1)), wad(4, 5), 1, 2_000_000_000)]
    // Output 50 of scaled coin 1 at a price scale of 2 and a report of 4.4, worth 110.
    #[case::price_scale(scaled_swap([1000, 2000], [1100, 1950], wad(2, 1)), wad(22, 5), 0, 909_090_910)]
    #[case::input_worth_more(scaled_swap([1000, 1000], [1100, 900], wad(1, 1)), wad(1, 1), 0, 0)]
    fn test_reported_edge(
        #[case] swap: ScaledSwap,
        #[case] report_price: U256,
        #[case] coin_in: usize,
        #[case] expected: u64,
    ) {
        let edge = reported_edge(&swap, report_price, coin_in);

        assert_eq!(edge, Some(U256::from(expected)));
    }

    #[rstest]
    #[case::coin_out_of_range(scaled_swap([1000, 1000], [1100, 900], wad(1, 1)), 2)]
    #[case::zero_price_scale(scaled_swap([1000, 1000], [1100, 900], U256::ZERO), 0)]
    #[case::wrong_direction(scaled_swap([1000, 1000], [1100, 900], wad(1, 1)), 1)]
    fn test_reported_edge_refused(#[case] swap: ScaledSwap, #[case] coin_in: usize) {
        assert_eq!(reported_edge(&swap, wad(1, 1), coin_in), None);
    }
}
