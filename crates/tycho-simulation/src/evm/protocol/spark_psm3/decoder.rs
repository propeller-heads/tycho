use std::{collections::HashMap, str::FromStr};

use alloy::primitives::U256;
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use super::state::{decode_pocket, decode_uint, Holding, SparkPsm3State, SusdsData};
use crate::protocol::{
    errors::InvalidSnapshotError,
    models::{DecoderContext, TryFromWithBlock},
};

impl TryFromWithBlock<ComponentWithState, BlockHeader> for SparkPsm3State {
    type Error = InvalidSnapshotError;

    /// Decodes a `spark_psm3` component: its id is the PSM's address, its tokens are
    /// `[USDC, USDS, sUSDS]` in that order, its attributes are the oracle's `ssr`, `chi` and `rho`
    /// (unsigned big-endian) and the 20-byte `pocket`, and it carries a balance for each token.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        all_tokens: &HashMap<Bytes, Token>,
        _decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let id = &snapshot.component.id;
        let psm = Bytes::from_str(id)
            .ok()
            .filter(|psm| psm.len() == 20)
            .ok_or_else(|| {
                InvalidSnapshotError::ValueError(format!(
                    "component id {id} is not a 20-byte address"
                ))
            })?;

        let attribute = |name: &str| -> Result<&Bytes, InvalidSnapshotError> {
            snapshot
                .state
                .attributes
                .get(name)
                .ok_or_else(|| InvalidSnapshotError::MissingAttribute(name.to_string()))
        };
        let oracle = SusdsData {
            ssr: decode_uint("ssr", attribute("ssr")?).map_err(InvalidSnapshotError::ValueError)?,
            chi: decode_uint("chi", attribute("chi")?).map_err(InvalidSnapshotError::ValueError)?,
            rho: decode_uint("rho", attribute("rho")?).map_err(InvalidSnapshotError::ValueError)?,
        };
        let pocket =
            decode_pocket(attribute("pocket")?).map_err(InvalidSnapshotError::ValueError)?;

        let [usdc, usds, susds] = <[Bytes; 3]>::try_from(snapshot.component.tokens.clone())
            .map_err(|tokens| {
                InvalidSnapshotError::ValueError(format!(
                    "component {id} has {} tokens, not [USDC, USDS, sUSDS]",
                    tokens.len()
                ))
            })?;
        let holding = |address: Bytes| -> Result<Holding, InvalidSnapshotError> {
            let token = all_tokens
                .get(&address)
                .cloned()
                .ok_or_else(|| {
                    InvalidSnapshotError::ValueError(format!("unknown token {address}"))
                })?;
            // The package seeds every balance at creation, so a missing one means a corrupt or
            // stale snapshot, not a zero balance.
            let raw = snapshot
                .state
                .balances
                .get(&address)
                .ok_or_else(|| {
                    InvalidSnapshotError::ValueError(format!(
                        "missing balance for token {address} on component {id}"
                    ))
                })?;
            let balance = U256::try_from_be_slice(raw).ok_or_else(|| {
                InvalidSnapshotError::ValueError(format!(
                    "balance {raw} of token {address} does not fit 256 bits"
                ))
            })?;
            Ok(Holding { token, balance })
        };

        // Seeded from the observed header; `apply_block` moves it to the execution block before
        // the state is quoted.
        Ok(SparkPsm3State::new(
            id.to_string(),
            psm,
            pocket,
            holding(usdc)?,
            holding(usds)?,
            holding(susds)?,
            oracle,
            block.timestamp,
        ))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use tycho_common::{
        models::{
            protocol::{ProtocolComponent, ProtocolComponentState},
            Chain,
        },
        simulation::protocol_sim::ProtocolSim,
    };

    use super::*;

    const PSM: &str = "0x1601843c5e9bc251a3272907010afa41fa18347e";
    const USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
    const USDS: &str = "0x820c137fa70c8691f0e44dc420a5e53c168921dc";
    const SUSDS: &str = "0x5875eee11cf8398102fdad704c9e96607675467a";

    fn all_tokens() -> HashMap<Bytes, Token> {
        [(USDC, "USDC", 6), (USDS, "USDS", 18), (SUSDS, "sUSDS", 18)]
            .into_iter()
            .map(|(address, symbol, decimals)| {
                let address = Bytes::from_str(address).unwrap();
                let token =
                    Token::new(&address, symbol, decimals, 0, &[Some(50_000)], Chain::Base, 100);
                (address, token)
            })
            .collect()
    }

    /// The Base test's component at block 28017950: the attributes the integration test expects
    /// and the custodian balances there.
    fn snapshot() -> ComponentWithState {
        let attribute = |hex: &str| Bytes::from_str(hex).unwrap();
        ComponentWithState {
            state: ProtocolComponentState {
                component_id: PSM.to_string(),
                attributes: HashMap::from([
                    ("ssr".to_string(), attribute("0x033b2e3cb32f424693241a53")),
                    ("chi".to_string(), attribute("0x0360544526a5928bbf482d63")),
                    ("rho".to_string(), attribute("0x67e16583")),
                    ("pocket".to_string(), attribute(PSM)),
                ]),
                balances: HashMap::from([
                    (attribute(USDC), attribute("0x0f4240")),
                    (attribute(USDS), attribute("0x0de0b6b3a7640000")),
                    (attribute(SUSDS), attribute("0x0de0b6b3a7640000")),
                ]),
            },
            component: ProtocolComponent {
                id: PSM.to_string(),
                tokens: [USDC, USDS, SUSDS]
                    .iter()
                    .map(|t| Bytes::from_str(t).unwrap())
                    .collect(),
                ..Default::default()
            },
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    async fn decode(snapshot: ComponentWithState) -> Result<SparkPsm3State, InvalidSnapshotError> {
        let header =
            BlockHeader { number: 28_017_950, timestamp: 1_742_825_253, ..Default::default() };
        SparkPsm3State::try_from_with_header(
            snapshot,
            header,
            &HashMap::new(),
            &all_tokens(),
            &DecoderContext::default(),
        )
        .await
    }

    #[tokio::test]
    async fn decodes_the_indexed_component() {
        let state = decode(snapshot()).await.unwrap();
        let tokens = all_tokens();
        let usdc = &tokens[&Bytes::from_str(USDC).unwrap()];
        let usds = &tokens[&Bytes::from_str(USDS).unwrap()];
        let (max_in, max_out) = state
            .get_limits(usds.address.clone(), usdc.address.clone())
            .unwrap();
        // 1 USDC (1e6) at the pocket takes at most (1e6 + 1) * 1e12 - 1 USDS-wei of input.
        assert_eq!(max_in, num_bigint::BigUint::from(1_000_000_999_999_999_999u64));
        assert_eq!(max_out, num_bigint::BigUint::from(1_000_000u32));
        // `0x033b2e3cb32f424693241a53` is the ssr set at Base block 28017850.
        assert!(
            state
                .spot_price(&tokens[&Bytes::from_str(SUSDS).unwrap()], usds)
                .unwrap() >
                1.04
        );
    }

    #[rstest]
    #[case::ssr("ssr")]
    #[case::chi("chi")]
    #[case::rho("rho")]
    #[case::pocket("pocket")]
    #[tokio::test]
    async fn a_missing_attribute_errors(#[case] name: &str) {
        let mut snapshot = snapshot();
        snapshot.state.attributes.remove(name);
        let err = decode(snapshot).await.unwrap_err();
        assert!(
            matches!(err, InvalidSnapshotError::MissingAttribute(ref missing) if missing == name)
        );
    }

    #[rstest]
    #[case::ssr_wider_than_u128("ssr", vec![1u8; 17])]
    #[case::rho_wider_than_u64("rho", vec![1u8; 9])]
    #[case::pocket_of_32_bytes("pocket", vec![0u8; 32])]
    #[tokio::test]
    async fn an_attribute_of_the_wrong_width_errors(#[case] name: &str, #[case] value: Vec<u8>) {
        let mut snapshot = snapshot();
        snapshot
            .state
            .attributes
            .insert(name.to_string(), Bytes::from(value));
        assert!(matches!(decode(snapshot).await, Err(InvalidSnapshotError::ValueError(_))));
    }

    #[tokio::test]
    async fn a_missing_balance_errors() {
        let mut snapshot = snapshot();
        snapshot
            .state
            .balances
            .remove(&Bytes::from_str(SUSDS).unwrap());
        assert!(matches!(decode(snapshot).await, Err(InvalidSnapshotError::ValueError(_))));
    }

    #[tokio::test]
    async fn a_component_without_three_tokens_errors() {
        let mut snapshot = snapshot();
        snapshot.component.tokens.pop();
        assert!(matches!(decode(snapshot).await, Err(InvalidSnapshotError::ValueError(_))));
    }

    #[tokio::test]
    async fn an_id_that_is_not_an_address_errors() {
        let mut snapshot = snapshot();
        snapshot.component.id = "psm3".to_string();
        assert!(matches!(decode(snapshot).await, Err(InvalidSnapshotError::ValueError(_))));
    }
}
