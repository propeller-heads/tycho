use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};
use tycho_common::{models::Chain, Bytes};

use crate::encoding::{
    errors::EncodingError,
    evm::{
        constants::ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM,
        swap_encoder::{
            elfomofi::{encode_book_swap, ElfomofiUserData, ELFOMOFI_CHAINS},
            fallback::FallbackSwap,
        },
    },
    models::{EncodingContext, Swap},
    swap_encoder::SwapEncoder,
};

/// The `user_data` keys that set the ElFomoFi leg rather than the fallback.
const BOOK_KEYS: [&str; 3] = ["slippage_bps", "min_amount_out", "max_amount_in"];

/// Encodes an ElFomoFi swap for `ElfomofiFallbackRouter` as `ElfomofiExecutor`'s data followed by
/// the fallback: `[tokenIn: 20][tokenOut: 20][referenceIn: 32][referenceMinOut: 32]
/// [maxAmountIn: 32][fallback]`.
///
/// `user_data` is one JSON object holding the fallback pool and, optionally, the ElFomoFi keys of
/// [`ElfomofiUserData`], e.g.
/// `{"fallback_protocol":"uniswap_v3","pool":"0x…","min_amount_out":"1250000000"}`. The floor and
/// input limit apply to the ElFomoFi leg only: the fallback swaps the whole input and the route's
/// `min_amount_out` checks what it pays.
#[derive(Clone)]
pub struct ElfomofiFallbackSwapEncoder {
    executor_address: Bytes,
    chain: Chain,
}

impl SwapEncoder for ElfomofiFallbackSwapEncoder {
    fn new(
        executor_address: Bytes,
        chain: Chain,
        _config: Option<HashMap<String, String>>,
    ) -> Result<Self, EncodingError> {
        if !ELFOMOFI_CHAINS.contains(&chain) {
            return Err(EncodingError::FatalError(format!(
                "ElFomoFi swaps are not supported on {chain}"
            )));
        }
        Ok(Self { executor_address, chain })
    }

    fn encode_swap(
        &self,
        swap: &Swap,
        _context: &EncodingContext,
    ) -> Result<Vec<u8>, EncodingError> {
        let (user_data, fallback) = split_user_data(swap)?;
        if !fallback
            .protocol
            .supported_on(self.chain)
        {
            return Err(EncodingError::InvalidInput(format!(
                "Fallback protocol {} is not supported on {}: the chain's ElfomofiFallbackRouter \
                 would revert the swap",
                fallback.protocol.user_data_name(),
                self.chain
            )));
        }
        let mut data =
            encode_book_swap(swap, self.chain, ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM, user_data)?;
        data.extend(fallback.encode()?);
        Ok(data)
    }

    fn executor_address(&self) -> &Bytes {
        &self.executor_address
    }

    fn clone_box(&self) -> Box<dyn SwapEncoder> {
        Box::new(self.clone())
    }
}

/// The swap's `user_data` split into the ElFomoFi leg's settings and the fallback. Fails on a key
/// that belongs to neither, so a misspelt ElFomoFi key is not dropped silently.
fn split_user_data(swap: &Swap) -> Result<(ElfomofiUserData, FallbackSwap), EncodingError> {
    let invalid = |reason: String| {
        EncodingError::InvalidInput(format!(
            "ElFomoFi fallback swap on component {} {reason}",
            swap.component().id
        ))
    };
    let fields: Map<String, Value> = match swap.user_data() {
        Some(bytes) if !bytes.is_empty() => serde_json::from_slice(bytes)
            .map_err(|e| invalid(format!("has user_data that is not a JSON object: {e}")))?,
        // `FallbackSwap` explains what a fallback's `user_data` must name.
        _ => {
            return Err(FallbackSwap::from_user_data(None)
                .err()
                .unwrap_or_else(|| invalid("needs user_data naming the fallback".to_string())))
        }
    };

    let mut book = Map::new();
    let mut rest = Map::new();
    for (key, value) in fields {
        if BOOK_KEYS.contains(&key.as_str()) {
            book.insert(key, value);
        } else {
            rest.insert(key, value);
        }
    }
    let user_data: ElfomofiUserData = serde_json::from_value(Value::Object(book))
        .map_err(|e| invalid(format!("has invalid ElFomoFi user_data: {e}")))?;

    let rest_keys: Vec<String> = rest.keys().cloned().collect();
    let rest = serde_json::to_vec(&Value::Object(rest))
        .map_err(|e| invalid(format!("cannot re-serialize its fallback: {e}")))?;
    let fallback = FallbackSwap::from_user_data(Some(&Bytes::from(rest)))?;
    let known = fallback_keys(&fallback)?;
    let unknown: Vec<&String> = rest_keys
        .iter()
        .filter(|key| !known.contains(key.as_str()))
        .collect();
    if !unknown.is_empty() {
        return Err(invalid(format!(
            "names {unknown:?}, which are neither ElFomoFi keys ({BOOK_KEYS:?}) nor fields of a \
             {} fallback",
            fallback.protocol.user_data_name()
        )));
    }
    Ok((user_data, fallback))
}

/// The `user_data` keys the fallback's protocol reads.
fn fallback_keys(fallback: &FallbackSwap) -> Result<HashSet<String>, EncodingError> {
    let Value::Object(fields) = serde_json::to_value(&fallback.data)
        .map_err(|e| EncodingError::FatalError(format!("Cannot serialize a fallback swap: {e}")))?
    else {
        return Err(EncodingError::FatalError(
            "A fallback swap does not serialize to a JSON object".to_string(),
        ));
    };
    Ok(fields.keys().cloned().collect())
}

#[cfg(test)]
mod tests {
    use alloy::hex::encode;
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::models::protocol::ProtocolComponent;

    use super::*;
    use crate::encoding::{
        evm::{constants::ELFOMOFI_PROTOCOL_SYSTEM, utils::write_calldata_to_file},
        models::default_token,
    };

    const WETH: &str = "4200000000000000000000000000000000000006";
    const USDC: &str = "833589fcd6edb6e08f4c7c32d4f71b54bda02913";
    const USDC_WETH_USV3: &str = "d0b53d9277642d899df5c87a3966a349a798f224";
    const ONE_TENTH_WETH: u64 = 100_000_000_000_000_000;

    fn address(hex: &str) -> Bytes {
        Bytes::from(format!("0x{hex}").as_str())
    }

    fn swap(
        protocol_system: &str,
        token_in: &str,
        token_out: &str,
        estimated_in: u64,
        user_data: Option<&str>,
    ) -> Swap {
        let component = ProtocolComponent {
            id: "elfomofi-weth-usdc".to_string(),
            protocol_system: protocol_system.to_string(),
            chain: Chain::Base,
            tokens: vec![address(WETH), address(USDC)],
            ..Default::default()
        };
        let mut swap = Swap::new(
            component,
            default_token(address(token_in)),
            default_token(address(token_out)),
            BigUint::ZERO,
        )
        .with_estimated_amount_in(BigUint::from(estimated_in));
        if let Some(data) = user_data {
            swap = swap.with_user_data(Bytes::from(data.as_bytes()));
        }
        swap
    }

    fn encode_on(chain: Chain, swap: &Swap) -> Result<String, EncodingError> {
        let context = EncodingContext {
            router_address: Some(Bytes::zero(20)),
            group_token_in: swap.token_in().address.clone(),
            group_token_out: swap.token_out().address.clone(),
            origin: None,
        };
        ElfomofiFallbackSwapEncoder::new(Bytes::zero(20), chain, None)?
            .encode_swap(swap, &context)
            .map(|encoded| encode(&encoded))
    }

    fn encode_fallback_swap(user_data: &str) -> Result<String, EncodingError> {
        encode_on(
            Chain::Base,
            &swap(ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM, WETH, USDC, ONE_TENTH_WETH, Some(user_data)),
        )
    }

    fn reason(result: Result<String, EncodingError>) -> String {
        let error = result.unwrap_err();
        assert!(matches!(error, EncodingError::InvalidInput(_)), "{error}");
        error.to_string()
    }

    /// The book's three words, as `ElfomofiExecutor` takes them, then protocol byte 01 and the
    /// Uniswap V3 pool. Selling 0.1 WETH (0x016345785d8a0000) with a floor of 166 USDC
    /// (0x09e4f580) and buying WETH with 300 USDC (0x11e1a300) for at least 0.17 WETH
    /// (0x025bf6196bd10000), each capped at its estimate: the amounts of the Foundry tests.
    #[rstest]
    #[case::sell_weth(
        WETH,
        USDC,
        ONE_TENTH_WETH,
        "166000000",
        "000000000000000000000000000000000000000000000000016345785d8a0000",
        "0000000000000000000000000000000000000000000000000000000009e4f580",
        "test_encode_elfomofi_fallback_sell_weth"
    )]
    #[case::buy_weth(
        USDC,
        WETH,
        300_000_000,
        "170000000000000000",
        "0000000000000000000000000000000000000000000000000000000011e1a300",
        "000000000000000000000000000000000000000000000000025bf6196bd10000",
        "test_encode_elfomofi_fallback_buy_weth"
    )]
    fn test_encode_elfomofi_with_uniswap_v3_fallback(
        #[case] token_in: &str,
        #[case] token_out: &str,
        #[case] estimated_in: u64,
        #[case] min_amount_out: &str,
        #[case] reference_in_word: &str,
        #[case] floor_word: &str,
        #[case] calldata_name: &str,
    ) {
        let user_data = format!(
            r#"{{"fallback_protocol":"uniswap_v3","pool":"0x{USDC_WETH_USV3}","min_amount_out":"{min_amount_out}"}}"#
        );
        let hex_swap = encode_on(
            Chain::Base,
            &swap(
                ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM,
                token_in,
                token_out,
                estimated_in,
                Some(&user_data),
            ),
        )
        .unwrap();

        assert_eq!(
            hex_swap,
            format!(
                "{token_in}{token_out}{reference_in_word}{floor_word}{reference_in_word}01\
                 {USDC_WETH_USV3}"
            )
        );
        // `ElfomofiFallbackRouterTest` runs this swap data against ElFomoFi on a Base fork.
        write_calldata_to_file(calldata_name, &hex_swap);
    }

    /// `max_amount_in` sets the third word and is not passed to the fallback.
    #[test]
    fn test_encode_elfomofi_fallback_max_amount_in() {
        let hex_swap = encode_fallback_swap(&format!(
            r#"{{"fallback_protocol":"uniswap_v3","pool":"0x{USDC_WETH_USV3}","min_amount_out":"166000000","max_amount_in":"200000000000000000"}}"#
        ))
        .unwrap();

        assert_eq!(
            &hex_swap[208..272],
            "00000000000000000000000000000000000000000000000002c68af0bb140000"
        );
        assert_eq!(&hex_swap[272..], format!("01{USDC_WETH_USV3}"));
    }

    #[test]
    fn test_rejects_missing_user_data() {
        let swap = swap(ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM, WETH, USDC, ONE_TENTH_WETH, None);

        assert!(reason(encode_on(Chain::Base, &swap)).contains("fallback_protocol"));
    }

    #[rstest]
    #[case::no_fallback(r#"{"min_amount_out":"166000000"}"#, "fallback_protocol")]
    #[case::misspelt_book_key(
        r#"{"fallback_protocol":"uniswap_v3","pool":"0xd0b53d9277642d899df5c87a3966a349a798f224","min_amount_out":"166000000","max_amout_in":"1"}"#,
        "max_amout_in"
    )]
    #[case::both_floor_rules(
        r#"{"fallback_protocol":"uniswap_v3","pool":"0xd0b53d9277642d899df5c87a3966a349a798f224","min_amount_out":"166000000","slippage_bps":30}"#,
        "both"
    )]
    #[case::not_an_object(r#"["uniswap_v3"]"#, "JSON object")]
    #[case::fluid_on_base(
        r#"{"fallback_protocol":"fluid_v1","dex":"0xd0b53d9277642d899df5c87a3966a349a798f224","zero2one":true,"min_amount_out":"166000000"}"#,
        "base"
    )]
    fn test_rejects_user_data(#[case] user_data: &str, #[case] expected: &str) {
        let message = reason(encode_fallback_swap(user_data));

        assert!(message.contains(expected), "{message}");
    }

    /// A component the feed built for Tycho's router selects `ElfomofiSwapEncoder`, not this one.
    #[test]
    fn test_rejects_component_of_the_plain_venue() {
        let swap = swap(
            ELFOMOFI_PROTOCOL_SYSTEM,
            WETH,
            USDC,
            ONE_TENTH_WETH,
            Some(&format!(
                r#"{{"fallback_protocol":"uniswap_v3","pool":"0x{USDC_WETH_USV3}","min_amount_out":"166000000"}}"#
            )),
        );

        assert!(reason(encode_on(Chain::Base, &swap)).contains("belongs to pamm:elfomofi"));
    }

    #[test]
    fn test_refuses_other_chains() {
        assert!(ElfomofiFallbackSwapEncoder::new(Bytes::zero(20), Chain::Ethereum, None).is_err());
        for chain in ELFOMOFI_CHAINS {
            assert!(ElfomofiFallbackSwapEncoder::new(Bytes::zero(20), chain, None).is_ok());
        }
    }
}
