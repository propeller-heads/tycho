use anyhow::{Context, Result};
use serde::Deserialize;

const PARAMS_SEPERATOR: &str = "#";

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PoolParams {
    pub address: String,
    pub block: u64,
    pub tx_hash: String,
    pub asset: String,
    pub static_attribute_keys: Option<Vec<String>>,
    pub static_attribute_vals: Option<Vec<String>>,
    /// DCI entrypoints traced in addition to the standard ERC4626 ones. The Readme's
    /// "Entrypoints" section says when a vault needs one.
    #[serde(default)]
    pub extra_entrypoints: Vec<ExtraEntrypoint>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExtraEntrypoint {
    /// Names the entrypoint; the tracer calls `calldata`, whose selector it must match.
    pub(crate) signature: String,
    #[serde(with = "hex")]
    pub(crate) calldata: Vec<u8>,
}

impl PoolParams {
    /// The id of the vault's component: its address.
    pub fn component_id(&self) -> String {
        format!("0x{}", self.address)
    }

    pub fn parse_params(params: &str) -> Result<Vec<PoolParams>> {
        let mut result = Vec::new();
        for param in params.split(PARAMS_SEPERATOR) {
            let pool: PoolParams = serde_qs::from_str(param)
                .with_context(|| format!("Failed to parse pool params: {param}"))?;
            result.push(pool);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    const SUBSTREAMS_YAML: &str = include_str!("../substreams.yaml");

    #[test]
    fn test_decode_configured_params() {
        let params = SUBSTREAMS_YAML
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("map_protocol_components: &vaults '")
            })
            .and_then(|line| line.strip_suffix('\''))
            .expect("substreams.yaml anchors the vault params on map_protocol_components");

        let pools = PoolParams::parse_params(params).unwrap();

        let configured: Vec<(&str, Vec<&str>)> = pools
            .iter()
            .map(|pool| {
                let signatures = pool
                    .extra_entrypoints
                    .iter()
                    .map(|entrypoint| entrypoint.signature.as_str())
                    .collect();
                (pool.address.as_str(), signatures)
            })
            .collect();
        assert_eq!(
            configured,
            [
                ("28b3a8fb53b741a8fd78c0fb9a6b2393d896a43d", vec!["vsr()"]), // spUSDC
                ("e2e7a17dff93280dec073c995595155283e3c372", vec!["vsr()"]), // spUSDT
                ("fe6eb3b609a7c8352a241f7f3a21cea4e9209b8f", vec!["vsr()"]), // spETH
                ("a3931d71877c0e7a3148cb7eb4463524fec27fbd", vec!["ssr()"]), // sUSDS
                ("bc65ad17c5c0a2a4d159fa5a503f4992c7b545fe", vec!["ssr()"]), // sUSDC
                ("83f20f44975d03b1b09e64809b757c47f942beea", vec![]),        // sDAI
                ("99cd4ec3f88a45940936f469e4bb72a2a701eeb9", vec!["str()"]), // stUSDS
            ]
        );
        for entrypoint in pools
            .iter()
            .flat_map(|pool| &pool.extra_entrypoints)
        {
            assert_eq!(
                entrypoint.calldata[..4],
                selector(&entrypoint.signature),
                "calldata of {} starts with another selector",
                entrypoint.signature
            );
        }
    }

    /// The 4-byte selector of a signature such as `balanceOf(address)`.
    fn selector(signature: &str) -> [u8; 4] {
        let (name, args) = signature
            .strip_suffix(')')
            .and_then(|rest| rest.split_once('('))
            .expect("a signature of the form name(args)");
        let params: Vec<ethabi::ParamType> = args
            .split(',')
            .filter(|arg| !arg.is_empty())
            .map(|arg| ethabi::param_type::Reader::read(arg).expect("a Solidity type"))
            .collect();
        ethabi::short_signature(name, &params)
    }

    #[test]
    fn test_decode_extra_entrypoints_in_order() {
        let params = "address=99cd&tx_hash=719e&asset=dc03&block=1&extra_entrypoints[0][signature]=str()&extra_entrypoints[0][calldata]=c15bae84&extra_entrypoints[1][signature]=chi()&extra_entrypoints[1][calldata]=c92aecc4";

        let pools = PoolParams::parse_params(params).unwrap();

        assert_eq!(
            pools[0].extra_entrypoints,
            vec![
                ExtraEntrypoint {
                    signature: "str()".to_string(),
                    calldata: hex::decode("c15bae84").unwrap()
                },
                ExtraEntrypoint {
                    signature: "chi()".to_string(),
                    calldata: hex::decode("c92aecc4").unwrap()
                },
            ]
        );
    }

    #[test]
    fn test_extra_entrypoints_default_to_empty() {
        let pools =
            PoolParams::parse_params("address=a393&tx_hash=e1be&asset=dc03&block=2").unwrap();

        assert!(pools[0].extra_entrypoints.is_empty());
    }

    #[test]
    fn test_parse_rejects_malformed_params() {
        let vault = "address=99cd&tx_hash=719e&asset=dc03&block=1";
        let cases = [
            ("&extra_entrypoints[0][signature]=str()", "calldata"),
            (
                "&extra_entrypoints[0][signature]=str()&extra_entrypoints[0][calldata]=0xc15bae84",
                "Invalid character",
            ),
            (
                "&extra_entrypoint[0][signature]=str()&extra_entrypoint[0][calldata]=c15bae84",
                "unknown field",
            ),
            (
                "&extra_entrypoints[0][sig]=str()&extra_entrypoints[0][calldata]=c15bae84",
                "unknown field",
            ),
        ];
        for (extra, expected) in cases {
            let err = PoolParams::parse_params(&format!("{vault}{extra}")).unwrap_err();

            assert!(format!("{err:#}").contains(expected), "{extra}: {err:#}");
        }
    }
}
