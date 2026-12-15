//! BSC LunarBase V2, one component per Core and zero-based lane ID.
use tycho_client::feed::BlockHeader;

use crate::evm::decoder::TychoStreamDecoder;

mod decoder;
mod state;
#[cfg(test)]
mod tests;

pub use state::LunarBaseV2State;

pub const PROTOCOL_SYSTEM: &str = "lunarbase_v2";

pub fn register_lunarbase_v2_decoder(decoder: &mut TychoStreamDecoder<BlockHeader>) {
    decoder.register_decoder::<LunarBaseV2State>(PROTOCOL_SYSTEM);
}
