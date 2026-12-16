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
