use num_bigint::BigUint;
use tycho_common::models::Chain;

use super::{
    constants::{
        BAIBAI_FALLBACK_PROTOCOL_SYSTEM, BAIBAI_PROTOCOL_SYSTEM, EFFICIENT_PROP_PROTOCOL_SYSTEM,
        ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM, ELFOMOFI_PROTOCOL_SYSTEM, FALLBACK_PREFIX,
        HANJI_FALLBACK_PROTOCOL_SYSTEM, HANJI_PROTOCOL_SYSTEM, LIQUIDFI_PROTOCOL_SYSTEM,
        METRIC_FALLBACK_PROTOCOL_SYSTEM, NATIVE_WRAPPER_PROTOCOL_SYSTEM, PRICE_LEVEL_STREAM_PREFIX,
        SIGNED_QUOTE_FALLBACK_PROTOCOL_SYSTEMS, SLIPSTREAMS_FORKS, UNISWAP_V3_FORKS,
    },
    group_swaps::group_swaps,
    subsidy::encoded_subsidy,
    swap_encoder::FallbackProtocol,
};
use crate::encoding::models::{Solution, Strategy, Swap, UserTransferType};

/// Default gas usage for an ERC-20 `transferFrom` or `transfer`. Used as fallback when the token
/// has no measured gas usage.
pub const DEFAULT_TOKEN_TRANSFER_GAS: u64 = 40_000;

/// Gas usage for an ERC-20 `approve`.
pub const TOKEN_APPROVAL_GAS: u64 = 25_000;

/// Gas usage for a permit2 transfer from the user
pub const USER_PERMIT2_TRANSFER: u64 = 80_000;

/// Gas for the router's `sendValue` of native ETH to an address without code:
/// 2,600 + 9,000 - 2,300 = 9,300. The call costs 2,600 for the first access to the address in the
/// transaction and 9,000 because it sends value. It also forwards 2,300 extra gas for the
/// receiver's code, which an address without code does not use, and unused gas returns to the
/// caller.
const NATIVE_TRANSFER_GAS: u64 = 9_300;

/// Exact-name callback-based protocols: the input `transferFrom` happens inside the callback,
/// which is inside `swap()`. The gas is thus already included in `get_amount_out`.
///
/// Incomplete on its own: every Uniswap V3 and Slipstream fork qualifies too. Use
/// [`is_callback_protocol`] for the full classification. The forks listed here before that
/// function existed stay listed, so code that reads this public list directly keeps its answer
/// for them.
pub const PROTOCOLS_CALLBACK: &[&str] = &[
    "uniswap_v3",
    "pancakeswap_v3",
    "uniswap_v4",
    "uniswap_v4_hooks",
    // Aqua0 settles through the Uniswap V4 executor, so its input moves inside the unlock
    // callback.
    "rfq:aqua0",
    "pancakeswap_infinity_cl",
    "pancakeswap_infinity_cl_hooks",
    "pancakeswap_infinity_bin",
    "ekubo_v2",
    "ekubo_v3",
    "aerodrome_slipstreams",
    "velodrome_slipstreams",
    "up_v3",
    "aero_cl",
    "vm:balancer_v3",
];

/// Whether `protocol_system` pulls its input inside a swap callback (see
/// [`PROTOCOLS_CALLBACK`]). Uniswap V3 and Slipstream forks all swap through the Uniswap V3 pool
/// ABI and pay in its callback, so a fork added to either list is covered without a second edit.
pub fn is_callback_protocol(protocol_system: &str) -> bool {
    PROTOCOLS_CALLBACK.contains(&protocol_system) ||
        UNISWAP_V3_FORKS.contains(&protocol_system) ||
        SLIPSTREAMS_FORKS.contains(&protocol_system)
}

/// Exact-name protocols where the router-to-pool input transfer is skipped (funds are sent
/// directly without an intermediate router hop). The input transfer cost is therefore not
/// double-counted — it is only charged once, on the first hop or when the optimized path applies.
///
/// This list is incomplete on its own: whole protocol families can qualify too. Use
/// [`optimizable_transfer_in`] for the full classification.
pub const PROTOCOLS_OPTIMIZABLE_TRANSFER_IN: &[&str] = &[
    "biconomy",
    "dodo_amm_v2",
    EFFICIENT_PROP_PROTOCOL_SYSTEM,
    ELFOMOFI_PROTOCOL_SYSTEM,
    "erc4626",
    LIQUIDFI_PROTOCOL_SYSTEM,
    "maverick_v2",
    "uniswap_v2",
    "sushiswap_v2",
    "pancakeswap_v2",
    "quickswap_v2",
];

/// Whether the router-to-pool input transfer is skipped for `protocol_system` (see
/// [`PROTOCOLS_OPTIMIZABLE_TRANSFER_IN`]). Price-level-stream pAMMs are push-payment venues whose
/// `fundsExpectedAddress` is the venue itself, so the whole `pricelevelstream:` family qualifies.
/// The `fallback:` family is push-payment too, with the TychoFallbackRouter as the funded address.
pub fn optimizable_transfer_in(protocol_system: &str) -> bool {
    PROTOCOLS_OPTIMIZABLE_TRANSFER_IN.contains(&protocol_system) ||
        protocol_system.starts_with(PRICE_LEVEL_STREAM_PREFIX) ||
        protocol_system.starts_with(FALLBACK_PREFIX)
}

/// Exact-name protocols where the router must `approve(protocol)` before swapping
/// (ProtocolWillDebit). The protocol's `transferFrom` is inside `swap()` and already in the gas
/// computation of `get_amount_out`, but the approval is not.
///
/// Incomplete on its own — use `needs_approval` for the full classification.
pub const PROTOCOLS_NEEDING_APPROVAL: &[&str] = &[
    "vm:balancer_v2",
    "vm:curve",
    "rfq:bebop",
    "rfq:euclid",
    "rfq:hashflow",
    "rfq:liquorice",
    "rfq:metric",
    "erc4626",
    "ring_swap_v2",
    "sky",
    "dollarstore",
    BAIBAI_PROTOCOL_SYSTEM,
    "pamm:kipseli",
];

/// Whether the router must approve the protocol before swapping (see
/// `PROTOCOLS_NEEDING_APPROVAL`).
pub fn needs_approval(protocol_system: &str) -> bool {
    PROTOCOLS_NEEDING_APPROVAL.contains(&protocol_system)
}

/// Extra gas a fallback router adds around a primary fill: the `executePrimary` try/catch
/// self-call, paying the primary, the `nonReentrant` guard and the no-output balance check. The
/// router is push-funded, so the input transfer is charged separately and this sits on top of it.
/// `estimate_gas_usage` adds on top the fallback quote, budgeted by fallback protocol, Metric's,
/// BaiBai's and ElFomoFi's primary quotes, the signed-quote routers' approval and output forward,
/// and a fitted residual for Hanji's router.
///
/// A swap that actually falls back pays for the fallback protocol on top.
pub const FALLBACK_ROUTER_OVERHEAD_GAS: u64 = 40_000;

/// Gas for a `quoteFallback` call that simulates a Uniswap V3 swap, also charged when the fallback
/// protocol is unknown. A 10 USDC simulation costs about 108k on a Base fork.
const FALLBACK_SIMULATED_QUOTE_GAS: u64 = 110_000;

/// Chains whose `TychoFallbackRouter` has a Uniswap V3 static quoter (`STATIC_QUOTERS` in
/// `deploy-fallback-router.js`, which points back here). Elsewhere it quotes a Uniswap V3 fallback
/// by simulation.
const FALLBACK_STATIC_QUOTER_CHAINS: &[Chain] = &[Chain::Ethereum, Chain::Base, Chain::Polygon];

/// Gas for the `quoteFallback` call a fallback router makes before it picks a side, by the
/// fallback protocol the swap's `user_data` names, on the chain of the swap's input token.
/// Each budget is the typical cost, not an upper bound: the estimate ranks routes against each
/// other, so a padded budget would rank fallback legs below what they cost. Measured with the pool
/// cold, for quotes that cross few ticks; a quote that walks many ticks costs more.
///
/// A `user_data` that does not parse into a fallback swap does not encode; it gets the simulated
/// budget.
fn fallback_quote_gas(swap: &Swap) -> u64 {
    let protocol = FallbackProtocol::from_user_data(swap.user_data().as_ref());
    let has_static_quoter = FALLBACK_STATIC_QUOTER_CHAINS.contains(&swap.token_in().chain);
    match protocol {
        // 7.9k in executed quotes on Ethereum, 7.4k in live Base swaps.
        Some(FallbackProtocol::UniswapV2) => 8_000,
        // Through the static quoter: a median of 27k to 29k over 347 executed quotes on Uniswap V3
        // and PancakeSwap V3 pools on Ethereum and Base.
        Some(FallbackProtocol::UniswapV3) if has_static_quoter => 30_000,
        // About 35k on 3pool and 71k on tricrypto on a Mainnet fork.
        Some(FallbackProtocol::Curve) => 50_000,
        // Simulated: a median of 87k over 121 executed quotes on Ethereum and 83k over 93 on Base.
        Some(FallbackProtocol::UniswapV4) => 85_000,
        // A median of 36.1k over 13 executed quotes on Ethereum.
        Some(FallbackProtocol::FluidV1) => 36_000,
        // 27.1k in executed quotes on Base, about 26k for 0.01 tBTC on a Base fork.
        Some(FallbackProtocol::AerodromeV1) => 27_000,
        // Simulated, 247k to 249k on a Base fork.
        Some(FallbackProtocol::Slipstreams) => 250_000,
        Some(FallbackProtocol::UniswapV3) | None => FALLBACK_SIMULATED_QUOTE_GAS,
    }
}

/// Whether the fallback router quotes the fallback before it picks a side.
fn quotes_fallback(protocol_system: &str) -> bool {
    protocol_system.starts_with(FALLBACK_PREFIX) && !runs_primary_first(protocol_system)
}

/// Whether the fallback router runs its primary first, unquoted, and the fallback only when the
/// primary fails: the signed-quote routers and `HanjiFallbackRouter`, whose orderbook has no quote
/// that takes an amount.
fn runs_primary_first(protocol_system: &str) -> bool {
    protocol_system == HANJI_FALLBACK_PROTOCOL_SYSTEM ||
        SIGNED_QUOTE_FALLBACK_PROTOCOL_SYSTEMS.contains(&protocol_system)
}

/// Gas a Hanji swap through `HanjiFallbackRouter` costs beyond the itemised terms: the orderbook
/// fill (the simulation's fill model, fitted to direct fills), the transfers and
/// `FALLBACK_ROUTER_OVERHEAD_GAS`. It stands for the TychoRouter's work around the swap that the
/// estimator does not itemise, and for where the fill model misses fills made through the router.
/// It is a fitted residual, not the cost of one step. The router's own work (reading the
/// orderbook's config, approving and revoking the input, wrapping a native output and forwarding
/// it) is not what it pays for: zeroing the router's balance and the allowance earns refunds that
/// cover that work. Fitted to 504 swaps in
/// all six directions of the three markets, simulated through the router on Base mainnet state
/// between blocks 65,461,609 and 65,463,948: this value makes the median estimate equal the gas
/// used, and 90% of the estimates fall within 2.5% of it. Fills that walk all five levels of a thin
/// ETH side can cost up to 15% more than the estimate. Re-fit when the router, the fallback
/// executor or the fill model changes.
const HANJI_FALLBACK_ROUTER_GAS: u64 = 58_000;

/// Share of an ElFomoFi swap's gas that `ElfomofiFallbackRouter`'s quote of it adds, in percent.
/// The router's `getAmountOut` runs the same pricing as the swap: alone it costs about 75% of the
/// swap (324,714 against 425,847 on a Base fork at block 61,817,000), and it warms the pricing
/// state, so the swap after it costs less. Through the router a 300 USDC buy of WETH cost 285,768
/// more than the same fill through `ElfomofiExecutor` (442,374), which less the router's work and
/// the Uniswap V3 quote leaves about half the swap.
const ELFOMOFI_QUOTE_GAS_PERCENT: u32 = 50;

/// Net gas for `BaibaiEntrypoint.quoteFor`, which `BaibaiFallbackRouter` calls on top of the
/// fallback quote before executing the swap. On v2.2 `quoteFor` calls into each registered vault:
/// measured at +20–22k net (after warming the entrypoint and vault for the subsequent swap) for a
/// single-vault pair on Base (block 64,740,000), and about +20k more for each extra registered
/// vault (+39–42k net for two vaults).
const BAIBAI_QUOTE_FOR_GAS: u64 = 22_000;

/// Extra gas of a subsidized swap.
pub const SUBSIDY_GAS: u64 = 65_000;

/// `outputToRouter = true`: the pool sends its output to the router. The router forwards it to the
/// next pool when that pool needs the input before its swap starts (see
/// `estimate_transfer_overhead`), and to the receiver at settlement (see `estimate_gas_usage`).
pub const PROTOCOLS_OUTPUT_TO_ROUTER: &[&str] = &[
    "vm:curve",
    "rocketpool",
    "fluid_v1",
    "native_wrapper",
    "lido_v4",
    "rfq:euclid",
    HANJI_PROTOCOL_SYSTEM,
    "pamm:kipseli",
];

/// Mainnet stETH, the only Lido input token whose leg the router has to approve. Lido is
/// configured on mainnet only, so a plain constant is enough.
const LIDO_STETH_ADDRESS: [u8; 20] =
    alloy::primitives::hex!("ae7ab96520DE3A18E5e111B5EaAb095312D7fE84");

/// Whether `token` is its chain's native token. The router moves native ETH as call value or with
/// `sendValue`, never with a token transfer or an approval, at any point in a route.
fn is_native_token(token: &tycho_common::models::token::Token) -> bool {
    token
        .chain
        .try_native_token()
        .is_ok_and(|native| native.address == token.address)
}

pub const ROUTER_FEES_ACTIVE: bool = true;

/// Estimates the total gas cost for executing a `Solution`.
///
/// Groups consecutive swaps on the same groupable protocol (UniswapV4, BalancerV3, Ekubo) via
/// `group_swaps`, which discounts intermediate token transfers saved by flash accounting. For each
/// group (or ungrouped swap), sums:
///
/// - **Pool gas** (`group.estimated_gas`): the simulation-reported cost with intermediate transfer
///   savings already subtracted for multi-swap groups (see `compute_group_gas`).
/// - **Transfer overhead**: the input transfer, including the router's forward of the previous
///   group's output, and the approval gas that is NOT captured by `get_amount_out`, computed via
///   `estimate_transfer_overhead` once per group.
/// - **Router overhead**: the user input transfer and the settlement transfer of the output to the
///   receiver, once per solution. For non-split swaps, callback protocols already include a regular
///   `transferFrom` in their pool gas, so only the Permit2 delta (`USER_PERMIT2_TRANSFER
///   - DEFAULT_TOKEN_TRANSFER_GAS`) is added for Permit2 users; regular transferFrom and vault
///   users pay nothing extra. Non-callback protocols add the full user transfer cost. For split
///   swaps, funds always go through the router first, so the full user input transfer is always
///   added regardless of protocol type. A native input adds nothing, because it arrives as
/// `msg.value`.
/// - **Fallback quotes**: the fallback quote of every fallback router that quotes before it picks a
///   side, budgeted by fallback protocol and by the chain of the swap's input token (Uniswap V3
///   quotes cheaply only where the router has a static quoter), plus Metric's and BaiBai's primary
///   quotes.
#[expect(
    clippy::needless_pass_by_value,
    reason = "public API; taking `&Strategy` is a breaking change"
)]
pub fn estimate_gas_usage(solution: &Solution, strategy: Strategy) -> BigUint {
    let mut total_gas = BigUint::ZERO;
    let swap_groups = group_swaps(solution.swaps());
    let mut previous_protocol_system: Option<&str> = None;
    for group in &swap_groups {
        let first_swap = &group.swaps[0];
        let last_swap = &group.swaps[group.swaps.len() - 1];
        let group_transfer_overhead = estimate_transfer_overhead(
            &group.protocol_system,
            first_swap.token_in(),
            last_swap.token_out(),
            previous_protocol_system,
            &strategy,
        );
        previous_protocol_system = Some(group.protocol_system.as_str());
        total_gas += group_transfer_overhead + &group.estimated_gas;
        if quotes_fallback(&group.protocol_system) {
            total_gas += BigUint::from(fallback_quote_gas(first_swap));
        }
        // `MetricFallbackRouter` quotes the pool by running its swap.
        if group.protocol_system == METRIC_FALLBACK_PROTOCOL_SYSTEM {
            total_gas += &group.estimated_gas;
        }
        if group.protocol_system == BAIBAI_FALLBACK_PROTOCOL_SYSTEM {
            total_gas += BigUint::from(BAIBAI_QUOTE_FOR_GAS);
        }
        // `ElfomofiFallbackRouter` quotes ElFomoFi with the venue's own pricing.
        if group.protocol_system == ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM {
            total_gas += &group.estimated_gas * ELFOMOFI_QUOTE_GAS_PERCENT / 100u32;
        }
    }
    if encoded_subsidy(solution).is_some() {
        total_gas += BigUint::from(SUBSIDY_GAS);
    }

    if let Some(first_group) = swap_groups.first() {
        total_gas += estimate_user_transfer_gas(
            &first_group.protocol_system,
            first_group.swaps[0].token_in(),
            solution.user_transfer_type(),
            &strategy,
        );
    }

    // The router sends the output to the receiver itself, once, when router fees are active, in a
    // split, or when the last protocol sends its output to the router.
    if let Some(last_group) = swap_groups.last() {
        let last_swap = &last_group.swaps[last_group.swaps.len() - 1];
        let output_in_router = ROUTER_FEES_ACTIVE ||
            strategy == Strategy::Split ||
            PROTOCOLS_OUTPUT_TO_ROUTER.contains(&last_group.protocol_system.as_str());
        if output_in_router {
            total_gas += transfer_token_gas(last_swap.token_out());
        }
    }

    total_gas
}

/// Gas for the user's input transfer that is NOT captured by the first swap's `get_amount_out`.
///
/// A non-split solution's first protocol, if it is a callback protocol, already pays a regular
/// `transferFrom` inside `swap()`, so only the Permit2 delta (`USER_PERMIT2_TRANSFER -
/// DEFAULT_TOKEN_TRANSFER_GAS`) is added for Permit2 users. Any other first protocol adds the full
/// user transfer. A split solution always adds the full user transfer, because its funds go
/// through the router first. A native `token_in` adds nothing for any transfer type or strategy,
/// because the user sends it as the `msg.value` of the call to the router.
///
/// Public so a solver can rank a route's first leg on the gas this estimator will charge for it.
pub fn estimate_user_transfer_gas(
    first_protocol_system: &str,
    token_in: &tycho_common::models::token::Token,
    user_transfer_type: &UserTransferType,
    strategy: &Strategy,
) -> BigUint {
    if is_native_token(token_in) {
        return BigUint::ZERO;
    }
    let full_transfer = match user_transfer_type {
        UserTransferType::TransferFromPermit2 => USER_PERMIT2_TRANSFER,
        // TransferFrom and UseVaultsFunds have similar overheads.
        UserTransferType::TransferFrom | UserTransferType::UseVaultsFunds => {
            DEFAULT_TOKEN_TRANSFER_GAS
        }
    };
    let included_in_swap =
        *strategy != Strategy::Split && is_callback_protocol(first_protocol_system);
    if included_in_swap {
        BigUint::from(full_transfer - DEFAULT_TOKEN_TRANSFER_GAS)
    } else {
        BigUint::from(full_transfer)
    }
}

/// Gas to send `token` from the router: [`NATIVE_TRANSFER_GAS`] for the native token, else the
/// token's measured transfer gas, or [`DEFAULT_TOKEN_TRANSFER_GAS`] when it has none.
fn transfer_token_gas(token: &tycho_common::models::token::Token) -> BigUint {
    if is_native_token(token) {
        return BigUint::from(NATIVE_TRANSFER_GAS);
    }
    let measured = token.gas_usage();
    if measured == BigUint::ZERO {
        BigUint::from(DEFAULT_TOKEN_TRANSFER_GAS)
    } else {
        measured
    }
}

/// Gas overhead for token transfers NOT captured by `get_amount_out`, for one leg of a route.
///
/// `get_amount_out` includes pool computation gas plus any transfers the pool performs during
/// `swap()`. The input transfer is included in `get_amount_out` for:
///
/// - **Callback protocols**: the user pays the pool directly inside the callback.
/// - **ProtocolWillDebit** (`PROTOCOLS_NEEDING_APPROVAL`): the vault pulls from the router via
///   `transferFrom` inside `swap()`.
/// - **Optimizable-transfer-in protocols** (`PROTOCOLS_OPTIMIZABLE_TRANSFER_IN`): the user or the
///   previous pool sends the input directly to the pool, so there is no extra transfer to account
///   for. If the previous protocol sends its output to the router (`PROTOCOLS_OUTPUT_TO_ROUTER`),
///   the router forwards it to this pool, and this leg is charged for that transfer, unless this
///   pool debits the router.
/// - **Split strategy**: funds always flow through the router first; the caller accounts for the
///   user input transfer separately.
///
/// For all other protocols (e.g. UniswapV2), the Dispatcher transfers tokens to the pool
/// *before* calling `executor.swap()`, so the cost is NOT included in `get_amount_out`.
///
/// No token moves before the swap, in any strategy and at any position in the route, for:
///
/// - **A native input**: the executor sends it as `msg.value`, and the router approves nothing.
/// - **A burn of the router's own balance**: the native wrapper's unwrap, Lido's wstETH unwrap and
///   Rocket Pool's rETH burn.
///
/// The output transfer (pool → receiver/router) is always included in `get_amount_out`. A leg is
/// never charged here for its own output. The next leg is charged for the router's forward of it,
/// and `estimate_gas_usage` charges the final transfer to the receiver once per route.
///
/// This function adds what's missing:
///
/// - **Input**: for non-callback, non-optimizable, non-split protocols, the `transfer` that happens
///   before `executor.swap()`, and for an optimizable protocol, the router's forward of the
///   previous leg's output.
/// - **Approval**: the router's `approve(vault)` for ProtocolWillDebit protocols (Balancer V2,
///   Curve, etc.), even when no input transfer is charged. A native input needs no approval.
///
/// `estimate_gas_usage` charges this once per swap group. It is public so a solver can rank each
/// leg of a route on the gas this estimator will charge for it. `previous_protocol_system` is the
/// protocol of the leg before, or `None` for the first leg.
pub fn estimate_transfer_overhead(
    protocol_system: &str,
    token_in: &tycho_common::models::token::Token,
    token_out: &tycho_common::models::token::Token,
    previous_protocol_system: Option<&str>,
    strategy: &Strategy,
) -> BigUint {
    let mut overhead = BigUint::ZERO;

    // Input transfer: only needed when the router moves the input before swap().
    // - Callback protocols pull it inside the callback (part of swap gas).
    // - Hanji's orderbook pulls an ERC20 input inside the call its simulated gas was measured on.
    // - A native input travels as `msg.value`, with no transfer.
    // - The native wrapper, Lido's wstETH unwrap and Rocket Pool's rETH burn use the router's own
    //   balance. Of Lido's legs, only the stETH wrap moves a token in.
    // - An optimizable-transfer-in protocol receives its input directly from the user or the
    //   previous pool, unless the previous protocol sent its output to the router, which forwards
    //   it here. A pool that debits the router pulls that output itself, inside swap(). A split
    //   sends every leg's input from the router.
    let lido_wraps_steth =
        protocol_system == "lido_v4" && token_in.address.as_ref() == LIDO_STETH_ADDRESS;
    let input_moves_without_transfer = is_callback_protocol(protocol_system) ||
        protocol_system == HANJI_PROTOCOL_SYSTEM ||
        protocol_system == NATIVE_WRAPPER_PROTOCOL_SYSTEM ||
        protocol_system == "rocketpool" ||
        (protocol_system == "lido_v4" && !lido_wraps_steth) ||
        is_native_token(token_in);
    let router_forwards_previous_output = !needs_approval(protocol_system) &&
        previous_protocol_system
            .is_some_and(|previous| PROTOCOLS_OUTPUT_TO_ROUTER.contains(&previous));
    let router_sends_input = *strategy == Strategy::Split ||
        !optimizable_transfer_in(protocol_system) ||
        router_forwards_previous_output;
    if router_sends_input && !input_moves_without_transfer {
        overhead += transfer_token_gas(token_in);
    }

    // Lido's stETH wrap and Hanji's orderbook debit an ERC20 input, which the router approves. No
    // protocol needs an approval for a native input, which travels as `msg.value`.
    let debits_input = needs_approval(protocol_system) ||
        lido_wraps_steth ||
        protocol_system == HANJI_PROTOCOL_SYSTEM;
    if debits_input && !is_native_token(token_in) {
        overhead += BigUint::from(TOKEN_APPROVAL_GAS);
    }

    // The pAMM gas from `get_amount_out` prices a direct call to an already-funded pAMM; the
    // TychoFallbackRouter's own work — including the transfer that funds the pAMM from the
    // fallback router — comes on top.
    if protocol_system.starts_with(FALLBACK_PREFIX) {
        overhead += BigUint::from(FALLBACK_ROUTER_OVERHEAD_GAS);
    }

    // `BaibaiFallbackRouter` approves the entrypoint itself, which pays the receiver directly.
    if protocol_system == BAIBAI_FALLBACK_PROTOCOL_SYSTEM {
        overhead += BigUint::from(TOKEN_APPROVAL_GAS);
    }

    if protocol_system == HANJI_FALLBACK_PROTOCOL_SYSTEM {
        overhead += BigUint::from(HANJI_FALLBACK_ROUTER_GAS);
    }

    // The signed-quote routers approve the venue themselves and forward the output.
    if SIGNED_QUOTE_FALLBACK_PROTOCOL_SYSTEMS.contains(&protocol_system) {
        overhead += BigUint::from(TOKEN_APPROVAL_GAS);
        overhead += transfer_token_gas(token_out);
    }

    overhead
}

#[cfg(test)]
mod tests {
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::{models::protocol::ProtocolComponent, Bytes};

    use super::*;
    use crate::encoding::{
        evm::{
            constants::{
                BEBOP_FALLBACK_PROTOCOL_SYSTEM, HASHFLOW_FALLBACK_PROTOCOL_SYSTEM,
                LIQUORICE_FALLBACK_PROTOCOL_SYSTEM, NATIVE_FALLBACK_PROTOCOL_SYSTEM,
            },
            swap_encoder::FallbackSwapData,
        },
        models::{default_token, Solution, Strategy, Swap, UserTransferType},
    };

    fn lido_swap(token_in: Bytes, token_out: Bytes) -> Swap {
        Swap::new(
            ProtocolComponent { protocol_system: "lido_v4".to_string(), ..Default::default() },
            default_token(token_in),
            default_token(token_out),
            BigUint::from(100_000u64),
        )
    }

    /// Only the wrap leg moves a token out of the router: the router approves the wstETH contract,
    /// which pulls stETH. The submit legs send native ETH as `msg.value`, and the unwrap burns the
    /// router's own wstETH. Every Lido direction sends its output to the router, and the next leg
    /// and the settlement are charged for moving it, not this leg.
    #[test]
    fn lido_overhead_charges_only_the_wrap_leg() {
        let eth = native();
        let steth = Bytes::from(LIDO_STETH_ADDRESS.to_vec());
        let wsteth = Bytes::from(vec![0x77u8; 20]);

        let overhead = |token_in: Bytes, token_out: Bytes| {
            let swap = lido_swap(token_in, token_out);
            estimate_transfer_overhead(
                "lido_v4",
                swap.token_in(),
                swap.token_out(),
                None,
                &Strategy::Single,
            )
        };

        // One transfer in, priced from the token's own measured gas.
        let input = transfer_token_gas(&default_token(steth.clone()));

        assert_eq!(overhead(eth.clone(), steth.clone()), BigUint::ZERO);
        assert_eq!(overhead(eth, wsteth.clone()), BigUint::ZERO);
        assert_eq!(overhead(wsteth.clone(), steth.clone()), BigUint::ZERO);
        assert_eq!(overhead(steth, wsteth), input + BigUint::from(TOKEN_APPROVAL_GAS));
    }

    /// The chain's native token. `default_token` sets its transfer gas to 60k, as for an ERC20, so
    /// a test that uses it shows the estimator ignores that figure for native ETH.
    fn native() -> Bytes {
        Chain::Ethereum.native_token().address
    }

    /// A native input travels as `msg.value`, so no protocol is charged an input transfer or an
    /// approval for it, in any strategy and after any leg.
    #[rstest]
    fn test_native_input_overhead(
        #[values(NATIVE_WRAPPER_PROTOCOL_SYSTEM, "vm:curve", "rocketpool")] protocol_system: &str,
        #[values(None, Some("uniswap_v4"), Some(NATIVE_WRAPPER_PROTOCOL_SYSTEM))]
        previous_protocol_system: Option<&str>,
        #[values(Strategy::Single, Strategy::Sequential, Strategy::Split)] strategy: Strategy,
    ) {
        let overhead = estimate_transfer_overhead(
            protocol_system,
            &default_token(native()),
            &default_token(token_b()),
            previous_protocol_system,
            &strategy,
        );

        // input transfer                            0  ← native, sent as msg.value
        // approval                                  0  ← native; vm:curve approves a token input
        assert_eq!(overhead, BigUint::ZERO);
    }

    /// The native wrapper's unwrap and Rocket Pool's rETH burn use the router's own balance, so no
    /// token moves in, after any leg and in any strategy.
    #[rstest]
    fn test_burn_of_router_balance_overhead(
        #[values(NATIVE_WRAPPER_PROTOCOL_SYSTEM, "rocketpool")] protocol_system: &str,
        #[values(None, Some("uniswap_v3"), Some("vm:curve"))] previous_protocol_system: Option<
            &str,
        >,
        #[values(Strategy::Single, Strategy::Sequential, Strategy::Split)] strategy: Strategy,
    ) {
        let overhead = estimate_transfer_overhead(
            protocol_system,
            &default_token(token_a()),
            &default_token(native()),
            previous_protocol_system,
            &strategy,
        );

        assert_eq!(overhead, BigUint::ZERO);
    }

    /// A push-payment pool receives its input directly from the user or the previous pool, unless
    /// the previous protocol sent its output to the router, which then forwards it to the pool.
    #[rstest]
    #[case::first_leg(None, 0)]
    #[case::after_a_pool_that_pays_it(Some("uniswap_v3"), 0)]
    #[case::after_the_native_wrapper(Some(NATIVE_WRAPPER_PROTOCOL_SYSTEM), 60_000)]
    #[case::after_curve(Some("vm:curve"), 60_000)]
    fn test_push_payment_input_after_previous_leg(
        #[case] previous_protocol_system: Option<&str>,
        #[case] expected: u64,
    ) {
        let overhead = estimate_transfer_overhead(
            "uniswap_v2",
            &default_token(token_a()),
            &default_token(token_b()),
            previous_protocol_system,
            &Strategy::Sequential,
        );

        // the router's forward of the previous leg's output, at token_a's measured gas
        assert_eq!(overhead, BigUint::from(expected));
    }

    /// An ERC-4626 vault is push-payment when it comes first, but it debits the router, so it
    /// pulls the previous leg's output from the router itself, inside swap().
    #[rstest]
    #[case::first_leg(None)]
    #[case::after_the_native_wrapper(Some(NATIVE_WRAPPER_PROTOCOL_SYSTEM))]
    #[case::after_curve(Some("vm:curve"))]
    fn test_debiting_push_payment_input_after_previous_leg(
        #[case] previous_protocol_system: Option<&str>,
    ) {
        let overhead = estimate_transfer_overhead(
            "erc4626",
            &default_token(token_a()),
            &default_token(token_b()),
            previous_protocol_system,
            &Strategy::Sequential,
        );

        // input transfer                            0  ← the vault pulls it inside swap()
        // approval                             25_000
        assert_eq!(overhead, BigUint::from(TOKEN_APPROVAL_GAS));
    }

    /// Hanji's overhead on Base: no input transfer, since the orderbook pulls an ERC20 input
    /// inside the call its gas was measured on and takes native ETH as `msg.value`, and the
    /// router's approval of an ERC20 input. Its output goes to the router, and the next leg and the
    /// settlement are charged for moving it.
    #[rstest]
    #[case::erc20_input(Chain::Base.wrapped_native_token().unwrap().address, true)]
    #[case::native_input(Chain::Base.native_token().address, false)]
    fn test_hanji_overhead(
        #[case] token_in: Bytes,
        #[case] approved: bool,
        #[values(Strategy::Single, Strategy::Sequential, Strategy::Split)] strategy: Strategy,
    ) {
        let mut token_in = default_token(token_in);
        token_in.chain = Chain::Base;
        let token_out = default_token(Bytes::from(vec![0x83; 20]));
        let approval = if approved { TOKEN_APPROVAL_GAS } else { 0 };

        let overhead = estimate_transfer_overhead(
            HANJI_PROTOCOL_SYSTEM,
            &token_in,
            &token_out,
            None,
            &strategy,
        );

        assert_eq!(overhead, BigUint::from(approval));
    }

    fn make_swap(protocol: &str) -> Swap {
        Swap::new(
            ProtocolComponent { protocol_system: protocol.to_string(), ..Default::default() },
            default_token(Bytes::from(vec![0x01u8; 20])),
            default_token(Bytes::from(vec![0x02u8; 20])),
            BigUint::from(100_000u64), // pool gas
        )
    }

    fn uniswap_v3_fallback() -> FallbackSwapData {
        FallbackSwapData::UniswapV3 { pool: Bytes::from(vec![0x0au8; 20]) }
    }

    /// A `protocol` leg whose `user_data` names `fallback` as its fallback pool.
    fn make_fallback_swap(protocol: &str, fallback: &FallbackSwapData) -> Swap {
        let user_data = serde_json::to_vec(fallback).expect("fallback data serializes");
        make_swap(protocol).with_user_data(Bytes::from(user_data))
    }

    fn make_solution(swaps: Vec<Swap>) -> Solution {
        Solution::new(
            Bytes::from(vec![0x00u8; 20]),
            Bytes::from(vec![0x00u8; 20]),
            Bytes::from(vec![0x01u8; 20]),
            Bytes::from(vec![0x02u8; 20]),
            BigUint::from(1u64),
            BigUint::from(0u64),
            BigUint::from(0u64),
            swaps,
        )
    }

    fn make_swap_with_tokens(protocol: &str, token_in: Bytes, token_out: Bytes, gas: u64) -> Swap {
        Swap::new(
            ProtocolComponent { protocol_system: protocol.to_string(), ..Default::default() },
            default_token(token_in),
            default_token(token_out),
            BigUint::from(gas),
        )
    }

    fn token_a() -> Bytes {
        Bytes::from(vec![0x01u8; 20])
    }
    fn token_b() -> Bytes {
        Bytes::from(vec![0x02u8; 20])
    }
    fn token_c() -> Bytes {
        Bytes::from(vec![0x03u8; 20])
    }

    #[rstest]
    #[case::uniswap_v2("uniswap_v2")]
    #[case::dodo_amm_v2("dodo_amm_v2")]
    fn test_single_optimizable_transfer_in(#[case] protocol_system: &str) {
        // Both are in PROTOCOLS_OPTIMIZABLE_TRANSFER_IN: the router-to-pool input transfer is
        // skipped (tokens are sent directly). Only the user transfer and the settlement remain.
        let solution = make_solution(vec![make_swap(protocol_system)]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // input transfer                            0  ← optimizable, skip router→pool hop
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(200_000u64));
    }

    #[test]
    fn test_single_price_level_stream_pamm() {
        // Push-payment pAMMs are funded directly (fundsExpectedAddress is the venue), so like
        // uniswap_v2 the router-to-pool input transfer is skipped — for every venue under the
        // prefix.
        let solution = make_solution(vec![make_swap("pricelevelstream:fermiswap")]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // input transfer                            0  ← push-payment, funds sent directly
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(200_000u64));
    }

    #[test]
    fn test_single_efficient_prop_listing_door() {
        // A listing door is push-payment like any IPropAMM venue: the router funds the door
        // directly, so the router-to-pool input transfer is skipped.
        let solution = make_solution(vec![make_swap(EFFICIENT_PROP_PROTOCOL_SYSTEM)]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // input transfer                            0  ← push-payment, funds sent directly
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(200_000u64));
    }

    #[test]
    fn test_single_fallback_router() {
        // Routing a pAMM through the TychoFallbackRouter keeps the leg push-payment (the funded
        // address is the fallback router), so no input transfer; the wrapper overhead is extra.
        let solution =
            make_solution(vec![make_fallback_swap("fallback:fermiswap", &uniswap_v3_fallback())]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // input transfer                            0  ← push-payment, funds sent directly
        // fallback router overhead             40_000  ← FALLBACK_ROUTER_OVERHEAD_GAS
        // fallback quote (Uniswap V3)          30_000  ← fallback_quote_gas
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(270_000u64));
    }

    #[test]
    fn test_single_metric_fallback_router() {
        let solution = make_solution(vec![make_fallback_swap(
            METRIC_FALLBACK_PROTOCOL_SYSTEM,
            &uniswap_v3_fallback(),
        )]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // fallback router overhead             40_000  ← FALLBACK_ROUTER_OVERHEAD_GAS
        // fallback quote (Uniswap V3)          30_000  ← fallback_quote_gas
        // pool gas                            100_000
        // simulated quote                     100_000  ← the pool gas again
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(370_000u64));
    }

    #[rstest]
    #[case::uniswap_v2(
        FallbackSwapData::UniswapV2 { pair: Bytes::from(vec![0x0au8; 20]), fee_bps: 30 },
        8_000
    )]
    #[case::uniswap_v3(uniswap_v3_fallback(), 30_000)]
    #[case::uniswap_v4(
        FallbackSwapData::UniswapV4 {
            fee: 500,
            tick_spacing: 10,
            hook: Bytes::default(),
            hook_data: Bytes::default(),
        },
        85_000
    )]
    #[case::curve(
        FallbackSwapData::Curve { pool: Bytes::from(vec![0x0au8; 20]), pool_type: 1, i: 0, j: 1 },
        50_000
    )]
    #[case::fluid_v1(
        FallbackSwapData::FluidV1 { dex: Bytes::from(vec![0x0au8; 20]), zero2one: true },
        36_000
    )]
    #[case::aerodrome_v1(
        FallbackSwapData::AerodromeV1 { pool: Bytes::from(vec![0x0au8; 20]) },
        27_000
    )]
    #[case::slipstreams(
        FallbackSwapData::Slipstreams { pool: Bytes::from(vec![0x0au8; 20]) },
        250_000
    )]
    fn test_fallback_quote_gas_by_protocol(
        #[case] fallback: FallbackSwapData,
        #[case] expected: u64,
    ) {
        let swap = make_fallback_swap("fallback:fermiswap", &fallback);

        assert_eq!(fallback_quote_gas(&swap), expected);
    }

    #[test]
    fn test_uniswap_v3_fallback_quote_simulated_without_static_quoter() {
        let mut token_in = default_token(token_a());
        token_in.chain = Chain::Arbitrum;
        let user_data =
            serde_json::to_vec(&uniswap_v3_fallback()).expect("fallback data serializes");
        let swap = Swap::new(
            ProtocolComponent {
                protocol_system: "fallback:fermiswap".to_string(),
                ..Default::default()
            },
            token_in,
            default_token(token_b()),
            BigUint::from(100_000u64),
        )
        .with_user_data(Bytes::from(user_data));

        assert_eq!(fallback_quote_gas(&swap), 110_000);
    }

    #[test]
    fn test_fallback_quote_without_fallback_protocol_takes_highest_budget() {
        assert_eq!(fallback_quote_gas(&make_swap("fallback:fermiswap")), 110_000);

        let unknown = make_swap("fallback:fermiswap")
            .with_user_data(Bytes::from(br#"{"fallback_protocol":"balancer_v2"}"#.to_vec()));
        assert_eq!(fallback_quote_gas(&unknown), 110_000);
    }

    #[test]
    fn test_single_baibai_fallback_router() {
        let solution = make_solution(vec![make_fallback_swap(
            BAIBAI_FALLBACK_PROTOCOL_SYSTEM,
            &uniswap_v3_fallback(),
        )]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // fallback router overhead             40_000  ← FALLBACK_ROUTER_OVERHEAD_GAS
        // entrypoint approval                  25_000  ← TOKEN_APPROVAL_GAS
        // quoteFor                             22_000  ← BAIBAI_QUOTE_FOR_GAS
        // fallback quote (Uniswap V3)          30_000  ← fallback_quote_gas
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(317_000u64));
    }

    /// `HanjiFallbackRouter` runs the orderbook first, so it quotes no fallback.
    #[test]
    fn test_single_hanji_fallback_router() {
        let solution = make_solution(vec![make_fallback_swap(
            HANJI_FALLBACK_PROTOCOL_SYSTEM,
            &uniswap_v3_fallback(),
        )]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // fallback router overhead             40_000  ← FALLBACK_ROUTER_OVERHEAD_GAS
        // fitted residual                      58_000  ← HANJI_FALLBACK_ROUTER_GAS
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(298_000u64));
    }

    /// `ElfomofiFallbackRouter` quotes ElFomoFi, at half its swap gas, and the fallback.
    #[test]
    fn test_single_elfomofi_fallback_router() {
        let solution = make_solution(vec![make_fallback_swap(
            ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM,
            &uniswap_v3_fallback(),
        )]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // fallback router overhead             40_000  ← FALLBACK_ROUTER_OVERHEAD_GAS
        // ElFomoFi quote                       50_000  ← ELFOMOFI_QUOTE_GAS_PERCENT of the pool gas
        // fallback quote (Uniswap V3)          30_000  ← fallback_quote_gas
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(320_000u64));
    }

    #[test]
    fn test_single_bebop_fallback_router() {
        let solution = make_solution(vec![make_swap(BEBOP_FALLBACK_PROTOCOL_SYSTEM)]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // fallback router overhead             40_000  ← FALLBACK_ROUTER_OVERHEAD_GAS
        // settlement approval                  25_000  ← TOKEN_APPROVAL_GAS
        // output forward                       60_000  ← TOKEN_GAS
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(325_000u64));
    }

    #[rstest]
    #[case::hashflow(HASHFLOW_FALLBACK_PROTOCOL_SYSTEM)]
    #[case::native(NATIVE_FALLBACK_PROTOCOL_SYSTEM)]
    #[case::liquorice(LIQUORICE_FALLBACK_PROTOCOL_SYSTEM)]
    fn test_single_signed_quote_fallback_router(#[case] protocol_system: &str) {
        let solution = make_solution(vec![make_swap(protocol_system)]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // The same charges as the Bebop fallback router.
        assert_eq!(gas, BigUint::from(325_000u64));
    }

    #[test]
    fn test_split_fallback_router() {
        // Split funds always route through the router first, so the router→fallback-router
        // transfer is back on top of the wrapper overhead.
        let solution = make_solution(vec![
            make_fallback_swap("fallback:fermiswap", &uniswap_v3_fallback()).with_split(0.5),
            make_swap("uniswap_v2").with_split(0.5),
        ]);
        let gas = estimate_gas_usage(&solution, Strategy::Split);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // leg1 input transfer                  60_000  ← Split reintroduces the router hop
        // leg1 fallback router overhead        40_000  ← FALLBACK_ROUTER_OVERHEAD_GAS
        // leg1 fallback quote (Uniswap V3)     30_000  ← fallback_quote_gas
        // leg1 pool gas                       100_000
        // leg2 input transfer                  60_000  ← Split reintroduces the router hop
        // leg2 pool gas                       100_000
        // settlement (router → receiver)       60_000  ← a split settles through the router
        assert_eq!(gas, BigUint::from(490_000u64));
    }

    #[test]
    fn test_single_transfer_from_with_approval() {
        let solution = make_solution(vec![make_swap("ring_swap_v2")]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // input transfer (router → wrapper)    60_000  ← measured token gas
        // approval (ProtocolWillDebit)         25_000  ← TOKEN_APPROVAL_GAS
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(285_000u64));
    }

    #[rstest]
    // callback pulls a regular transfer inside swap()          0
    #[case::callback_transfer_from(
        "uniswap_v3",
        UserTransferType::TransferFrom,
        Strategy::Single,
        0
    )]
    // USER_PERMIT2_TRANSFER − the transfer in pool gas    40_000
    #[case::callback_permit2(
        "uniswap_v3",
        UserTransferType::TransferFromPermit2,
        Strategy::Single,
        40_000
    )]
    // DEFAULT_TOKEN_TRANSFER_GAS                          40_000
    #[case::push_payment_transfer_from(
        "fallback:fermiswap",
        UserTransferType::TransferFrom,
        Strategy::Sequential,
        40_000
    )]
    // USER_PERMIT2_TRANSFER                               80_000
    #[case::push_payment_permit2(
        "uniswap_v2",
        UserTransferType::TransferFromPermit2,
        Strategy::Single,
        80_000
    )]
    // split funds go through the router first: DEFAULT_TOKEN_TRANSFER_GAS 40_000
    #[case::split_callback("uniswap_v3", UserTransferType::UseVaultsFunds, Strategy::Split, 40_000)]
    fn test_user_transfer_gas(
        #[case] first_protocol_system: &str,
        #[case] user_transfer_type: UserTransferType,
        #[case] strategy: Strategy,
        #[case] expected: u64,
    ) {
        let gas = estimate_user_transfer_gas(
            first_protocol_system,
            &default_token(token_a()),
            &user_transfer_type,
            &strategy,
        );

        assert_eq!(gas, BigUint::from(expected));
    }

    /// The user sends a native input as the `msg.value` of the call to the router, so it adds no
    /// gas for any first protocol, transfer type or strategy.
    #[rstest]
    fn test_user_transfer_gas_native_input(
        #[values(NATIVE_WRAPPER_PROTOCOL_SYSTEM, "vm:curve", "uniswap_v4")]
        first_protocol_system: &str,
        #[values(
            UserTransferType::TransferFrom,
            UserTransferType::TransferFromPermit2,
            UserTransferType::UseVaultsFunds
        )]
        user_transfer_type: UserTransferType,
        #[values(Strategy::Single, Strategy::Sequential, Strategy::Split)] strategy: Strategy,
    ) {
        let gas = estimate_user_transfer_gas(
            first_protocol_system,
            &default_token(native()),
            &user_transfer_type,
            &strategy,
        );

        assert_eq!(gas, BigUint::ZERO);
    }

    #[test]
    fn test_single_native_input_wrap() {
        let solution = make_solution(vec![make_swap_with_tokens(
            NATIVE_WRAPPER_PROTOCOL_SYSTEM,
            native(),
            token_b(),
            7_000,
        )]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer                             0  ← native, sent as msg.value
        // input transfer                            0  ← native, sent as msg.value
        // pool gas                              7_000
        // settlement (router → receiver)       60_000  ← token_b's measured gas
        assert_eq!(gas, BigUint::from(67_000u64));
    }

    #[test]
    fn test_single_native_output_unwrap() {
        let solution = make_solution(vec![make_swap_with_tokens(
            NATIVE_WRAPPER_PROTOCOL_SYSTEM,
            token_a(),
            native(),
            14_000,
        )]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // input transfer                            0  ← withdraw burns the router's balance
        // pool gas                             14_000
        // settlement (router → receiver)        9_300  ← NATIVE_TRANSFER_GAS, sent with sendValue
        assert_eq!(gas, BigUint::from(63_300u64));
    }

    #[test]
    fn test_single_callback_protocol_native_output() {
        let solution =
            make_solution(vec![make_swap_with_tokens("uniswap_v4", token_a(), native(), 100_000)]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer                             0  ← callback + TransferFrom, nothing extra
        // input transfer                            0  ← callback, in pool gas
        // pool gas                            100_000
        // settlement (router → receiver)        9_300  ← NATIVE_TRANSFER_GAS, sent with sendValue
        assert_eq!(gas, BigUint::from(109_300u64));
    }

    #[test]
    fn test_sequential_native_input_through_the_wrapper() {
        // ETH -> WETH on the native wrapper, then WETH -> C on uniswap_v2. The router forwards the
        // wrapped output to the pair.
        let solution = make_solution(vec![
            make_swap_with_tokens(NATIVE_WRAPPER_PROTOCOL_SYSTEM, native(), token_b(), 7_000),
            make_swap_with_tokens("uniswap_v2", token_b(), token_c(), 100_000),
        ]);
        let gas = estimate_gas_usage(&solution, Strategy::Sequential);

        // user transfer                             0  ← native, sent as msg.value
        // hop1 input transfer                       0  ← native, sent as msg.value
        // hop1 pool gas                         7_000
        // hop2 input (router → pair)           60_000  ← the router forwards the wrapped output
        // hop2 pool gas                       100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(227_000u64));
    }

    #[test]
    fn test_sequential_native_input_wrap_then_callback_pool() {
        // ETH -> WETH on the native wrapper, then WETH -> C on uniswap_v3, which pulls the wrapped
        // output from the router inside its callback.
        let solution = make_solution(vec![
            make_swap_with_tokens(NATIVE_WRAPPER_PROTOCOL_SYSTEM, native(), token_b(), 7_000),
            make_swap_with_tokens("uniswap_v3", token_b(), token_c(), 100_000),
        ]);
        let gas = estimate_gas_usage(&solution, Strategy::Sequential);

        // user transfer                             0  ← native, sent as msg.value
        // hop1 input transfer                       0  ← native, sent as msg.value
        // hop1 pool gas                         7_000
        // hop2 input transfer                       0  ← callback, in pool gas
        // hop2 pool gas                       100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(167_000u64));
    }

    #[test]
    fn test_sequential_native_output_callback_pool_then_unwrap() {
        // A -> WETH on uniswap_v3, which sends its output to the router, then WETH -> ETH on the
        // native wrapper.
        let solution = make_solution(vec![
            make_swap_with_tokens("uniswap_v3", token_a(), token_b(), 100_000),
            make_swap_with_tokens(NATIVE_WRAPPER_PROTOCOL_SYSTEM, token_b(), native(), 14_000),
        ]);
        let gas = estimate_gas_usage(&solution, Strategy::Sequential);

        // user transfer                             0  ← callback + TransferFrom, nothing extra
        // hop1 pool gas                       100_000
        // hop2 input transfer                       0  ← withdraw burns the router's balance
        // hop2 pool gas                        14_000
        // settlement (router → receiver)        9_300  ← NATIVE_TRANSFER_GAS, sent with sendValue
        assert_eq!(gas, BigUint::from(123_300u64));
    }

    #[test]
    fn test_sequential_unwrap_then_native_input_callback_pool() {
        // WETH -> ETH on the native wrapper, then ETH -> C on uniswap_v4, which receives the ETH
        // from the router.
        let solution = make_solution(vec![
            make_swap_with_tokens(NATIVE_WRAPPER_PROTOCOL_SYSTEM, token_a(), native(), 14_000),
            make_swap_with_tokens("uniswap_v4", native(), token_c(), 100_000),
        ]);
        let gas = estimate_gas_usage(&solution, Strategy::Sequential);

        // user transfer (TransferFrom)         40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // hop1 input transfer                       0  ← withdraw burns the router's balance
        // hop1 pool gas                        14_000
        // hop2 input transfer                       0  ← native, from the router's balance
        // hop2 pool gas                       100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(214_000u64));
    }

    #[test]
    fn test_split_native_input_wrap_leg() {
        // ETH -> WETH split between the native wrapper and uniswap_v4. Both legs leave their
        // output in the router, which settles it once.
        let solution = make_solution(vec![
            make_swap_with_tokens(NATIVE_WRAPPER_PROTOCOL_SYSTEM, native(), token_b(), 7_000)
                .with_split(0.5),
            make_swap_with_tokens("uniswap_v4", native(), token_b(), 100_000),
        ]);
        let gas = estimate_gas_usage(&solution, Strategy::Split);

        // user transfer                             0  ← native, sent as msg.value
        // leg1 input transfer                       0  ← native, sent as msg.value
        // leg1 pool gas                         7_000
        // leg2 input transfer                       0  ← native and callback
        // leg2 pool gas                       100_000
        // settlement (router → receiver)       60_000  ← a split settles through the router
        assert_eq!(gas, BigUint::from(167_000u64));
    }

    #[test]
    fn test_single_callback_protocol() {
        // The pool pulls funds inside the callback, so that cost is already in pool gas. The only
        // extra is the fee path's output transfer.
        let solution = make_solution(vec![make_swap("uniswap_v4")]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user transfer                             0  ← callback + TransferFrom, nothing extra
        // input transfer                            0  ← callback, in pool gas
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(160_000u64));
    }

    #[test]
    fn test_single_callback_protocol_covers_every_v3_and_slipstream_fork() {
        // Every fork in either list pays inside the Uniswap V3 swap callback, so each costs the
        // same as `test_single_callback_protocol`, including a fork added to a list later.
        for protocol_system in UNISWAP_V3_FORKS
            .iter()
            .chain(SLIPSTREAMS_FORKS)
        {
            let solution = make_solution(vec![make_swap(protocol_system)]);
            let gas = estimate_gas_usage(&solution, Strategy::Single);

            assert_eq!(gas, BigUint::from(160_000u64), "{protocol_system}");
        }
    }

    #[test]
    fn test_single_permit2_with_approval() {
        // rfq:bebop is not callback, not optimizable, and needs an approval (ProtocolWillDebit).
        // With Permit2 the user transfer costs 80k instead of 40k.
        let solution = make_solution(vec![make_swap("rfq:bebop")])
            .with_user_transfer_type(UserTransferType::TransferFromPermit2);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // user permit2 transfer                80_000  ← USER_PERMIT2_TRANSFER
        // approval (ProtocolWillDebit)         25_000  ← TOKEN_APPROVAL_GAS
        // input transfer (router → pool)       60_000  ← TOKEN_GAS
        // pool gas                            100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(325_000u64));
    }

    #[test]
    fn test_sequential_two_hops() {
        // Sequential uniswap_v2 → uniswap_v3: uniswap_v2 is in PROTOCOLS_OPTIMIZABLE_TRANSFER_IN
        // so its input transfer is skipped; uniswap_v3 is callback so its input is also
        // skipped. User transfer once (first hop, non-callback). Settlement once.
        let solution = make_solution(vec![make_swap("uniswap_v2"), make_swap("uniswap_v3")]);
        let gas = estimate_gas_usage(&solution, Strategy::Sequential);

        // user transfer (first hop, TransferFrom) 40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // hop1 input transfer                       0  ← uniswap_v2 is optimizable
        // hop1 pool gas                        100_000
        // hop2 input transfer                       0  ← callback
        // hop2 pool gas                        100_000
        // settlement (router → receiver)       60_000
        assert_eq!(gas, BigUint::from(300_000u64));
    }

    #[test]
    fn test_sequential_two_hops_output_to_router() {
        // Sequential curve → uniswap_v2:
        // vm:curve sends its output to the router, which forwards it to the uniswap_v2 pair
        let solution = make_solution(vec![make_swap("vm:curve"), make_swap("uniswap_v2")]);
        let gas = estimate_gas_usage(&solution, Strategy::Sequential);

        // user transfer (first hop, TransferFrom) 40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // hop1 pool gas                        100_000
        // hop1 input transfer (router → pool)   60_000  ← vm:curve is not optimizable/callback
        // hop1 approval (ProtocolWillDebit)     25_000  ← TOKEN_APPROVAL_GAS
        // hop2 pool gas                        100_000
        // hop2 input (router → pair)            60_000  ← the router forwards vm:curve's output
        // settlement (router → receiver)        60_000
        assert_eq!(gas, BigUint::from(445_000u64));
    }

    #[test]
    fn test_sequential_two_hops_signed_quote_output_to_router() {
        // Sequential rfq:euclid → uniswap_v2:
        // the 1inch router pays the TychoRouter, which sends the output on to the next pool
        let solution = make_solution(vec![make_swap("rfq:euclid"), make_swap("uniswap_v2")]);
        let gas = estimate_gas_usage(&solution, Strategy::Sequential);

        // user transfer (first hop, TransferFrom) 40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // hop1 pool gas                        100_000
        // hop1 input transfer (router → pool)   60_000  ← rfq:euclid is not optimizable/callback
        // hop1 approval (ProtocolWillDebit)     25_000  ← TOKEN_APPROVAL_GAS
        // hop2 pool gas                        100_000
        // hop2 input (router → pair)            60_000  ← the router forwards rfq:euclid's output
        // settlement (router → receiver)        60_000
        assert_eq!(gas, BigUint::from(445_000u64));
    }

    #[test]
    fn test_single_grouped_two_hops_usv4() {
        // Two consecutive USV4 hops get grouped: intermediate transfer is saved.
        // A→B→C on uniswap_v4 becomes one group with flash accounting.
        let solution = make_solution(vec![
            make_swap_with_tokens("uniswap_v4", token_a(), token_b(), 100_000),
            make_swap_with_tokens("uniswap_v4", token_b(), token_c(), 100_000),
        ]);
        let gas = estimate_gas_usage(&solution, Strategy::Single);

        // group estimated_gas: 200_000 - token_b.gas(60k) - token_b.gas(60k) = 80_000
        //   (first.token_out=60k + last.token_in=60k subtracted by compute_group_gas)
        // transfer overhead: 0 (callback protocol)
        // user transfer: 0 (callback + TransferFrom)
        // settlement: 60_000 (router → receiver)
        assert_eq!(gas, BigUint::from(140_000u64));
    }

    #[test]
    fn test_sequential_mixed_grouped_and_ungrouped() {
        // A→B→C on uniswap_v4 (grouped), then C→D on uniswap_v2 (separate).
        let token_d = Bytes::from(vec![0x04u8; 20]);
        let solution = make_solution(vec![
            make_swap_with_tokens("uniswap_v4", token_a(), token_b(), 100_000),
            make_swap_with_tokens("uniswap_v4", token_b(), token_c(), 100_000),
            make_swap_with_tokens("uniswap_v2", token_c(), token_d, 100_000),
        ]);
        let gas = estimate_gas_usage(&solution, Strategy::Sequential);

        // group1 (usv4): 200_000 - 60k - 60k = 80_000 (intermediate B transfers saved)
        // group1 transfer overhead: 0 (callback)
        // group2 (usv2): 100_000
        // group2 transfer overhead: 0 (optimizable transfer in)
        // user transfer: 0 (first group is callback + TransferFrom)
        // settlement: 60_000 (router → receiver)
        assert_eq!(gas, BigUint::from(240_000u64));
    }

    #[test]
    fn test_split_two_legs() {
        // Split swap with two equal legs. User transfer once. Extra router transfer at the end
        // because it is a split swap
        let solution = make_solution(vec![
            make_swap("uniswap_v2").with_split(0.5),
            make_swap("uniswap_v3").with_split(0.5),
        ]);
        let gas = estimate_gas_usage(&solution, Strategy::Split);

        // user transfer (TransferFrom)          40_000  ← DEFAULT_TOKEN_TRANSFER_GAS
        // transfer for leg1 (not optimized)     60_000  ← TOKEN_GAS
        // leg1 pool gas                        100_000
        // leg2 pool gas                        100_000
        // settlement (router → receiver)       60_000  ← a split settles through the router
        assert_eq!(gas, BigUint::from(360_000u64));
    }
}
