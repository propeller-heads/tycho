//! Fixtures shared by the `spark_psm3` state and decoder tests.
use std::str::FromStr;

use tycho_common::{
    models::{token::Token, Chain},
    Bytes,
};

pub(super) const BASE_PSM: &str = "0x1601843c5e9bc251a3272907010afa41fa18347e";
pub(super) const BASE_USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
pub(super) const BASE_USDS: &str = "0x820c137fa70c8691f0e44dc420a5e53c168921dc";
pub(super) const BASE_SUSDS: &str = "0x5875eee11cf8398102fdad704c9e96607675467a";
pub(super) const ARB_PSM: &str = "0x2b05f8e1cacc6974fd79a673a341fe1f58d27266";
/// The external pocket the fork tests move the pocket to (`EXTERNAL_POCKET` in
/// crates/tycho-execution/contracts/test/protocols/SparkPsm3.t.sol).
pub(super) const EXTERNAL_POCKET: &str = "0x00000000000000000000000000000000000fe7e1";
const ARB_USDC: &str = "0xaf88d065e77c8cc2239327c5edb3a432268e5831";
const ARB_USDS: &str = "0x6491c05a82219b8d1479057361ff1654749b876b";
const ARB_SUSDS: &str = "0xddb46999f8891663a8f2828d25298f70416d7610";

/// Which deployment a test component is of.
#[derive(Clone, Copy, Debug)]
pub(super) enum Deployment {
    Base,
    Arbitrum,
}

pub(super) fn token(address: &str, symbol: &str, decimals: u32, chain: Chain) -> Token {
    Token::new(&Bytes::from_str(address).unwrap(), symbol, decimals, 0, &[Some(50_000)], chain, 100)
}

/// The deployment's `[USDC, USDS, sUSDS]`.
pub(super) fn tokens(deployment: Deployment) -> [Token; 3] {
    match deployment {
        Deployment::Base => [
            token(BASE_USDC, "USDC", 6, Chain::Base),
            token(BASE_USDS, "USDS", 18, Chain::Base),
            token(BASE_SUSDS, "sUSDS", 18, Chain::Base),
        ],
        Deployment::Arbitrum => [
            token(ARB_USDC, "USDC", 6, Chain::Arbitrum),
            token(ARB_USDS, "USDS", 18, Chain::Arbitrum),
            token(ARB_SUSDS, "sUSDS", 18, Chain::Arbitrum),
        ],
    }
}
