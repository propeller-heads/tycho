//! PancakeSwap LiquidFi on BSC and Base: per-pair prices pushed on chain by an operator, filled
//! from one shared vault.
//!
//! The feed reads the venue over JSON-RPC in two Multicall3 batches per poll. The first, at the
//! latest block, reads the entry's pairs and the pricing contract and vault it delegates to, and
//! for every pair its capacity per price push, the input it took since the last push, the vault's
//! balance of both tokens and a small quote each way. From these it bounds each direction: the
//! capacity left, and the input that would buy the vault's whole balance of the output at the
//! small quote's price. The second batch quotes 16 evenly spaced sizes up to that bound through
//! the entry's `quoteExactInput`, at the first batch's block with the block number set to the
//! next one, which is what a swap landing next sees: the price push's expiry is checked against
//! it, and the read block's opposing flow, which the venue's quotes count within a block, no
//! longer applies. The states price
//! swaps by interpolating those quotes; they do not model the pricing contract, whose
//! implementation is unverified and has been replaced without a change of interface, so the
//! entry's own answers are the whole model.
//!
//! # What this integration depends on
//!
//! The same contracts sit at the same addresses on both chains:
//!
//! | Contract | Address                                      | Notes                              |
//! |----------|----------------------------------------------|------------------------------------|
//! | Entry    | `0x114B11ae066A7785452c4570b42Fff1b7fa5b001` | beacon proxy; swaps and quotes     |
//! | Pricing  | `0x19F45175E813338fc79E972601a0ceC7182BdDc8` | UUPS proxy, read from the entry    |
//! | Vault    | `0x8d6fCF96253cD9C828b7C5D37eBcC1E1F0D7aA5e` | every pair's inventory             |
//!
//! The feed reads the pricing contract and vault from the entry on every poll, and the entry's
//! public views only: `getSupportedPairs`, `pricing`, `vault` and `quoteExactInput`, and the
//! pricing contract's `getPairGlobalConfig` and `getPairCumulatives`. The pricing implementation
//! was last replaced on 2026-11-24 (BSC 135,443,491, Base 61,621,146).
//!
//! # Known limits
//!
//! - Interpolating between samples never pays more than the venue: its price only worsens with
//!   size. Sixteen samples kept the shortfall within 0.02 bp of the entry's quotes on every pair
//!   (2026-12-10, 400 sizes per direction).
//! - A direction's limit is its last sample that quoted. The venue's own bound lies between that
//!   sample and the next, so up to one sample step of capacity (a sixteenth of the bound) goes
//!   unused. On a pair whose quotes stop short of the capacity left, as USDT/USDC on BSC stopped at
//!   8,000 of its 10,000 USDT per push (2026-12-10), the samples past that stop are refused and the
//!   loss is the same one step.
//! - The operator pushes a price every 3 to 4.5 s, and each push names the last block it is valid
//!   for. A quote for a block past that reverts, so a price that expires leaves its pair without
//!   samples until the next push. The feed withdraws books 2 s old. A swap carries no minimum of
//!   its own, so a price that moves in flight fills worse until the route's `min_amount_out`
//!   reverts it.
//! - All pairs pay out of one vault, and each pair's quotes count the vault's whole balance of its
//!   output token, so pairs that share a token each claim all of it. When fills in one block
//!   together exceed it, the venue reverts the later one.
//! - A fill moves the rest of the same direction's curve, which a continued quote on the returned
//!   state includes. How the opposite direction moves after a fill is not sampled, so a state that
//!   has filled one way refuses the other.
//! - The feed quotes with no caller and no discount voucher. The entry's pricing takes the caller
//!   only to check a voucher, so the quotes hold for the TychoRouter, whose swaps carry none.
//! - The gas a swap reports (`models::LiquidfiSupportedChain::swap_gas`) is a measured constant;
//!   the estimate only ranks routes, and the transaction's gas limit comes from the node.

mod client;
pub mod feed;
mod models;
mod source;
pub mod state;
#[cfg(test)]
mod test_support;

pub use models::LiquidfiSupportedChain;

/// Protocol system stamped on every component this integration emits.
pub const PROTOCOL_SYSTEM: &str = "pamm:liquidfi";

/// Component type stamped on every pair this integration emits.
pub(crate) const PROTOCOL_TYPE: &str = "liquidfi_pair";

#[cfg(test)]
mod tests {
    use tycho_common::models::protocol::ProtocolComponent;
    use tycho_execution::encoding::{
        evm::swap_encoder::swap_encoder_registry::SwapEncoderRegistry,
        models::{EncodingContext, Swap},
    };

    use super::*;
    use crate::pamm::protocols::liquidfi::test_support::{usdt, wbnb};

    /// tycho-execution's encoder registry keys the encoder on its own copy of this string.
    #[test]
    fn the_protocol_system_is_the_key_the_encoder_registry_expects() {
        assert_eq!(PROTOCOL_SYSTEM, tycho_execution::encoding::evm::LIQUIDFI_PROTOCOL_SYSTEM);
    }

    /// A component this integration emits encodes through the default registry as its two
    /// tokens.
    #[test]
    fn components_encode() {
        let component = ProtocolComponent {
            id: "liquidfi".to_string(),
            protocol_system: PROTOCOL_SYSTEM.to_string(),
            chain: tycho_common::models::Chain::Bsc,
            tokens: vec![usdt().address, wbnb().address],
            ..Default::default()
        };
        let swap = Swap::new(component, wbnb(), usdt(), Default::default());
        let executors =
            format!(r#"{{"bsc": {{"{PROTOCOL_SYSTEM}": "{}"}}}}"#, tycho_common::Bytes::zero(20));
        let registry = SwapEncoderRegistry::new(tycho_common::models::Chain::Bsc)
            .add_default_encoders(Some(executors))
            .unwrap();
        let context = EncodingContext {
            router_address: None,
            group_token_in: wbnb().address,
            group_token_out: usdt().address,
            origin: None,
        };

        let data = registry
            .get_encoder(PROTOCOL_SYSTEM)
            .unwrap()
            .encode_swap(&swap, &context)
            .unwrap();

        assert_eq!(data, [wbnb().address.to_vec(), usdt().address.to_vec()].concat());
    }
}
