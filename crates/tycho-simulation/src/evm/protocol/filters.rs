use std::collections::HashMap;

use tracing::debug;
use tycho_client::feed::synchronizer::ComponentWithState;
use tycho_common::Bytes;

pub use crate::evm::protocol::{
    ekubo_v3::{
        filter_fn as ekubo_v3_extension_filter,
        filter_fn_with_signed_exclusive_swap as ekubo_v3_extension_filter_with_signed_exclusive_swap,
    },
    uniswap_v4::dynamic_fee_filter_fn as uniswap_v4_dynamic_fee_pool_filter,
};

/// Filters out pools that DCI currently fails to find some accounts for
pub fn balancer_v2_pool_filter(component: &ComponentWithState) -> bool {
    const UNSUPPORTED_COMPONENT_IDS: [&str; 6] = [
        "0x848a5564158d84b8a8fb68ab5d004fae11619a5400000000000000000000066a",
        "0x596192bb6e41802428ac943d2f1476c1af25cc0e000000000000000000000659",
        "0x05ff47afada98a98982113758878f9a8b9fdda0a000000000000000000000645",
        "0x265b6d1a6c12873a423c177eba6dd2470f40a3b50001000000000000000003fd",
        "0x9f9d900462492d4c21e9523ca95a7cd86142f298000200000000000000000462",
        "0x42ed016f826165c2e5976fe5bc3df540c5ad0af700000000000000000000058b",
    ];

    if UNSUPPORTED_COMPONENT_IDS.contains(
        &component
            .component
            .id
            .to_lowercase()
            .as_str(),
    ) {
        debug!(
            "Filtering out Balancer pools {} that have missing Accounts after DCI update.",
            component.component.id
        );
        return false;
    }

    true
}

/// Filters out uniswap v4 pools with non-Euler hooks
pub fn uniswap_v4_euler_hook_pool_filter(component: &ComponentWithState) -> bool {
    component
        .component
        .static_attributes
        .get("hook_identifier")
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .is_some_and(|s| s == "euler_v1")
}

/// Filters out uniswap v4 pools with non-Angstrom hooks
pub fn uniswap_v4_angstrom_hook_pool_filter(component: &ComponentWithState) -> bool {
    component
        .component
        .static_attributes
        .get("hook_identifier")
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .is_some_and(|s| s == "angstrom_v1")
}

/// Filters out uniswap v4 pools with Angstrom hooks.
///
/// Encoding an Angstrom swap requires per-block attestations fetched from the Angstrom API,
/// authenticated with `ANGSTROM_API_KEY`. Without the key the swap fails at encoding time —
/// after route selection — so consumers without the key should exclude these pools up front.
/// [`ProtocolStreamBuilder`](crate::evm::stream::ProtocolStreamBuilder) applies this filter to
/// `uniswap_v4_hooks` whenever the key is unset, alongside any filter function the caller passes.
pub fn uniswap_v4_non_angstrom_hook_pool_filter(component: &ComponentWithState) -> bool {
    !uniswap_v4_angstrom_hook_pool_filter(component)
}

pub fn fluid_v1_paused_pools_filter(component: &ComponentWithState) -> bool {
    const PAUSED_POOLS: [&str; 6] = [
        // The components below are properly paused by substreams but the way indexer
        // handles tracing atm wrongly paused all components due to tracing failure. The
        // failure is unrelated to any issues with the protocol itself.
        "0x97479d9c09c7fd333bbfd07e93d4c8a669698ebc",
        "0xd0810e5cf08dcde266ecebef40cad806c7768d72",
        "0xf507a38aaf37339cc3beac4c7a58b17401bdf6bc",
        // The substreams did not detect this component as paused. It still reports
        // a high tvl value.
        "0x2886a01a0645390872a9eb99dae1283664b0c524",
        "0x276084527b801e00db8e4410504f9baf93f72c67",
        // Fluid governance unpaused swaps on this pool, but the pool storage is empty on chain.
        // Keep it blocked until a swap through it is confirmed.
        "0xba9ed8ae94c70ef9aa2cd1045ed473aaa405c6c7",
    ];

    !PAUSED_POOLS.contains(
        &component
            .component
            .id
            .to_lowercase()
            .as_str(),
    )
}

/// Filters `vm:curve` components to those the hybrid `CurveState` can quote correctly.
///
/// Excludes pools with rate-bearing or rebasing coins, unless the pool is on a trusted list. An
/// oracle coin is trusted when its rate provider is on the trusted list, and an ERC4626 coin when
/// its vault is on the trusted list. A pool with rebasing coins is trusted only by its pool id.
/// Such a coin prices through a per-block rate (an oracle, an ERC4626 vault, or an in-place rebase
/// exposed via `stored_rates`) whose source is an external contract. The hybrid reads that rate via
/// VM getters against the locally indexed storage. If DCI does not capture every slot the rate read
/// touches, the hybrid gets a stale or default value and the quote drifts from the on-chain swap
/// (observed up to ~30% on oracle-rate NG pools). Some providers also return an inflated rate to
/// callers that look like a quote.
///
/// Detection uses the substreams' static markers:
/// - `rebase_tokens` — non-empty list of rebasing coins (e.g. stETH, ETHx). A pool carrying it is
///   kept only if its id is on a trusted list.
/// - `asset_types` — per-coin Curve NG asset type encoded as a hex int. Standard coins encode as
///   `"0x"` / `"0x00"`. An oracle coin (`"0x01"`) is kept only if its entry in `oracles` and
///   `method_ids` is a trusted provider. An ERC4626 coin (`"0x03"`) is kept only if its entry in
///   `coins` is a trusted vault. Rebasing (`"0x02"`) coins are always excluded.
pub fn curve_filter(component: &ComponentWithState) -> bool {
    let attrs = &component.component.static_attributes;
    if has_untrusted_rebase_tokens(component) || has_unsupported_asset_type(attrs) {
        debug!(
            "Filtering out curve pool {} with rate-bearing/rebasing coins (unsupported by hybrid)",
            component.component.id
        );
        return false;
    }
    true
}

/// Filters out Killed LiquidityParty pools
///
/// The Substreams module sets a `killed` dynamic attribute (`0x01`) and this
/// filter removes such components from the stream.
/// Attempting a swap on a killed pool will revert.
pub fn liquidityparty_killed_pools_filter(component: &ComponentWithState) -> bool {
    if let Some(killed) = component.state.attributes.get("killed") {
        if killed.to_vec() == [1u8] {
            debug!(
                "Filtering out LiquidityParty pool {} because it is killed",
                component.component.id
            );
            return false;
        }
    }
    true
}

/// Parse a static attribute whose value is the UTF-8 bytes of a JSON array of strings.
fn attr_json_list(attrs: &HashMap<String, Bytes>, key: &str) -> Option<Vec<String>> {
    let text = std::str::from_utf8(attrs.get(key)?.as_ref()).ok()?;
    serde_json::from_str::<Vec<String>>(text).ok()
}

/// True when `key` is a present, non-empty JSON list (the substreams only emits `rebase_tokens`
/// when at least one coin rebases).
fn attr_json_list_non_empty(attrs: &HashMap<String, Bytes>, key: &str) -> bool {
    attr_json_list(attrs, key).is_some_and(|list| !list.is_empty())
}

/// True when the pool lists `rebase_tokens` and is not on the trusted list below.
fn has_untrusted_rebase_tokens(component: &ComponentWithState) -> bool {
    // Pools whose rebasing coins the hybrid quotes correctly. An entry must read each rebasing
    // coin's balance live through `balanceOf(pool)` rather than caching it in pool storage, so
    // the substreams' `balanceOf` DCI entrypoint captures every slot a rebase changes and the pool
    // is re-emitted when it does.
    //
    // The two ETH/stETH pools hold native ETH, which the pool reads as `self.balance`. That balance
    // is only correct from tycho-substreams 0.8.2 (#1544): earlier packages missed ETH sent out of
    // the pool, and the legacy pool's indexed native balance drifted ~299 ETH above the chain.
    //
    // Checked on Ethereum on 2026-10-09: the hybrid quote equalled the pool's `get_dy` to the wei
    // in both directions over 5 ETH swaps (blocks 26152141-26152169), and the 17 slots DCI traces
    // for `balanceOf(pool)` matched the chain at block 26152079. Executed swaps land 1-2 wei
    // under the quote because a stETH transfer rounds down to whole shares; `get_dy` does not
    // model that either.
    //
    // LINK/stLINK is not listed: a StableSwap-NG pool with a rebasing coin reads every coin's
    // balance through `balanceOf(pool)`, but the substreams traces that call only for the coins
    // that rebase. The indexed storage has no LINK balance, so the hybrid cannot decode the pool.
    const TRUSTED_REBASE_POOLS: [&str; 3] = [
        // Lido ETH/stETH, the legacy StableSwap pool.
        "0xdc24316b9ae028f1497c275eb9192a3ea0f67022",
        // ETH/stETH-ng, a plain pool from the meta pool factory.
        "0x21e27a5e5513d6e65c4f830167390997aa84843a",
        // stETH/frxETH, a plain pool from the meta pool factory. Its `rebase_tokens` has both
        // coins, so both balances are traced.
        "0x4d9f9d15101eec665f77210cb999639f760f831e",
    ];

    if !attr_json_list_non_empty(&component.component.static_attributes, "rebase_tokens") {
        return false;
    }
    let id = &component.component.id;
    !TRUSTED_REBASE_POOLS
        .iter()
        .any(|trusted| id.eq_ignore_ascii_case(trusted))
}

/// True when `asset_types` contains a coin the hybrid cannot quote: any non-standard coin other
/// than an oracle coin backed by a trusted rate provider or an ERC4626 coin on the trusted vault
/// list. Each entry is a hex-encoded integer (`"0x"`/`"0x00"` = standard; `"0x01"` oracle,
/// `"0x02"` rebasing, `"0x03"` ERC4626). A pool without `asset_types` has only standard coins.
fn has_unsupported_asset_type(attrs: &HashMap<String, Bytes>) -> bool {
    // Oracle rate providers as `(oracle, method id)` pairs, matched against the pool's `oracles`
    // and `method_ids` static attributes. An entry must return the same rate to a quote as to a
    // swap (no branch on the caller or the gas price, no value set from outside the issuer), and
    // DCI must capture every storage slot the rate read touches, so the pool is re-emitted when
    // the rate changes.
    const TRUSTED_RATE_ORACLES: [(&str, &str); 5] = [
        // weETH `getRate()` on Ethereum: the rate is ether.fi's own share accounting. The
        // weETH/WETH NG pool quoted wei-exact against `get_dy` over 1000 blocks, rate updates
        // included.
        ("0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee", "0x679aefce"),
        // osETH `getRate()` on Ethereum: StakeWise's price feed, which reads the share accounting
        // of its `OsTokenVaultController`.
        ("0x8023518b2192fb5384dadc596765b3dd1cdfe471", "0x679aefce"),
        // rETH `getExchangeRate()` on Ethereum: Rocket Pool's reported ETH balance over the rETH
        // supply. DCI traces the rate again when Rocket Pool replaces the contract it reads.
        // The osETH/rETH NG pool quoted wei-exact against `get_dy` from indexed state at block
        // 18665757, ten days and several updates of both rates after its creation.
        ("0xae78736cd615f374d3085123a210448e74fc6393", "0xe6aa216c"),
        // ETH+ `exchangeRate()` on Ethereum: Reserve's `basketsNeeded` over the ETH+ supply, two
        // slots of the token.
        ("0x0caa3eb22aa22efb7886308942870ba81aaa05c6", "0x3ba0b9a9"),
        // apyUSD `rate()` on Ethereum: the apyUSD vault's `convertToAssets`, times an adjustment
        // of 0.9 to 1.1 that only the admin of that vault can set (1.0 on 2026-12-26). The oracle
        // and the vesting contract behind the vault are not tokens, so DCI indexes all of their
        // storage.
        ("0x4756171ef30754db66885720b84c2caa70d7f53e", "0x2c4e722e"),
    ];

    // ERC4626 coins whose `convertToAssets` the hybrid reads correctly. The pool reads the rate
    // through `stored_rates()`, so DCI must capture every slot that read touches, on every branch.
    //
    // scrvUSD is not listed: once its profit unlock period ends, `convertToAssets` reads
    // `balance_of[vault]`, which DCI does not capture. The rate then reads low by the locked share
    // of the supply (3.7 bps on 2026-10-16).
    const TRUSTED_ERC4626_COINS: [&str; 5] = [
        // sDAI: the rate reads only `pot` (`chi`, `dsr`, `rho`) on every branch. `pot` is not a
        // component token, so DCI indexes all of its storage.
        "0x83f20f44975d03b1b09e64809b757c47f942beea",
        // sUSDS and stUSDS: the rate reads the vault's own `chi`, `rho` and savings rate (`ssr`,
        // `str`). The savings rate is read only when `block.timestamp > rho`, the branch the
        // traces of the Curve pools holding them take.
        "0xa3931d71877c0e7a3148cb7eb4463524fec27fbd",
        "0x99cd4ec3f88a45940936f469e4bb72a2a701eeb9",
        // sUSDe: the rate reads the vault's USDe balance, its share supply and its vesting state.
        // `vestingAmount` is read only while a reward vests, as it did when the DOLA/sUSDe pool
        // was traced. DCI indexes a slot for every pool once one trace has read it.
        "0x9d39a5de30e57443bff2a8307a4256c8797a3497",
        // sfrxUSD: the price per share compounds from the vault's own storage, with no branch
        // that reads another slot.
        "0xcf62f905562626cfcdd2261162a51fd02fc9c5b6",
    ];

    let Some(types) = attr_json_list(attrs, "asset_types") else {
        return false;
    };
    let oracles = attr_json_list(attrs, "oracles").unwrap_or_default();
    let method_ids = attr_json_list(attrs, "method_ids").unwrap_or_default();
    let coins = attr_json_list(attrs, "coins").unwrap_or_default();
    for (index, entry) in types.iter().enumerate() {
        let asset_type = entry
            .trim_start_matches("0x")
            .trim_start_matches('0');
        if asset_type.is_empty() {
            continue;
        }
        if asset_type == "3" {
            let trusted_vault = coins.get(index).is_some_and(|coin| {
                TRUSTED_ERC4626_COINS
                    .iter()
                    .any(|trusted| coin.eq_ignore_ascii_case(trusted))
            });
            if !trusted_vault {
                return true;
            }
            continue;
        }
        let (Some(oracle), Some(method_id)) = (oracles.get(index), method_ids.get(index)) else {
            return true;
        };
        let trusted = TRUSTED_RATE_ORACLES
            .iter()
            .any(|(trusted_oracle, trusted_method_id)| {
                oracle.eq_ignore_ascii_case(trusted_oracle) &&
                    method_id.eq_ignore_ascii_case(trusted_method_id)
            });
        if asset_type != "1" || !trusted {
            return true;
        }
    }
    false
}

/// Filters out ERC4626 vaults that cannot be quoted correctly.
///
/// FIXME: spETH, sUSDS and sUSDC are knowingly left in, and are correct only where `vm:curve` is
/// indexed: its components trace their rate getter at a block where the accrual branch runs,
/// which is what puts `vsr`/`ssr` into the indexed slot set. A deployment without it fails to
/// decode them exactly like the vaults listed below. They stay because consumers route through
/// them, and each one is a whole leg rather than depth — a vault converts at a fixed rate at any
/// size up to its caps — so excluding one takes USDS/sUSDS, USDC/sUSDC or WETH/spETH out of the
/// graph outright. ethereum-erc4626 v0.2.0 fixes this with an entrypoint per vault reading its
/// rate (`vsr()`, `ssr()`, under `extra_entrypoints` in its `params.json`), so the slot is
/// captured whichever branch a conversion takes. Extra entrypoints are emitted only at a vault's
/// first interaction, so the fix reaches an indexer only with its full resync on v0.2.0. Remove
/// this filter once every indexer consumers read from runs it.
pub fn erc4626_filter(component: &ComponentWithState) -> bool {
    const UNSUPPORTED_POOLS: [&str; 2] = [
        // Spark Vault V2 (spUSDC, spUSDT). Their rate is `nowChi()`, which reads `vsr` (slot 4)
        // only on the `block.timestamp > rho` branch. Any deposit/withdraw leaves
        // `rho == block.timestamp`, and entrypoints are traced once, at the component's first
        // one — so the trace takes the `chi` branch and never touches `vsr`. The vault is one
        // of the component's tokens, so DCI indexes only the slots the trace saw: `vsr` reads
        // back as 0, `_rpow(0, dt)` collapses `nowChi()` to 0, and `convertToShares` reverts
        // on the division, so the component fails to decode. Confirmed against production.
        // spETH is not affected: a Curve pool holding it traces `convertToAssets` off a
        // non-drip block, so `vsr` is captured and stays indexed.
        "0x28b3a8fb53b741a8fd78c0fb9a6b2393d896a43d",
        "0xe2e7a17dff93280dec073c995595155283e3c372",
    ];
    !UNSUPPORTED_POOLS.contains(
        &component
            .component
            .id
            .to_lowercase()
            .as_str(),
    )
}

#[cfg(test)]
mod tests {
    use tycho_common::models::protocol::{ProtocolComponent, ProtocolComponentState};

    use super::*;

    fn attrs(pairs: &[(&str, &str)]) -> HashMap<String, Bytes> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), Bytes::from(v.as_bytes().to_vec())))
            .collect()
    }

    fn hooks_component(hook_identifier: Option<&str>) -> ComponentWithState {
        let static_attributes = match hook_identifier {
            Some(id) => attrs(&[("hook_identifier", id)]),
            None => HashMap::new(),
        };
        ComponentWithState {
            state: ProtocolComponentState::new("test_pool", HashMap::new(), HashMap::new()),
            component: ProtocolComponent { static_attributes, ..Default::default() },
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    fn curve_component(static_attributes: &[(&str, &str)]) -> ComponentWithState {
        ComponentWithState {
            state: ProtocolComponentState::new("curve_pool", HashMap::new(), HashMap::new()),
            component: ProtocolComponent {
                static_attributes: attrs(static_attributes),
                ..Default::default()
            },
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    fn erc4626_component(id: &str) -> ComponentWithState {
        ComponentWithState {
            state: ProtocolComponentState::new(id, HashMap::new(), HashMap::new()),
            component: ProtocolComponent { id: id.to_string(), ..Default::default() },
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    #[test]
    fn non_angstrom_filter_excludes_angstrom_pools() {
        assert!(!uniswap_v4_non_angstrom_hook_pool_filter(&hooks_component(Some("angstrom_v1"))));
        assert!(uniswap_v4_non_angstrom_hook_pool_filter(&hooks_component(Some("euler_v1"))));
        assert!(uniswap_v4_non_angstrom_hook_pool_filter(&hooks_component(None)));
    }

    #[test]
    fn curve_keeps_standard_pool() {
        // 3pool-style: no rate markers.
        assert!(curve_filter(&curve_component(&[])));
        // An all-standard NG pool emits asset_types but every entry is zero.
        assert!(curve_filter(&curve_component(&[("asset_types", r#"["0x00","0x00"]"#)])));
    }

    fn oracle_pool(asset_type: &str, oracle: &str, method_id: &str) -> ComponentWithState {
        let asset_types = format!(r#"["0x00","{asset_type}"]"#);
        let oracles = format!(r#"["0x0000000000000000000000000000000000000000","{oracle}"]"#);
        let method_ids = format!(r#"["0x00000000","{method_id}"]"#);
        curve_component(&[
            ("asset_types", asset_types.as_str()),
            ("oracles", oracles.as_str()),
            ("method_ids", method_ids.as_str()),
        ])
    }

    #[rstest::rstest]
    // Checksummed input still matches.
    #[case::weeth("0xCd5fE23C85820F7B72D0926FC9b05b43E359b7ee", "0x679aefce")]
    #[case::eth_plus("0x0caa3eb22aa22efb7886308942870ba81aaa05c6", "0x3ba0b9a9")]
    #[case::apyusd("0x4756171ef30754db66885720b84c2caa70d7f53e", "0x2c4e722e")]
    fn curve_keeps_trusted_oracle_asset_type(#[case] oracle: &str, #[case] method_id: &str) {
        assert!(curve_filter(&oracle_pool("0x01", oracle, method_id)));
    }

    #[test]
    fn curve_excludes_untrusted_rate_coins() {
        let weeth = "0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee";
        // Oracle outside the allowlist.
        assert!(!curve_filter(&oracle_pool(
            "0x01",
            "0x1111111111111111111111111111111111111111",
            "0x679aefce"
        )));
        // Trusted oracle, other method.
        assert!(!curve_filter(&oracle_pool("0x01", weeth, "0x12345678")));
        // A trusted oracle does not make an ERC4626 coin trusted.
        assert!(!curve_filter(&oracle_pool("0x03", weeth, "0x679aefce")));
        // Oracle coin without the oracle attributes.
        assert!(!curve_filter(&curve_component(&[("asset_types", r#"["0x00","0x01"]"#)])));
    }

    fn steth_pool(id: &str) -> ComponentWithState {
        let mut component = curve_component(&[(
            "rebase_tokens",
            r#"["0xae7ab96520de3a18e5e111b5eaab095312d7fe84"]"#,
        )]);
        component.component.id = id.to_string();
        component
    }

    #[test]
    fn curve_excludes_rebase_tokens() {
        // ETH/ETHx exposes a non-empty rebase_tokens list.
        assert!(!curve_filter(&curve_component(&[(
            "rebase_tokens",
            r#"["0xa35b1b31ce002fbf2058d22f30f95d405200a15b"]"#
        )])));
        // A stETH pool outside the trusted list stays out.
        assert!(!curve_filter(&steth_pool("0x1111111111111111111111111111111111111111")));
    }

    #[test]
    fn curve_keeps_trusted_rebase_pools_regardless_of_id_case() {
        assert!(curve_filter(&steth_pool("0xDC24316b9AE028F1497c275EB9192a3Ea0f67022")));
        assert!(curve_filter(&steth_pool("0x21e27a5e5513d6e65c4f830167390997aa84843a")));
        assert!(curve_filter(&steth_pool("0x4d9f9d15101eec665f77210cb999639f760f831e")));
    }

    #[test]
    fn curve_trusted_rebase_pool_still_checks_asset_types() {
        let mut component = steth_pool("0xdc24316b9ae028f1497c275eb9192a3ea0f67022");
        component
            .component
            .static_attributes
            .extend(attrs(&[("asset_types", r#"["0x00","0x03"]"#)]));
        assert!(!curve_filter(&component));
    }

    fn erc4626_coin_pool(coin: &str) -> ComponentWithState {
        let coins = format!(r#"["0x853d955acef822db058eb8505911ed77f175b99e","{coin}"]"#);
        curve_component(&[("asset_types", r#"["0x00","0x03"]"#), ("coins", coins.as_str())])
    }

    #[test]
    fn curve_keeps_oseth_reth_pool() {
        let pool = |oseth_method: &str| {
            let method_ids = format!(r#"["{oseth_method}","0xe6aa216c"]"#);
            curve_component(&[
                ("asset_types", r#"["0x01","0x01"]"#),
                (
                    "oracles",
                    r#"["0x8023518b2192fb5384dadc596765b3dd1cdfe471","0xae78736cd615f374d3085123a210448e74fc6393"]"#,
                ),
                ("method_ids", method_ids.as_str()),
            ])
        };

        assert!(curve_filter(&pool("0x679aefce")));
        // Another method of a trusted oracle is not trusted.
        assert!(!curve_filter(&pool("0x50d25bcd")));
    }

    #[rstest::rstest]
    // Checksummed input still matches.
    #[case::sdai("0x83F20F44975D03b1b09e64809B757c47f942BEeA")]
    #[case::susds("0xa3931d71877c0e7a3148cb7eb4463524fec27fbd")]
    #[case::stusds("0x99cd4ec3f88a45940936f469e4bb72a2a701eeb9")]
    #[case::susde("0x9d39a5de30e57443bff2a8307a4256c8797a3497")]
    #[case::sfrxusd("0xcf62f905562626cfcdd2261162a51fd02fc9c5b6")]
    fn curve_keeps_trusted_erc4626_coin(#[case] coin: &str) {
        assert!(curve_filter(&erc4626_coin_pool(coin)));
    }

    #[test]
    fn curve_excludes_untrusted_erc4626_coin() {
        // scrvUSD.
        assert!(!curve_filter(&erc4626_coin_pool("0x0655977feb2f289a4ab78af67bab0d17aab84367")));
        // ERC4626 coin without the `coins` attribute.
        assert!(!curve_filter(&curve_component(&[("asset_types", r#"["0x00","0x03"]"#)])));
    }

    #[test]
    fn erc4626_keeps_sdai() {
        assert!(erc4626_filter(&erc4626_component("0x83f20f44975d03b1b09e64809b757c47f942beea")));
    }

    #[test]
    fn erc4626_excludes_unsupported_pools_regardless_of_id_case() {
        // Component ids arrive checksummed; the entries must be lower case to ever match.
        assert!(!erc4626_filter(&erc4626_component("0x28B3a8fb53B741A8Fd78c0fb9A6B2393d896a43d")));
        assert!(!erc4626_filter(&erc4626_component("0x28b3a8fb53b741a8fd78c0fb9a6b2393d896a43d")));
        assert!(erc4626_filter(&erc4626_component("0xa3931d71877c0e7a3148cb7eb4463524fec27fbd")));
    }

    #[test]
    fn curve_zero_encoded_as_empty_hex_is_standard() {
        // BigInt 0 serializes to "0x" (empty bytes); must count as standard.
        assert!(curve_filter(&curve_component(&[("asset_types", r#"["0x","0x"]"#)])));
    }
}
