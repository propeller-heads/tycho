//! PancakeSwap LiquidFi on BSC and Base: per-pair prices pushed on chain by an operator, filled
//! from one shared vault.
//!
//! The feed reads the venue over JSON-RPC in two Multicall3 batches per poll (three on the first
//! poll and after the venue changes, when the first is made again). The first, at the
//! latest block, reads the entry's pairs and the pricing contract and vault it delegates to, and
//! for every pair its capacity per price push, the input it took since the last push, the vault's
//! balance of both tokens and a small quote each way. From these it bounds each direction: the
//! capacity left, and the input that would buy the vault's whole balance of the output at the
//! small quote's price. The second batch quotes 16 evenly spaced sizes up to that bound through
//! the entry's `quoteExactInput`. It runs at the first batch's block with the block number set to
//! the next one, which is what a swap landing next sees: the price push's expiry is checked
//! against that number, and the read block's opposing flow no longer applies (the venue's quotes
//! count it within a block). The states price swaps by interpolating those quotes. They do not
//! model the pricing contract, whose implementation is unverified and has been replaced without a
//! change of interface: the entry's own answers are the whole model.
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
//! | Beacon   | `0xd477349548e0515e5a68cce75942771c49e9bdf3` | the entry's implementation         |
//! | Owner    | `0x0451b8C0079d4e515442dAEa146345Ae1C81CE4e` | upgrades beacon, pricing and vault |
//!
//! The feed reads the pricing contract and vault from the entry on every poll, and the entry's
//! public views only: `getSupportedPairs`, `pricing`, `vault` and `quoteExactInput`, and the
//! pricing contract's `getPairGlobalConfig` and `getPairCumulatives`. As of 2026-12-10 the
//! pricing implementation was last replaced on 2026-11-24 (BSC 135,443,491, Base 61,621,146); an
//! upgrade of the beacon can change the entry's swap and with it the measured gas.
//!
//! # Known limits
//!
//! - The entry pays out of the vault with an allowance the vault gives it, which the feed does not
//!   read: it was the maximum for every pair token as of 2026-12-10. If the owner lowered it,
//!   quotes would still succeed while swaps revert.
//! - Interpolating between samples never pays more than the venue while its price only worsens with
//!   size. It did on every pair at 400 sizes per direction (2026-12-10), which the unverified
//!   pricing contract does not promise. In that sweep sixteen samples kept the shortfall within
//!   0.02 bp of the entry's quotes.
//! - A direction's limit is its last sample that quoted. The venue's own bound lies between that
//!   sample and the next, so up to one sample step of capacity (a sixteenth of the bound) goes
//!   unused. On a pair whose quotes stop short of the capacity left, as USDT/USDC on BSC stopped at
//!   8,000 of its 10,000 USDT per push (2026-12-10), the samples past that stop are refused and the
//!   loss is the same one step.
//! - The operator pushes a price every 3 to 4.5 s, and each push names the last block it is valid
//!   for. A quote for a block past that reverts, so a price that expires leaves its pair without
//!   samples until the next push. The feed withdraws a book 2 s after its last refresh, when the
//!   block it rests on can be about 6 s old: up to 2 s of read lag, under 2 s to sample, then the 2
//!   s without a refresh. A swap carries no minimum of its own, so a price that moves in flight
//!   fills worse until the route's `min_amount_out` reverts it.
//! - All pairs pay out of one vault, and each pair's quotes count the vault's whole balance of its
//!   output token, so pairs that share a token each claim all of it. When fills in one block
//!   together exceed it, the venue reverts the later one.
//! - A fill moves the rest of the same direction's curve, which a continued quote on the returned
//!   state includes. How the opposite direction moves after a fill is not sampled, so a state that
//!   has filled one way refuses the other.
//! - The feed quotes with no caller. The entry quoted the same with no caller, from Multicall3 and
//!   from the TychoRouter on both chains (2026-12-22), and the caller mattered only to discount
//!   vouchers, so the quotes hold for any router. The unverified pricing contract could change
//!   that.
//! - With discount vouchers (`feed::LiquidfiFeedBuilder::with_discount_vouchers`) the feed holds
//!   one reusable voucher per direction, issued to the router the routes settle through, and asks
//!   for a new one when less than 45 s of its roughly 100 s remain; the request names that router
//!   as the recipient too. It quotes a direction with its voucher while 30 s or more remain, so the
//!   samples include the discount, and publishes the voucher in the component's static attributes
//!   (`voucher:<sold token>`) for the encoder; a route must be encoded with the component of the
//!   snapshot that priced it, since the voucher changes under the same id. A direction the service
//!   declines, or whose voucher the entry refuses on the probe (revoked), is quoted at the standard
//!   price and asked again a minute later; a failed request is retried after 15 s. The encoder
//!   sends a voucher only through the router it was issued to and with 15 s or more left, and
//!   tycho-execution's executor makes the swap again at the standard price when the entry refuses
//!   the voucher at execution; either way that swap fills up to the discount short of its quote.
//! - The gas a swap reports, 187,000 on BSC and 189,000 on Base (210,000 and 213,000 for a
//!   direction quoted with a voucher), is a measured constant; the estimate only ranks routes, and
//!   the transaction's gas limit comes from the node.

mod client;
pub mod feed;
mod models;
mod source;
pub mod state;
#[cfg(test)]
mod test_support;
mod voucher;

pub use models::LiquidfiSupportedChain;
pub use voucher::{DiscountVouchers, DEFAULT_VOUCHER_URL};

/// Protocol system stamped on every component this integration emits.
pub const PROTOCOL_SYSTEM: &str = "pamm:liquidfi";

/// Component type stamped on every pair this integration emits.
pub(crate) const PROTOCOL_TYPE: &str = "liquidfi_pair";

/// Prefix of the static attribute holding the `pricingData` of the voucher a direction was quoted
/// with; the sold token's address follows, as `0x`-prefixed lowercase hex.
pub(crate) const VOUCHER_ATTRIBUTE_PREFIX: &str = "voucher:";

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

    /// The encoder reads a direction's voucher under its own copy of this prefix.
    #[test]
    fn the_voucher_attribute_is_the_one_the_encoder_reads() {
        assert_eq!(
            VOUCHER_ATTRIBUTE_PREFIX,
            tycho_execution::encoding::evm::LIQUIDFI_VOUCHER_ATTRIBUTE_PREFIX
        );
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
