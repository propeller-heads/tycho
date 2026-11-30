//! Execution setup utilities module.
//!
//! This module provides helper functions for setting up execution environments,
//! including loading router and executor bytecode for various protocols.
//! The actual execution logic is from the tycho-test library.

use std::{collections::HashMap, str::FromStr, sync::LazyLock};

use alloy::primitives::Address;
use miette::{miette, IntoDiagnostic, WrapErr};
use tycho_simulation::tycho_common::models::Chain;
use tycho_test::execution::{encoding::EXECUTOR_ADDRESS, models::RouterOverwritesData};
pub const ROUTER_BYTECODE_JSON: &str = include_str!("../fixtures/TychoRouterV3.runtime.json");
const FEE_CALCULATOR_BYTECODE_JSON: &str = include_str!("../fixtures/FeeCalculator.runtime.json");

// Include all executor bytecode files at compile time
const UNISWAP_V2_BYTECODE_JSON: &str = include_str!("../fixtures/UniswapV2.runtime.json");
const RING_SWAP_V2_BYTECODE_JSON: &str = include_str!("../fixtures/RingSwapV2.runtime.json");
const RING_SWAP_V2_BSC_BYTECODE_JSON: &str = include_str!("../fixtures/RingSwapV2Bsc.runtime.json");
const UNISWAP_V3_BYTECODE_JSON: &str = include_str!("../fixtures/UniswapV3.runtime.json");
const UNISWAP_V4_BYTECODE_JSON: &str = include_str!("../fixtures/UniswapV4.runtime.json");
const UNISWAP_V4_ANGSTROM_BYTECODE_JSON: &str =
    include_str!("../fixtures/UniswapV4Angstrom.runtime.json");
const AERO_BASIC_BYTECODE_JSON: &str = include_str!("../fixtures/AeroBasic.runtime.json");
const BALANCER_V2_BYTECODE_JSON: &str = include_str!("../fixtures/BalancerV2.runtime.json");
const BALANCER_V3_BYTECODE_JSON: &str = include_str!("../fixtures/BalancerV3.runtime.json");
const CURVE_BYTECODE_JSON: &str = include_str!("../fixtures/Curve.runtime.json");
const DODO_AMM_V2_ARBITRUM_BYTECODE_JSON: &str =
    include_str!("../fixtures/DodoAmmV2Arbitrum.runtime.json");
const DODO_AMM_V2_BASE_BYTECODE_JSON: &str = include_str!("../fixtures/DodoAmmV2Base.runtime.json");
const DODO_AMM_V2_BSC_BYTECODE_JSON: &str = include_str!("../fixtures/DodoAmmV2Bsc.runtime.json");
const DODO_AMM_V2_ETHEREUM_BYTECODE_JSON: &str =
    include_str!("../fixtures/DodoAmmV2Ethereum.runtime.json");
const DODO_AMM_V2_POLYGON_BYTECODE_JSON: &str =
    include_str!("../fixtures/DodoAmmV2Polygon.runtime.json");
const DOLLARSTORE_BYTECODE_JSON: &str = include_str!("../fixtures/DollarStore.runtime.json");
const FERMISWAP_BYTECODE_JSON: &str = include_str!("../fixtures/FermiSwap.runtime.json");
const MAVERICK_V2_BYTECODE_JSON: &str = include_str!("../fixtures/MaverickV2.runtime.json");
const EKUBO_V3_BYTECODE_JSON: &str = include_str!("../fixtures/EkuboV3.runtime.json");
const EKUBO_V3_ROBINHOOD_BYTECODE_JSON: &str =
    include_str!("../fixtures/EkuboV3Robinhood.runtime.json");
const UNISWAP_V4_ROBINHOOD_BYTECODE_JSON: &str =
    include_str!("../fixtures/UniswapV4Robinhood.runtime.json");
const UNISWAP_V4_ELYSIUM_BYTECODE_JSON: &str =
    include_str!("../fixtures/UniswapV4Elysium.runtime.json");
const FLUIDV1_BYTECODE_JSON: &str = include_str!("../fixtures/FluidV1.runtime.json");
const LIQUIDITYPARTY_BYTECODE_JSON: &str = include_str!("../fixtures/LiquidityParty.runtime.json");
const BICONOMY_BYTECODE_JSON: &str = include_str!("../fixtures/Biconomy.runtime.json");
const LUNARBASE_BYTECODE_JSON: &str = include_str!("../fixtures/LunarBase.runtime.json");
const SKY_BYTECODE_JSON: &str = include_str!("../fixtures/Sky.runtime.json");
const SLIPSTREAMS_BYTECODE_JSON: &str = include_str!("../fixtures/Slipstreams.runtime.json");
const SPARK_PSM3_BASE_BYTECODE_JSON: &str = include_str!("../fixtures/SparkPsm3.runtime.json");
const SPARK_PSM3_ARBITRUM_BYTECODE_JSON: &str =
    include_str!("../fixtures/SparkPsm3Arbitrum.runtime.json");
const LIDO_V4_BYTECODE_JSON: &str = include_str!("../fixtures/LidoV4.runtime.json");
const PANCAKESWAP_INFINITY_BYTECODE_JSON: &str =
    include_str!("../fixtures/PancakeswapInfinity.runtime.json");
const PANCAKESWAP_INFINITY_CL_ROBINHOOD_BYTECODE_JSON: &str =
    include_str!("../fixtures/PancakeswapInfinityRobinhood.runtime.json");

/// Mapping from protocol component patterns to executor bytecode JSON strings
static EXECUTOR_MAPPING: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    map.insert("uniswap_v2", UNISWAP_V2_BYTECODE_JSON);
    map.insert("sushiswap", UNISWAP_V2_BYTECODE_JSON);
    map.insert("ring_swap_v2", RING_SWAP_V2_BYTECODE_JSON);
    map.insert("pancakeswap_v2", UNISWAP_V2_BYTECODE_JSON);
    map.insert("uniswap_v3", UNISWAP_V3_BYTECODE_JSON);
    map.insert("pancakeswap_v3", UNISWAP_V3_BYTECODE_JSON);
    map.insert("gigadex_v3", UNISWAP_V3_BYTECODE_JSON);
    map.insert("swaphood_v3", UNISWAP_V3_BYTECODE_JSON);
    map.insert("kleos_v3", UNISWAP_V3_BYTECODE_JSON);
    map.insert("elyspump_v3", UNISWAP_V3_BYTECODE_JSON);
    map.insert("stockiumswap_v3", UNISWAP_V3_BYTECODE_JSON);
    map.insert("ramses_v3", UNISWAP_V3_BYTECODE_JSON);
    map.insert("uniswap_v4", UNISWAP_V4_BYTECODE_JSON);
    // If you would like to test any other hook, replace this bytecode with the
    // desired hook bytecode
    map.insert("uniswap_v4_hooks", UNISWAP_V4_ANGSTROM_BYTECODE_JSON);
    map.insert("vm:balancer_v2", BALANCER_V2_BYTECODE_JSON);
    map.insert("vm:balancer_v3", BALANCER_V3_BYTECODE_JSON);
    map.insert("vm:curve", CURVE_BYTECODE_JSON);
    map.insert("dollarstore", DOLLARSTORE_BYTECODE_JSON);
    map.insert("vm:fermiswap", FERMISWAP_BYTECODE_JSON);
    map.insert("vm:maverick_v2", MAVERICK_V2_BYTECODE_JSON);
    map.insert("ekubo_v3", EKUBO_V3_BYTECODE_JSON);
    map.insert("fluid_v1", FLUIDV1_BYTECODE_JSON);
    map.insert("vm:liquidityparty", LIQUIDITYPARTY_BYTECODE_JSON);
    map.insert("lunarbase", LUNARBASE_BYTECODE_JSON);
    map.insert("biconomy", BICONOMY_BYTECODE_JSON);
    map.insert("sky", SKY_BYTECODE_JSON);
    map.insert("aerodrome_slipstreams", SLIPSTREAMS_BYTECODE_JSON);
    map.insert("aero_basic", AERO_BASIC_BYTECODE_JSON);
    map.insert("aero_cl", SLIPSTREAMS_BYTECODE_JSON);
    map.insert("lido_v4", LIDO_V4_BYTECODE_JSON);
    map.insert("up_v3", SLIPSTREAMS_BYTECODE_JSON);
    map.insert("pancakeswap_infinity_cl", PANCAKESWAP_INFINITY_BYTECODE_JSON);
    map.insert("pancakeswap_infinity_cl_hooks", PANCAKESWAP_INFINITY_BYTECODE_JSON);
    map.insert("pancakeswap_infinity_bin", PANCAKESWAP_INFINITY_BYTECODE_JSON);
    map
});

/// Executors that differ per chain, keyed by (chain, protocol system). Looked up before
/// [`EXECUTOR_MAPPING`], which holds the executor used on every other chain.
static CHAIN_SPECIFIC_EXECUTORS: LazyLock<HashMap<(Chain, &'static str), &'static str>> =
    LazyLock::new(|| {
        HashMap::from([
            ((Chain::Bsc, "ring_swap_v2"), RING_SWAP_V2_BSC_BYTECODE_JSON),
            // The executor's factory immutable differs per chain, and it has no default chain.
            ((Chain::Ethereum, "dodo_amm_v2"), DODO_AMM_V2_ETHEREUM_BYTECODE_JSON),
            ((Chain::Arbitrum, "dodo_amm_v2"), DODO_AMM_V2_ARBITRUM_BYTECODE_JSON),
            ((Chain::Base, "dodo_amm_v2"), DODO_AMM_V2_BASE_BYTECODE_JSON),
            ((Chain::Bsc, "dodo_amm_v2"), DODO_AMM_V2_BSC_BYTECODE_JSON),
            ((Chain::Polygon, "dodo_amm_v2"), DODO_AMM_V2_POLYGON_BYTECODE_JSON),
            ((Chain::Robinhood, "ekubo_v3"), EKUBO_V3_ROBINHOOD_BYTECODE_JSON),
            ((Chain::Robinhood, "uniswap_v4"), UNISWAP_V4_ROBINHOOD_BYTECODE_JSON),
            ((Chain::Robinhood, "uniswap_v4_hooks"), UNISWAP_V4_ROBINHOOD_BYTECODE_JSON),
            ((Chain::Elysium, "uniswap_v4"), UNISWAP_V4_ELYSIUM_BYTECODE_JSON),
            ((Chain::Elysium, "uniswap_v4_hooks"), UNISWAP_V4_ELYSIUM_BYTECODE_JSON),
            (
                (Chain::Robinhood, "pancakeswap_infinity_cl"),
                PANCAKESWAP_INFINITY_CL_ROBINHOOD_BYTECODE_JSON,
            ),
            // The executor holds its chain's PSM as an immutable, so `spark_psm3` has no
            // chain-agnostic entry in EXECUTOR_MAPPING.
            ((Chain::Base, "spark_psm3"), SPARK_PSM3_BASE_BYTECODE_JSON),
            ((Chain::Arbitrum, "spark_psm3"), SPARK_PSM3_ARBITRUM_BYTECODE_JSON),
        ])
    });

/// Get executor bytecode JSON for a protocol system on `chain`.
fn get_executor_bytecode_json(chain: Chain, protocol_system: &str) -> miette::Result<&'static str> {
    if let Some(executor_json) = CHAIN_SPECIFIC_EXECUTORS.get(&(chain, protocol_system)) {
        return Ok(executor_json);
    }
    EXECUTOR_MAPPING
        .get(protocol_system)
        .copied()
        .ok_or_else(|| miette!("No executor for protocol system '{protocol_system}' on {chain}"))
}

/// Decode the `runtimeBytecode` field from a `*.runtime.json` fixture string.
///
/// The `label` identifies the fixture in error messages (e.g. "router", "executor").
fn decode_runtime_bytecode(bytecode_json: &str, label: &str) -> miette::Result<Vec<u8>> {
    let json_value: serde_json::Value = serde_json::from_str(bytecode_json)
        .into_diagnostic()
        .wrap_err_with(|| format!("Failed to parse {label} JSON"))?;

    let bytecode_str = json_value["runtimeBytecode"]
        .as_str()
        .ok_or_else(|| miette!("No runtimeBytecode field found in {label} JSON"))?;

    let bytecode_hex = bytecode_str
        .strip_prefix("0x")
        .unwrap_or(bytecode_str);

    hex::decode(bytecode_hex)
        .into_diagnostic()
        .wrap_err_with(|| format!("Failed to decode {label} bytecode from hex"))
}

/// Load executor bytecode from embedded constants based on the protocol system
pub fn load_executor_bytecode(chain: Chain, protocol_system: &str) -> miette::Result<Vec<u8>> {
    let executor_json = get_executor_bytecode_json(chain, protocol_system)?;
    decode_runtime_bytecode(executor_json, "executor")
}

/// Creates router overwrites data for execution simulation.
///
/// This function loads the router bytecode, the appropriate executor bytecode for the given
/// protocol system, and the fee calculator bytecode, packaging them into a RouterOverwritesData
/// struct that can be used with tycho-test's execution functions. The fee calculator is a fresh
/// deployment with zero fees, so it acts as a no-op during simulation.
///
/// # Arguments
/// * `chain` - The chain the swaps run on; selects the executor where it differs per chain
/// * `protocol_system` - The protocol system identifier (e.g., "uniswap_v2", "balancer_v2")
///
/// # Returns
/// A `RouterOverwritesData` struct containing the router, executor, and fee calculator bytecode.
/// The executor bytecode is planted at `EXECUTOR_ADDRESS`, which is the address the swaps are
/// encoded against.
///
/// # Errors
/// Returns an error if:
/// - Router or fee calculator bytecode JSON parsing fails
/// - Executor bytecode loading fails for the protocol system
/// - Bytecode hex decoding fails
/// - The executor address cannot be parsed
pub fn create_router_overwrites_data(
    chain: Chain,
    protocol_system: &str,
) -> miette::Result<RouterOverwritesData> {
    let router_bytecode = decode_runtime_bytecode(ROUTER_BYTECODE_JSON, "router")?;
    let executor_bytecode = load_executor_bytecode(chain, protocol_system)?;
    let fee_calculator_bytecode =
        decode_runtime_bytecode(FEE_CALCULATOR_BYTECODE_JSON, "fee calculator")?;
    let executor_address = Address::from_str(EXECUTOR_ADDRESS).into_diagnostic()?;

    Ok(RouterOverwritesData {
        router_bytecode: Some(router_bytecode),
        executors: HashMap::from([(executor_address, Some(executor_bytecode))]),
        fee_calculator_bytecode: Some(fee_calculator_bytecode),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robinhood_uniswap_v4_and_hooks_use_the_robinhood_specific_executor() {
        let ethereum_v4 = load_executor_bytecode(Chain::Ethereum, "uniswap_v4").unwrap();
        let robinhood_v4 = load_executor_bytecode(Chain::Robinhood, "uniswap_v4").unwrap();
        let robinhood_v4_hooks =
            load_executor_bytecode(Chain::Robinhood, "uniswap_v4_hooks").unwrap();

        assert!(!robinhood_v4.is_empty());
        assert!(!robinhood_v4_hooks.is_empty());
        assert_eq!(
            robinhood_v4, robinhood_v4_hooks,
            "both Robinhood protocol systems must use the same chain-specific executor"
        );
        assert_ne!(
            robinhood_v4, ethereum_v4,
            "Robinhood must not silently fall back to the Ethereum executor"
        );
    }

    #[test]
    fn elysium_uniswap_v4_and_hooks_use_the_elysium_specific_executor() {
        let ethereum_v4 = load_executor_bytecode(Chain::Ethereum, "uniswap_v4").unwrap();
        let elysium_v4 = load_executor_bytecode(Chain::Elysium, "uniswap_v4").unwrap();
        let elysium_v4_hooks = load_executor_bytecode(Chain::Elysium, "uniswap_v4_hooks").unwrap();

        assert!(!elysium_v4.is_empty());
        assert_eq!(
            elysium_v4, elysium_v4_hooks,
            "both Elysium protocol systems must use the same chain-specific executor"
        );
        assert_ne!(
            elysium_v4, ethereum_v4,
            "Elysium must not silently fall back to the Ethereum executor"
        );
    }

    #[test]
    fn ethereum_uniswap_v4_hooks_bytecode_is_unaffected_by_the_robinhood_override() {
        let expected =
            decode_runtime_bytecode(UNISWAP_V4_ANGSTROM_BYTECODE_JSON, "executor").unwrap();
        let actual = load_executor_bytecode(Chain::Ethereum, "uniswap_v4_hooks").unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn ring_swap_v2_uses_chain_specific_runtime_bytecode() {
        let ethereum = load_executor_bytecode(Chain::Ethereum, "ring_swap_v2").unwrap();
        let bsc = load_executor_bytecode(Chain::Bsc, "ring_swap_v2").unwrap();

        assert_ne!(ethereum, bsc);
    }

    /// Whether `bytecode` holds the 20 bytes of `address` (a PSM the executor keeps as an
    /// immutable).
    fn contains_address(bytecode: &[u8], address: &str) -> bool {
        let address = hex::decode(address).unwrap();
        bytecode
            .windows(address.len())
            .any(|window| window == address.as_slice())
    }

    #[test]
    fn test_spark_psm3_executor_holds_its_chains_psm() {
        const BASE_PSM: &str = "1601843c5e9bc251a3272907010afa41fa18347e";
        const ARBITRUM_PSM: &str = "2b05f8e1cacc6974fd79a673a341fe1f58d27266";
        let base = load_executor_bytecode(Chain::Base, "spark_psm3").unwrap();
        let arbitrum = load_executor_bytecode(Chain::Arbitrum, "spark_psm3").unwrap();

        assert!(contains_address(&base, BASE_PSM));
        assert!(!contains_address(&base, ARBITRUM_PSM));
        assert!(contains_address(&arbitrum, ARBITRUM_PSM));
        assert!(!contains_address(&arbitrum, BASE_PSM));
    }

    #[test]
    fn test_spark_psm3_has_no_executor_on_other_chains() {
        let err = load_executor_bytecode(Chain::Ethereum, "spark_psm3").unwrap_err();
        assert_eq!(err.to_string(), "No executor for protocol system 'spark_psm3' on ethereum");
    }

    #[test]
    fn chain_agnostic_executor_uses_default_runtime_bytecode() {
        let ethereum = load_executor_bytecode(Chain::Ethereum, "uniswap_v2").unwrap();
        let bsc = load_executor_bytecode(Chain::Bsc, "uniswap_v2").unwrap();

        assert_eq!(ethereum, bsc);
    }

    /// Each chain's executor carries that chain's factory, and a chain without a deployment has
    /// no executor rather than another chain's.
    #[test]
    fn dodo_amm_v2_uses_the_executor_with_each_chains_factory() {
        let factories = [
            (Chain::Ethereum, "7386f6f2375a38fbd1f4da1d3eb39cd8dd8d1b40"),
            (Chain::Arbitrum, "38886ede1fc92886f9a11c37a1f5e75474858eaa"),
            (Chain::Base, "1909b6842964030af3897bdf8ba760bd91439463"),
            (Chain::Bsc, "562723560131c47417dfcd6bb1a089e4d7c7943c"),
            (Chain::Polygon, "562723560131c47417dfcd6bb1a089e4d7c7943c"),
        ];
        for (chain, factory) in factories {
            let bytecode = hex::encode(load_executor_bytecode(chain, "dodo_amm_v2").unwrap());
            assert!(bytecode.contains(factory), "{chain}: factory {factory} not in the executor");
        }

        assert!(load_executor_bytecode(Chain::Unichain, "dodo_amm_v2").is_err());
    }
}
