//! Spark PSM3 (`sparkdotfi/spark-psm@6a5a579`, `src/PSM3.sol`): a feeless, fixed-rate swap venue
//! between USDC, USDS and sUSDS on L2s, priced by an SSR oracle
//! (`sparkdotfi/xchain-ssr-oracle@dc9fc30`).
mod decoder;
pub mod state;
#[cfg(test)]
mod test_fixtures;
