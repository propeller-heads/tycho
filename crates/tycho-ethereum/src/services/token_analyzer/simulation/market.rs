//! What an analysis works on.

use alloy::{
    primitives::{keccak256, Address, B256, U256},
    rpc::types::{BlockId, BlockNumberOrTag, BlockOverrides},
};

use super::error::AnalysisError;
use crate::rpc::EthereumRpcClient;

/// The most blocks a scenario skips: time shifts move the block number by at most this while
/// moving the timestamp in full. `eth_simulateV1` materialises every skipped block, which
/// dominates the cost of the scenario, and refuses gaps above 256. How long 50 blocks last depends
/// on the chain: 10 minutes on Ethereum, 10 seconds with 200 ms blocks. A launch window counted
/// in blocks can outlast them.
const MAX_BLOCK_SKIP: u64 = 50;

/// The block and transaction environment of the swap legs. The direct legs always run without
/// validation and at zero gas price: the pool sends them, and it is a contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    /// What the chain enforces: base fee, gas price paid, funded senders without code, a
    /// non-zero `prevrandao`.
    Realistic,
    /// Validation off, zero gas price, zero base fee and `prevrandao`. For owner calls: the owner
    /// may be a contract, which a validating simulation rejects as a sender.
    Bare,
}

/// The token under analysis and the pool it is traded against.
#[derive(Debug, Clone, Copy)]
pub struct Market {
    pub token: Address,
    pub pool: Address,
    /// The pool's balance of the token, after funding when the pool was funded.
    pub pool_balance: U256,
    pub block: AnalysedBlock,
    pub participants: Participants,
}

/// The block an analysis runs at, and how the simulated blocks follow it.
#[derive(Debug, Clone, Copy)]
pub struct AnalysedBlock {
    pub number: u64,
    pub timestamp: u64,
    /// `None` before London.
    pub base_fee: Option<u64>,
    /// The chain's block time, by which each simulated block moves the time, rounded up to a
    /// whole second: block timestamps are whole seconds, and the node refuses a simulated block
    /// whose timestamp is not above the one before.
    pub seconds_per_block: u64,
}

impl AnalysedBlock {
    pub async fn fetch(
        rpc: &EthereumRpcClient,
        block: BlockNumberOrTag,
        seconds_per_block: u64,
    ) -> Result<Self, AnalysisError> {
        let header = rpc
            .eth_get_block_by_number(BlockId::Number(block))
            .await
            .map_err(|e| AnalysisError::rpc(format!("block {block}"), e))?
            .header;
        Ok(Self {
            number: header.number,
            timestamp: header.timestamp,
            base_fee: header.base_fee_per_gas,
            seconds_per_block,
        })
    }

    pub fn tag(&self) -> BlockNumberOrTag {
        BlockNumberOrTag::Number(self.number)
    }

    /// The block after this one, moved by `time_shift_days`, with a non-zero `prevrandao` in the
    /// `Realistic` environment.
    pub fn first_simulated_block(
        &self,
        environment: Environment,
        time_shift_days: u64,
    ) -> BlockOverrides {
        let shift_secs = time_shift_days * 86_400;
        let skipped_blocks = (shift_secs / self.seconds_per_block.max(1)).min(MAX_BLOCK_SKIP);
        BlockOverrides {
            number: Some(U256::from(self.number + 1 + skipped_blocks)),
            time: Some(self.timestamp + self.seconds_per_block + shift_secs),
            random: match environment {
                Environment::Realistic => Some(keccak256(self.number.to_be_bytes())),
                Environment::Bare => None,
            },
            // A shift can move the timestamp past a fork activation; after Cancun the node
            // requires a parent beacon block root.
            beacon_root: (time_shift_days > 0).then_some(B256::ZERO),
            ..Default::default()
        }
    }

    /// The block after the simulated `block`, with a new `prevrandao` when `block` has one, and
    /// its beacon root, which blocks after Cancun need.
    pub fn block_after(&self, block: &BlockOverrides) -> BlockOverrides {
        BlockOverrides {
            number: block.number.map(|n| n + U256::ONE),
            time: block
                .time
                .map(|t| t + self.seconds_per_block),
            random: block.random.map(keccak256),
            beacon_root: block.beacon_root,
            ..Default::default()
        }
    }
}

/// The addresses the analysis acts as. They are not expected to exist on the chain.
#[derive(Debug, Clone, Copy)]
pub struct Participants {
    /// Receives the direct buy and sells, running `Runner`.
    pub trader: Address,
    /// Receives the forwarded tokens; in the swap legs it also sells.
    pub wallet: Address,
    /// Sends the buy of the swap legs.
    pub buyer: Address,
    /// Runs `Runner` in the swap legs.
    pub router: Address,
    /// Gets the roles the probes grant: an address of its own, so that the grants change nothing
    /// else.
    pub role_holder: Address,
}

impl Participants {
    /// New addresses, so that a token cannot recognise the analysis by a known address.
    pub fn random() -> Self {
        let address = || Address::from(rand::random::<[u8; 20]>());
        Self {
            trader: address(),
            wallet: address(),
            buyer: address(),
            router: address(),
            role_holder: address(),
        }
    }

    pub fn all(&self) -> [Address; 5] {
        [self.trader, self.wallet, self.buyer, self.router, self.role_holder]
    }
}

#[cfg(test)]
pub mod tests {
    use std::collections::HashSet;

    use super::*;

    fn participants() -> Participants {
        Participants {
            trader: Address::repeat_byte(0x11),
            wallet: Address::repeat_byte(0x12),
            buyer: Address::repeat_byte(0x13),
            router: Address::repeat_byte(0x14),
            role_holder: Address::repeat_byte(0x15),
        }
    }

    pub fn market() -> Market {
        Market {
            token: Address::repeat_byte(7),
            pool: Address::repeat_byte(8),
            pool_balance: U256::from(1_000_000),
            block: AnalysedBlock { number: 1, timestamp: 1, base_fee: None, seconds_per_block: 12 },
            participants: participants(),
        }
    }

    #[rstest::rstest]
    #[case::ethereum(12)]
    #[case::base(1)]
    fn simulated_blocks_move_the_time_by_the_chains_block_time(#[case] seconds_per_block: u64) {
        let block =
            AnalysedBlock { number: 100, timestamp: 1_000, base_fee: None, seconds_per_block };

        let first = block.first_simulated_block(Environment::Bare, 0);
        assert_eq!(first.number, Some(U256::from(101)));
        assert_eq!(first.time, Some(1_000 + seconds_per_block));
        let next = block.block_after(&first);
        assert_eq!(next.time, Some(1_000 + 2 * seconds_per_block));

        let later = block.first_simulated_block(Environment::Bare, 30);
        assert_eq!(later.number, Some(U256::from(101 + MAX_BLOCK_SKIP)));
        assert_eq!(later.time, Some(1_000 + seconds_per_block + 30 * 86_400));
    }

    #[test]
    fn each_analysis_acts_as_addresses_of_its_own() {
        let addresses = [Participants::random().all(), Participants::random().all()].concat();
        let distinct: HashSet<Address> = addresses.iter().copied().collect();
        assert_eq!(distinct.len(), addresses.len());
    }
}
