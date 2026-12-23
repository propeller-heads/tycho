use std::{any::Any, collections::HashMap};

use chrono::NaiveDateTime;
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::{token::Token, Chain},
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{Balances, GetAmountOutResult, ProtocolSim},
    },
    Bytes,
};

use crate::protocol::models::ProtocolComponent;

pub const NATIVE_WRAPPER_ID: &str = "native_wrapper";
const NATIVE_WRAPPER_PROTOCOL_SYSTEM: &str = "native_wrapper";
const NATIVE_WRAPPER_PROTOCOL_TYPE: &str = "NativeWrapper";
/// Gas that the router pays for one call to a chain's wrapped token.
struct WrapperGas {
    wrap: u64,
    unwrap: u64,
}

/// Returns the gas that the router pays to wrap and to unwrap on `chain`.
///
/// Measured on traces of swaps through each chain's Tycho router in December 2026, with 10 to 26
/// swaps per chain and direction. `call` is the gas that the trace reports for the call to the
/// wrapped token:
///
/// - wrap = `call` + 100 to reach the contract, which the router touched earlier + 9,000 to send
///   the native token - 2,300 that the EVM gives to a call that sends it.
/// - unwrap = `call` + 100 to reach the contract.
///
/// Each value applies while the router holds some of the wrapped token, as it does on every
/// measured chain. A wrap into an empty balance costs about 17,100 more. A wrap costs 2,800 less
/// if the same transaction already changed the router's balance.
///
/// Arbitrum, Robinhood and Elysium cost more because their wrapped token is a proxy. Re-measure
/// when a router or a wrapped token contract changes.
fn get_wrapper_gas(chain: Chain) -> WrapperGas {
    match chain {
        Chain::Ethereum | Chain::Bsc => WrapperGas { wrap: 11_674, unwrap: 9_590 },
        Chain::Base => WrapperGas { wrap: 11_502, unwrap: 9_514 },
        Chain::Unichain => WrapperGas { wrap: 11_568, unwrap: 9_609 },
        Chain::Polygon => WrapperGas { wrap: 10_837, unwrap: 9_625 },
        Chain::Arbitrum => WrapperGas { wrap: 18_111, unwrap: 16_075 },
        Chain::Robinhood | Chain::Elysium => WrapperGas { wrap: 17_783, unwrap: 15_771 },
        // Not measured. Plasma's router has no swap through the wrapper in its last 1.5 million
        // blocks. The other chains have no wrapper or no router in this repo.
        Chain::Plasma | Chain::ZkSync | Chain::Starknet | Chain::Arc | Chain::Custom(_) | _ => {
            WrapperGas { wrap: 11_674, unwrap: 9_590 }
        }
    }
}

/// Stateless 1:1 bridge between a chain's native token and its wrapped
/// counterpart (e.g. ETH ↔ WETH).
///
/// This component is auto-injected by `ProtocolStreamBuilder` so every
/// consumer automatically sees the bridge without manual wiring.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeWrapperState {
    native_token: Token,
    wrapped_token: Token,
}

impl NativeWrapperState {
    pub fn new(chain: Chain) -> Option<Self> {
        let native_asset = chain.native_asset();
        Some(Self {
            native_token: native_asset.native_token().clone(),
            wrapped_token: native_asset.wrapper()?.clone(),
        })
    }

    /// Builds the `ProtocolComponent` metadata for stream injection.
    pub fn component(&self) -> ProtocolComponent {
        ProtocolComponent::new(
            Bytes::from(NATIVE_WRAPPER_ID.as_bytes()),
            NATIVE_WRAPPER_PROTOCOL_SYSTEM.to_string(),
            NATIVE_WRAPPER_PROTOCOL_TYPE.to_string(),
            self.native_token.chain,
            vec![self.native_token.clone(), self.wrapped_token.clone()],
            vec![],
            HashMap::new(),
            Bytes::default(),
            NaiveDateTime::default(),
        )
    }

    fn validate_tokens(&self, token_in: &Bytes, token_out: &Bytes) -> Result<(), SimulationError> {
        let valid_pair = (*token_in == self.native_token.address &&
            *token_out == self.wrapped_token.address) ||
            (*token_in == self.wrapped_token.address && *token_out == self.native_token.address);
        if !valid_pair {
            return Err(SimulationError::InvalidInput(
                format!(
                    "NativeWrapper only supports {} ↔ {}, got {} → {}",
                    self.native_token.address, self.wrapped_token.address, token_in, token_out,
                ),
                None,
            ));
        }
        Ok(())
    }
}

#[typetag::serde]
impl ProtocolSim for NativeWrapperState {
    fn fee(&self) -> f64 {
        0.0
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        self.validate_tokens(&base.address, &quote.address)?;
        Ok(1.0)
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        self.validate_tokens(&token_in.address, &token_out.address)?;
        let is_wrapping = token_in.address == self.native_token.address;
        let wrapper_gas = get_wrapper_gas(self.native_token.chain);
        let gas = if is_wrapping { wrapper_gas.wrap } else { wrapper_gas.unwrap };
        Ok(GetAmountOutResult::new(amount_in, BigUint::from(gas), self.clone_box()))
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        self.validate_tokens(&sell_token, &buy_token)?;
        Ok((BigUint::from(u128::MAX), BigUint::from(u128::MAX)))
    }

    fn delta_transition(
        &mut self,
        _delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        Ok(())
    }

    fn clone_box(&self) -> Box<dyn ProtocolSim> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn eq(&self, other: &dyn ProtocolSim) -> bool {
        other
            .as_any()
            .downcast_ref::<NativeWrapperState>()
            .is_some_and(|o| {
                self.native_token == o.native_token && self.wrapped_token == o.wrapped_token
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eth_state() -> NativeWrapperState {
        NativeWrapperState::new(Chain::Ethereum).expect("Ethereum should have a wrapper")
    }

    fn native_token() -> Token {
        Chain::Ethereum.native_token()
    }

    fn wrapped_token() -> Token {
        Chain::Ethereum
            .wrapped_native_token()
            .expect("Ethereum should have a wrapper")
    }

    #[test]
    fn test_new_rejects_chains_without_wrapper_contracts() {
        assert!(NativeWrapperState::new(Chain::Arc).is_none());
        assert!(NativeWrapperState::new(Chain::Starknet).is_none());
    }

    #[test]
    fn test_fee_is_zero() {
        assert_eq!(eth_state().fee(), 0.0);
    }

    #[test]
    fn test_spot_price_is_one() {
        let state = eth_state();
        let price = state
            .spot_price(&native_token(), &wrapped_token())
            .expect("valid pair");
        assert_eq!(price, 1.0);

        let price = state
            .spot_price(&wrapped_token(), &native_token())
            .expect("valid pair");
        assert_eq!(price, 1.0);
    }

    #[test]
    fn test_get_amount_out_wrapping() {
        let state = eth_state();
        let amount = BigUint::from(1_000_000u64);
        let result = state
            .get_amount_out(amount.clone(), &native_token(), &wrapped_token())
            .expect("valid pair");
        assert_eq!(result.amount, amount);
        assert_eq!(result.gas, BigUint::from(11_674u64));
    }

    #[test]
    fn test_get_amount_out_unwrapping() {
        let state = eth_state();
        let amount = BigUint::from(1_000_000u64);
        let result = state
            .get_amount_out(amount.clone(), &wrapped_token(), &native_token())
            .expect("valid pair");
        assert_eq!(result.amount, amount);
        assert_eq!(result.gas, BigUint::from(9_590u64));
    }

    #[test]
    fn test_get_amount_out_gas_on_proxy_wrapper_chain() {
        let state =
            NativeWrapperState::new(Chain::Arbitrum).expect("Arbitrum should have a wrapper");
        let native = Chain::Arbitrum.native_token();
        let wrapped = Chain::Arbitrum
            .wrapped_native_token()
            .expect("Arbitrum should have a wrapper");
        let amount = BigUint::from(1_000_000u64);

        let wrap = state
            .get_amount_out(amount.clone(), &native, &wrapped)
            .expect("valid pair");
        let unwrap = state
            .get_amount_out(amount, &wrapped, &native)
            .expect("valid pair");

        assert_eq!(wrap.gas, BigUint::from(18_111u64));
        assert_eq!(unwrap.gas, BigUint::from(16_075u64));
    }

    #[test]
    fn test_get_amount_out_invalid_pair() {
        let state = eth_state();
        let bogus = Token { address: Bytes::from("0xdead"), ..native_token() };
        let result = state.get_amount_out(BigUint::from(1u64), &bogus, &wrapped_token());
        assert!(result.is_err());
    }

    #[test]
    fn test_get_limits() {
        let state = eth_state();
        let (sell_limit, buy_limit) = state
            .get_limits(native_token().address, wrapped_token().address)
            .expect("valid pair");
        assert_eq!(sell_limit, BigUint::from(u128::MAX));
        assert_eq!(buy_limit, BigUint::from(u128::MAX));
    }

    #[test]
    fn test_spot_price_invalid_pair() {
        let state = eth_state();
        let bogus = Token { address: Bytes::from("0xdead"), ..native_token() };
        let result = state.spot_price(&bogus, &wrapped_token());
        assert!(result.is_err());
    }

    #[test]
    fn test_component_metadata() {
        let component = eth_state().component();
        assert_eq!(component.id, Bytes::from(NATIVE_WRAPPER_ID.as_bytes()));
        assert_eq!(component.protocol_system, "native_wrapper");
        assert_eq!(component.protocol_type_name, "NativeWrapper");
    }
}
