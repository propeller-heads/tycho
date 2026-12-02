use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result};
use serde::Deserialize;

/// Deployment-specific configuration passed through substreams params: one PSM3 instance, its
/// immutable addresses, its anchor and its seeds.
///
/// The anchor is the transaction the component is created in. The seeds are the state just before
/// it. Readme.md, Anchors, says where each manifest anchors.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    /// The PSM3 contract. Its lowercase address is the component id.
    pub(crate) psm: Address,
    /// The PSM's `rateProvider()` immutable, an SSRAuthOracle.
    pub(crate) oracle: Address,
    /// The PSM's `usdc()` immutable.
    pub(crate) usdc: Address,
    /// The PSM's `usds()` immutable.
    pub(crate) usds: Address,
    /// The PSM's `susds()` immutable.
    pub(crate) susds: Address,
    /// The block of the anchor transaction.
    pub(crate) creation_block: u64,
    /// The hash of the anchor transaction.
    pub(crate) creation_tx: B256,
    /// The PSM's `pocket()`, the holder of its USDC, before the anchor.
    pub(crate) pocket: Address,
    /// The oracle's `getSUSDSData().ssr` before the anchor, in ray per second.
    pub(crate) ssr: U256,
    /// The oracle's `getSUSDSData().chi` before the anchor, in ray.
    pub(crate) chi: U256,
    /// The oracle's `getSUSDSData().rho` before the anchor, in seconds.
    pub(crate) rho: U256,
    /// `usdc.balanceOf(pocket)` before the anchor.
    pub(crate) usdc_balance: U256,
    /// `usds.balanceOf(psm)` before the anchor.
    pub(crate) usds_balance: U256,
    /// `susds.balanceOf(psm)` before the anchor.
    pub(crate) susds_balance: U256,
}

impl Config {
    /// Parses the `serde_qs` params string. Fails on a missing, unknown or malformed key.
    pub(crate) fn parse(params: &str) -> Result<Self> {
        serde_qs::from_str(params).context("parsing substreams params")
    }

    pub(crate) fn component_id(&self) -> String {
        format!("{:#x}", self.psm)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::*;

    #[test]
    fn test_parse_reads_every_base_param() {
        let config = Config::parse(BASE_PARAMS).expect("valid params");
        assert_eq!(config.component_id(), "0x1601843c5e9bc251a3272907010afa41fa18347e");
        assert_eq!(config.psm, Address::from(PSM));
        assert_eq!(config.oracle, Address::from(ORACLE));
        assert_eq!(config.usdc, Address::from(USDC));
        assert_eq!(config.usds, Address::from(USDS));
        assert_eq!(config.susds, Address::from(SUSDS));
        assert_eq!(config.creation_block, 21452622);
        assert_eq!(config.creation_tx, B256::from(CREATION_TX));
        assert_eq!(config.pocket, Address::from(PSM));
        // Decimal ray values wider than u64 parse exactly.
        assert_eq!(config.ssr.to_string(), "1000000001996917783620820123");
        assert_eq!(config.chi.to_string(), "1005758693910085918655622446");
        assert_eq!(config.rho, U256::from(1729514699u64));
        assert_eq!(config.usdc_balance, U256::ZERO);
        assert_eq!(config.usds_balance, U256::ZERO);
        assert_eq!(config.susds_balance, U256::ZERO);
    }

    #[rstest]
    #[case::unknown_param(format!("{BASE_PARAMS}&fee=1"), "unknown field `fee`")]
    #[case::missing_param(BASE_PARAMS.replace("&rho=1729514699", ""), "missing field `rho`")]
    #[case::malformed_seed(BASE_PARAMS.replace("rho=1729514699", "rho=x"), "invalid value: string \"x\"")]
    fn test_parse_rejects_bad_params(#[case] params: String, #[case] expected: &str) {
        let err = Config::parse(&params).unwrap_err();
        assert!(format!("{err:#}").contains(expected), "{err:#}");
    }

    /// The params string and the first `initialBlock` of a manifest.
    fn manifest_params_and_initial_block(manifest: &str) -> (&str, u64) {
        let params = manifest
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("map_protocol_components: &config ")
            })
            .expect("params line")
            .trim_matches('"');
        let initial_block = manifest
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("initialBlock: &start_block ")
            })
            .expect("initialBlock line")
            .parse()
            .expect("numeric initialBlock");
        (params, initial_block)
    }

    const MANIFESTS: [(&str, &str); 4] = [
        ("base-spark-psm3.yaml", include_str!("../base-spark-psm3.yaml")),
        ("arbitrum-spark-psm3.yaml", include_str!("../arbitrum-spark-psm3.yaml")),
        ("test-base-spark-psm3.yaml", include_str!("../test-base-spark-psm3.yaml")),
        ("test-arbitrum-spark-psm3.yaml", include_str!("../test-arbitrum-spark-psm3.yaml")),
    ];

    #[test]
    fn test_every_manifest_starts_at_its_anchor_block() {
        for (name, manifest) in MANIFESTS {
            let (params, initial_block) = manifest_params_and_initial_block(manifest);
            let config = Config::parse(params).unwrap_or_else(|err| panic!("{name}: {err:#}"));
            assert_eq!(initial_block, config.creation_block, "{name}");
        }
    }

    #[rstest]
    #[case::base(include_str!("../base-spark-psm3.yaml"), BASE_PARAMS)]
    #[case::arbitrum(include_str!("../arbitrum-spark-psm3.yaml"), ARBITRUM_PARAMS)]
    fn test_production_manifest_params_equal_the_fixture(
        #[case] manifest: &str,
        #[case] fixture: &str,
    ) {
        let (params, _) = manifest_params_and_initial_block(manifest);
        assert_eq!(params, fixture);
    }
}
