use std::{collections::HashMap, str::FromStr};

use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, simulation::errors::TransitionError, Bytes};

use crate::{
    evm::{
        engine_db::{create_engine, SHARED_TYCHO_DB},
        protocol::fluid::{
            v1::FluidV1,
            vm::{self, decode_paused, PAUSED_ATTRIBUTE},
        },
    },
    protocol::{
        errors::InvalidSnapshotError,
        models::{DecoderContext, TryFromWithBlock},
    },
};

impl TryFromWithBlock<ComponentWithState, BlockHeader> for FluidV1 {
    type Error = InvalidSnapshotError;

    /// Takes the state the indexer emitted (`pool_reserves_adjusted` and `liquidity_storage`) when
    /// the snapshot carries it, as on Arbitrum; otherwise reads the pool in the local VM.
    ///
    /// On Arbitrum the VM holds no Fluid account, so a snapshot without the emitted state fails
    /// to decode. Clients subscribe only once the indexer reaches the chain head, past the
    /// package's `resolver_calls[start_block]`, so every pool has been read by then, except one
    /// whose resolver call has reverted since its initialization.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        _block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        all_tokens: &HashMap<Bytes, Token>,
        decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let pool_address = Bytes::from_str(snapshot.component.id.as_str()).map_err(|e| {
            InvalidSnapshotError::ValueError(format!(
                "Expected component id to be pool contract address: {e}"
            ))
        })?;
        let token0_address = snapshot
            .component
            .tokens
            .first()
            .ok_or_else(|| {
                InvalidSnapshotError::ValueError("Missing token0 in component".to_string())
            })?;
        let token0 = all_tokens
            .get(token0_address)
            .ok_or_else(|| {
                InvalidSnapshotError::ValueError(format!(
                    "Missing token0 in state: {token0_address}"
                ))
            })?;
        let token1_address = snapshot
            .component
            .tokens
            .get(1)
            .ok_or_else(|| {
                InvalidSnapshotError::ValueError("Missing token1 in component".to_string())
            })?;
        let token1 = all_tokens
            .get(token1_address)
            .ok_or_else(|| {
                InvalidSnapshotError::ValueError(format!(
                    "Missing token1 in state: {token1_address}"
                ))
            })?;
        let resolver_address = snapshot
            .component
            .static_attributes
            .get("reserves_resolver_address")
            .ok_or_else(|| {
                InvalidSnapshotError::ValueError(
                    "Missing reserves resolver address in component".to_string(),
                )
            })?;
        let paused = snapshot
            .state
            .attributes
            .get(PAUSED_ATTRIBUTE)
            .is_some_and(decode_paused);
        let indexed =
            FluidV1::from_indexed_state(&pool_address, token0, token1, &snapshot.state.attributes)
                .map_err(|e| {
                    if let TransitionError::MissingAttribute(name) = e {
                        InvalidSnapshotError::MissingAttribute(name)
                    } else {
                        InvalidSnapshotError::ValueError(format!(
                            "Fluid pool {pool_address} state emitted by the indexer: {e:?}"
                        ))
                    }
                })?;
        if let Some(state) = indexed {
            return Ok(state.with_paused(paused));
        }
        let engine = create_engine(
            SHARED_TYCHO_DB.clone(),
            decoder_context
                .vm_traces
                .unwrap_or_default(),
        )
        .expect("Infallible");
        let state = vm::decode_from_vm(&pool_address, token0, token1, resolver_address, &engine)?;

        Ok(state.with_paused(paused))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use tycho_common::models::{
        protocol::{ProtocolComponent, ProtocolComponentState},
        Chain,
    };

    use super::*;

    const POOL: &str = "0x0b1a513ee24972daef112bc777a5610d4325c9e7";

    fn tokens() -> HashMap<Bytes, Token> {
        ["0x5979d7b546e38e414f7e9822514be443a4800529", "0x0000000000000000000000000000000000000000"]
            .into_iter()
            .map(|address| {
                let address = Bytes::from_str(address).expect("address");
                let token =
                    Token::new(&address, "T", 18, 0, &[Some(100_000)], Chain::Arbitrum, 100);
                (address, token)
            })
            .collect()
    }

    fn snapshot(attributes: HashMap<String, Bytes>) -> ComponentWithState {
        ComponentWithState {
            state: ProtocolComponentState {
                component_id: POOL.to_string(),
                attributes,
                balances: HashMap::new(),
            },
            component: ProtocolComponent {
                id: POOL.to_string(),
                tokens: tokens()
                    .into_keys()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                static_attributes: HashMap::from([(
                    "reserves_resolver_address".to_string(),
                    Bytes::from_str("0x05bd8269a20c472b148246de20e6852091bf16ff").expect("address"),
                )]),
                ..Default::default()
            },
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    async fn decode(snapshot: ComponentWithState) -> Result<FluidV1, InvalidSnapshotError> {
        FluidV1::try_from_with_header(
            snapshot,
            BlockHeader::default(),
            &HashMap::new(),
            &tokens(),
            &DecoderContext::new(),
        )
        .await
    }

    fn emitted_state(sync_time: u64) -> HashMap<String, Bytes> {
        let mut attributes = HashMap::from(vm::pending_state_attributes(
            alloy::sol_types::SolValue::abi_encode(&vm::sample_pool_with_reserves()),
            sync_time,
        ));
        let tokens: Vec<Token> = tokens().into_values().collect();
        attributes.insert(
            vm::LIQUIDITY_STORAGE_ATTRIBUTE.to_string(),
            vm::sample_liquidity_storage(
                &Bytes::from_str(POOL).expect("address"),
                FluidV1::sorted_liquidity_token_keys(&tokens[0], &tokens[1]),
                |_, slot| alloy::primitives::U256::from(slot.as_limbs()[0]),
            ),
        );
        attributes
    }

    #[tokio::test]
    async fn emitted_state_decodes_without_the_vm() {
        let mut attributes = emitted_state(1_766_000_000);
        attributes.insert(PAUSED_ATTRIBUTE.to_string(), Bytes::from(vec![1u8]));

        // The shared engine holds no Fluid storage: a VM read would fail.
        let pool = decode(snapshot(attributes))
            .await
            .expect("decodes from the attributes");

        let expected = FluidV1::from_indexed_state(
            &Bytes::from_str(POOL).expect("address"),
            &tokens()
                [&Bytes::from_str("0x5979d7b546e38e414f7e9822514be443a4800529").expect("address")],
            &tokens()[&Bytes::zero(20)],
            &emitted_state(1_766_000_000),
        )
        .expect("decodes")
        .expect("has reserves")
        .with_paused(true);
        assert_eq!(pool, expected);
    }

    #[tokio::test]
    async fn emitted_state_without_liquidity_storage_is_missing_an_attribute() {
        let mut attributes = emitted_state(1_766_000_000);
        attributes.remove(vm::LIQUIDITY_STORAGE_ATTRIBUTE);

        let error = decode(snapshot(attributes))
            .await
            .expect_err("reserves without their storage");

        assert!(
            matches!(&error, InvalidSnapshotError::MissingAttribute(name)
                if name == vm::LIQUIDITY_STORAGE_ATTRIBUTE),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn malformed_emitted_state_is_refused() {
        let mut attributes = emitted_state(1_766_000_000);
        attributes.insert(vm::BLOCK_TIMESTAMP_ATTRIBUTE.to_string(), Bytes::from(vec![1u8]));

        let error = decode(snapshot(attributes))
            .await
            .expect_err("a one-byte timestamp");

        assert!(
            error
                .to_string()
                .contains("state emitted by the indexer"),
            "{error}"
        );
    }
}
