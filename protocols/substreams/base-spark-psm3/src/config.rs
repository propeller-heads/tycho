use alloy_primitives::{Address, B256, U256};
use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use substreams::scalar::BigInt;
use substreams_ethereum::pb::eth::v2::{Block, TransactionTrace};

/// Deployment-specific configuration passed through substreams params: the PSM3 instance, its
/// immutable token and rate-provider addresses, the transaction the component is anchored to, and
/// the state just before that transaction.
///
/// The seeds are the values at the anchor: for a production manifest the PSM's deployment
/// transaction (the oracle triple from `getSUSDSData()` at the creation block, zero balances and
/// the PSM as its own pocket); for a test manifest a transaction at the start of the test range.
/// Every event from the anchor transaction on is applied on top of them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The PSM3 contract; its lowercase address is the component id.
    pub psm: Address,
    /// The PSM's `rateProvider()` (an SSRAuthOracle), an immutable of the PSM.
    pub oracle: Address,
    /// The PSM's `usdc()`, `usds()` and `susds()` immutables.
    pub usdc: Address,
    pub usds: Address,
    pub susds: Address,
    /// The block and transaction the component is created in.
    pub creation_block: u64,
    pub creation_tx: B256,
    /// The PSM's `pocket()`, the holder of its USDC, at the anchor.
    pub pocket: Address,
    /// The oracle's `getSUSDSData()` at the anchor: `ssr` and `chi` in ray, `rho` in seconds.
    pub ssr: U256,
    pub chi: U256,
    pub rho: U256,
    /// `usdc.balanceOf(pocket)`, `usds.balanceOf(psm)` and `susds.balanceOf(psm)` at the anchor.
    pub usdc_balance: U256,
    pub usds_balance: U256,
    pub susds_balance: U256,
}

impl Config {
    pub fn parse(params: &str) -> Result<Self> {
        serde_qs::from_str(params).context("parsing substreams params")
    }

    pub fn component_id(&self) -> String {
        format!("{:#x}", self.psm)
    }

    /// The anchor transaction, when `block` is the creation block.
    pub fn creation_tx_in<'a>(&self, block: &'a Block) -> Result<Option<&'a TransactionTrace>> {
        if block.number != self.creation_block {
            return Ok(None);
        }
        block
            .transactions()
            .find(|tx| tx.hash == self.creation_tx.as_slice())
            .map(Some)
            .ok_or_else(|| {
                anyhow!("creation tx {} not found in block {}", self.creation_tx, block.number)
            })
    }
}

/// Which ordinals of a block the component's state follows.
///
/// The component follows the chain once it exists in this run: in the creation block from the
/// anchor transaction on, since the seeds hold the state just before it, and in every later block
/// throughout. The anchors are chosen so that no event the package tracks precedes the anchor
/// transaction in its block (the package README lists the checks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tracking {
    /// The component does not exist in this run.
    Off,
    /// The creation block: logs at or after this ordinal (the anchor transaction's first).
    From(u64),
    /// A block after the creation block.
    Whole,
}

impl Tracking {
    /// `created`: whether the component exists in this run, as the component store says.
    pub fn of(config: &Config, block: &Block, created: bool) -> Result<Self> {
        if !created {
            return Ok(Tracking::Off);
        }
        Ok(match config.creation_tx_in(block)? {
            Some(tx) => Tracking::From(tx.begin_ordinal),
            None => Tracking::Whole,
        })
    }

    pub fn covers(self, ordinal: u64) -> bool {
        match self {
            Tracking::Off => false,
            Tracking::From(first) => ordinal >= first,
            Tracking::Whole => true,
        }
    }
}

/// An unsigned integer as minimal big-endian bytes (`[0]` for zero), the encoding of every integer
/// attribute and balance the package emits.
pub fn uint_bytes(value: &BigInt) -> Vec<u8> {
    value.to_bytes_be().1
}

pub fn u256_to_bigint(value: &U256) -> BigInt {
    BigInt::from_unsigned_bytes_be(&value.to_be_bytes::<32>())
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{address, b256};

    use super::*;
    use crate::{
        testing,
        testing::{hash, BASE_PARAMS, CREATION_TX},
    };

    fn tx(hash: [u8; 32], index: u32, begin: u64, end: u64) -> TransactionTrace {
        testing::tx(hash, index, begin, end, vec![])
    }

    fn block(number: u64, txs: Vec<TransactionTrace>) -> Block {
        testing::block(number, txs)
    }

    #[test]
    fn parses_base_params() {
        let config = Config::parse(BASE_PARAMS).expect("valid params");
        assert_eq!(config.component_id(), "0x1601843c5e9bc251a3272907010afa41fa18347e");
        assert_eq!(config.psm, address!("1601843c5e9bc251a3272907010afa41fa18347e"));
        assert_eq!(config.oracle, address!("65d946e533748a998b1f0e430803e39a6388f7a1"));
        assert_eq!(config.susds, address!("5875eee11cf8398102fdad704c9e96607675467a"));
        assert_eq!(config.creation_block, 21452622);
        assert_eq!(
            config.creation_tx,
            b256!("8c26f8f3e655ee78ed291b5ddccc5ec5e3634d98dded06c63a536042da319c3a")
        );
        // Decimal ray values wider than u64 parse exactly.
        assert_eq!(config.ssr.to_string(), "1000000001996917783620820123");
        assert_eq!(config.chi.to_string(), "1005758693910085918655622446");
        assert_eq!(config.rho, U256::from(1729514699u64));
        assert_eq!(config.usds_balance, U256::ZERO);
    }

    #[test]
    fn rejects_unknown_and_missing_params() {
        let unknown = format!("{BASE_PARAMS}&fee=1");
        assert!(Config::parse(&unknown).is_err());
        let missing = BASE_PARAMS.replace("&rho=1729514699", "");
        assert!(Config::parse(&missing).is_err());
    }

    #[test]
    fn uint_bytes_are_minimal_big_endian() {
        assert_eq!(uint_bytes(&BigInt::from(0)), vec![0u8]);
        assert_eq!(uint_bytes(&BigInt::from(0x0102)), vec![1u8, 2]);
        let rho = u256_to_bigint(&U256::from(1729514699u64));
        assert_eq!(uint_bytes(&rho), vec![0x67, 0x16, 0x4c, 0xcb]);
    }

    #[test]
    fn tracking_starts_at_the_anchor_transaction() {
        let config = Config::parse(BASE_PARAMS).unwrap();
        let creation = block(
            21452622,
            vec![tx(hash(1), 0, 3, 39), tx(CREATION_TX, 1, 40, 89), tx(hash(2), 2, 90, 99)],
        );
        let tracking = Tracking::of(&config, &creation, true).unwrap();
        assert_eq!(tracking, Tracking::From(40));
        assert!(!tracking.covers(39));
        assert!(tracking.covers(40));

        let later = testing::block(21452623, vec![]);
        assert_eq!(Tracking::of(&config, &later, true).unwrap(), Tracking::Whole);
        assert_eq!(Tracking::of(&config, &later, false).unwrap(), Tracking::Off);
        assert!(!Tracking::Off.covers(0));
    }

    #[test]
    fn missing_anchor_transaction_is_an_error() {
        let config = Config::parse(BASE_PARAMS).unwrap();
        let creation = block(21452622, vec![tx(hash(1), 0, 3, 39)]);
        assert!(Tracking::of(&config, &creation, true).is_err());
    }
}
