//! Core v5. Only store keys are physical slots; public attributes are big-endian
//! numeric fields. The pair observation is the input to LaneOracle::from_pair.
use std::collections::BTreeMap;

use ethabi::ethereum_types::U256;
use tiny_keccak::{Hasher, Keccak};
use tycho_substreams::prelude as tycho;

pub type Address = [u8; 20];
pub type Fields = BTreeMap<String, Vec<u8>>;
pub const NATIVE: Address = [0xee; 20];

pub fn token(asset: Address) -> Address {
    if asset == NATIVE {
        [0; 20]
    } else {
        asset
    }
}

pub fn hash(data: &[u8]) -> [u8; 32] {
    let mut output = [0; 32];
    let mut hasher = Keccak::v256();
    hasher.update(data);
    hasher.finalize(&mut output);
    output
}

pub fn word(n: U256) -> [u8; 32] {
    let mut data = [0; 32];
    n.to_big_endian(&mut data);
    data
}

pub fn root(name: &str) -> U256 {
    let id = hash(format!("lunarbase.storage.{name}").as_bytes());
    let mut slot = hash(&word(U256::from_big_endian(&id) - 1));
    slot[31] = 0;
    U256::from_big_endian(&slot)
}

pub fn mapping(slot: U256, key: U256) -> U256 {
    let mut data = [0; 64];
    data[..32].copy_from_slice(&word(key));
    data[32..].copy_from_slice(&word(slot));
    U256::from_big_endian(&hash(&data))
}

#[derive(Clone, Copy)]
pub struct Deployment {
    pub core: Address,
    pub cash: Address,
    pub router: Address,
}

#[derive(Clone, Copy)]
pub struct Lane {
    pub id: u64,
    pub asset: Address,
}

impl Lane {
    pub fn component(self, cfg: &Deployment) -> tycho::ProtocolComponent {
        let id = format!("0x{}{:016x}", hex::encode(cfg.core), self.id);
        let base = token(self.asset);
        tycho::ProtocolComponent::new(&id)
            .with_tokens(&[base, cfg.cash])
            .with_attributes(&[
                ("core", cfg.core.as_slice()),
                ("lane_id", self.id.to_be_bytes().as_slice()),
                ("base", base.as_slice()),
                ("cash", cfg.cash.as_slice()),
            ])
            .as_swap_type("lunarbase_v2_pool", tycho::ImplementationType::Custom)
    }
}

fn bits(value: U256, shift: usize, width: usize) -> u32 {
    (value >> shift).low_u32() & (u32::MAX >> (32 - width))
}

fn ledger(
    fields: &mut Fields,
    read: &impl Fn(U256) -> U256,
    name: &str,
    asset: Address,
    router: U256,
) {
    let key = U256::from_big_endian(&asset);
    let reserves = mapping(root("reserves"), key);
    let positions = mapping(root("positions") + 2, key);
    let partner = read(mapping(mapping(root("partners") + 1, router), key));
    let fees = read(reserves + 1);
    let mut put = |suffix: &str, bytes: &[u8]| {
        fields.insert(format!("{name}_{suffix}"), bytes.to_vec());
    };
    put("treasury_fees", &word(read(reserves))[..16]);
    put("partner_fees", &fees.low_u128().to_be_bytes());
    put("escrowed_assets", &word(fees)[..16]);
    put("claim_liability", &word(read(positions)));
    put("claim_liability_remainder", &word(read(positions + 1)));
    put("weighted_yield_rate_bps", &word(read(positions + 2)));
    put("last_accrued_at", &word(read(positions + 3))[27..]);
    put("partner_active", &[bits(partner, 240, 8) as u8]);
    put("partner_share_ppm", &bits(partner, 192, 24).to_be_bytes());
    put("partner_markup_ppm", &bits(partner, 216, 24).to_be_bytes());
    put("partner_remainder", &bits(partner, 160, 32).to_be_bytes());
    put("partner_cumulative_fees", &partner.low_u128().to_be_bytes());
    if name == "cash" {
        fields.insert(
            "principal_cash".into(),
            read(reserves + 2)
                .low_u128()
                .to_be_bytes()
                .to_vec(),
        );
    }
}

pub fn project(
    deployment: &Deployment,
    lane: Lane,
    read: impl Fn(U256) -> U256,
    upgraded: bool,
) -> Option<Fields> {
    let lanes = root("lanes");
    let key = U256::from_big_endian(&lane.asset);
    let config = read(mapping(lanes, key));
    // Removal clears the config. Re-adding an asset gets a fresh ID.
    if !config.bit(100) || config.low_u64().checked_sub(1) != Some(lane.id) {
        return None;
    }
    let curve = read(mapping(lanes + 1, key));
    let router = U256::from_big_endian(&deployment.router);
    let id = U256::from(lane.id);
    let guarded = upgraded ||
        !(read(root("blacklist") + 3) >> 64).is_zero() ||
        !read(mapping(root("pancakeGuard"), id)).is_zero() ||
        !read(mapping(root("moolahGuard"), id)).is_zero();
    let mut fields = Fields::new();
    let mut put = |name: &str, bytes: &[u8]| {
        fields.insert(name.to_owned(), bytes.to_vec());
    };
    put("core_paused", &[u8::from(!read(root("pausable")).is_zero())]);
    put("lane_paused", &[u8::from(config.bit(101))]);
    put("unsupported_policy", &[u8::from(guarded)]);
    put("router_registered", &[u8::from(!read(mapping(root("partners") + 2, router)).is_zero())]);
    put("fee_multiplier", &word(read(root("blacklist") + 1)));
    put("principal_target_bps", &bits(config, 118, 20).to_be_bytes());
    put("block_delay", &[bits(config, 84, 8) as u8]);
    put("price_exponent", &(bits(config, 102, 16) as i16).to_be_bytes());
    put("quote_pair", &word(read(mapping(lanes + 2, id >> 1))));
    put("g_eq_ppm", &bits(curve, 0, 32).to_be_bytes());
    put("g_imb_ppm", &bits(curve, 32, 32).to_be_bytes());
    put("q_max_bps", &bits(curve, 64, 20).to_be_bytes());
    put("s_max_bps", &bits(curve, 84, 20).to_be_bytes());
    put("d_min_bps", &bits(curve, 104, 20).to_be_bytes());
    // Sign-extend Solidity's signed 21-bit dMaxBps.
    let d_max = (bits(curve, 124, 21) << 11) as i32 >> 11;
    put("d_max_bps", &d_max.to_be_bytes());
    ledger(&mut fields, &read, "base", lane.asset, router);
    ledger(&mut fields, &read, "cash", deployment.cash, router);
    Some(fields)
}
