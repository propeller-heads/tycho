//! Resolves a Curve pool's [`CurveVariant`] from its static attributes, falling back to on-chain
//! probing when the factory/address are unknown.
//!
//! Static attributes carry the deploying `factory` address and a coarse `pool_type`. On a chain
//! with a factory table, the factory address determines the math variant of every pool its listed
//! factories deploy; elsewhere the variant is probed on chain. `pool_type` alone is insufficient
//! because the same value (`plain_pool`) maps to different variants across factories. `twocrypto`
//! factory pools split into NG vs Stable by their MATH contract.
use std::{collections::HashMap, fmt::Debug};

use alloy::primitives::{address, Address as AlloyAddress};
use revm::DatabaseRef;
use tycho_common::{models::Chain, simulation::errors::SimulationError, Bytes};

use crate::evm::{
    engine_db::engine_db_interface::EngineDatabaseInterface,
    protocol::curve::{
        adapter::{detect_variant, CurveVariant},
        vm,
    },
    simulation::SimulationEngine,
};

// Ethereum Curve factories (from `protocols/substreams/ethereum-curve/ethereum-params.json`).
const ETHEREUM_CRYPTO_POOL_FACTORY: AlloyAddress =
    address!("f18056bbd320e96a48e3fbf8bc061322531aac99");
const ETHEREUM_META_POOL_FACTORY: AlloyAddress =
    address!("b9fc157394af804a3578134a6585c0dc9cc990d4");
const ETHEREUM_CRYPTO_SWAP_NG_FACTORY: AlloyAddress =
    address!("6a8cbed756804b16e05e741edabd5cb544ae21bf");
const ETHEREUM_TRICRYPTO_FACTORY: AlloyAddress =
    address!("0c0e5f2ff0ff18a3be9b835635039256dc4b4963");
const ETHEREUM_TWOCRYPTO_FACTORY: AlloyAddress =
    address!("98ee851a00abee0d95d08cf4ca2bdce32aeaaf7f");
const ETHEREUM_STABLESWAP_FACTORY: AlloyAddress =
    address!("4f8846ae9380b90d2e71d5e3d042dff3e7ebb40d");

// Base Curve factories (from `protocols/substreams/ethereum-curve/base-params.json`), named after
// their params keys like the Ethereum ones.
const BASE_CRYPTO_POOL_FACTORY: AlloyAddress = address!("5ef72230578b3e399e6c6f4f6360edf95e83bbfd");
const BASE_META_POOL_FACTORY: AlloyAddress = address!("3093f9b57a428f3eb6285a589cb35bea6e78c336");
const BASE_CRYPTO_SWAP_NG_FACTORY: AlloyAddress =
    address!("d2002373543ce3527023c75e7518c274a51ce712");
const BASE_TRICRYPTO_FACTORY: AlloyAddress = address!("a5961898870943c68037f6848d2d866ed2016bcb");
const BASE_TWOCRYPTO_FACTORY: AlloyAddress = address!("c9fe0c63af9a39402e8a5514f9c43af0322b665f");

/// MATH contract of Ethereum's legacy `v0.1.0` TwoCrypto deployment (StableSwap math, gamma
/// ignored). No other chain has code at this address.
const ETHEREUM_TWOCRYPTO_CUSTOM_MATH: AlloyAddress =
    address!("79839c2d74531a8222c0f555865aac1834e82e51");

// Manually admitted legacy Ethereum pools (no factory), resolved from the table without probing.
const ETHEREUM_POOL_3POOL: AlloyAddress = address!("bebc44782c7db0a1a60cb6fe97d0b483032ff1c7");
const ETHEREUM_POOL_STETH: AlloyAddress = address!("dc24316b9ae028f1497c275eb9192a3ea0f67022");
const ETHEREUM_POOL_TRICRYPTO2: AlloyAddress = address!("d51a44d3fae010294c616388b506acda1bfaae46");
const ETHEREUM_POOL_FRAXUSDC: AlloyAddress = address!("dcef968d416a41cdac0ed8702fac8128a64241a2");
const ETHEREUM_POOL_TRICRYPTO: AlloyAddress = address!("80466c64868e1ab14a1ddf27a676c3fcbe638fe5");
const ETHEREUM_POOL_CVXETH: AlloyAddress = address!("b576491f1e6e5e62f1d8f26062ee822b40b0e0d4");
const ETHEREUM_POOL_TETH: AlloyAddress = address!("752ebeb79963cf0732e9c0fec72a49fd1defaeac");
const ETHEREUM_POOL_FRXETH: AlloyAddress = address!("a1f8a6807c402e4a15ef4eba36528a3fed24e577");

/// The Curve deployments of one chain that resolve a pool's variant without probing.
struct ChainDeployments {
    /// Factories that deploy a single, unambiguous math variant. The TwoCrypto factory is absent
    /// (NG vs Stable needs the MATH contract — see [`resolve_twocrypto`]), as are unknown
    /// factories (resolved by on-chain probing).
    factory_variants: &'static [(AlloyAddress, CurveVariant)],
    /// The TwoCrypto factory, whose pools split into NG and Stable by their MATH contract.
    twocrypto_factory: Option<AlloyAddress>,
    /// Pools deployed without a recognised factory, mapped to their known math variant.
    legacy_pool_variants: &'static [(AlloyAddress, CurveVariant)],
}

const ETHEREUM: ChainDeployments = ChainDeployments {
    factory_variants: &[
        (ETHEREUM_CRYPTO_POOL_FACTORY, CurveVariant::TwoCryptoV1),
        (ETHEREUM_CRYPTO_SWAP_NG_FACTORY, CurveVariant::StableSwapNG),
        (ETHEREUM_STABLESWAP_FACTORY, CurveVariant::StableSwapNG),
        // This factory deploys plain pools and metapools, but only its plain-pool branch is live
        // in the substreams, and plain pools are the base template. Should the metapool branch be
        // enabled, its pools need `StableSwapMeta` and this entry becomes wrong for them: the
        // factory table is consulted before the probing that is the only source of
        // `StableSwapMeta`.
        (ETHEREUM_META_POOL_FACTORY, CurveVariant::StableSwapV2),
        (ETHEREUM_TRICRYPTO_FACTORY, CurveVariant::TriCryptoNG),
    ],
    twocrypto_factory: Some(ETHEREUM_TWOCRYPTO_FACTORY),
    legacy_pool_variants: &[
        (ETHEREUM_POOL_3POOL, CurveVariant::StableSwapV1),
        (ETHEREUM_POOL_STETH, CurveVariant::StableSwapSTETH),
        (ETHEREUM_POOL_TRICRYPTO2, CurveVariant::TriCryptoV1),
        (ETHEREUM_POOL_FRAXUSDC, CurveVariant::StableSwapV2),
        (ETHEREUM_POOL_TRICRYPTO, CurveVariant::TriCryptoV1),
        (ETHEREUM_POOL_CVXETH, CurveVariant::TwoCryptoV1),
        (ETHEREUM_POOL_TETH, CurveVariant::TwoCryptoV1),
        (ETHEREUM_POOL_FRXETH, CurveVariant::StableSwapV2),
    ],
};

const BASE: ChainDeployments = ChainDeployments {
    factory_variants: &[
        (BASE_CRYPTO_POOL_FACTORY, CurveVariant::TwoCryptoV1),
        (BASE_CRYPTO_SWAP_NG_FACTORY, CurveVariant::StableSwapNG),
        // This factory deploys plain pools and metapools. Metapools need DCI, so `map_components`
        // drops them while `dci_enabled` is false, and plain pools are the base template. Should
        // Base enable DCI, its metapools need `StableSwapMeta` and this entry becomes wrong for
        // them, as for the Ethereum metapool factory.
        (BASE_META_POOL_FACTORY, CurveVariant::StableSwapV2),
        (BASE_TRICRYPTO_FACTORY, CurveVariant::TriCryptoNG),
    ],
    twocrypto_factory: Some(BASE_TWOCRYPTO_FACTORY),
    legacy_pool_variants: &[],
};

/// Chains without a factory table: every pool's variant is probed on chain.
const PROBE_ONLY: ChainDeployments =
    ChainDeployments { factory_variants: &[], twocrypto_factory: None, legacy_pool_variants: &[] };

fn chain_deployments(chain: Chain) -> &'static ChainDeployments {
    match chain {
        Chain::Ethereum => &ETHEREUM,
        Chain::Base => &BASE,
        Chain::Starknet |
        Chain::ZkSync |
        Chain::Arbitrum |
        Chain::Bsc |
        Chain::Unichain |
        Chain::Polygon |
        Chain::Plasma |
        Chain::Robinhood |
        Chain::Arc |
        Chain::Elysium |
        Chain::Custom(_) |
        _ => &PROBE_ONLY,
    }
}

/// Resolve the variant for `pool` on `chain` from `static_attributes`, probing on-chain only when
/// needed.
///
/// Returns the matched [`CurveVariant`], or a [`SimulationError`] if probing fails to classify the
/// pool.
pub fn resolve_variant<D: EngineDatabaseInterface + Clone + Debug>(
    chain: Chain,
    static_attributes: &HashMap<String, Bytes>,
    pool: &AlloyAddress,
    n_coins: usize,
    engine: &SimulationEngine<D>,
) -> Result<CurveVariant, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let deployments = chain_deployments(chain);
    if let Some(factory) = attr_address(static_attributes, "factory") {
        if let Some(variant) = factory_variant(deployments, factory) {
            return Ok(variant);
        }
        if deployments.twocrypto_factory == Some(factory) {
            return Ok(resolve_twocrypto(engine, pool));
        }
    }
    resolve_legacy_or_probe(deployments, engine, pool, n_coins)
}

/// Deterministic factory → variant mapping for factories that emit a single math variant.
///
/// Returns `None` for the TwoCrypto factory (NG vs Stable needs the MATH contract) and unknown
/// factories (require on-chain probing).
fn factory_variant(deployments: &ChainDeployments, factory: AlloyAddress) -> Option<CurveVariant> {
    deployments
        .factory_variants
        .iter()
        .find(|(addr, _)| *addr == factory)
        .map(|(_, variant)| *variant)
}

/// TwoCrypto factory pools split by their MATH contract: `v0.x` MATH is StableSwap math
/// (TwoCryptoStable, gamma ignored), `v2.x` is CryptoSwap math (TwoCryptoNG). Classification reads
/// `MATH().version()`; if the MATH contract exposes no `version()`, fall back to the known v0.1.0
/// address. Defaults to TwoCryptoNG when the MATH contract is unavailable.
fn resolve_twocrypto<D: EngineDatabaseInterface + Clone + Debug>(
    engine: &SimulationEngine<D>,
    pool: &AlloyAddress,
) -> CurveVariant
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let Some(math) = vm::read_math_address(engine, pool) else {
        return CurveVariant::TwoCryptoNG;
    };
    if let Some(version) = vm::read_version(engine, &math) {
        if version.starts_with("v0.") {
            return CurveVariant::TwoCryptoStable;
        }
        return CurveVariant::TwoCryptoNG;
    }
    if math == ETHEREUM_TWOCRYPTO_CUSTOM_MATH {
        CurveVariant::TwoCryptoStable
    } else {
        CurveVariant::TwoCryptoNG
    }
}

/// Resolve pools without a recognised factory: known legacy addresses first, then on-chain probing.
fn resolve_legacy_or_probe<D: EngineDatabaseInterface + Clone + Debug>(
    deployments: &ChainDeployments,
    engine: &SimulationEngine<D>,
    pool: &AlloyAddress,
    n_coins: usize,
) -> Result<CurveVariant, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    if let Some((_, variant)) = deployments
        .legacy_pool_variants
        .iter()
        .find(|(addr, _)| addr == pool)
    {
        return Ok(*variant);
    }
    let probing = vm::probe(engine, pool, n_coins);
    detect_variant(&probing)
        .map_err(|e| SimulationError::FatalError(format!("curve variant detection failed: {e}")))
}

/// Read an address-typed static attribute. The substreams stores addresses as the ASCII bytes of
/// their `"0x…"` string representation.
fn attr_address(attrs: &HashMap<String, Bytes>, key: &str) -> Option<AlloyAddress> {
    let raw = attrs.get(key)?;
    let text = String::from_utf8(raw.to_vec()).ok()?;
    text.trim().parse::<AlloyAddress>().ok()
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use rstest::rstest;

    use super::*;

    fn attrs(factory: &str) -> HashMap<String, Bytes> {
        let mut m = HashMap::new();
        // Stored as the ASCII bytes of the "0x…" string, matching the substreams encoding.
        m.insert("factory".to_string(), Bytes::from(factory.as_bytes().to_vec()));
        m
    }

    #[test]
    fn attr_address_decodes_ascii_hex() {
        let m = attrs("0xf18056bbd320e96a48e3fbf8bc061322531aac99");
        assert_eq!(attr_address(&m, "factory"), Some(ETHEREUM_CRYPTO_POOL_FACTORY));
    }

    #[test]
    fn attr_address_missing_is_none() {
        let m: HashMap<String, Bytes> = HashMap::new();
        assert_eq!(attr_address(&m, "factory"), None);
    }

    #[test]
    fn legacy_addresses_map_to_known_variants() {
        let three_pool =
            AlloyAddress::from_str("0xbebc44782c7db0a1a60cb6fe97d0b483032ff1c7").unwrap();
        assert_eq!(three_pool, ETHEREUM_POOL_3POOL);
    }

    #[rstest]
    #[case::tricrypto("0x80466c64868e1ab14a1ddf27a676c3fcbe638fe5", CurveVariant::TriCryptoV1)]
    #[case::cvxeth("0xb576491f1e6e5e62f1d8f26062ee822b40b0e0d4", CurveVariant::TwoCryptoV1)]
    #[case::teth("0x752ebeb79963cf0732e9c0fec72a49fd1defaeac", CurveVariant::TwoCryptoV1)]
    #[case::frxeth("0xa1f8a6807c402e4a15ef4eba36528a3fed24e577", CurveVariant::StableSwapV2)]
    fn legacy_table_lists_factoryless_pool(#[case] pool: &str, #[case] variant: CurveVariant) {
        let pool = AlloyAddress::from_str(pool).unwrap();

        let entry = chain_deployments(Chain::Ethereum)
            .legacy_pool_variants
            .iter()
            .find(|(address, _)| *address == pool);

        assert_eq!(entry, Some(&(pool, variant)));
    }

    #[test]
    fn factory_variant_maps_unambiguous_ethereum_factories() {
        let ethereum = chain_deployments(Chain::Ethereum);
        assert_eq!(
            factory_variant(ethereum, ETHEREUM_CRYPTO_POOL_FACTORY),
            Some(CurveVariant::TwoCryptoV1)
        );
        assert_eq!(
            factory_variant(ethereum, ETHEREUM_CRYPTO_SWAP_NG_FACTORY),
            Some(CurveVariant::StableSwapNG)
        );
        assert_eq!(
            factory_variant(ethereum, ETHEREUM_STABLESWAP_FACTORY),
            Some(CurveVariant::StableSwapNG)
        );
        assert_eq!(
            factory_variant(ethereum, ETHEREUM_META_POOL_FACTORY),
            Some(CurveVariant::StableSwapV2)
        );
        assert_eq!(
            factory_variant(ethereum, ETHEREUM_TRICRYPTO_FACTORY),
            Some(CurveVariant::TriCryptoNG)
        );
    }

    #[test]
    fn factory_variant_maps_unambiguous_base_factories() {
        let base = chain_deployments(Chain::Base);
        assert_eq!(
            factory_variant(base, BASE_CRYPTO_POOL_FACTORY),
            Some(CurveVariant::TwoCryptoV1)
        );
        assert_eq!(
            factory_variant(base, BASE_CRYPTO_SWAP_NG_FACTORY),
            Some(CurveVariant::StableSwapNG)
        );
        assert_eq!(factory_variant(base, BASE_META_POOL_FACTORY), Some(CurveVariant::StableSwapV2));
        assert_eq!(factory_variant(base, BASE_TRICRYPTO_FACTORY), Some(CurveVariant::TriCryptoNG));
    }

    #[test]
    fn factory_variant_none_for_twocrypto_and_unknown() {
        // TwoCrypto needs the MATH contract to disambiguate NG vs Stable.
        for chain in [Chain::Ethereum, Chain::Base] {
            let deployments = chain_deployments(chain);
            let twocrypto = deployments.twocrypto_factory.unwrap();
            assert_eq!(factory_variant(deployments, twocrypto), None);
            assert_eq!(factory_variant(deployments, AlloyAddress::ZERO), None);
        }
    }

    #[test]
    fn factory_tables_do_not_cross_chains() {
        // The same factory address on another chain is a different contract.
        assert_eq!(
            factory_variant(chain_deployments(Chain::Base), ETHEREUM_CRYPTO_POOL_FACTORY),
            None
        );
        assert_eq!(
            factory_variant(chain_deployments(Chain::Ethereum), BASE_CRYPTO_POOL_FACTORY),
            None
        );
        assert_eq!(
            factory_variant(chain_deployments(Chain::Unichain), ETHEREUM_CRYPTO_POOL_FACTORY),
            None
        );
    }
}
