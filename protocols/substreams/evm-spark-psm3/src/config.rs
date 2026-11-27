use alloy_primitives::{Address, B256, U256};
use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use substreams::scalar::BigInt;
use substreams_ethereum::pb::eth::v2::{Block, TransactionTrace};

/// Deployment-specific configuration passed through substreams params: one PSM3 instance, its
/// immutable addresses, its anchor and its seeds.
///
/// The anchor is the transaction the component is created in. The seeds are the state just before
/// it. Readme.md, Anchors, says where each manifest anchors.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The PSM3 contract. Its lowercase address is the component id.
    pub psm: Address,
    /// The PSM's `rateProvider()` immutable, an SSRAuthOracle.
    pub oracle: Address,
    /// The PSM's `usdc()` immutable.
    pub usdc: Address,
    /// The PSM's `usds()` immutable.
    pub usds: Address,
    /// The PSM's `susds()` immutable.
    pub susds: Address,
    /// The block of the anchor transaction.
    pub creation_block: u64,
    /// The hash of the anchor transaction.
    pub creation_tx: B256,
    /// The PSM's `pocket()`, the holder of its USDC, before the anchor.
    pub pocket: Address,
    /// The oracle's `getSUSDSData().ssr` before the anchor, in ray per second.
    pub ssr: U256,
    /// The oracle's `getSUSDSData().chi` before the anchor, in ray.
    pub chi: U256,
    /// The oracle's `getSUSDSData().rho` before the anchor, in seconds.
    pub rho: U256,
    /// `usdc.balanceOf(pocket)` before the anchor.
    pub usdc_balance: U256,
    /// `usds.balanceOf(psm)` before the anchor.
    pub usds_balance: U256,
    /// `susds.balanceOf(psm)` before the anchor.
    pub susds_balance: U256,
}

impl Config {
    /// Parses the `serde_qs` params string. Fails on a missing, unknown or malformed key.
    pub fn parse(params: &str) -> Result<Self> {
        serde_qs::from_str(params).context("parsing substreams params")
    }

    pub fn component_id(&self) -> String {
        format!("{:#x}", self.psm)
    }
}

/// Which logs of a block the package applies to the component.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Tracking<'a> {
    /// A block before the anchor block: none.
    Off,
    /// The anchor block: the logs from the anchor transaction on.
    From(&'a TransactionTrace),
    /// A block after the anchor block: all.
    Whole,
}

impl<'a> Tracking<'a> {
    /// The tracking of `block`. Fails when `block` is the anchor block but holds no successful
    /// transaction with the hash `creation_tx`.
    pub(crate) fn of(config: &Config, block: &'a Block) -> Result<Self> {
        if block.number < config.creation_block {
            return Ok(Tracking::Off);
        }
        if block.number > config.creation_block {
            return Ok(Tracking::Whole);
        }
        block
            .transactions()
            .find(|tx| tx.hash == config.creation_tx.as_slice())
            .map(Tracking::From)
            .ok_or_else(|| {
                anyhow!("creation tx {} not found in block {}", config.creation_tx, block.number)
            })
    }

    /// Whether the log at `ordinal` is applied.
    pub(crate) fn covers(self, ordinal: u64) -> bool {
        match self {
            Tracking::Off => false,
            Tracking::From(anchor) => ordinal >= anchor.begin_ordinal,
            Tracking::Whole => true,
        }
    }

    pub(crate) fn is_off(self) -> bool {
        matches!(self, Tracking::Off)
    }
}

/// An unsigned integer as minimal big-endian bytes (`[0]` for zero). Every integer attribute and
/// balance the package emits uses this encoding.
pub(crate) fn uint_bytes(value: &BigInt) -> Vec<u8> {
    value.to_bytes_be().1
}

pub(crate) fn u256_to_bigint(value: &U256) -> BigInt {
    BigInt::from_unsigned_bytes_be(&value.to_be_bytes::<32>())
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{address, b256};

    use super::*;
    use crate::testing::{block, hash, tx, BASE_PARAMS, CREATION_TX};

    #[test]
    fn test_parse_reads_every_base_param() {
        let config = Config::parse(BASE_PARAMS).expect("valid params");
        assert_eq!(config.component_id(), "0x1601843c5e9bc251a3272907010afa41fa18347e");
        assert_eq!(config.psm, address!("1601843c5e9bc251a3272907010afa41fa18347e"));
        assert_eq!(config.oracle, address!("65d946e533748a998b1f0e430803e39a6388f7a1"));
        assert_eq!(config.usdc, address!("833589fcd6edb6e08f4c7c32d4f71b54bda02913"));
        assert_eq!(config.usds, address!("820c137fa70c8691f0e44dc420a5e53c168921dc"));
        assert_eq!(config.susds, address!("5875eee11cf8398102fdad704c9e96607675467a"));
        assert_eq!(config.creation_block, 21452622);
        assert_eq!(
            config.creation_tx,
            b256!("8c26f8f3e655ee78ed291b5ddccc5ec5e3634d98dded06c63a536042da319c3a")
        );
        assert_eq!(config.pocket, address!("1601843c5e9bc251a3272907010afa41fa18347e"));
        // Decimal ray values wider than u64 parse exactly.
        assert_eq!(config.ssr.to_string(), "1000000001996917783620820123");
        assert_eq!(config.chi.to_string(), "1005758693910085918655622446");
        assert_eq!(config.rho, U256::from(1729514699u64));
        assert_eq!(config.usdc_balance, U256::ZERO);
        assert_eq!(config.usds_balance, U256::ZERO);
        assert_eq!(config.susds_balance, U256::ZERO);
    }

    #[test]
    fn test_parse_rejects_an_unknown_param() {
        let err = Config::parse(&format!("{BASE_PARAMS}&fee=1")).unwrap_err();
        assert!(format!("{err:#}").contains("unknown field `fee`"), "{err:#}");
    }

    #[test]
    fn test_parse_rejects_a_missing_param() {
        let err = Config::parse(&BASE_PARAMS.replace("&rho=1729514699", "")).unwrap_err();
        assert!(format!("{err:#}").contains("missing field `rho`"), "{err:#}");
    }

    #[test]
    fn test_uint_bytes_are_minimal_big_endian() {
        assert_eq!(uint_bytes(&BigInt::from(0)), vec![0u8]);
        assert_eq!(uint_bytes(&BigInt::from(0x0102)), vec![1u8, 2]);
        // 1729514699 = 0x67164ccb
        let rho = u256_to_bigint(&U256::from(1729514699u64));
        assert_eq!(uint_bytes(&rho), vec![0x67, 0x16, 0x4c, 0xcb]);
    }

    #[test]
    fn test_tracking_of_the_anchor_block_starts_at_the_anchor_transaction() {
        let config = Config::parse(BASE_PARAMS).unwrap();
        let creation = block(
            21452622,
            vec![
                tx(hash(1), 0, 3, 39, vec![]),
                tx(CREATION_TX, 1, 40, 89, vec![]),
                tx(hash(2), 2, 90, 99, vec![]),
            ],
        );
        let tracking = Tracking::of(&config, &creation).unwrap();
        let Tracking::From(anchor) = tracking else {
            panic!("expected From, got {tracking:?}");
        };
        assert_eq!(anchor.hash, CREATION_TX.to_vec());
        assert!(!tracking.covers(39));
        assert!(tracking.covers(40));
    }

    #[test]
    fn test_tracking_by_block_number() {
        let config = Config::parse(BASE_PARAMS).unwrap();
        let later = block(21452623, vec![]);
        assert!(matches!(Tracking::of(&config, &later).unwrap(), Tracking::Whole));
        let earlier = block(21452621, vec![]);
        let off = Tracking::of(&config, &earlier).unwrap();
        assert!(off.is_off());
        assert!(!off.covers(0));
    }

    #[test]
    fn test_tracking_fails_without_the_anchor_transaction() {
        let config = Config::parse(BASE_PARAMS).unwrap();
        let creation = block(21452622, vec![tx(hash(1), 0, 3, 39, vec![])]);
        let err = Tracking::of(&config, &creation).unwrap_err();
        assert_eq!(
            err.to_string(),
            "creation tx 0x8c26f8f3e655ee78ed291b5ddccc5ec5e3634d98dded06c63a536042da319c3a not \
             found in block 21452622"
        );
    }
}
