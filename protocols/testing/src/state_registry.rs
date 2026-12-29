use tycho_simulation::{
    evm::{
        engine_db::tycho_db::PreCachedDB,
        protocol::{
            aero_basic::state::AeroBasicState,
            aerodrome_slipstreams::state::AerodromeSlipstreamsState,
            aerodrome_v1::state::AerodromeV1State,
            biconomy::BiconomyState,
            curve::CurveState,
            dodo_amm_v2::state::DodoAmmV2State,
            dollarstore::state::DollarStoreState,
            ekubo::state::EkuboState,
            ekubo_v3::state::EkuboV3State,
            erc4626::state::ERC4626State,
            etherfi::state::EtherfiState,
            filters::{curve_filter, ekubo_v3_extension_filter},
            fluid::FluidV1,
            lido_v4::state::LidoV4State,
            lunarbase::LunarBaseState,
            pancakeswap_infinity_bin::state::PancakeswapInfinityBinState,
            pancakeswap_v2::state::PancakeswapV2State,
            ramses_v3::state::RamsesV3State,
            ring_swap_v2::state::RingSwapV2State,
            rocketpool::state::RocketpoolState,
            sky::state::SkyState,
            uniswap_v2::state::UniswapV2State,
            uniswap_v3::state::UniswapV3State,
            uniswap_v4::state::UniswapV4State,
            vm::state::EVMPoolState,
        },
        stream::ProtocolStreamBuilder,
    },
    protocol::models::DecoderContext,
    tycho_client::feed::component_tracker::ComponentFilter,
    tycho_common::{dto::TvlThresholdTier, models::Chain},
};

/// Register decoder based on protocol system. Defaults to EVMPoolState.
/// To add a new protocol, just add a case to the match statement.
pub fn register_protocol(
    stream_builder: ProtocolStreamBuilder,
    protocol_system: &str,
    chain: Chain,
    decoder_context: DecoderContext,
) -> ProtocolStreamBuilder {
    let tvl = chain.default_tvl_threshold(TvlThresholdTier::Medium);
    let tvl_filter = ComponentFilter::with_tvl_range(tvl, tvl);

    match protocol_system {
        "uniswap_v2" | "sushiswap_v2" => stream_builder
            .exchange_with_decoder_context::<UniswapV2State>(
                protocol_system,
                tvl_filter,
                None,
                decoder_context,
            ),
        "ring_swap_v2" => stream_builder.exchange_with_decoder_context::<RingSwapV2State>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "dodo_amm_v2" => stream_builder.exchange_with_decoder_context::<DodoAmmV2State>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "pancakeswap_v2" => stream_builder.exchange_with_decoder_context::<PancakeswapV2State>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "uniswap_v3" | "pancakeswap_v3" | "sushiswap_v3" | "robinswap_v3" | "gigadex_v3" |
        "swaphood_v3" | "kleos_v3" | "elyspump_v3" | "stockiumswap_v3" | "lista_v3" => {
            stream_builder.exchange_with_decoder_context::<UniswapV3State>(
                protocol_system,
                tvl_filter,
                None,
                decoder_context,
            )
        }
        "ramses_v3" => stream_builder.exchange_with_decoder_context::<RamsesV3State>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        // SignedExclusiveSwap pools are excluded: swapping one needs a per-swap signature the
        // harness has no source for.
        "ekubo_v3" => stream_builder.exchange_with_decoder_context::<EkuboV3State>(
            protocol_system,
            tvl_filter,
            Some(ekubo_v3_extension_filter),
            decoder_context,
        ),
        "ekubo_v2" => stream_builder.exchange_with_decoder_context::<EkuboState>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        // PancakeSwap Infinity CL pools are Uniswap v4 pools with the same attribute schema; the
        // hooked ones carry their hook in `hooks` for the registered native handler.
        "uniswap_v4" |
        "uniswap_v4_hooks" |
        "pancakeswap_infinity_cl" |
        "pancakeswap_infinity_cl_hooks" |
        "pancakeswap_infinity_cl_dual_yield" => stream_builder
            .exchange_with_decoder_context::<UniswapV4State>(
                protocol_system,
                tvl_filter,
                None,
                decoder_context,
            ),
        "fluid_v1" => stream_builder.exchange_with_decoder_context::<FluidV1>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "erc4626" => stream_builder.exchange_with_decoder_context::<ERC4626State>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "etherfi" => stream_builder.exchange_with_decoder_context::<EtherfiState>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "lido_v4" => stream_builder.exchange_with_decoder_context::<LidoV4State>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "rocketpool" => stream_builder.exchange_with_decoder_context::<RocketpoolState>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "dollarstore" => stream_builder.exchange_with_decoder_context::<DollarStoreState>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "sky" => stream_builder.exchange_with_decoder_context::<SkyState>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "lunarbase" => stream_builder.exchange_with_decoder_context::<LunarBaseState>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "biconomy" => stream_builder.exchange_with_decoder_context::<BiconomyState>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "aerodrome_slipstreams" => stream_builder
            .exchange_with_decoder_context::<AerodromeSlipstreamsState>(
                protocol_system,
                tvl_filter,
                None,
                decoder_context,
            ),
        "aerodrome_v1" => stream_builder.exchange_with_decoder_context::<AerodromeV1State>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "aero_basic" => stream_builder.exchange_with_decoder_context::<AeroBasicState>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
        "up_v3" | "aero_cl" => stream_builder
            .exchange_with_decoder_context::<AerodromeSlipstreamsState>(
                protocol_system,
                tvl_filter,
                None,
                decoder_context,
            ),
        "pancakeswap_infinity_bin" => stream_builder
            .exchange_with_decoder_context::<PancakeswapInfinityBinState>(
                protocol_system,
                tvl_filter,
                None,
                decoder_context,
            ),
        "vm:curve" => stream_builder.exchange_with_decoder_context::<CurveState>(
            protocol_system,
            tvl_filter,
            Some(curve_filter),
            decoder_context,
        ),
        // Default to EVMPoolState for all other protocols
        _ => stream_builder.exchange_with_decoder_context::<EVMPoolState<PreCachedDB>>(
            protocol_system,
            tvl_filter,
            None,
            decoder_context,
        ),
    }
}
