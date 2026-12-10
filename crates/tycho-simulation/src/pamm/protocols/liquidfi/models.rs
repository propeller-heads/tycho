//! The ABI the feed reads LiquidFi through, and the chains it is deployed on with their tuning.

use std::time::Duration;

use alloy::{
    primitives::{address, Address},
    sol,
};
use serde::{Deserialize, Serialize};
use tycho_common::models::Chain;

use crate::snapshot_feed::errors::FeedError;

sol! {
    /// One call of a Multicall3 batch.
    #[derive(Debug)]
    struct Call3 {
        address target;
        bool allowFailure;
        bytes callData;
    }

    /// One call's result in a Multicall3 batch.
    #[derive(Debug)]
    struct Result3 {
        bool success;
        bytes returnData;
    }

    function aggregate3(Call3[] calls) external payable returns (Result3[] returnData);
    function getBlockNumber() external view returns (uint256 blockNumber);
    function getCurrentBlockTimestamp() external view returns (uint256 timestamp);

    /// One pair the entry trades, its tokens in address order. Its position in
    /// `getSupportedPairs` plus one is its id on the pricing contract.
    #[derive(Debug, PartialEq, Eq)]
    struct TokenPair {
        address token0;
        address token1;
    }

    function getSupportedPairs() external view returns (TokenPair[] pairs);
    function pricing() external view returns (address pricingContract);
    function vault() external view returns (address vaultContract);
    function quoteExactInput(address fromToken, address toToken, uint256 fromAmount)
        external view returns (uint256 toAmount);

    /// The most of each token a pair takes as input between two price pushes.
    function getPairGlobalConfig(uint256 pairId)
        external view returns (uint256 maxInput0, uint256 maxInput1);
    /// The input of each token a pair has taken since the last price push.
    function getPairCumulatives(uint256 pairId)
        external view returns (uint256 input0Cumulative, uint256 input1Cumulative);

    function balanceOf(address account) external view returns (uint256 balance);

    /// A discount voucher, the first half of the voucher service's `pricingData`; the
    /// signature follows it.
    #[derive(Debug)]
    struct DiscountVoucher {
        address caller;
        address origin;
        address fromToken;
        address toToken;
        uint256 discountMillibps;
        uint256 nonce;
        uint256 deadline;
    }

    /// The entry's quote with a voucher's `pricingData` as `data`.
    interface IVoucherQuote {
        function quoteExactInput(
            address fromToken,
            address toToken,
            uint256 fromAmount,
            bytes data
        ) external view returns (uint256 toAmount);
    }
}

/// A chain LiquidFi is deployed on, with the contracts the feed reads and its tuning there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiquidfiSupportedChain {
    Bsc,
    Base,
}

impl TryFrom<Chain> for LiquidfiSupportedChain {
    type Error = FeedError;

    fn try_from(chain: Chain) -> Result<Self, Self::Error> {
        match chain {
            Chain::Bsc => Ok(LiquidfiSupportedChain::Bsc),
            Chain::Base => Ok(LiquidfiSupportedChain::Base),
            Chain::Ethereum |
            Chain::Starknet |
            Chain::ZkSync |
            Chain::Arbitrum |
            Chain::Unichain |
            Chain::Polygon |
            Chain::Plasma |
            Chain::Robinhood |
            Chain::Arc |
            Chain::Elysium |
            Chain::Custom(_) |
            _ => Err(FeedError::InvalidInput(format!("LiquidFi is not deployed on {chain}"))),
        }
    }
}

impl LiquidfiSupportedChain {
    pub fn chain(self) -> Chain {
        match self {
            LiquidfiSupportedChain::Bsc => Chain::Bsc,
            LiquidfiSupportedChain::Base => Chain::Base,
        }
    }

    /// LiquidFi's entry: the contract swaps call and the feed quotes through.
    pub(super) fn entry(self) -> Address {
        match self {
            LiquidfiSupportedChain::Bsc | LiquidfiSupportedChain::Base => {
                address!("114b11ae066a7785452c4570b42fff1b7fa5b001")
            }
        }
    }

    /// The Multicall3 deployment the feed batches its reads through.
    pub(super) fn multicall(self) -> Address {
        match self {
            LiquidfiSupportedChain::Bsc | LiquidfiSupportedChain::Base => {
                address!("ca11bde05977b3631167028862be2a173976ca11")
            }
        }
    }

    /// How far behind the local clock a read's block may be before the poll is refused.
    ///
    /// The operator pushes a new price every 3 to 4.5 s (median per pair over 24 h to
    /// 2026-12-08), and every swap moves the curve until the next push. A read more than 2 s old
    /// has likely missed a push or a fill.
    pub(super) fn max_read_lag(self) -> Duration {
        match self {
            LiquidfiSupportedChain::Bsc | LiquidfiSupportedChain::Base => Duration::from_secs(2),
        }
    }

    /// The longest a published snapshot may serve without a refresh, and the feed's default.
    /// Under the same bound as [`Self::max_read_lag`].
    pub fn max_snapshot_age(self) -> Duration {
        match self {
            LiquidfiSupportedChain::Bsc | LiquidfiSupportedChain::Base => Duration::from_secs(2),
        }
    }

    /// Gas of the protocol part of one swap: the executor and the entry's
    /// `swapWithContractBalance`, as tycho-execution's gas estimator counts it.
    ///
    /// Measured by tycho-execution's `Liquidfi.t.sol` (`testGas*`, every account cold, each
    /// direction in its own test) and rounded up from the highest direction per chain: on BSC at
    /// 138,509,000 selling USDC for USDT (186,007; the WBNB pair 172,381 to 177,944), and on Base
    /// at 68,500,000 selling WETH for USDC (188,805; buying WETH 183,354). The gas tests assert
    /// each swap stays within its chain's value here; change both together, and re-measure when
    /// the entry or its pricing contract is upgraded.
    pub(super) fn swap_gas(self) -> u64 {
        match self {
            LiquidfiSupportedChain::Bsc => 187_000,
            LiquidfiSupportedChain::Base => 189_000,
        }
    }

    /// [`Self::swap_gas`] for a swap carrying a discount voucher, which the venue checks against
    /// its signers: about 23k more. Measured the same way (`testVoucherGas*`, vouchers signed by a
    /// signer the test registers): on BSC up to 209,620 (buying USDC with USDT) and on Base up to
    /// 212,190 (selling WETH), rounded up.
    pub(super) fn voucher_swap_gas(self) -> u64 {
        match self {
            LiquidfiSupportedChain::Bsc => 210_000,
            LiquidfiSupportedChain::Base => 213_000,
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::bsc(Chain::Bsc, LiquidfiSupportedChain::Bsc)]
    #[case::base(Chain::Base, LiquidfiSupportedChain::Base)]
    fn deployed_chains_resolve_both_ways(
        #[case] chain: Chain,
        #[case] supported: LiquidfiSupportedChain,
    ) {
        assert_eq!(LiquidfiSupportedChain::try_from(chain).unwrap(), supported);
        assert_eq!(supported.chain(), chain);
    }

    #[test]
    fn another_chain_is_invalid_input() {
        let error = LiquidfiSupportedChain::try_from(Chain::Ethereum).unwrap_err();

        assert!(matches!(error, FeedError::InvalidInput(_)), "{error}");
    }
}
