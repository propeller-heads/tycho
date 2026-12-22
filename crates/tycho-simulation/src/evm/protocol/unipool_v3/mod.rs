//! UniPool V3 pairs (protocol system `unipool_v3`), indexed natively by the
//! `ethereum-unipool-v3` Substreams package on Ethereum and Arbitrum.
//!
//! A quote is the pair's whole swap (`pair`, its Solidity ported line by line) on the storage the
//! package indexes, at the block it executes in.
mod attributes;
pub mod decoder;
mod gas;
mod limits;
mod pair;
mod price;
pub mod state;

#[cfg(test)]
mod tests;
