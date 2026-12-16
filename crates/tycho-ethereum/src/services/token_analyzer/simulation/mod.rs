//! Simulates buying, forwarding and selling a token against the pool it was found in.

mod callers;
mod code;
mod error;
mod evm;
mod fee_fields;
mod legs;
mod market;
mod owner_calls;
mod pool_funding;
mod pool_seizure;
mod runner;
mod scenario;
mod simulator;
mod trace;
mod verdict;

/// Stored with each analysis, to tell which version of the rules produced it.
///
/// Raise the number when a change can give a token another result at the same block, for example a
/// new check, another threshold or a different simulated trade. Refactoring does not need it.
pub const ANALYZER_NAME: &str = "simulation/1";
