use tycho_substreams::{attributes::json_deserialize_address_list, prelude::*};

use crate::{consts::ZERO_ADDRESS, params::ProtocolParams};

/// Whether simulating `component` needs contracts that only Dynamic Contract Indexing tracks.
///
/// These are the components `map_protocol_changes` emits entrypoints for, and the pools whose
/// rates come from a contract the package never indexes itself:
/// - `rebase_tokens`: the pool reads `balanceOf` on a rebasing token;
/// - `base_pool`: a metapool prices its last coin from the base pool's virtual price;
/// - a non-zero `asset_types` entry: the rate comes from an oracle (1), a rebasing token (2) or an
///   ERC4626 vault (3);
/// - `set_oracle`: the pool's oracle is set after creation;
/// - an rUSDY or stETH coin: the pool calls the token's blocklist or pause state.
///
/// Keep this in sync with the entrypoints `map_protocol_changes` emits. Without DCI these pools
/// would simulate against contracts the indexer never saw, so `map_components` drops them when
/// `dci_enabled` is false.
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
    use super::*;
    use crate::params::parse_curve_params;

    const STETH: &str = "ae7ab96520de3a18e5e111b5eaab095312d7fe84";

    fn params() -> ProtocolParams {
        let query = format!(
            "protocol_params[meta_registry]=&protocol_params[crypto_pool_factory]=\
            &protocol_params[meta_pool_factory]=&protocol_params[crypto_swap_ng_factory]=\
            &protocol_params[tricrypto_factory]=&protocol_params[twocrypto_factory]=\
            &protocol_params[stableswap_factory]=&protocol_params[core_stableswap_factory]=\
            &protocol_params[weth]=&protocol_params[steth]={STETH}&protocol_params[rusdy]=\
            &protocol_params[rusdy_blocklist]=&protocol_params[old_susd]=\
            &protocol_params[new_susd]=&protocol_params[tricrypto_2_lp]=\
            &protocol_params[tricrypto_2_math]=&protocol_params[twocrypto_custom_view]=\
            &protocol_params[twocrypto_custom_math]=&protocol_params[dci_enabled]=false"
        );
        parse_curve_params(&query)
            .unwrap()
            .protocol_params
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

    const PLAIN_COINS: &[u8] = br#"["0x4200000000000000000000000000000000000006","0xdbfefd2e8460a6ee4955a68582f85708baea60a3"]"#;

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
    fn oracle_rebasing_and_erc4626_assets_need_dci() {
        for asset_types in
            [&br#"["0x00","0x01"]"#[..], br#"["0x02","0x00"]"#, br#"["0x00","0x03"]"#]
        {
            let pool = component(&[("coins", PLAIN_COINS), ("asset_types", asset_types)]);
            assert!(requires_dci(&pool, &params()), "{}", String::from_utf8_lossy(asset_types));
        }
    }

    #[test]
    fn undecodable_asset_types_need_dci() {
        let pool = component(&[("coins", PLAIN_COINS), ("asset_types", b"not json")]);
        assert!(requires_dci(&pool, &params()));
    }

    #[test]
    fn rebase_tokens_metapools_and_set_oracle_need_dci() {
        let rebase = component(&[("coins", PLAIN_COINS), ("rebase_tokens", PLAIN_COINS)]);
        let metapool = component(&[("coins", PLAIN_COINS), ("base_pool", b"0x1234")]);
        let set_oracle = component(&[("coins", PLAIN_COINS), ("set_oracle", &[1u8])]);
        for pool in [rebase, metapool, set_oracle] {
            assert!(requires_dci(&pool, &params()));
        }
    }

    #[test]
    fn steth_coin_needs_dci() {
        let coins = format!(r#"["0x0000000000000000000000000000000000000000","0x{STETH}"]"#);
        let pool = component(&[("coins", coins.as_bytes())]);
        assert!(requires_dci(&pool, &params()));
    }
}
