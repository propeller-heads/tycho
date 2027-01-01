use std::{collections::HashMap, str::FromStr};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::{
        constants::{
            BAIBAI_FALLBACK_PROTOCOL_SYSTEM, BAIBAI_PROTOCOL_SYSTEM,
            BEBOP_FALLBACK_PROTOCOL_SYSTEM, DEFAULT_EXECUTORS_JSON, EFFICIENT_PROP_PROTOCOL_SYSTEM,
            ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM, ELFOMOFI_PROTOCOL_SYSTEM, FALLBACK_KEY,
            FALLBACK_PREFIX, HANJI_FALLBACK_PROTOCOL_SYSTEM, HANJI_PROTOCOL_SYSTEM,
            HASHFLOW_FALLBACK_PROTOCOL_SYSTEM, LIQUIDFI_PROTOCOL_SYSTEM,
            LIQUORICE_FALLBACK_PROTOCOL_SYSTEM, METRIC_FALLBACK_PROTOCOL_SYSTEM,
            NATIVE_FALLBACK_PROTOCOL_SYSTEM, NATIVE_WRAPPER_PROTOCOL_SYSTEM, NEW_EXECUTORS_JSON,
            PRICE_LEVEL_STREAM_KEY, PRICE_LEVEL_STREAM_PREFIX, PROTOCOL_SPECIFIC_CONFIG,
            SIGNED_QUOTE_FALLBACK_PROTOCOL_SYSTEMS, SLIPSTREAMS_FORKS, SUBSIDY_KEY,
            UNISWAP_V2_FORKS, UNISWAP_V3_FORKS,
        },
        subsidy::SubsidyEncoder,
        swap_encoder::{
            aerodrome_v1::AerodromeV1SwapEncoder, aqua0::Aqua0SwapEncoder,
            baibai::BaibaiSwapEncoder, baibai_fallback::BaibaiFallbackSwapEncoder,
            balancer_v2::BalancerV2SwapEncoder, balancer_v3::BalancerV3SwapEncoder,
            bebop::BebopSwapEncoder, bebop_fallback::BebopFallbackSwapEncoder,
            curve::CurveSwapEncoder, dodo_amm_v2::DodoAmmV2SwapEncoder,
            dollarstore::DollarStoreSwapEncoder, ekubo::EkuboSwapEncoder,
            ekubo_v3::EkuboV3SwapEncoder, elfomofi::ElfomofiSwapEncoder,
            elfomofi_fallback::ElfomofiFallbackSwapEncoder, erc_4626::ERC4626SwapEncoder,
            etherfi::EtherfiSwapEncoder, euclid::EuclidSwapEncoder, fallback::FallbackSwapEncoder,
            fermiswap::FermiSwapEncoder, fluid_v1::FluidV1SwapEncoder, hanji::HanjiSwapEncoder,
            hanji_fallback::HanjiFallbackSwapEncoder, hashflow::HashflowSwapEncoder,
            hashflow_fallback::HashflowFallbackSwapEncoder, lido_v4::LidoV4SwapEncoder,
            liquidfi::LiquidfiSwapEncoder, liquidity_party::LiquidityPartySwapEncoder,
            liquorice::LiquoriceSwapEncoder, liquorice_fallback::LiquoriceFallbackSwapEncoder,
            lunarbase::LunarBaseSwapEncoder, maverick_v2::MaverickV2SwapEncoder,
            metric::MetricSwapEncoder, metric_fallback::MetricFallbackSwapEncoder,
            native::NativeSwapEncoder, native_fallback::NativeFallbackSwapEncoder,
            native_wrap::WrapSwapEncoder, pancakeswap_infinity::PancakeswapInfinitySwapEncoder,
            propamm::PropAMMSwapEncoder, ring_swap_v2::RingSwapV2SwapEncoder,
            rocketpool::RocketpoolSwapEncoder, sky::SkySwapEncoder,
            slipstreams::SlipstreamsSwapEncoder, uniswap_v2::UniswapV2SwapEncoder,
            uniswap_v3::UniswapV3SwapEncoder, uniswap_v4::UniswapV4SwapEncoder,
        },
    },
    swap_encoder::SwapEncoder,
};

/// The protocol system of a Uniswap V4 pool whose pool key names a hook.
const UNISWAP_V4_HOOKS: &str = "uniswap_v4_hooks";
/// Fallback protocol systems, besides the signed-quote ones, with an encoder of their own rather
/// than the shared pAMM fallback encoder.
const OWN_ENCODER_FALLBACK_PROTOCOL_SYSTEMS: [&str; 4] = [
    METRIC_FALLBACK_PROTOCOL_SYSTEM,
    BAIBAI_FALLBACK_PROTOCOL_SYSTEM,
    HANJI_FALLBACK_PROTOCOL_SYSTEM,
    ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM,
];
const PANCAKESWAP_INFINITY_BIN: &str = "pancakeswap_infinity_bin";
const PANCAKESWAP_INFINITY_CL: &str = "pancakeswap_infinity_cl";
const PANCAKESWAP_INFINITY_CL_HOOKS: &str = "pancakeswap_infinity_cl_hooks";

/// A chain's entry in `new_executors.json`.
#[derive(Deserialize)]
struct NewExecutors {
    active_from: DateTime<Utc>,
    executors: HashMap<String, String>,
}

/// An encoder that replaces the registered one for its protocol from `active_from` on.
#[derive(Clone)]
struct NewEncoder {
    active_from: DateTime<Utc>,
    encoder: Box<dyn SwapEncoder>,
}

/// Registry containing all supported `SwapEncoders`.
#[derive(Clone)]
pub struct SwapEncoderRegistry {
    chain: Chain,
    /// A hashmap containing the protocol system as a key and the `SwapEncoder` as a value.
    encoders: HashMap<String, Box<dyn SwapEncoder>>,
    new_encoders: HashMap<String, NewEncoder>,
    subsidy_encoder: Option<SubsidyEncoder>,
}

impl SwapEncoderRegistry {
    pub fn new(chain: Chain) -> Self {
        Self {
            chain,
            encoders: HashMap::new(),
            new_encoders: HashMap::new(),
            subsidy_encoder: None,
        }
    }

    /// Creates a new registry pre-populated with all default encoders for the given chain.
    pub fn new_with_defaults(chain: Chain) -> Result<Self, EncodingError> {
        Self::new(chain).add_default_encoders(None)
    }

    /// Populates the registry with the default `SwapEncoders` for the given blockchain by
    /// parsing the executors' addresses in the file at the given path.
    ///
    /// Without `executors_addresses`, the executors in `new_executors.json` replace the default
    /// ones from their `active_from` on. Given addresses are used as they are.
    pub fn add_default_encoders(
        mut self,
        executors_addresses: Option<String>,
    ) -> Result<Self, EncodingError> {
        let (config_str, new_executors_str) = match executors_addresses {
            Some(addresses) => (addresses, "{}"),
            None => (DEFAULT_EXECUTORS_JSON.to_string(), NEW_EXECUTORS_JSON),
        };
        let config: HashMap<Chain, HashMap<String, String>> = serde_json::from_str(&config_str)?;
        let executors = config
            .get(&self.chain)
            .ok_or_else(|| EncodingError::FatalError("No executors found for chain".to_string()))?;

        let protocol_specific_config: HashMap<Chain, HashMap<String, HashMap<String, String>>> =
            serde_json::from_str(PROTOCOL_SPECIFIC_CONFIG)?;
        let protocol_specific_config = protocol_specific_config
            .get(&self.chain)
            .ok_or_else(|| {
                EncodingError::FatalError("No protocol specific config found for chain".to_string())
            })?;
        for (protocol, executor_address) in executors {
            let executor_address = parse_executor_address(protocol, executor_address)?;
            let config = protocol_specific_config.get(protocol);
            if protocol == SUBSIDY_KEY {
                self.subsidy_encoder =
                    Some(SubsidyEncoder::from_config(executor_address, self.chain, config)?);
                continue;
            }
            if let Some(encoder) =
                self.create_encoder(protocol, executor_address, config.cloned())?
            {
                self = self.register_encoder(protocol, encoder);
            }
        }
        self.add_new_encoders(new_executors_str, protocol_specific_config)
    }

    /// Adds the encoders for the chain's entry in `new_executors`, if it has one.
    fn add_new_encoders(
        mut self,
        new_executors: &str,
        protocol_specific_config: &HashMap<String, HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        let mut new_executors: HashMap<Chain, NewExecutors> = serde_json::from_str(new_executors)?;
        let Some(NewExecutors { active_from, executors }) = new_executors.remove(&self.chain)
        else {
            return Ok(self);
        };
        for (protocol, executor_address) in executors {
            let executor_address = parse_executor_address(&protocol, &executor_address)?;
            let config = protocol_specific_config
                .get(&protocol)
                .cloned();
            if let Some(encoder) = self.create_encoder(&protocol, executor_address, config)? {
                self.new_encoders
                    .insert(protocol, NewEncoder { active_from, encoder });
            }
        }
        Ok(self)
    }

    /// Sets the subsidizing executor and the subsidy payer, replacing the configured ones.
    pub fn register_subsidy_contracts(
        mut self,
        executor_address: Bytes,
        payer_address: Bytes,
    ) -> Self {
        self.subsidy_encoder =
            Some(SubsidyEncoder::new(executor_address, payer_address, self.chain));
        self
    }

    pub(crate) fn get_subsidy_encoder(&self) -> Result<&SubsidyEncoder, EncodingError> {
        self.subsidy_encoder
            .as_ref()
            .ok_or_else(|| {
                EncodingError::FatalError(format!(
                    "No subsidizing executor is configured for {}",
                    self.chain
                ))
            })
    }

    /// Adds an encoder to the registry, replacing any existing encoder for the same protocol.
    pub fn register_encoder(mut self, protocol: &str, encoder: Box<dyn SwapEncoder>) -> Self {
        self.new_encoders.remove(protocol);
        self.encoders
            .insert(protocol.to_string(), encoder);
        self
    }

    /// Returns the encoder registered for `protocol_system`.
    ///
    /// Price-level-stream protocols (`pricelevelstream:{protocol}`) without an exact entry fall
    /// back to the family entry registered under `pricelevelstream`, so a single configured
    /// executor address serves every pAMM — including auto-detected, address-named ones.
    /// `fallback:{protocol}` resolves the same way against `fallback`, except the RFQ fallback
    /// routers, which have no family entry.
    ///
    /// `uniswap_v4_hooks` without an exact entry resolves to the `uniswap_v4` encoder: a hooked
    /// pool swaps through the same PoolManager and the same executor as a core V4 pool.
    ///
    /// `pancakeswap_infinity_cl_hooks` and `pancakeswap_infinity_bin` resolve to the
    /// `pancakeswap_infinity_cl` encoder the same way: one Infinity executor serves hooked and
    /// hookless CL pools and Bin pools, picking the pool type by a byte in the swap data. Bin only
    /// on the chains whose executor holds a BinPoolManager; the Robinhood one has none and would
    /// revert `PancakeswapInfinityRobinhoodExecutor__UnknownPoolType(1)`. A configured
    /// `pancakeswap_infinity_bin` entry is refused at build on those chains, so an exact entry
    /// never bypasses the check.
    ///
    /// A protocol with a new executor resolves to it once its `active_from` has passed. The clock
    /// is read on every call, so a long-running process switches without a restart.
    #[expect(
        clippy::borrowed_box,
        reason = "public API; returning Option<&dyn SwapEncoder> is a breaking change"
    )]
    pub fn get_encoder(&self, protocol_system: &str) -> Option<&Box<dyn SwapEncoder>> {
        self.get_encoder_at(protocol_system, Utc::now())
    }

    #[expect(clippy::borrowed_box, reason = "same return type as `get_encoder`")]
    fn get_encoder_at(
        &self,
        protocol_system: &str,
        now: DateTime<Utc>,
    ) -> Option<&Box<dyn SwapEncoder>> {
        if let Some(encoder) = self.get_exact_encoder_at(protocol_system, now) {
            return Some(encoder);
        }
        let family = match protocol_system {
            UNISWAP_V4_HOOKS => "uniswap_v4",
            PANCAKESWAP_INFINITY_CL_HOOKS => PANCAKESWAP_INFINITY_CL,
            PANCAKESWAP_INFINITY_BIN if self.has_bin_pool_manager() => PANCAKESWAP_INFINITY_CL,
            _ if protocol_system.starts_with(PRICE_LEVEL_STREAM_PREFIX) => PRICE_LEVEL_STREAM_KEY,
            _ if protocol_system.starts_with(FALLBACK_PREFIX) &&
                !OWN_ENCODER_FALLBACK_PROTOCOL_SYSTEMS.contains(&protocol_system) &&
                !SIGNED_QUOTE_FALLBACK_PROTOCOL_SYSTEMS.contains(&protocol_system) =>
            {
                FALLBACK_KEY
            }
            _ => return None,
        };
        self.get_exact_encoder_at(family, now)
    }

    #[expect(clippy::borrowed_box, reason = "same return type as `get_encoder`")]
    fn get_exact_encoder_at(
        &self,
        protocol_system: &str,
        now: DateTime<Utc>,
    ) -> Option<&Box<dyn SwapEncoder>> {
        self.new_encoders
            .get(protocol_system)
            .filter(|new| new.active_from <= now)
            .map(|new| &new.encoder)
            .or_else(|| self.encoders.get(protocol_system))
    }

    /// Whether the chain's Infinity executor holds a BinPoolManager. Hardcoded: the registry sees
    /// executor addresses, not the constructor arguments in `executor_deployments.json`.
    fn has_bin_pool_manager(&self) -> bool {
        matches!(self.chain, Chain::Base | Chain::Bsc)
    }

    /// The executor address `get_encoder` resolves to now, keyed by protocol system.
    ///
    /// Several protocol systems may share one executor address, so the returned addresses are not
    /// necessarily distinct.
    pub fn executor_addresses(&self) -> HashMap<String, Bytes> {
        let now = Utc::now();
        self.encoders
            .keys()
            .filter_map(|protocol| {
                let encoder = self.get_exact_encoder_at(protocol, now)?;
                Some((protocol.clone(), encoder.executor_address().clone()))
            })
            .collect()
    }

    fn create_encoder(
        &self,
        protocol_system: &str,
        executor_address: Bytes,
        config: Option<HashMap<String, String>>,
    ) -> Result<Option<Box<dyn SwapEncoder>>, EncodingError> {
        let encoder: Box<dyn SwapEncoder> = match protocol_system {
            p if UNISWAP_V2_FORKS.contains(&p) => {
                Box::new(UniswapV2SwapEncoder::new(executor_address, self.chain, config)?)
            }
            "ring_swap_v2" => {
                Box::new(RingSwapV2SwapEncoder::new(executor_address, self.chain, config)?)
            }
            // Not a UNISWAP_V2_FORKS member: its swap data carries the pair's fee.
            "dodo_amm_v2" => {
                Box::new(DodoAmmV2SwapEncoder::new(executor_address, self.chain, config)?)
            }
            // AERO basic pools take Aerodrome V1 calldata; only their executor differs.
            "aerodrome_v1" | "aero_basic" => {
                Box::new(AerodromeV1SwapEncoder::new(executor_address, self.chain, config)?)
            }
            "vm:balancer_v2" => {
                Box::new(BalancerV2SwapEncoder::new(executor_address, self.chain, config)?)
            }
            p if UNISWAP_V3_FORKS.contains(&p) => {
                Box::new(UniswapV3SwapEncoder::new(executor_address, self.chain, config)?)
            }
            // A hooked pool swaps through the same PoolManager as a core one; the encoder reads
            // the pool's hook out of its `hooks` attribute either way.
            "uniswap_v4" | UNISWAP_V4_HOOKS => {
                Box::new(UniswapV4SwapEncoder::new(executor_address, self.chain, config)?)
            }
            PANCAKESWAP_INFINITY_BIN if !self.has_bin_pool_manager() => {
                return Err(EncodingError::FatalError(format!(
                    "{PANCAKESWAP_INFINITY_BIN} on {}: the Infinity executor there has no \
                     BinPoolManager",
                    self.chain
                )));
            }
            PANCAKESWAP_INFINITY_CL | PANCAKESWAP_INFINITY_CL_HOOKS | PANCAKESWAP_INFINITY_BIN => {
                Box::new(PancakeswapInfinitySwapEncoder::new(executor_address, self.chain, config)?)
            }
            "ekubo_v2" => Box::new(EkuboSwapEncoder::new(executor_address, self.chain, config)?),
            "ekubo_v3" => Box::new(EkuboV3SwapEncoder::new(executor_address, self.chain, config)?),
            "dollarstore" => {
                Box::new(DollarStoreSwapEncoder::new(executor_address, self.chain, config)?)
            }
            "vm:curve" => Box::new(CurveSwapEncoder::new(executor_address, self.chain, config)?),
            "vm:maverick_v2" => {
                Box::new(MaverickV2SwapEncoder::new(executor_address, self.chain, config)?)
            }
            "vm:balancer_v3" => {
                Box::new(BalancerV3SwapEncoder::new(executor_address, self.chain, config)?)
            }
            "rfq:aqua0" => Box::new(Aqua0SwapEncoder::new(executor_address, self.chain, config)?),
            "rfq:bebop" => Box::new(BebopSwapEncoder::new(executor_address, self.chain, config)?),
            "rfq:euclid" => Box::new(EuclidSwapEncoder::new(executor_address, self.chain, config)?),
            "rfq:hashflow" => {
                Box::new(HashflowSwapEncoder::new(executor_address, self.chain, config)?)
            }
            "rfq:liquorice" => {
                Box::new(LiquoriceSwapEncoder::new(executor_address, self.chain, config)?)
            }
            "rfq:metric" => Box::new(MetricSwapEncoder::new(executor_address, self.chain, config)?),
            "rfq:native" => Box::new(NativeSwapEncoder::new(executor_address, self.chain, config)?),
            "fluid_v1" => Box::new(FluidV1SwapEncoder::new(executor_address, self.chain, config)?),
            "vm:fermiswap" => {
                Box::new(FermiSwapEncoder::new(executor_address, self.chain, config)?)
            }
            "vm:liquidityparty" => {
                Box::new(LiquidityPartySwapEncoder::new(executor_address, self.chain, config)?)
            }
            p if SLIPSTREAMS_FORKS.contains(&p) => {
                Box::new(SlipstreamsSwapEncoder::new(executor_address, self.chain, config)?)
            }
            "rocketpool" => {
                Box::new(RocketpoolSwapEncoder::new(executor_address, self.chain, config)?)
            }
            BAIBAI_PROTOCOL_SYSTEM => {
                Box::new(BaibaiSwapEncoder::new(executor_address, self.chain, config)?)
            }
            ELFOMOFI_PROTOCOL_SYSTEM => {
                Box::new(ElfomofiSwapEncoder::new(executor_address, self.chain, config)?)
            }
            HANJI_PROTOCOL_SYSTEM => {
                Box::new(HanjiSwapEncoder::new(executor_address, self.chain, config)?)
            }
            LIQUIDFI_PROTOCOL_SYSTEM => {
                Box::new(LiquidfiSwapEncoder::new(executor_address, self.chain, config)?)
            }
            "sky" => Box::new(SkySwapEncoder::new(executor_address, self.chain, config)?),
            "erc4626" => Box::new(ERC4626SwapEncoder::new(executor_address, self.chain, config)?),
            "lunarbase" => {
                Box::new(LunarBaseSwapEncoder::new(executor_address, self.chain, config)?)
            }
            NATIVE_WRAPPER_PROTOCOL_SYSTEM => {
                Box::new(WrapSwapEncoder::new(executor_address, self.chain, config)?)
            }
            "etherfi" => Box::new(EtherfiSwapEncoder::new(executor_address, self.chain, config)?),
            // All pAMMs following the standard IPropAMM interface share one generic encoder /
            // executor; the concrete protocol is identified by the component, not the encoder. The
            // bare family key serves every protocol via the `get_encoder` fallback;
            // protocol-specific `pricelevelstream:{protocol}` entries override it per
            // protocol.
            pls if pls == PRICE_LEVEL_STREAM_KEY || pls.starts_with(PRICE_LEVEL_STREAM_PREFIX) => {
                Box::new(PropAMMSwapEncoder::new(executor_address, self.chain, config)?)
            }
            // The Biconomy venue on Base implements the same IPropAMM interface, indexed natively
            // instead of through the price level stream.
            "biconomy" => Box::new(PropAMMSwapEncoder::new(executor_address, self.chain, config)?),
            // Each Efficient PropAMM listing door is its own IPropAMM venue, named by the
            // component's `pamm_address`.
            EFFICIENT_PROP_PROTOCOL_SYSTEM => {
                Box::new(PropAMMSwapEncoder::new(executor_address, self.chain, config)?)
            }
            "lido_v4" => Box::new(LidoV4SwapEncoder::new(executor_address, self.chain, config)?),
            // Matched before the `fallback:` family.
            METRIC_FALLBACK_PROTOCOL_SYSTEM => {
                Box::new(MetricFallbackSwapEncoder::new(executor_address, self.chain, config)?)
            }
            BAIBAI_FALLBACK_PROTOCOL_SYSTEM => {
                Box::new(BaibaiFallbackSwapEncoder::new(executor_address, self.chain, config)?)
            }
            HANJI_FALLBACK_PROTOCOL_SYSTEM => {
                Box::new(HanjiFallbackSwapEncoder::new(executor_address, self.chain, config)?)
            }
            ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM => {
                Box::new(ElfomofiFallbackSwapEncoder::new(executor_address, self.chain, config)?)
            }
            BEBOP_FALLBACK_PROTOCOL_SYSTEM => {
                Box::new(BebopFallbackSwapEncoder::new(executor_address, self.chain, config)?)
            }
            HASHFLOW_FALLBACK_PROTOCOL_SYSTEM => {
                Box::new(HashflowFallbackSwapEncoder::new(executor_address, self.chain, config)?)
            }
            NATIVE_FALLBACK_PROTOCOL_SYSTEM => {
                Box::new(NativeFallbackSwapEncoder::new(executor_address, self.chain, config)?)
            }
            LIQUORICE_FALLBACK_PROTOCOL_SYSTEM => {
                Box::new(LiquoriceFallbackSwapEncoder::new(executor_address, self.chain, config)?)
            }
            // The PropAMMFallbackRouter path carries the fallback protocol in the swap data, so it
            // needs its own encoder; the family resolves like the price-level-stream one.
            f if f == FALLBACK_KEY || f.starts_with(FALLBACK_PREFIX) => {
                Box::new(FallbackSwapEncoder::new(executor_address, self.chain, config)?)
            }
            // Hosted Fynd registers this encoder: the swap data carries a signature Kipseli's API
            // issues per swap, for an API key Fynd holds.
            "pamm:kipseli" => return Ok(None),
            // The executor stays in the published deployment registry, but it swaps through a
            // Bebop settlement contract the venue has moved off, so nothing encodes for it. Bebop's
            // current router is served as `pricelevelstream:bebop`.
            "vm:bopamm" => return Ok(None),
            _ => {
                return Err(EncodingError::FatalError(format!(
                    "Unknown protocol system: {protocol_system}"
                )))
            }
        };
        Ok(Some(encoder))
    }
}

fn parse_executor_address(protocol: &str, address: &str) -> Result<Bytes, EncodingError> {
    Bytes::from_str(address).map_err(|e| {
        EncodingError::FatalError(format!("Invalid executor address for protocol {protocol}: {e}"))
    })
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;
    use rstest::rstest;

    use super::*;

    /// A single `pricelevelstream` config entry serves the whole protocol family: the bare
    /// family key resolves as an exact entry, and every `pricelevelstream:{protocol}` protocol —
    /// including auto-detected, address-named protocols no config could enumerate — resolves to it
    /// through the fallback.
    #[test]
    fn test_price_level_stream_protocols_route_to_generic_encoder() {
        let executors = std::fs::read_to_string("config/test_executor_addresses.json").unwrap();
        let registry = SwapEncoderRegistry::new(Chain::Ethereum)
            .add_default_encoders(Some(executors))
            .unwrap();

        for protocol in [
            PRICE_LEVEL_STREAM_KEY,
            "pricelevelstream:fermiswap",
            "pricelevelstream:kipseli",
            "pricelevelstream:0x2222222222222222222222222222222222222222",
        ] {
            assert!(registry.get_encoder(protocol).is_some(), "no encoder resolved for {protocol}");
        }
        // The fallback is scoped to the price-level-stream prefix.
        assert!(registry
            .get_encoder("unknown_protocol")
            .is_none());
    }

    /// The published registry still lists the BopAMM executor, so the default addresses must load
    /// without an encoder for it.
    #[test]
    fn test_listed_bopamm_executor_has_no_encoder() {
        assert!(DEFAULT_EXECUTORS_JSON.contains("\"vm:bopamm\""));

        let registry = SwapEncoderRegistry::new_with_defaults(Chain::Ethereum).unwrap();

        assert!(registry
            .get_encoder("vm:bopamm")
            .is_none());
    }

    /// The PropAMMFallbackRouter family resolves like the price-level-stream family: the single
    /// `fallback` config entry serves the bare key and every `fallback:{protocol}` protocol,
    /// against the `PropAMMFallbackExecutor` address.
    #[test]
    fn test_fallback_protocol_resolution() {
        let executors = std::fs::read_to_string("config/test_executor_addresses.json").unwrap();
        let registry = SwapEncoderRegistry::new(Chain::Ethereum)
            .add_default_encoders(Some(executors))
            .unwrap();
        let executor_address =
            Bytes::from_str("0xFEd4f910b27fCcaBE9C83D89220adbF066E784E8").unwrap();

        for protocol in [
            FALLBACK_KEY,
            "fallback:fermiswap",
            "fallback:0xf6d5b2fefec7b420d9990b95790adfd3d4c4f977",
        ] {
            let resolved = registry
                .get_encoder(protocol)
                .unwrap_or_else(|| panic!("no encoder resolved for {protocol}"));
            assert_eq!(resolved.executor_address(), &executor_address);
        }
        // The family fallback is scoped to the prefix.
        assert!(registry
            .get_encoder("fallbackless_protocol")
            .is_none());
    }

    /// A native IPropAMM venue published as `fallback:biconomy` resolves to Base's deployed
    /// fallback executor through the family entry.
    #[test]
    fn test_native_venue_fallback_resolves_on_base() {
        let registry = SwapEncoderRegistry::new(Chain::Base)
            .add_default_encoders(None)
            .unwrap();
        let resolved = registry
            .get_encoder("fallback:biconomy")
            .expect("no encoder resolved for fallback:biconomy");

        assert_eq!(
            resolved.executor_address(),
            &Bytes::from_str("0xf4F3Bea9B64A9AC846a95607354B4911255db129").unwrap()
        );
    }

    /// An exact entry wins over the `fallback` family entry.
    #[test]
    fn test_rfq_fallback_routers_resolve_before_the_family() {
        let family = "0x1111111111111111111111111111111111111111";
        let metric = "0x2222222222222222222222222222222222222222";
        let executors = format!(
            r#"{{"ethereum": {{"fallback": "{family}", "fallback:rfq:metric": "{metric}"}}}}"#
        );
        let registry = SwapEncoderRegistry::new(Chain::Ethereum)
            .add_default_encoders(Some(executors))
            .unwrap();

        let resolved = registry
            .get_encoder("fallback:rfq:metric")
            .unwrap();
        assert_eq!(resolved.executor_address(), &Bytes::from_str(metric).unwrap());
        let resolved = registry
            .get_encoder("fallback:fermiswap")
            .unwrap();
        assert_eq!(resolved.executor_address(), &Bytes::from_str(family).unwrap());
        assert!(registry
            .get_encoder(BEBOP_FALLBACK_PROTOCOL_SYSTEM)
            .is_none());
        assert!(registry
            .get_encoder(HASHFLOW_FALLBACK_PROTOCOL_SYSTEM)
            .is_none());
        assert!(registry
            .get_encoder(NATIVE_FALLBACK_PROTOCOL_SYSTEM)
            .is_none());
        assert!(registry
            .get_encoder(LIQUORICE_FALLBACK_PROTOCOL_SYSTEM)
            .is_none());
        assert!(registry
            .get_encoder(BAIBAI_FALLBACK_PROTOCOL_SYSTEM)
            .is_none());
        assert!(registry
            .get_encoder(HANJI_FALLBACK_PROTOCOL_SYSTEM)
            .is_none());
        assert!(registry
            .get_encoder(ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM)
            .is_none());
    }

    #[test]
    fn test_default_encoders_build_for_every_configured_chain() {
        let chains = [
            Chain::Ethereum,
            Chain::Base,
            Chain::Unichain,
            Chain::Arbitrum,
            Chain::Bsc,
            Chain::Polygon,
            Chain::Plasma,
            Chain::Robinhood,
            Chain::Arc,
            Chain::Elysium,
        ];
        for chain in chains {
            let registry = SwapEncoderRegistry::new_with_defaults(chain).unwrap_or_else(|e| {
                panic!("default encoders failed to build for chain {chain}: {e}")
            });
            assert!(
                registry
                    .get_encoder("uniswap_v3")
                    .is_some(),
                "chain {chain} is missing the uniswap_v3 encoder"
            );
        }
    }

    /// The listing doors published as `fallback:pamm:efficient_prop` resolve to Ethereum's deployed
    /// fallback executor through the family entry, not to the doors' own PropAMMExecutor.
    #[test]
    fn test_efficient_prop_fallback_resolves_on_ethereum() {
        let registry = SwapEncoderRegistry::new_with_defaults(Chain::Ethereum).unwrap();
        let executor = |system: &str| {
            registry
                .get_encoder(system)
                .unwrap_or_else(|| panic!("no encoder resolved for {system}"))
                .executor_address()
                .clone()
        };

        assert_eq!(
            executor(&format!("{FALLBACK_PREFIX}{EFFICIENT_PROP_PROTOCOL_SYSTEM}")),
            Bytes::from_str("0x71990c2e2124e6A50283A2F906B3D2E7B9141804").unwrap()
        );
        assert_ne!(
            executor("fallback:pamm:efficient_prop"),
            executor(EFFICIENT_PROP_PROTOCOL_SYSTEM)
        );
    }

    /// On Base the listing doors encode through the generic pAMM encoder against the
    /// PropAMMExecutor Base already runs for its native IPropAMM venue.
    #[test]
    fn test_efficient_prop_resolves_to_the_base_propamm_executor() {
        /// The PropAMMExecutor on Base.
        const PROPAMM_EXECUTOR: &str = "0xF30f4c985fCA63913f421F78058031FA6514eF7f";
        let registry = SwapEncoderRegistry::new_with_defaults(Chain::Base).unwrap();

        let doors = registry
            .get_encoder(EFFICIENT_PROP_PROTOCOL_SYSTEM)
            .expect("Base configures the listing doors' executor");

        assert_eq!(doors.executor_address(), &Bytes::from(PROPAMM_EXECUTOR));
    }

    /// On Base the listing doors are an alias of the chain's one PropAMMExecutor, the one its
    /// native IPropAMM venue deploys: at its address in the executor addresses, the deployment
    /// registry and the test addresses, with no deployment of their own.
    #[test]
    fn test_efficient_prop_is_listed_as_an_alias_of_the_base_propamm_executor() {
        let config = |name: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(format!("config/{name}.json")).unwrap())
                .unwrap()
        };
        let (addresses, deployments, tests, registry) = (
            config("executor_addresses"),
            config("executor_deployments"),
            config("test_executor_addresses"),
            config("deployment_registry"),
        );
        let base = deployments["base"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, deployment)| deployment["contract"] == "PropAMMExecutor")
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        assert_eq!(base.len(), 1, "Base deploys one PropAMMExecutor");
        let base = &base[0];
        let listed = &registry["chains"]["base"]["executors"];

        assert_ne!(base, EFFICIENT_PROP_PROTOCOL_SYSTEM);
        let door = &addresses["base"][EFFICIENT_PROP_PROTOCOL_SYSTEM];
        assert!(door.is_string(), "Base lists the listing doors' executor");
        assert_eq!(door, &addresses["base"][base]);
        assert_eq!(&listed[EFFICIENT_PROP_PROTOCOL_SYSTEM], door);
        assert_eq!(tests["base"][EFFICIENT_PROP_PROTOCOL_SYSTEM], tests["base"][base]);
    }

    /// BNB Chain, Arbitrum and Robinhood run no other PropAMMExecutor, so each deploys the listing
    /// doors' own: the deployment config names it under their key, and once its address is in the
    /// executor addresses the chain's registry encodes their swaps against it.
    #[rstest]
    #[case::bnb_chain(Chain::Bsc)]
    #[case::arbitrum(Chain::Arbitrum)]
    #[case::robinhood(Chain::Robinhood)]
    fn test_efficient_prop_deploys_its_own_propamm_executor(#[case] chain: Chain) {
        const EXECUTOR: &str = "0x41c4c22b718Af74c42AEBd9eae99929F5F322039";
        let deployments: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string("config/executor_deployments.json").unwrap(),
        )
        .unwrap();
        let addresses = format!(r#"{{"{chain}":{{"pamm:efficient_prop":"{EXECUTOR}"}}}}"#);

        let registry = SwapEncoderRegistry::new(chain)
            .add_default_encoders(Some(addresses))
            .unwrap();

        assert_eq!(
            deployments[chain.to_string()][EFFICIENT_PROP_PROTOCOL_SYSTEM],
            serde_json::json!({ "contract": "PropAMMExecutor", "args": [] })
        );
        let doors = registry
            .get_encoder(EFFICIENT_PROP_PROTOCOL_SYSTEM)
            .expect("the chain encodes the listing doors' swaps");
        assert_eq!(doors.executor_address(), &Bytes::from(EXECUTOR));
    }

    /// On Ethereum the listing doors encode through the generic pAMM encoder against the
    /// PropAMMExecutor Ethereum already runs for its price level stream venues.
    #[test]
    fn test_efficient_prop_resolves_to_the_ethereum_propamm_executor() {
        /// The PropAMMExecutor on Ethereum.
        const PROPAMM_EXECUTOR: &str = "0xc196f22d69d41A2B1DbF6ef8d28C09bc2CA4E4fa";
        let registry = SwapEncoderRegistry::new_with_defaults(Chain::Ethereum).unwrap();

        let doors = registry
            .get_encoder(EFFICIENT_PROP_PROTOCOL_SYSTEM)
            .expect("Ethereum configures the listing doors' executor");

        assert_eq!(doors.executor_address(), &Bytes::from(PROPAMM_EXECUTOR));
    }

    /// On Ethereum too the listing doors are an alias of the chain's one PropAMMExecutor: at its
    /// address in the executor addresses, the deployment registry and the test addresses, with no
    /// deployment of their own.
    #[test]
    fn test_efficient_prop_is_listed_as_an_alias_of_the_ethereum_propamm_executor() {
        let config = |name: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(format!("config/{name}.json")).unwrap())
                .unwrap()
        };
        let (addresses, deployments, tests, registry) = (
            config("executor_addresses"),
            config("executor_deployments"),
            config("test_executor_addresses"),
            config("deployment_registry"),
        );
        let ethereum = deployments["ethereum"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, deployment)| deployment["contract"] == "PropAMMExecutor")
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        assert_eq!(ethereum.len(), 1, "Ethereum deploys one PropAMMExecutor");
        let ethereum = &ethereum[0];
        let listed = &registry["chains"]["ethereum"]["executors"];

        assert_ne!(ethereum, EFFICIENT_PROP_PROTOCOL_SYSTEM);
        let door = &addresses["ethereum"][EFFICIENT_PROP_PROTOCOL_SYSTEM];
        assert!(door.is_string(), "Ethereum lists the listing doors' executor");
        assert_eq!(door, &addresses["ethereum"][ethereum]);
        assert_eq!(&listed[EFFICIENT_PROP_PROTOCOL_SYSTEM], door);
        assert_eq!(tests["ethereum"][EFFICIENT_PROP_PROTOCOL_SYSTEM], tests["ethereum"][ethereum]);
    }

    /// A hooked V4 pool encodes through the Uniswap V4 encoder, at the chain's `uniswap_v4`
    /// executor address, whether or not the registry carries an explicit `uniswap_v4_hooks`
    /// entry. A swap on such a pool is what the Robinhood Pons pools and the Ethereum Angstrom
    /// pools both are.
    #[rstest]
    #[case::ethereum(Chain::Ethereum)]
    #[case::robinhood(Chain::Robinhood)]
    fn test_uniswap_v4_hooks_resolves_to_the_uniswap_v4_encoder(#[case] chain: Chain) {
        let registry = SwapEncoderRegistry::new_with_defaults(chain).unwrap();

        let core = registry
            .get_encoder("uniswap_v4")
            .expect("every chain configures the uniswap_v4 executor");
        let hooked = registry
            .get_encoder("uniswap_v4_hooks")
            .expect("a hooked V4 pool must resolve to an encoder");

        assert_eq!(hooked.executor_address(), core.executor_address());
    }

    /// One Infinity executor serves hooked CL pools and Bin pools, so the `pancakeswap_infinity_cl`
    /// entry serves them without a deployment of their own. Bin only where the executor holds a
    /// BinPoolManager: the Robinhood one has none.
    #[rstest]
    #[case::cl_hooks_on_bsc(Chain::Bsc, "pancakeswap_infinity_cl_hooks", true)]
    #[case::bin_on_base(Chain::Base, "pancakeswap_infinity_bin", true)]
    #[case::bin_on_bsc(Chain::Bsc, "pancakeswap_infinity_bin", true)]
    #[case::bin_on_robinhood(Chain::Robinhood, "pancakeswap_infinity_bin", false)]
    fn test_pancakeswap_infinity_aliases_resolve_to_the_cl_encoder(
        #[case] chain: Chain,
        #[case] protocol_system: &str,
        #[case] resolves: bool,
    ) {
        let executor = "0xe54a55121A47451c5727ADBAF9b9FC1643477e25";
        let executors = format!(r#"{{"{chain}": {{"pancakeswap_infinity_cl": "{executor}"}}}}"#);

        let registry = SwapEncoderRegistry::new(chain)
            .add_default_encoders(Some(executors))
            .unwrap();

        match registry.get_encoder(protocol_system) {
            Some(encoder) if resolves => {
                assert_eq!(encoder.executor_address(), &Bytes::from_str(executor).unwrap())
            }
            None if !resolves => {}
            found => panic!("{protocol_system} on {chain}: resolved = {}", found.is_some()),
        }
    }

    /// An exact `pancakeswap_infinity_bin` entry would skip the alias gate, so building one is
    /// refused where the executor has no BinPoolManager.
    #[rstest]
    #[case::base(Chain::Base, true)]
    #[case::robinhood(Chain::Robinhood, false)]
    fn test_bin_entry_builds_only_with_a_bin_pool_manager(
        #[case] chain: Chain,
        #[case] builds: bool,
    ) {
        let executor = "0xe54a55121A47451c5727ADBAF9b9FC1643477e25";
        let executors = format!(r#"{{"{chain}": {{"pancakeswap_infinity_bin": "{executor}"}}}}"#);

        let result = SwapEncoderRegistry::new(chain).add_default_encoders(Some(executors));

        match result {
            Ok(registry) if builds => assert!(registry
                .get_encoder("pancakeswap_infinity_bin")
                .is_some()),
            Err(EncodingError::FatalError(message)) if !builds => {
                assert!(message.contains("BinPoolManager"), "{message}")
            }
            other => panic!("{chain}: built = {}", other.is_ok()),
        }
    }

    #[test]
    fn test_registry_configured_with_subsidizing_executor_without_payer() {
        let executors = r#"{"polygon": {"subsidy": "0x1111111111111111111111111111111111111111"}}"#;

        let result = SwapEncoderRegistry::new(Chain::Polygon)
            .add_default_encoders(Some(executors.to_string()));

        assert!(
            matches!(result, Err(EncodingError::FatalError(ref message)) if message.contains("payer_address")),
            "{:?}",
            result.err()
        );
    }

    /// A registry configured with `uniswap_v4_hooks` alone — what the integration-test harness
    /// builds from a test config's protocol system — resolves both names to that entry's
    /// executor rather than failing to build.
    #[test]
    fn test_registry_configured_with_uniswap_v4_hooks_alone_builds() {
        let executor = "0xaE04CA7E9Ed79cBD988f6c536CE11C621166f41B";
        let executors = format!(r#"{{"robinhood": {{"uniswap_v4_hooks": "{executor}"}}}}"#);

        let registry = SwapEncoderRegistry::new(Chain::Robinhood)
            .add_default_encoders(Some(executors))
            .expect("a uniswap_v4_hooks entry must build an encoder");

        let expected = Bytes::from_str(executor).unwrap();
        assert_eq!(
            registry
                .get_encoder("uniswap_v4_hooks")
                .expect("the configured protocol resolves")
                .executor_address(),
            &expected
        );
        // The fallback runs one way only, which is why the integration-test harness registers
        // its executor under both names: swaps are grouped under `uniswap_v4` before the lookup.
        assert!(registry
            .get_encoder("uniswap_v4")
            .is_none());
    }

    /// Aqua0 has no executor of its own: on every chain with an `rfq:aqua0` entry in
    /// `executor_addresses.json`, that entry is the chain's Uniswap V4 executor.
    #[test]
    fn aqua0_reuses_the_existing_v4_executor() {
        let executors: HashMap<Chain, HashMap<String, String>> =
            serde_json::from_str(DEFAULT_EXECUTORS_JSON).unwrap();
        let chains: Vec<Chain> = executors
            .into_iter()
            .filter(|(_, protocols)| protocols.contains_key("rfq:aqua0"))
            .map(|(chain, _)| chain)
            .collect();
        assert!(!chains.is_empty());
        for chain in chains {
            let registry = SwapEncoderRegistry::new_with_defaults(chain).unwrap();
            let aqua0 = registry
                .get_encoder("rfq:aqua0")
                .unwrap();
            let v4 = registry
                .get_encoder("uniswap_v4")
                .unwrap();
            assert_eq!(aqua0.executor_address(), v4.executor_address());
            assert!(aqua0.blocks_on_quote());
        }
    }

    /// Kipseli's executor in the config does not stop the registry from building, and no encoder
    /// is built for it until one is registered.
    #[test]
    fn test_kipseli_executor_builds_without_an_encoder() {
        let executors = r#"{"base": {
            "uniswap_v2": "0x0000000000000000000000000000000000000001",
            "pamm:kipseli": "0x00000000000000000000000000000000004b1b5e"
        }}"#;

        let registry = SwapEncoderRegistry::new(Chain::Base)
            .add_default_encoders(Some(executors.to_string()))
            .expect("a Kipseli entry must not fail the registry");

        assert!(registry
            .get_encoder("pamm:kipseli")
            .is_none());
        assert!(registry
            .get_encoder("uniswap_v2")
            .is_some());
    }

    #[test]
    fn test_executor_addresses_match_registered_encoders() {
        let registry = SwapEncoderRegistry::new_with_defaults(Chain::Ethereum).unwrap();

        let executor_addresses = registry.executor_addresses();

        assert!(!executor_addresses.is_empty());
        for (protocol, executor_address) in executor_addresses {
            let encoder = registry
                .get_encoder(&protocol)
                .unwrap_or_else(|| panic!("no encoder registered for {protocol}"));
            assert_eq!(encoder.executor_address(), &executor_address);
        }
    }

    fn executor_at(
        registry: &SwapEncoderRegistry,
        protocol: &str,
        now: DateTime<Utc>,
    ) -> Option<Bytes> {
        registry
            .get_encoder_at(protocol, now)
            .map(|encoder| encoder.executor_address().clone())
    }

    /// Every configured chain, for each protocol whose executor changes, before and at
    /// `active_from`.
    #[test]
    fn test_new_executors_around_active_from() {
        let current: HashMap<Chain, HashMap<String, Bytes>> =
            serde_json::from_str(DEFAULT_EXECUTORS_JSON).unwrap();
        let new: HashMap<Chain, NewExecutors> = serde_json::from_str(NEW_EXECUTORS_JSON).unwrap();

        for (chain, NewExecutors { active_from, executors }) in new {
            let registry = SwapEncoderRegistry::new_with_defaults(chain).unwrap();
            for (protocol, new_address) in executors {
                assert_eq!(
                    executor_at(&registry, &protocol, active_from - TimeDelta::seconds(1)),
                    Some(current[&chain][&protocol].clone()),
                    "{chain} {protocol} before active_from"
                );
                assert_eq!(
                    executor_at(&registry, &protocol, active_from),
                    Some(Bytes::from_str(&new_address).unwrap()),
                    "{chain} {protocol} at active_from"
                );
            }
        }
    }

    /// Protocols that share an executor today, such as `uniswap_v4` and `rfq:aqua0`, change
    /// together.
    #[test]
    fn test_new_executors_for_protocols_sharing_an_executor() {
        let current: HashMap<Chain, HashMap<String, Bytes>> =
            serde_json::from_str(DEFAULT_EXECUTORS_JSON).unwrap();
        let new: HashMap<Chain, NewExecutors> = serde_json::from_str(NEW_EXECUTORS_JSON).unwrap();

        for (chain, NewExecutors { executors, .. }) in new {
            for (protocol, new_address) in &executors {
                let replaced = &current[&chain][protocol];
                for (sharing, _) in current[&chain]
                    .iter()
                    .filter(|(_, address)| *address == replaced)
                {
                    assert_eq!(executors.get(sharing), Some(new_address), "{chain} {sharing}");
                }
            }
        }
    }

    #[test]
    fn test_new_executor_for_hooked_uniswap_v4_pools() {
        let registry = SwapEncoderRegistry::new_with_defaults(Chain::Ethereum).unwrap();
        let active_from = registry.new_encoders["uniswap_v4"].active_from;

        assert_eq!(
            executor_at(&registry, UNISWAP_V4_HOOKS, active_from),
            executor_at(&registry, "uniswap_v4", active_from)
        );
    }

    #[test]
    fn test_custom_executors_after_active_from() {
        let custom = "0x0000000000000000000000000000000000000001";
        let executors = format!(r#"{{"ethereum": {{"uniswap_v4": "{custom}"}}}}"#);
        let registry = SwapEncoderRegistry::new(Chain::Ethereum)
            .add_default_encoders(Some(executors))
            .unwrap();

        assert_eq!(
            executor_at(&registry, "uniswap_v4", DateTime::<Utc>::MAX_UTC),
            Some(Bytes::from_str(custom).unwrap())
        );
    }

    #[test]
    fn test_registered_encoder_after_active_from() {
        let registry = SwapEncoderRegistry::new_with_defaults(Chain::Ethereum).unwrap();
        let uniswap_v2 = registry
            .get_encoder("uniswap_v2")
            .unwrap()
            .clone();
        let registered = uniswap_v2.executor_address().clone();
        let registry = registry.register_encoder("uniswap_v4", uniswap_v2);

        assert_eq!(
            executor_at(&registry, "uniswap_v4", DateTime::<Utc>::MAX_UTC),
            Some(registered)
        );
    }
}
