use std::{collections::HashMap, str::FromStr};

use alloy::primitives::{Address, U256};
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use super::state::{
    decode_balance, AttributeValues, SparkPsm3State, SusdsData, CHI_ATTRIBUTE, POCKET_ATTRIBUTE,
    RHO_ATTRIBUTE, SSR_ATTRIBUTE,
};
use crate::protocol::{
    errors::InvalidSnapshotError,
    models::{DecoderContext, TryFromWithBlock},
};

impl TryFromWithBlock<ComponentWithState, BlockHeader> for SparkPsm3State {
    type Error = InvalidSnapshotError;

    /// Decodes a `spark_psm3` component: its id is the PSM's lowercase address, its tokens are
    /// `[USDC, USDS, sUSDS]` in that order, its attributes are the oracle's `ssr`, `chi` and `rho`
    /// (unsigned big-endian) and the 20-byte `pocket`, and it carries a balance for each token.
    /// The state prices at `block`'s timestamp until `apply_block` moves it to a later observed
    /// block.
    ///
    /// # Errors
    /// `MissingAttribute` for an absent attribute; `ValueError` for an id that is not a lowercase
    /// address, a token list other than three known tokens, a missing or over-wide balance, an
    /// attribute of the wrong width, or a token whose `10 ** decimals` does not fit 256 bits.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        all_tokens: &HashMap<Bytes, Token>,
        _decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let id = &snapshot.component.id;
        let psm = Address::from_str(id)
            .ok()
            .filter(|psm| format!("{psm:#x}") == *id)
            .ok_or_else(|| {
                InvalidSnapshotError::ValueError(format!(
                    "component id {id} is not a lowercase 0x-prefixed address"
                ))
            })?;

        let values = AttributeValues::decode(&snapshot.state.attributes)
            .map_err(InvalidSnapshotError::ValueError)?;
        let missing = |name: &str| InvalidSnapshotError::MissingAttribute(name.to_string());
        let oracle = SusdsData {
            ssr: values
                .ssr
                .ok_or_else(|| missing(SSR_ATTRIBUTE))?,
            chi: values
                .chi
                .ok_or_else(|| missing(CHI_ATTRIBUTE))?,
            rho: values
                .rho
                .ok_or_else(|| missing(RHO_ATTRIBUTE))?,
        };
        let pocket = values
            .pocket
            .ok_or_else(|| missing(POCKET_ATTRIBUTE))?;

        let [usdc, usds, susds] = <[Bytes; 3]>::try_from(snapshot.component.tokens.clone())
            .map_err(|tokens| {
                InvalidSnapshotError::ValueError(format!(
                    "component {id} has {} tokens, not [USDC, USDS, sUSDS]",
                    tokens.len()
                ))
            })?;
        let (usdc, usdc_balance) = token_and_balance(&snapshot, all_tokens, &usdc)?;
        let (usds, usds_balance) = token_and_balance(&snapshot, all_tokens, &usds)?;
        let (susds, susds_balance) = token_and_balance(&snapshot, all_tokens, &susds)?;

        SparkPsm3State::try_new(
            psm,
            pocket,
            [usdc, usds, susds],
            [usdc_balance, usds_balance, susds_balance],
            oracle,
            block.timestamp,
        )
    }
}

/// The token at `address` and the snapshot's balance of it.
///
/// The package seeds every balance at creation, so a missing one means a corrupt or stale
/// snapshot, not a zero balance.
fn token_and_balance(
    snapshot: &ComponentWithState,
    all_tokens: &HashMap<Bytes, Token>,
    address: &Bytes,
) -> Result<(Token, U256), InvalidSnapshotError> {
    let token = all_tokens
        .get(address)
        .cloned()
        .ok_or_else(|| InvalidSnapshotError::ValueError(format!("unknown token {address}")))?;
    let raw = snapshot
        .state
        .balances
        .get(address)
        .ok_or_else(|| {
            InvalidSnapshotError::ValueError(format!(
                "missing balance for token {address} on component {}",
                snapshot.component.id
            ))
        })?;
    let balance = decode_balance(address, raw).map_err(InvalidSnapshotError::ValueError)?;
    Ok((token, balance))
}

#[cfg(test)]
mod tests {
    use num_bigint::BigUint;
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
    /// The timestamp of Base block 28017950.
    const TIMESTAMP: u64 = 1_742_825_247;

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

    fn token(address: &str) -> Token {
        all_tokens()[&Bytes::from_str(address).unwrap()].clone()
    }

    fn uint(value: &str) -> Bytes {
        Bytes::from(
            U256::from_str(value)
                .unwrap()
                .to_be_bytes_trimmed_vec(),
        )
    }

    /// The Base test's component at block 28017950: the attributes the integration test expects
    /// (`getSUSDSData()` and `pocket()` there) and the custodians' `balanceOf` there.
    fn snapshot() -> ComponentWithState {
        ComponentWithState {
            state: ProtocolComponentState {
                component_id: PSM.to_string(),
                attributes: HashMap::from([
                    (
                        SSR_ATTRIBUTE.to_string(),
                        Bytes::from_str("0x033b2e3cb32f424693241a53").unwrap(),
                    ),
                    (
                        CHI_ATTRIBUTE.to_string(),
                        Bytes::from_str("0x0360544526a5928bbf482d63").unwrap(),
                    ),
                    (RHO_ATTRIBUTE.to_string(), Bytes::from_str("0x67e16583").unwrap()),
                    (POCKET_ATTRIBUTE.to_string(), Bytes::from_str(PSM).unwrap()),
                ]),
                balances: HashMap::from([
                    (Bytes::from_str(USDC).unwrap(), uint("14723682269834")),
                    (Bytes::from_str(USDS).unwrap(), uint("43774875900653464259333335")),
                    (Bytes::from_str(SUSDS).unwrap(), uint("38013607875194864265268574")),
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
        let header = BlockHeader { number: 28_017_950, timestamp: TIMESTAMP, ..Default::default() };
        SparkPsm3State::try_from_with_header(
            snapshot,
            header,
            &HashMap::new(),
            &all_tokens(),
            &DecoderContext::default(),
        )
        .await
    }

    /// Quotes and limits at Base block 28017950 match the chain there, so every attribute and
    /// balance landed in its own field: a swapped `ssr` and `chi` would move the sUSDS quote.
    #[tokio::test]
    async fn decodes_the_indexed_component() {
        let state = decode(snapshot()).await.unwrap();
        // `previewSwapExactIn(sUSDS, USDS, 1e24)` at Base 28017950.
        let sold = BigUint::from(10u8).pow(24);
        let quote = state
            .get_amount_out(sold, &token(SUSDS), &token(USDS))
            .unwrap();
        assert_eq!(quote.amount, BigUint::from(1_044_910_463_423_287_864_143_308u128));
        // The USDC balance (14723682269834) takes at most (balance + 1) * 1e12 - 1 USDS-wei.
        let (max_in, max_out) = state
            .get_limits(Bytes::from_str(USDS).unwrap(), Bytes::from_str(USDC).unwrap())
            .unwrap();
        assert_eq!(max_in, BigUint::from(14_723_682_269_834_999_999_999_999u128));
        assert_eq!(max_out, BigUint::from(14_723_682_269_834u64));
        let (_, max_susds) = state
            .get_limits(Bytes::from_str(USDS).unwrap(), Bytes::from_str(SUSDS).unwrap())
            .unwrap();
        assert_eq!(max_susds, BigUint::from(38_013_607_875_194_864_265_268_574u128));
        let (_, max_usds) = state
            .get_limits(Bytes::from_str(SUSDS).unwrap(), Bytes::from_str(USDS).unwrap())
            .unwrap();
        assert_eq!(max_usds, BigUint::from(43_774_875_900_653_464_259_333_335u128));
    }

    #[rstest]
    #[case::ssr(SSR_ATTRIBUTE)]
    #[case::chi(CHI_ATTRIBUTE)]
    #[case::rho(RHO_ATTRIBUTE)]
    #[case::pocket(POCKET_ATTRIBUTE)]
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
    #[case::ssr_wider_than_u128(SSR_ATTRIBUTE, vec![1u8; 17])]
    #[case::rho_wider_than_u64(RHO_ATTRIBUTE, vec![1u8; 9])]
    #[case::pocket_of_32_bytes(POCKET_ATTRIBUTE, vec![0u8; 32])]
    #[tokio::test]
    async fn an_attribute_of_the_wrong_width_errors(#[case] name: &str, #[case] value: Vec<u8>) {
        let mut snapshot = snapshot();
        snapshot
            .state
            .attributes
            .insert(name.to_string(), Bytes::from(value));
        assert!(matches!(decode(snapshot).await, Err(InvalidSnapshotError::ValueError(_))));
    }

    #[rstest]
    #[case::missing_balance(|snapshot: &mut ComponentWithState| {
        snapshot.state.balances.remove(&Bytes::from_str(SUSDS).unwrap());
    })]
    #[case::balance_wider_than_u256(|snapshot: &mut ComponentWithState| {
        snapshot.state.balances.insert(Bytes::from_str(USDC).unwrap(), Bytes::from(vec![1u8; 33]));
    })]
    #[case::two_tokens(|snapshot: &mut ComponentWithState| {
        snapshot.component.tokens.pop();
    })]
    #[case::unknown_token(|snapshot: &mut ComponentWithState| {
        snapshot.component.tokens[2] = Bytes::from_str("0x0000000000000000000000000000000000000001").unwrap();
    })]
    #[case::id_not_an_address(|snapshot: &mut ComponentWithState| {
        snapshot.component.id = "psm3".to_string();
    })]
    #[case::id_not_lowercase(|snapshot: &mut ComponentWithState| {
        snapshot.component.id = "0x1601843c5E9bC251A3272907010AFa41Fa18347E".to_string();
    })]
    #[tokio::test]
    async fn a_malformed_component_errors(#[case] break_it: fn(&mut ComponentWithState)) {
        let mut snapshot = snapshot();
        break_it(&mut snapshot);
        assert!(matches!(decode(snapshot).await, Err(InvalidSnapshotError::ValueError(_))));
    }
}
