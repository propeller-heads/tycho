use substreams::scalar::BigInt;
use tycho_substreams::{
    attributes::json_deserialize_address_list, entrypoint::create_entrypoint,
    models::entry_point_params::TraceData, prelude::*,
};

use crate::{consts::ZERO_ADDRESS, params::ProtocolParams};

/// `balanceOf(address)`
const BALANCE_OF_SELECTOR: [u8; 4] = [0x70, 0xa0, 0x82, 0x31];

/// Whether simulating `component` needs contracts that only Dynamic Contract Indexing tracks.
///
/// These are the components `map_protocol_changes` emits entrypoints for, and the pools whose
/// rates come from a contract the package never indexes itself:
/// - `rebase_tokens`: the pool reads `balanceOf` on its tokens (see [`live_balance_tokens`]);
/// - `base_pool`: a metapool prices its last coin from the base pool's virtual price;
/// - a non-zero `asset_types` entry: the rate comes from an oracle (1) or an ERC4626 vault (3), or
///   the pool reads `balanceOf` on all its coins (2);
/// - `set_oracle`: the pool's oracle is set after creation;
/// - an rUSDY or stETH coin: the pool calls the token's blocklist or pause state.
///
/// Keep this in sync with the entrypoints `map_protocol_changes` emits, and add a case for each new
/// kind to the `every_entrypoint_kind_needs_dci` test. Without DCI these pools would simulate
/// against contracts the indexer never saw, so `map_components` drops them when `dci_enabled` is
/// false.
pub fn requires_dci(component: &ProtocolComponent, params: &ProtocolParams) -> bool {
    let attribute = |name: &str| {
        component
            .static_att
            .iter()
            .find(|att| att.name == name)
            .map(|att| att.value.as_slice())
    };

    if attribute("rebase_tokens").is_some() || attribute("base_pool").is_some() {
        return true;
    }
    if attribute("set_oracle") == Some([1u8].as_slice()) {
        return true;
    }
    if attribute("asset_types").is_some_and(has_non_standard_asset) {
        return true;
    }
    let dci_coins: Vec<[u8; 20]> = [params.rusdy, params.steth]
        .into_iter()
        .filter(|address| *address != ZERO_ADDRESS)
        .collect();
    attribute("coins").is_some_and(|coins| {
        json_deserialize_address_list(coins)
            .iter()
            .any(|coin| {
                dci_coins
                    .iter()
                    .any(|dci_coin| coin.as_slice() == dci_coin)
            })
    })
}

/// The Curve asset type of each coin of `component`: 0 standard, 1 oracle, 2 rebasing, 3 ERC4626.
/// `None` for a pool without the `asset_types` attribute.
///
/// # Panics
///
/// Panics if the attribute is not a JSON list of hex strings.
pub fn asset_types(component: &ProtocolComponent) -> Option<Vec<BigInt>> {
    let attribute = component
        .static_att
        .iter()
        .find(|att| att.name == "asset_types")?;
    let types: Vec<String> = serde_json::from_slice(&attribute.value)
        .unwrap_or_else(|e| panic!("Failed to decode asset_types: {e}"));
    let types = types
        .iter()
        .map(|asset_type| {
            let bytes = hex::decode(asset_type.trim_start_matches("0x"))
                .unwrap_or_else(|e| panic!("Invalid hex in asset_types: {e}"));
            BigInt::from_signed_bytes_be(&bytes)
        })
        .collect();
    Some(types)
}

/// The tokens whose `balanceOf(pool)` the pool reads to price a swap, instead of a balance it
/// keeps in its own storage.
///
/// A StableSwap-NG pool with a rebasing coin reads the balance of every coin this way
/// (`_balances()` in its source), so all its coins are returned, not only the `rebase_tokens`. The
/// other pools that read balances this way list each such token in `rebase_tokens`.
fn live_balance_tokens(component: &ProtocolComponent) -> Vec<Vec<u8>> {
    let has_rebasing_coin =
        asset_types(component).is_some_and(|types| types.contains(&BigInt::from(2)));
    let attribute = if has_rebasing_coin { "coins" } else { "rebase_tokens" };
    component
        .static_att
        .iter()
        .find(|att| att.name == attribute)
        .map(|att| json_deserialize_address_list(&att.value))
        .unwrap_or_default()
}

/// An entrypoint for the `balanceOf(pool)` call of each of the [`live_balance_tokens`] of
/// `component`, whose address is `pool`. The pool is the caller, as in a swap.
pub fn live_balance_entrypoints(
    component: &ProtocolComponent,
    pool: &[u8],
) -> Vec<(EntryPoint, EntryPointParams)> {
    live_balance_tokens(component)
        .into_iter()
        .map(|token| {
            let trace_data = TraceData::Rpc(RpcTraceData {
                caller: Some(pool.to_vec()),
                calldata: [&BALANCE_OF_SELECTOR, [0u8; 12].as_slice(), pool].concat(),
            });
            create_entrypoint(token, "balanceOf".to_string(), component.id.clone(), trace_data)
        })
        .collect()
}

/// Whether a JSON list of hex-encoded asset types holds any type other than 0 (a standard ERC20).
/// A list that does not decode counts as non-standard, so an unknown pool is dropped rather than
/// simulated without its rate contracts.
fn has_non_standard_asset(asset_types: &[u8]) -> bool {
    let Ok(types) = serde_json::from_slice::<Vec<String>>(asset_types) else {
        return true;
    };
    types.iter().any(|asset_type| {
        hex::decode(asset_type.trim_start_matches("0x"))
            .map_or(true, |bytes| bytes.iter().any(|byte| *byte != 0))
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::params::test_params;

    const STETH: [u8; 20] = [0xae; 20];
    const PLAIN_COINS: &[u8] = br#"["0x4200000000000000000000000000000000000006","0xdbfefd2e8460a6ee4955a68582f85708baea60a3"]"#;
    const ZERO_COIN: &[u8] = br#"["0x0000000000000000000000000000000000000000","0x4200000000000000000000000000000000000006"]"#;

    fn params() -> ProtocolParams {
        ProtocolParams { steth: STETH, ..test_params() }
    }

    fn component(static_att: &[(&str, &[u8])]) -> ProtocolComponent {
        ProtocolComponent {
            id: "0x302a94e3c28c290eaf2a4605fc52e11eb915f378".to_string(),
            static_att: static_att
                .iter()
                .map(|(name, value)| Attribute {
                    name: name.to_string(),
                    value: value.to_vec(),
                    change: ChangeType::Creation.into(),
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn plain_pool_with_standard_assets_needs_no_dci() {
        let pool = component(&[
            ("coins", PLAIN_COINS),
            ("asset_types", br#"["0x00","0x00"]"#),
            ("set_oracle", &[0u8]),
        ]);
        assert!(!requires_dci(&pool, &params()));
    }

    #[test]
    fn crypto_pool_without_asset_types_needs_no_dci() {
        assert!(!requires_dci(&component(&[("coins", PLAIN_COINS)]), &params()));
    }

    #[test]
    fn zero_coin_needs_no_dci_when_rusdy_and_steth_are_unset() {
        let pool = component(&[("coins", ZERO_COIN)]);
        assert!(!requires_dci(&pool, &test_params()));
    }

    const RUSDY: [u8; 20] = [0xaf; 20];
    const STETH_COINS: &[u8] = br#"["0x4200000000000000000000000000000000000006","0xaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeae"]"#;
    const RUSDY_COINS: &[u8] = br#"["0x4200000000000000000000000000000000000006","0xafafafafafafafafafafafafafafafafafafafaf"]"#;

    /// One case per kind of entrypoint `map_protocol_changes` emits. A new entrypoint kind adds a
    /// case here and a condition in `requires_dci`.
    #[rstest]
    #[case::rebase_tokens_balance_of(&[("coins", PLAIN_COINS), ("rebase_tokens", PLAIN_COINS)])]
    #[case::metapool_base_pool_virtual_price(&[("coins", PLAIN_COINS), ("base_pool", b"0x1234")])]
    #[case::rusdy_blocklist(&[("coins", RUSDY_COINS)])]
    #[case::steth_is_stopped(&[("coins", STETH_COINS)])]
    #[case::oracle_asset_type(&[("coins", PLAIN_COINS), ("asset_types", br#"["0x00","0x01"]"#)])]
    #[case::erc4626_asset_type(&[("coins", PLAIN_COINS), ("asset_types", br#"["0x00","0x03"]"#)])]
    #[case::oracle_set_after_creation(&[("coins", PLAIN_COINS), ("set_oracle", &[1u8])])]
    #[case::rebasing_asset_type(&[("coins", PLAIN_COINS), ("asset_types", br#"["0x02","0x00"]"#)])]
    fn every_entrypoint_kind_needs_dci(#[case] static_att: &[(&str, &[u8])]) {
        let params = ProtocolParams { steth: STETH, rusdy: RUSDY, ..test_params() };
        assert!(requires_dci(&component(static_att), &params));
    }

    const LINK: [u8; 20] = [0x51; 20];
    const STLINK: [u8; 20] = [0xb8; 20];
    const LINK_COINS: &[u8] = br#"["0x5151515151515151515151515151515151515151","0xb8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8"]"#;
    const STLINK_LIST: &[u8] = br#"["0xb8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8"]"#;

    #[rstest]
    // A StableSwap-NG pool with one rebasing coin reads both balances.
    #[case::ng_with_a_rebasing_coin(
        &[("coins", LINK_COINS), ("asset_types", br#"["0x00","0x02"]"#), ("rebase_tokens", STLINK_LIST)],
        vec![LINK, STLINK]
    )]
    // The core factory sets `rebase_tokens` from the implementation index, not from the types.
    #[case::rebasing_type_without_rebase_tokens(
        &[("coins", LINK_COINS), ("asset_types", br#"["0x00","0x02"]"#)],
        vec![LINK, STLINK]
    )]
    #[case::older_pool_with_rebase_tokens(
        &[("coins", LINK_COINS), ("rebase_tokens", STLINK_LIST)],
        vec![STLINK]
    )]
    #[case::ng_without_a_rebasing_coin(
        &[("coins", LINK_COINS), ("asset_types", br#"["0x00","0x03"]"#)],
        vec![]
    )]
    #[case::crypto_pool(&[("coins", LINK_COINS)], vec![])]
    fn live_balance_tokens_of_each_pool_kind(
        #[case] static_att: &[(&str, &[u8])],
        #[case] expected: Vec<[u8; 20]>,
    ) {
        assert_eq!(live_balance_tokens(&component(static_att)), expected);
    }

    /// The entrypoints must reach the balance of the coin that does not rebase too: without it that
    /// balance is not indexed, and the pool fails to decode in a simulation.
    #[test]
    fn rebasing_ng_pool_traces_the_balance_of_every_coin() {
        let pool = [0x7e; 20];
        let component = component(&[
            ("coins", LINK_COINS),
            ("asset_types", br#"["0x00","0x02"]"#),
            ("rebase_tokens", STLINK_LIST),
        ]);

        let entrypoints = live_balance_entrypoints(&component, &pool);

        let mut calldata = hex::decode("70a08231000000000000000000000000").unwrap();
        calldata.extend(pool);
        assert_eq!(entrypoints.len(), 2);
        for ((entrypoint, params), token) in entrypoints.iter().zip([LINK, STLINK]) {
            assert_eq!(entrypoint.target, token);
            assert_eq!(entrypoint.signature, "balanceOf");
            assert_eq!(params.entrypoint_id, entrypoint.id);
            assert_eq!(params.component_id, Some(component.id.clone()));
            assert_eq!(
                params.trace_data,
                Some(TraceData::Rpc(RpcTraceData {
                    caller: Some(pool.to_vec()),
                    calldata: calldata.clone(),
                }))
            );
        }
    }

    #[test]
    fn undecodable_asset_types_need_dci() {
        let pool = component(&[("coins", PLAIN_COINS), ("asset_types", b"not json")]);
        assert!(requires_dci(&pool, &params()));
    }
}
