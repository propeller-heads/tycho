//! The Hanji markets the feed serves, each pinned to what its fills were recorded against.

use alloy::primitives::Address;
use tycho_common::Bytes;

/// One market the feed reads: its proxy orderbook and CLOB with the implementation each must
/// run, its two tokens as the contracts name them, token X (the base) then token Y (the quote),
/// which side if any is the native token, and the gas of a fill from its first level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Market {
    /// For logs and failure messages, e.g. `ETH/USDC`.
    pub name: &'static str,
    pub orderbook: Address,
    pub orderbook_implementation: Address,
    /// The CLOB the quoters place their orders on.
    pub clob: Address,
    pub clob_implementation: Address,
    pub token_x: Address,
    pub token_y: Address,
    /// The side `getConfig()` names by the wrapped native token and the proxy pays and takes as
    /// native ETH.
    pub native: NativeSide,
    /// Gas of the proxy's swap for a contract caller when it fills from the first price level;
    /// each further level adds the state's per-level figure (see the module docs).
    pub first_level_gas: u64,
}

/// Which side of a market, if any, the native token is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSide {
    None,
    X,
    Y,
}

impl Market {
    /// The market's base and quote as components carry them: `native` (the chain's native token)
    /// for the native side, the contract's address for the other.
    pub(super) fn published_tokens(&self, native: &Bytes) -> (Bytes, Bytes) {
        let side = |token: Address, is_native: bool| {
            if is_native {
                native.clone()
            } else {
                Bytes::from(token.to_vec())
            }
        };
        (
            side(self.token_x, self.native == NativeSide::X),
            side(self.token_y, self.native == NativeSide::Y),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pamm::protocols::hanji::test_support::{CBBTC, USDC};

    /// The native side is published as the chain's native token, the other side as is.
    #[test]
    fn the_native_side_is_published_as_the_native_token() {
        let native = Bytes::from(vec![0; 20]);
        let market = Market {
            name: "cbBTC/ETH",
            orderbook: Address::repeat_byte(1),
            orderbook_implementation: Address::repeat_byte(2),
            clob: Address::repeat_byte(3),
            clob_implementation: Address::repeat_byte(4),
            token_x: CBBTC,
            token_y: Address::repeat_byte(0x42),
            native: NativeSide::Y,
            first_level_gas: 1,
        };
        let usdc_market = Market { token_y: USDC, native: NativeSide::None, ..market };

        let (base, quote) = market.published_tokens(&native);

        assert_eq!(base, Bytes::from(CBBTC.to_vec()));
        assert_eq!(quote, native);
        assert_eq!(usdc_market.published_tokens(&native).1, Bytes::from(USDC.to_vec()));
    }
}
