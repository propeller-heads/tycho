use std::{
    any::Any,
    collections::{hash_map::Entry, HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::Arc,
};

use alloy::primitives::{Address, U256};
use thiserror::Error;
use tokio::sync::{watch, RwLock, RwLockReadGuard};
use tracing::{debug, error, info, warn};
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader, FeedMessage, HeaderLike};
use tycho_common::{
    dto::{ChangeType, ProtocolStateDelta},
    models::{blockchain::BlockAggregatedChanges, token::Token, Chain},
    simulation::protocol_sim::{Balances, BlockContext, ProtocolSim},
    Bytes,
};
#[cfg(test)]
use {
    mockall::mock,
    num_bigint::BigUint,
    tycho_common::simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::GetAmountOutResult,
    },
};

use crate::{
    evm::{
        engine_db::{update_engine, SHARED_TYCHO_DB},
        execution_block::ExecutionBlockProjector,
        override_stream::{OverrideSnapshot, StateOverrideProvider},
        protocol::{
            utils::bytes_to_address,
            vm::{constants::ERC20_PROXY_BYTECODE, erc20_token::IMPLEMENTATION_SLOT},
        },
        simulation::{BlockEnvOverrides, PendingOverrides},
        tycho_models::{AccountUpdate, ResponseAccount},
    },
    protocol::{
        errors::InvalidSnapshotError,
        models::{DecoderContext, ProtocolComponent, TryFromWithBlock, Update},
    },
};

#[derive(Error, Debug)]
pub enum StreamDecodeError {
    #[error("{0}")]
    Fatal(String),
}

struct DecoderState {
    tokens: HashMap<Bytes, Token>,
    states: HashMap<String, Box<dyn ProtocolSim>>,
    components: HashMap<String, ProtocolComponent>,
    // maps contract address to the pools they affect
    contracts_map: HashMap<Bytes, HashSet<String>>,
    // Maps original token address to their new proxy token address
    proxy_token_addresses: HashMap<Address, Address>,
    // Set of failed components, these are components that failed to decode and will not be emitted
    // again TODO: handle more gracefully inside tycho-client. We could fetch the snapshot and
    // try to decode it again.
    failed_components: HashSet<String>,
    // Projects the block quotes decoded from a header are expected to execute in.
    projector: ExecutionBlockProjector,
    // The block `decode` last priced block-sensitive states for.
    execution_block: Option<BlockContext>,
}

impl DecoderState {
    fn new(chain: Chain) -> Self {
        Self {
            tokens: HashMap::new(),
            states: HashMap::new(),
            components: HashMap::new(),
            contracts_map: HashMap::new(),
            proxy_token_addresses: HashMap::new(),
            failed_components: HashSet::new(),
            projector: ExecutionBlockProjector::new(chain),
            execution_block: None,
        }
    }
}

type DecodeFut =
    Pin<Box<dyn Future<Output = Result<Box<dyn ProtocolSim>, InvalidSnapshotError>> + Send + Sync>>;
type AccountBalances = HashMap<Bytes, HashMap<Bytes, Bytes>>;
type RegistryFn<H> = dyn Fn(
        ComponentWithState,
        H,
        AccountBalances,
        Arc<RwLock<DecoderState>>,
        Option<watch::Receiver<OverrideSnapshot>>,
    ) -> DecodeFut
    + Send
    + Sync;
type FilterFn = fn(&ComponentWithState) -> bool;

/// A decoder to process raw messages.
///
/// This struct decodes incoming messages of type `FeedMessage` and converts it into the
/// `BlockUpdate` struct.
///
/// # Important:
/// - Supports registering exchanges and their associated filters for specific protocol components.
/// - Allows the addition of client-side filters for custom conditions.
///
/// **Note:** Tokens provided via [`set_tokens`](Self::set_tokens) are used to decode startup
/// snapshots and initialize protocol states. This is not an ongoing filter — components arriving
/// after startup include their own token metadata.
pub struct TychoStreamDecoder<H>
where
    H: HeaderLike,
{
    state: Arc<RwLock<DecoderState>>,
    skip_state_decode_failures: bool,
    min_token_quality: u32,
    registry: HashMap<String, Box<RegistryFn<H>>>,
    inclusion_filters: HashMap<String, Vec<FilterFn>>,
    /// Protocols whose components drop an unknown token and keep the rest.
    protocols_skip_unknown_tokens: HashSet<String>,
    /// Live override providers keyed by `protocol_system`. A pool of that protocol subscribes to
    /// its provider at creation time and reads fresh overrides on every simulation.
    override_providers: HashMap<String, Arc<dyn StateOverrideProvider>>,
    /// Protocol systems to publish an exchange's components under, keyed by exchange. Decoding
    /// is unaffected: states still decode with the exchange's registered decoder.
    component_labels: HashMap<String, String>,
    /// Chain every component this decoder handles lives on. Stamped into each registered
    /// [`DecoderContext`] so chain-specific decoders cannot be pointed at the wrong chain.
    chain: Chain,
}

/// Curve migrated from the generic VM adapter (`EVMPoolState`) to the native [`CurveState`]
/// decoder. Returns true when `vm:curve` is registered with any other type — i.e. the deprecated
/// VM-adapter path, still supported for a few releases before removal.
fn is_deprecated_curve_registration<T: 'static>(exchange: &str) -> bool {
    exchange == "vm:curve" &&
        std::any::type_name::<T>() !=
            std::any::type_name::<crate::evm::protocol::curve::CurveState>()
}

impl<H> TychoStreamDecoder<H>
where
    H: HeaderLike + Clone + Sync + Send + 'static + std::fmt::Debug,
{
    /// Creates a decoder for `chain`.
    ///
    /// # Panics
    ///
    /// Panics if `chain` is a custom chain with no registered config.
    pub fn new(chain: Chain) -> Self {
        Self {
            state: Arc::new(RwLock::new(DecoderState::new(chain))),
            skip_state_decode_failures: false,
            min_token_quality: 100,
            registry: HashMap::new(),
            inclusion_filters: HashMap::new(),
            protocols_skip_unknown_tokens: HashSet::new(),
            override_providers: HashMap::new(),
            component_labels: HashMap::new(),
            chain,
        }
    }

    /// Advances every state to `execution_block` via [`ProtocolSim::apply_block`].
    ///
    /// States already being emitted are advanced in place. Stored states absent from this
    /// message are advanced in place under the write guard and cloned into `updated_states`
    /// only when their quoting behavior changed — so an idle block-sensitive pool costs one
    /// `apply_block` call per message (which may itself run the VM, as `erc4626`'s re-read of
    /// the vault does) and no clone, and consumers are only told about pools whose quotes
    /// actually moved. Stored states of failed or removed components are left untouched,
    /// so a component the consumer was told is gone is never re-emitted.
    fn refresh_execution_block<C>(
        updated_states: &mut HashMap<String, Box<dyn ProtocolSim>>,
        stored_states: &mut HashMap<String, Box<dyn ProtocolSim>>,
        failed_components: &HashSet<String>,
        removed_components: &HashMap<String, C>,
        execution_block: &BlockContext,
    ) {
        for state in updated_states.values_mut() {
            state.apply_block(execution_block);
        }
        for (id, state) in stored_states.iter_mut() {
            if failed_components.contains(id) ||
                removed_components.contains_key(id) ||
                updated_states.contains_key(id)
            {
                continue;
            }
            if state.apply_block(execution_block) {
                updated_states.insert(id.clone(), state.clone_box());
            }
        }
    }

    /// Registers `provider` as the live override source for `protocol_system`.
    ///
    /// Pools of that protocol subscribe to it at creation time, so overrides apply from the first
    /// simulation onward. A later call for the same `protocol_system` replaces the previous
    /// provider.
    pub fn set_override_provider(
        &mut self,
        protocol_system: String,
        provider: Arc<dyn StateOverrideProvider>,
    ) {
        self.override_providers
            .insert(protocol_system, provider);
    }

    /// Provides token metadata used to decode startup snapshots and initialize protocol states.
    ///
    /// This is not an ongoing stream filter. Components arriving after startup include their
    /// own token metadata for decoding.
    pub async fn set_tokens(&self, tokens: HashMap<Bytes, Token>) {
        let mut guard = self.state.write().await;
        guard.tokens = tokens;
    }

    /// Returns read access to the decoder's token metadata, keyed by token address.
    pub(crate) async fn tokens(&self) -> RwLockReadGuard<'_, HashMap<Bytes, Token>> {
        RwLockReadGuard::map(self.state.read().await, |state| &state.tokens)
    }

    pub fn skip_state_decode_failures(&mut self, skip: bool) {
        self.skip_state_decode_failures = skip;
    }

    /// Sets the minimum token quality for decoding.
    ///
    /// Tokens arriving in stream deltas below this threshold are ignored. Defaults to 100.
    /// Set this to the same value used in [`load_all_tokens()`](crate::utils::load_all_tokens) to
    /// apply consistent filtering.
    pub fn min_token_quality(&mut self, quality: u32) {
        self.min_token_quality = quality;
    }

    /// Registers a decoder for a given exchange with a decoder context.
    ///
    /// This method maps an exchange identifier to a specific protocol simulation type.
    /// The associated type must implement the `TryFromWithBlock` trait to enable decoding
    /// of state updates from `ComponentWithState` objects. This allows the decoder to transform
    /// the component data into the appropriate protocol simulation type based on the current
    /// blockchain state and the provided block header.
    /// For example, to register a decoder for the `uniswap_v2` exchange with an additional decoder
    /// context, you must call this function with
    /// `register_decoder_with_context::<UniswapV2State>("uniswap_v2", context)`.
    /// This ensures that the exchange ID `uniswap_v2` is properly associated with the
    /// `UniswapV2State` decoder for use in the protocol stream.
    ///
    /// The decoder's own chain is stamped into `context`, overriding any chain the caller set.
    pub fn register_decoder_with_context<T>(&mut self, exchange: &str, mut context: DecoderContext)
    where
        T: ProtocolSim
            + TryFromWithBlock<ComponentWithState, H, Error = InvalidSnapshotError>
            + Send
            + 'static,
    {
        if let Some(requested) = context
            .chain
            .filter(|requested| *requested != self.chain)
        {
            warn!(
                exchange,
                requested_chain = %requested,
                decoder_chain = %self.chain,
                "DecoderContext declares a different chain than the decoder; using the decoder's \
                 chain"
            );
        }
        context.chain = Some(self.chain);

        if is_deprecated_curve_registration::<T>(exchange) {
            warn!(
                registered_type = std::any::type_name::<T>(),
                "Registering \"vm:curve\" with the generic VM adapter is deprecated; register the \
                 native `CurveState` decoder instead (`exchange::<CurveState>(\"vm:curve\", ...)`). \
                 The VM-adapter path still works but will be removed in a future release."
            );
        }
        let decoder = Box::new(
            move |component: ComponentWithState,
                  header: H,
                  account_balances: AccountBalances,
                  state: Arc<RwLock<DecoderState>>,
                  live_override: Option<watch::Receiver<OverrideSnapshot>>| {
                let mut context = context.clone();
                context.live_override = live_override;
                Box::pin(async move {
                    let guard = state.read().await;
                    T::try_from_with_header(
                        component,
                        header,
                        &account_balances,
                        &guard.tokens,
                        &context,
                    )
                    .await
                    .map(|c| Box::new(c) as Box<dyn ProtocolSim>)
                }) as DecodeFut
            },
        );
        self.registry
            .insert(exchange.to_string(), decoder);
    }

    /// Publishes `exchange`'s components under `protocol_system` instead of the indexer's name.
    ///
    /// Used to route a native protocol through another execution path, e.g. `fallback:biconomy`
    /// for a natively indexed `IPropAMM` venue: the components keep their id, attributes and
    /// decoder, and only `protocol_system` changes, so the encoder registry picks the other path.
    pub fn label_components(&mut self, exchange: &str, protocol_system: String) {
        self.component_labels
            .insert(exchange.to_string(), protocol_system);
    }

    fn labelled(&self, exchange: &str, mut component: ProtocolComponent) -> ProtocolComponent {
        if let Some(label) = self.component_labels.get(exchange) {
            component.protocol_system = label.clone();
        }
        component
    }

    /// Registers a decoder for a given exchange.
    ///
    /// This method maps an exchange identifier to a specific protocol simulation type.
    /// The associated type must implement the `TryFromWithBlock` trait to enable decoding
    /// of state updates from `ComponentWithState` objects. This allows the decoder to transform
    /// the component data into the appropriate protocol simulation type based on the current
    /// blockchain state and the provided block header.
    /// For example, to register a decoder for the `uniswap_v2` exchange, you must call
    /// this function with `register_decoder::<UniswapV2State>("uniswap_v2", vm_attributes)`.
    /// This ensures that the exchange ID `uniswap_v2` is properly associated with the
    /// `UniswapV2State` decoder for use in the protocol stream.
    pub fn register_decoder<T>(&mut self, exchange: &str)
    where
        T: ProtocolSim
            + TryFromWithBlock<ComponentWithState, H, Error = InvalidSnapshotError>
            + Send
            + 'static,
    {
        let context = DecoderContext::new();
        self.register_decoder_with_context::<T>(exchange, context);
    }

    /// Registers a decoder for `exchange` that drops a token it does not know, or whose address it
    /// cannot decode, and keeps the component. Other registrations fail the component. Use it for
    /// a component with a fixed id, such as an all-pairs RFQ component: a failed one stays failed.
    pub fn register_decoder_dropping_unknown_tokens<T>(&mut self, exchange: &str)
    where
        T: ProtocolSim
            + TryFromWithBlock<ComponentWithState, H, Error = InvalidSnapshotError>
            + Send
            + 'static,
    {
        self.register_decoder::<T>(exchange);
        self.protocols_skip_unknown_tokens
            .insert(exchange.to_string());
    }

    /// Registers a client-side filter function for a given exchange.
    ///
    /// Associates a filter function with an exchange ID, enabling custom filtering of protocol
    /// components. The filter function is applied client-side to refine the data received from the
    /// stream. It can be used to exclude certain components based on attributes or conditions that
    /// are not supported by the server-side filtering logic. This is particularly useful for
    /// implementing custom behaviors, such as:
    /// - Filtering out pools with specific attributes (e.g., unsupported features).
    /// - Blacklisting pools based on custom criteria.
    /// - Excluding pools that do not meet certain requirements (e.g., token pairs or liquidity
    ///   constraints).
    ///
    /// For example, you might use a filter to exclude pools that are not fully supported in the
    /// protocol, or to ignore pools with certain attributes that are irrelevant to your
    /// application.
    ///
    /// Filters accumulate: registering a second predicate for the same exchange keeps the first,
    /// and a component is admitted only when every registered predicate accepts it.
    pub fn register_filter(&mut self, exchange: &str, predicate: FilterFn) {
        self.inclusion_filters
            .entry(exchange.to_string())
            .or_default()
            .push(predicate);
    }

    /// Whether every filter registered for `exchange` accepts `snapshot`. An exchange with no
    /// registered filter admits every component.
    fn admits(&self, exchange: &str, snapshot: &ComponentWithState) -> bool {
        let Some(predicates) = self.inclusion_filters.get(exchange) else { return true };
        predicates
            .iter()
            .all(|predicate| predicate(snapshot))
    }

    /// Decodes a `FeedMessage` into a `BlockUpdate` containing the updated states of protocol
    /// components
    ///
    /// The round advances the chain to the header of a synchronizer `msg.sync_states` lists as
    /// Ready ([`FeedMessage::new_tip`]), and the update's [`Update::execution_block`] is the
    /// block after a sealed header, or the open block of a partial one.
    ///
    /// A message without a Ready synchronizer is a round that advanced nothing. Its update
    /// carries the lagging extractors' changes, each from its own block, and names the header
    /// [`FeedMessage::leading_header`] ranks first. It prices them for the previous execution
    /// block, and before the first round with a Ready synchronizer for none. A message built
    /// outside a stream lists its extractor as Ready at the message's header.
    ///
    /// Fails with [`StreamDecodeError::Fatal`] when `msg.sync_states` is empty, which
    /// tycho-client's `BlockSynchronizer` never sends: it starts only with at least one
    /// synchronizer and lists every one in each round, ended ones included. Fails too when the
    /// round advanced nothing and no message's header carries a block, so the update has no block
    /// to name.
    ///
    /// A snapshot decodes only through the decoder registered for its protocol system. A snapshot
    /// of a protocol with none registered fails with [`StreamDecodeError::Fatal`], or is dropped
    /// with a warning under `skip_state_decode_failures`.
    pub async fn decode(&self, msg: &FeedMessage<H>) -> Result<Update, StreamDecodeError> {
        if msg.sync_states.is_empty() {
            return Err(StreamDecodeError::Fatal(
                "the message lists no synchronizer state: list each extractor as Ready at its \
                 message's header"
                    .into(),
            ));
        }
        // stores all states updated in this tick/msg
        let mut updated_states = HashMap::new();
        let mut new_pairs = HashMap::new();
        let mut removed_pairs = HashMap::new();
        let mut contracts_map = HashMap::new();
        let mut msg_failed_components = HashSet::new();
        // Pools whose snapshot in this message gave no state
        let mut pools_without_new_state = Vec::new();

        // The block the client advanced the chain to. A round that advanced none carries only
        // the messages of extractors behind the others: it takes the header the same rule picks
        // among them, and does not move the execution block.
        let new_tip = msg.new_tip();
        let header = new_tip
            .or_else(|| msg.leading_header())
            .ok_or_else(|| {
                StreamDecodeError::Fatal(
                    "the round advanced nothing and no message's header carries a block".into(),
                )
            })?;
        let block_number = header
            .clone()
            .block_number_or_timestamp();
        let current_block = header.clone().block();
        let is_partial = current_block
            .as_ref()
            .map(|h| h.partial_block_index.is_some())
            .unwrap_or(false);

        for (protocol, protocol_msg) in msg.state_msgs.iter() {
            let drops_unknown_tokens = self
                .protocols_skip_unknown_tokens
                .contains(protocol.as_str());
            // Add any new tokens
            if let Some(deltas) = protocol_msg.deltas.as_ref() {
                let mut state_guard = self.state.write().await;

                let new_tokens = deltas
                    .new_tokens
                    .iter()
                    .filter(|(addr, t)| {
                        t.quality >= self.min_token_quality &&
                            !state_guard.tokens.contains_key(*addr)
                    })
                    .map(|(addr, t)| (addr.clone(), t.clone()))
                    .collect::<HashMap<Bytes, Token>>();

                if !new_tokens.is_empty() {
                    debug!(n = new_tokens.len(), "NewTokens");
                    state_guard.tokens.extend(new_tokens);
                }
            }

            // Remove untracked components
            {
                let mut state_guard = self.state.write().await;
                let removed_components: Vec<(String, ProtocolComponent)> = protocol_msg
                    .removed_components
                    .iter()
                    .map(|(id, comp)| {
                        if *id != comp.id {
                            error!(
                                "Component id mismatch in removed components {id} != {}",
                                comp.id
                            );
                            return Err(StreamDecodeError::Fatal("Component id mismatch".into()));
                        }

                        let tokens = comp
                            .tokens
                            .iter()
                            .flat_map(|addr| state_guard.tokens.get(addr).cloned())
                            .collect::<Vec<_>>();

                        if tokens.len() == comp.tokens.len() {
                            Ok(Some((
                                id.clone(),
                                self.labelled(
                                    protocol.as_str(),
                                    ProtocolComponent::from_with_tokens(comp.clone(), tokens),
                                ),
                            )))
                        } else {
                            // The removal can name a token the decoder skipped. The pool goes all
                            // the same, as the consumer knows it.
                            Ok(state_guard
                                .components
                                .get(id)
                                .map(|held| (id.clone(), held.clone())))
                        }
                    })
                    .collect::<Result<Vec<Option<(String, ProtocolComponent)>>, StreamDecodeError>>(
                    )?
                    .into_iter()
                    .flatten()
                    .collect();

                // Remove components from state and add to removed_pairs. Another protocol of this
                // message may have staged an update of the pool already.
                for (id, component) in removed_components {
                    state_guard.components.remove(&id);
                    state_guard.states.remove(&id);
                    updated_states.remove(&id);
                    removed_pairs.insert(id, component);
                }

                // UPDATE VM STORAGE
                info!(
                    "Processing {} contracts from snapshots",
                    protocol_msg
                        .snapshots
                        .get_vm_storage()
                        .len()
                );

                let mut proxy_token_accounts: HashMap<Address, AccountUpdate> = HashMap::new();
                let mut storage_by_address: HashMap<Address, ResponseAccount> = HashMap::new();
                for (key, value) in protocol_msg
                    .snapshots
                    .get_vm_storage()
                    .iter()
                {
                    let account: ResponseAccount = value.clone().into();

                    if state_guard.tokens.contains_key(key) {
                        let original_address = account.address;
                        // To work with Tycho's token overwrites system, if we get account
                        // snapshots for a token we must handle them with a proxy/wrapper
                        // contract.
                        // Note: storage for the original contract must be set at the proxy
                        // contract address. This is because the proxy contract uses
                        // delegatecall to the original (implementation) contract.

                        // Handle proxy token accounts
                        let (impl_addr, proxy_state) = match state_guard
                            .proxy_token_addresses
                            .get(&original_address)
                        {
                            Some(impl_addr) => {
                                // Token already has a proxy contract, simply update it.

                                // Note: we apply the snapshot as an update. This is to cover the
                                // case where a contract may be stale as it stopped being tracked
                                // for some reason (e.g. due to a drop in tvl) and is now being
                                // tracked again.
                                let proxy_state = AccountUpdate::new(
                                    original_address,
                                    value.chain,
                                    account.slots.clone(),
                                    Some(account.native_balance),
                                    None,
                                    ChangeType::Update,
                                );
                                (*impl_addr, proxy_state)
                            }
                            None => {
                                // Token does not have a proxy contract yet, create one

                                // Assign original token contract to new address
                                let impl_addr = generate_proxy_token_address(
                                    state_guard.proxy_token_addresses.len(),
                                )?;
                                state_guard
                                    .proxy_token_addresses
                                    .insert(original_address, impl_addr);

                                // Add proxy token contract at original token address
                                let proxy_state = create_proxy_token_account(
                                    original_address,
                                    Some(impl_addr),
                                    &account.slots,
                                    value.chain,
                                    Some(account.native_balance),
                                );

                                (impl_addr, proxy_state)
                            }
                        };

                        proxy_token_accounts.insert(original_address, proxy_state);

                        // Assign original token contract to the implementation address
                        let impl_update = ResponseAccount {
                            address: impl_addr,
                            slots: HashMap::new(),
                            ..account
                        };
                        storage_by_address.insert(impl_addr, impl_update);
                    } else {
                        // Not a token, apply snapshot to the account at its original address
                        storage_by_address.insert(account.address, account);
                    }
                }

                // Split proxy accounts by change type:
                // - Creation: new proxies that must overwrite any existing placeholder
                // - Update: existing proxies whose storage is being refreshed (handled normally)
                let mut proxy_creates: Vec<AccountUpdate> = Vec::new();
                let mut proxy_updates: HashMap<Address, AccountUpdate> = HashMap::new();
                for (addr, update) in proxy_token_accounts {
                    if matches!(update.change, ChangeType::Creation) {
                        proxy_creates.push(update);
                    } else {
                        proxy_updates.insert(addr, update);
                    }
                }

                info!("Updating engine with {} contracts from snapshots", storage_by_address.len());
                update_engine(
                    SHARED_TYCHO_DB.clone(),
                    header.clone().block(),
                    Some(storage_by_address),
                    proxy_updates,
                )
                .map_err(|e| StreamDecodeError::Fatal(e.to_string()))?;

                // Force-overwrite new proxy token accounts so that authoritative vm_storage data
                // always wins over any empty placeholder previously inserted by engine setup
                // (which uses init_account / init-if-not-exists).
                if !proxy_creates.is_empty() {
                    SHARED_TYCHO_DB
                        .force_update_accounts(proxy_creates)
                        .map_err(|e| StreamDecodeError::Fatal(e.to_string()))?;
                }
                info!("Engine updated");
                drop(state_guard);
            }

            // Construct a contract to token balances map: HashMap<ContractAddress,
            // HashMap<TokenAddress, Balance>>
            let account_balances = protocol_msg
                .clone()
                .snapshots
                .get_vm_storage()
                .iter()
                .filter_map(|(addr, acc)| {
                    if acc.token_balances.is_empty() {
                        return None;
                    }
                    let balances = acc
                        .token_balances
                        .iter()
                        .map(|(token_addr, ab)| (token_addr.clone(), ab.balance.clone()))
                        .collect::<HashMap<Bytes, Bytes>>();
                    Some((addr.clone(), balances))
                })
                .collect::<AccountBalances>();

            let mut new_components = HashMap::new();
            let mut count_token_skips = 0;
            {
                let state_guard = self.state.read().await;

                // PROCESS SNAPSHOTS
                'snapshot_loop: for (id, snapshot) in protocol_msg
                    .snapshots
                    .get_states()
                    .clone()
                {
                    // Skip any unsupported pools
                    if !self.admits(protocol.as_str(), &snapshot) {
                        continue;
                    }

                    // Construct component from snapshot
                    let mut component_tokens = Vec::new();
                    let mut new_tokens_accounts = HashMap::new();
                    for token in snapshot.component.tokens.clone() {
                        match state_guard.tokens.get(&token) {
                            Some(token) => {
                                // If the token is not an existing proxy token, we need to add it to
                                // the simulation engine
                                let token_address = match bytes_to_address(&token.address) {
                                    Ok(addr) => addr,
                                    Err(_) if drops_unknown_tokens => {
                                        warn!(
                                            "Token address could not be decoded {}, ignoring the token in component {:x?}",
                                            token.address, id
                                        );
                                        continue;
                                    }
                                    Err(_) => {
                                        count_token_skips += 1;
                                        msg_failed_components.insert(id.clone());
                                        warn!(
                                            "Token address could not be decoded {}, ignoring pool {:x?}",
                                            token.address, id
                                        );
                                        continue 'snapshot_loop;
                                    }
                                };
                                component_tokens.push(token.clone());
                                // Deploy a proxy account without an implementation set
                                if !state_guard
                                    .proxy_token_addresses
                                    .contains_key(&token_address)
                                {
                                    new_tokens_accounts.insert(
                                        token_address,
                                        create_proxy_token_account(
                                            token_address,
                                            None,
                                            &HashMap::new(),
                                            snapshot.component.chain,
                                            None,
                                        ),
                                    );
                                }
                            }
                            None if drops_unknown_tokens => {
                                warn!(
                                    "Token not found {}, ignoring the token in component {:x?}",
                                    token, id
                                );
                            }
                            None => {
                                count_token_skips += 1;
                                msg_failed_components.insert(id.clone());
                                debug!("Token not found {}, ignoring pool {:x?}", token, id);
                                continue 'snapshot_loop;
                            }
                        }
                    }
                    let component = self.labelled(
                        protocol.as_str(),
                        ProtocolComponent::from_with_tokens(
                            snapshot.component.clone(),
                            component_tokens,
                        ),
                    );

                    // Add new tokens to the simulation engine
                    if !new_tokens_accounts.is_empty() {
                        update_engine(
                            SHARED_TYCHO_DB.clone(),
                            header.clone().block(),
                            None,
                            new_tokens_accounts,
                        )
                        .map_err(|e| StreamDecodeError::Fatal(e.to_string()))?;
                    }

                    // collect contracts:ids mapping for states that should update on contract
                    // changes (non-manual updates)
                    if !component
                        .static_attributes
                        .contains_key("manual_updates")
                    {
                        for contract in &component.contract_ids {
                            contracts_map
                                .entry(contract.clone())
                                .or_insert_with(HashSet::new)
                                .insert(id.clone());
                        }
                        // Add DCI contracts so changes to these contracts trigger
                        // an update
                        for (_, tracing) in snapshot.entrypoints.iter() {
                            for contract in tracing.accessed_slots.keys().cloned() {
                                contracts_map
                                    .entry(contract)
                                    .or_insert_with(HashSet::new)
                                    .insert(id.clone());
                            }
                        }
                    }

                    // Collect new pairs (components)
                    new_pairs.insert(id.clone(), component);

                    // Construct state from snapshot
                    if let Some(state_decode_f) = self.registry.get(protocol.as_str()) {
                        let live_override = self
                            .override_providers
                            .get(protocol.as_str())
                            .and_then(|provider| provider.subscribe(protocol.as_str()));
                        match state_decode_f(
                            snapshot,
                            header.clone(),
                            account_balances.clone(),
                            self.state.clone(),
                            live_override,
                        )
                        .await
                        {
                            Ok(state) => {
                                new_components.insert(id.clone(), state);
                            }
                            Err(e) => {
                                if self.skip_state_decode_failures {
                                    warn!(pool = id, error = %e, "StateDecodingFailure");
                                    msg_failed_components.insert(id.clone());
                                    continue 'snapshot_loop;
                                }
                                error!(pool = id, error = %e, "StateDecodingFailure");
                                return Err(StreamDecodeError::Fatal(format!("{e}")));
                            }
                        }
                    } else if self.skip_state_decode_failures {
                        warn!(pool = id, "MissingDecoderRegistration");
                        msg_failed_components.insert(id.clone());
                    } else {
                        error!(pool = id, "MissingDecoderRegistration");
                        return Err(StreamDecodeError::Fatal(format!(
                            "Missing decoder registration for: {id}"
                        )));
                    }
                }
            }

            pools_without_new_state.extend(
                protocol_msg
                    .snapshots
                    .states
                    .keys()
                    .filter(|id| !new_components.contains_key(*id))
                    .cloned(),
            );

            if !protocol_msg.snapshots.states.is_empty() {
                info!("Decoded {} snapshots for protocol {protocol}", new_components.len());
            }
            if count_token_skips > 0 {
                info!("Skipped {count_token_skips} pools due to missing tokens");
            }

            //TODO: should we remove failed components for new_components?
            updated_states.extend(new_components);

            // PROCESS DELTAS
            if let Some(deltas) = protocol_msg.deltas.clone() {
                // Update engine with account changes
                let mut state_guard = self.state.write().await;

                let mut account_update_by_address: HashMap<Address, AccountUpdate> = HashMap::new();
                // New proxy token accounts that must overwrite any existing placeholder.
                let mut new_proxy_accounts: Vec<AccountUpdate> = Vec::new();
                for (key, value) in deltas.account_deltas.iter() {
                    let mut update: AccountUpdate = value.clone().into();

                    // TEMP PATCH (ENG-4993)
                    //
                    // The indexer may emit Creation deltas with no code for EOA addresses.
                    // Treat them as EOAs (empty code) rather than downgrading to Update, which
                    // would skip init_account and cause "uninitialized account" warnings.
                    if update.code.is_none() && matches!(update.change, ChangeType::Creation) {
                        error!(
                            update = ?update,
                            "FaultyCreationDelta"
                        );
                        update.code = Some(vec![]);
                    }

                    if state_guard.tokens.contains_key(key) {
                        let original_address = update.address;
                        // If the account is a token, we need to handle it with a proxy contract.
                        // Storage updates apply to the proxy contract (at original address).
                        // Code updates (if any) apply to the token implementation contract (at
                        // impl_addr).

                        // Handle proxy contract updates
                        let impl_addr = match state_guard
                            .proxy_token_addresses
                            .get(&original_address)
                        {
                            Some(impl_addr) => {
                                // Token already has a proxy contract.

                                // The proxy account already exists, so this is always a plain
                                // storage update regardless of the incoming change type.
                                let proxy_update = AccountUpdate {
                                    code: None,
                                    change: ChangeType::Update,
                                    ..update.clone()
                                };
                                account_update_by_address.insert(original_address, proxy_update);

                                *impl_addr
                            }
                            None => {
                                // Token does not have a proxy contract yet, create one

                                // Assign original token (implementation) contract to new proxy
                                // address
                                let impl_addr = generate_proxy_token_address(
                                    state_guard.proxy_token_addresses.len(),
                                )?;
                                state_guard
                                    .proxy_token_addresses
                                    .insert(original_address, impl_addr);

                                // Create proxy token account with original account's storage (at
                                // original address). Track it separately so it can be
                                // force-overwritten and win over any placeholder that an engine
                                // setup routine may have written earlier.
                                let proxy_state = create_proxy_token_account(
                                    original_address,
                                    Some(impl_addr),
                                    &update.slots,
                                    update.chain,
                                    update.balance,
                                );
                                new_proxy_accounts.push(proxy_state);

                                impl_addr
                            }
                        };

                        // Apply code update to token implementation contract
                        if update.code.is_some() {
                            let impl_update = AccountUpdate {
                                address: impl_addr,
                                slots: HashMap::new(),
                                ..update
                            };
                            account_update_by_address.insert(impl_addr, impl_update);
                        }
                    } else {
                        // Not a token, apply update to the account at its original address
                        account_update_by_address.insert(update.address, update);
                    }
                }
                drop(state_guard);

                let state_guard = self.state.read().await;
                info!("Updating engine with {} contract deltas", deltas.account_deltas.len());
                update_engine(
                    SHARED_TYCHO_DB.clone(),
                    header.clone().block(),
                    None,
                    account_update_by_address,
                )
                .map_err(|e| StreamDecodeError::Fatal(e.to_string()))?;

                // Force-overwrite any newly-created proxy token accounts so they always win
                // over placeholder entries inserted by engine setup.
                if !new_proxy_accounts.is_empty() {
                    SHARED_TYCHO_DB
                        .force_update_accounts(new_proxy_accounts)
                        .map_err(|e| StreamDecodeError::Fatal(e.to_string()))?;
                }
                info!("Engine updated");

                // Collect all pools related to the updated accounts
                let mut pools_to_update = HashSet::new();
                for (account, _update) in deltas.account_deltas {
                    // get new pools related to the account updated
                    pools_to_update.extend(
                        contracts_map
                            .get(&account)
                            .cloned()
                            .unwrap_or_default(),
                    );
                    // get existing pools related to the account updated
                    pools_to_update.extend(
                        state_guard
                            .contracts_map
                            .get(&account)
                            .cloned()
                            .unwrap_or_default(),
                    );
                }

                // Collect all balance changes this block
                let all_balances = Balances {
                    component_balances: deltas
                        .component_balances
                        .iter()
                        .map(|(pool_id, bals)| {
                            let mut balances = HashMap::new();
                            for (t, b) in bals {
                                balances.insert(t.clone(), b.balance.clone());
                            }
                            pools_to_update.insert(pool_id.clone());
                            (pool_id.clone(), balances)
                        })
                        .collect(),
                    account_balances: deltas
                        .account_balances
                        .iter()
                        .map(|(account, bals)| {
                            let mut balances = HashMap::new();
                            for (t, b) in bals {
                                balances.insert(t.clone(), b.balance.clone());
                            }
                            pools_to_update.extend(
                                contracts_map
                                    .get(account)
                                    .cloned()
                                    .unwrap_or_default(),
                            );
                            (account.clone(), balances)
                        })
                        .collect(),
                };

                // update states with protocol state deltas (attribute changes etc.)
                for (id, update) in deltas.state_deltas {
                    // TODO: is this needed?
                    let update_with_block = Self::add_block_info_to_delta(
                        ProtocolStateDelta::from(update),
                        current_block.clone(),
                    );
                    match Self::apply_update(
                        &id,
                        update_with_block,
                        &mut updated_states,
                        &state_guard,
                        &all_balances,
                    ) {
                        Ok(_) => {
                            pools_to_update.remove(&id);
                        }
                        Err(e) => {
                            if self.skip_state_decode_failures {
                                warn!(pool = id, error = %e, "Failed to apply state update, marking component as removed");
                                // Remove from updated_states if it was there
                                updated_states.remove(&id);
                                // Try to get component from new_pairs first, then from state
                                if let Some(component) = new_pairs.remove(&id) {
                                    removed_pairs.insert(id.clone(), component);
                                } else if let Some(component) = state_guard.components.get(&id) {
                                    removed_pairs.insert(id.clone(), component.clone());
                                } else {
                                    // Component not found in new_pairs or state, this shouldn't
                                    // happen
                                    warn!(pool = id, "Component not found in new_pairs or state, cannot add to removed_pairs");
                                }
                                pools_to_update.remove(&id);

                                // Add to failed components
                                msg_failed_components.insert(id.clone());
                            } else {
                                return Err(e);
                            }
                        }
                    }
                }

                // update remaining pools linked to updated contracts/updated balances
                for pool in pools_to_update {
                    // TODO: is this needed?
                    let default_delta_with_block = Self::add_block_info_to_delta(
                        ProtocolStateDelta::default(),
                        current_block.clone(),
                    );
                    match Self::apply_update(
                        &pool,
                        default_delta_with_block,
                        &mut updated_states,
                        &state_guard,
                        &all_balances,
                    ) {
                        Ok(_) => {}
                        Err(e) => {
                            if self.skip_state_decode_failures {
                                warn!(pool = pool, error = %e, "Failed to apply contract/balance update, marking component as removed");
                                // Remove from updated_states if it was there
                                updated_states.remove(&pool);
                                // Try to get component from new_pairs first, then from state
                                if let Some(component) = new_pairs.remove(&pool) {
                                    removed_pairs.insert(pool.clone(), component);
                                } else if let Some(component) = state_guard.components.get(&pool) {
                                    removed_pairs.insert(pool.clone(), component.clone());
                                } else {
                                    // Component not found in new_pairs or state, this shouldn't
                                    // happen
                                    warn!(pool = pool, "Component not found in new_pairs or state, cannot add to removed_pairs");
                                }

                                // Add to failed components
                                msg_failed_components.insert(pool.clone());
                            } else {
                                return Err(e);
                            }
                        }
                    }
                }
            };
        }

        // Persist the newly added/updated states
        let mut state_guard = self.state.write().await;

        // Drop the former state of a pool whose new snapshot gave none. Only here, because an error
        // above ends the call without telling the consumer.
        for id in pools_without_new_state {
            if state_guard.states.remove(&id).is_none() {
                continue;
            }
            updated_states.remove(&id);
            if let Some(component) = state_guard.components.remove(&id) {
                removed_pairs.insert(id, component);
            }
        }

        // Update failed components with any new ones
        state_guard
            .failed_components
            .extend(msg_failed_components);

        // Remove any failed components from Updates
        // Perf: we could do it directly in the decoder logic to avoid some steps, but this logic is
        // complex and this is more robust.
        updated_states.retain(|id, _| {
            !state_guard
                .failed_components
                .contains(id)
        });
        new_pairs.retain(|id, _| {
            !state_guard
                .failed_components
                .contains(id)
        });

        let execution_block = new_tip
            .and(current_block.as_ref())
            .map_or(state_guard.execution_block, |tip| Some(state_guard.projector.project(tip)));
        state_guard.execution_block = execution_block;
        if let Some(execution_block) = &execution_block {
            let decoder_state = &mut *state_guard;
            Self::refresh_execution_block(
                &mut updated_states,
                &mut decoder_state.states,
                &decoder_state.failed_components,
                &removed_pairs,
                execution_block,
            );
        }

        state_guard
            .states
            .extend(updated_states.clone());

        // Add new components to persistent state
        for (id, component) in new_pairs.iter() {
            state_guard
                .components
                .insert(id.clone(), component.clone());
        }

        // Remove components from persistent state
        for id in removed_pairs.keys() {
            state_guard.components.remove(id);
        }

        for (key, values) in contracts_map {
            state_guard
                .contracts_map
                .entry(key)
                .or_insert_with(HashSet::new)
                .extend(values);
        }

        // Send the tick with all updated states
        Ok(Update::new(block_number, updated_states, new_pairs)
            .set_is_partial(is_partial)
            .set_removed_pairs(removed_pairs)
            .set_sync_states(msg.sync_states.clone())
            .set_execution_block(execution_block))
    }

    /// Applies pending deltas from one or more `TxDeltaIndexer`s against the current confirmed
    /// state and returns an ephemeral `Update`.
    ///
    /// This is the read-only counterpart of `decode()`. It clones pool states, applies the
    /// supplied `pending_deltas`, and returns the result — **without writing back** to
    /// `DecoderState`. Calling this method twice with the same input produces identical results.
    ///
    /// This method writes nothing to the VM database. A protocol decoding into the generic VM
    /// adapter therefore cannot take part: it re-reads pool state from that database, so its
    /// storage-derived values stay at the confirmed block — even though the delta's balance and
    /// block-environment attributes do get applied.
    ///
    /// # Parameters
    /// * `pending_deltas` — map from protocol system to the `BlockAggregatedChanges` that its
    ///   `TxDeltaIndexer::generate_deltas()` produced. The account deltas under each key reach only
    ///   pools of that protocol system, so that key's indexer must emit the writes to every account
    ///   those pools read.
    /// * `header` — the target block header. Its `block_number_or_timestamp()` is stamped on the
    ///   returned [`Update`]; its `block_number` and `block_timestamp` are injected into each state
    ///   delta so that protocols relying on block context (e.g. aerodrome slipstreams, etherfi)
    ///   receive correct values.
    pub async fn apply_deltas_ephemeral(
        &self,
        pending_deltas: &HashMap<String, BlockAggregatedChanges>,
        header: H,
    ) -> Result<Update, StreamDecodeError> {
        let block_number = header
            .clone()
            .block_number_or_timestamp();
        let current_block = header.block();
        let state_guard = self.state.read().await;

        let mut updated_states: HashMap<String, Box<dyn ProtocolSim>> = HashMap::new();
        for (protocol_system, deltas) in pending_deltas {
            let changes = ExtractorChanges::new(protocol_system, deltas);
            let mut failed_pools = HashSet::new();
            for (id, state_delta) in &deltas.state_deltas {
                let dto_delta = Self::add_block_info_to_delta(
                    ProtocolStateDelta::from(state_delta.clone()),
                    current_block.clone(),
                );
                if let Err(e) = Self::apply_update(
                    id,
                    dto_delta,
                    &mut updated_states,
                    &state_guard,
                    &changes.balances,
                ) {
                    warn!(pool = id, error = %e, "EphemeralDeltaTransitionError");
                    failed_pools.insert(id);
                }
            }
            if !deltas.account_deltas.is_empty() {
                Self::apply_pending_overrides(
                    &changes,
                    &failed_pools,
                    current_block.as_ref(),
                    &mut updated_states,
                    &state_guard,
                )?;
            }
        }

        // `header` is the block being built, so it already *is* the execution block — unlike
        // `decode`, there is nothing to project forward here. Only the delta-applied clones are
        // advanced: this path is read-only. The stored states stay at the block `decode()`
        // projected from the confirmed stream, whose timestamp can differ from this header's.
        let execution_block = current_block
            .as_ref()
            .map(|header| BlockContext::new(header.number, header.timestamp));
        if let Some(execution_block) = &execution_block {
            for state in updated_states.values_mut() {
                state.apply_block(execution_block);
            }
        }

        Ok(Update::new(block_number, updated_states, HashMap::new())
            .set_execution_block(execution_block))
    }

    /// Sets one extractor's account deltas as overrides on each pool that has the extractor's
    /// protocol system and is linked to a written account.
    ///
    /// A hooked pool prices from its hook's storage, which only the account deltas carry. An
    /// override for an account a hook never reads is inert.
    ///
    /// Skips pools of other protocol systems, even when they are linked to a written account such
    /// as a token contract. A pool holds one override set, so another extractor's set would
    /// replace the pool's own. Linking such a pool would also rebuild it from confirmed state with
    /// an empty delta. For a pool whose transition reads the VM, each rebuild costs one EVM call
    /// and changes nothing.
    ///
    /// Skips the pools in `failed_pools`, whose own state delta failed. A rebuild would pair the
    /// pool's confirmed state with the pending overrides and return the mix as pending. Left out,
    /// the pool stays at confirmed state for a consumer that overlays the update on it.
    ///
    /// # Errors
    /// Fails when a pool rejects the overrides' type, since its quotes would silently run
    /// against confirmed state.
    fn apply_pending_overrides(
        changes: &ExtractorChanges<'_>,
        failed_pools: &HashSet<&String>,
        current_block: Option<&BlockHeader>,
        updated_states: &mut HashMap<String, Box<dyn ProtocolSim>>,
        state_guard: &RwLockReadGuard<'_, DecoderState>,
    ) -> Result<(), StreamDecodeError> {
        let is_linkable = |id: &&String| {
            !failed_pools.contains(id) &&
                state_guard
                    .components
                    .get(*id)
                    .is_some_and(|component| {
                        component.protocol_system == changes.protocol_system
                    })
        };
        let mut linked_pools: HashSet<&String> = HashSet::new();
        for account in changes.deltas.account_deltas.keys() {
            if let Some(pools) = state_guard.contracts_map.get(account) {
                linked_pools.extend(pools.iter().filter(is_linkable));
            }
        }
        if linked_pools.is_empty() {
            return Ok(());
        }

        let block = current_block
            .map(|h| BlockEnvOverrides { number: Some(h.number), timestamp: Some(h.timestamp) });
        let overrides: Arc<dyn Any + Send + Sync> =
            Arc::new(PendingOverrides::from_account_deltas(&changes.deltas.account_deltas, block));
        for id in linked_pools {
            if !updated_states.contains_key(id) {
                let empty_delta = Self::add_block_info_to_delta(
                    ProtocolStateDelta { component_id: id.clone(), ..Default::default() },
                    current_block.cloned(),
                );
                if let Err(e) = Self::apply_update(
                    id,
                    empty_delta,
                    updated_states,
                    state_guard,
                    &changes.balances,
                ) {
                    warn!(pool = id, error = %e, "EphemeralDeltaTransitionError");
                    continue;
                }
            }
            if let Some(state) = updated_states.get_mut(id) {
                state
                    .set_pending_overrides(Arc::clone(&overrides))
                    .map_err(|e| {
                        StreamDecodeError::Fatal(format!("Pending overrides for pool {id}: {e}"))
                    })?;
            }
        }
        Ok(())
    }

    /// Add current block information (number and timestamp) to a ProtocolStateDelta.
    fn add_block_info_to_delta(
        mut delta: ProtocolStateDelta,
        block_header_opt: Option<BlockHeader>,
    ) -> ProtocolStateDelta {
        if let Some(header) = block_header_opt {
            // Add block_number and block_timestamp attributes to ensure pool states
            // receive current block information during delta_transition
            delta.updated_attributes.insert(
                "block_number".to_string(),
                Bytes::from(header.number.to_be_bytes().to_vec()),
            );
            delta.updated_attributes.insert(
                "block_timestamp".to_string(),
                Bytes::from(header.timestamp.to_be_bytes().to_vec()),
            );
        }
        delta
    }

    fn apply_update(
        id: &String,
        update: ProtocolStateDelta,
        updated_states: &mut HashMap<String, Box<dyn ProtocolSim>>,
        state_guard: &RwLockReadGuard<'_, DecoderState>,
        all_balances: &Balances,
    ) -> Result<(), StreamDecodeError> {
        match updated_states.entry(id.clone()) {
            Entry::Occupied(mut entry) => {
                // If state exists in updated_states, apply the delta to it
                let state: &mut Box<dyn ProtocolSim> = entry.get_mut();
                state
                    .delta_transition(update, &state_guard.tokens, all_balances)
                    .map_err(|e| {
                        error!(pool = id, error = ?e, "DeltaTransitionError");
                        StreamDecodeError::Fatal(format!("TransitionFailure: {e:?}"))
                    })?;
            }
            Entry::Vacant(_) => {
                match state_guard.states.get(id) {
                    // If state does not exist in updated_states, apply the delta to the stored
                    // state
                    Some(stored_state) => {
                        let mut state = stored_state.clone();
                        state
                            .delta_transition(update, &state_guard.tokens, all_balances)
                            .map_err(|e| {
                                error!(pool = id, error = ?e, "DeltaTransitionError");
                                StreamDecodeError::Fatal(format!("TransitionFailure: {e:?}"))
                            })?;
                        updated_states.insert(id.clone(), state);
                    }
                    None => debug!(pool = id, reason = "MissingState", "DeltaTransitionError"),
                }
            }
        }
        Ok(())
    }
}

/// One extractor's pending changes, with its `pending_deltas` key and its component balances.
struct ExtractorChanges<'a> {
    protocol_system: &'a str,
    deltas: &'a BlockAggregatedChanges,
    balances: Balances,
}

impl<'a> ExtractorChanges<'a> {
    /// Collects the component balances in `deltas`, with empty account balances.
    fn new(protocol_system: &'a str, deltas: &'a BlockAggregatedChanges) -> Self {
        let mut all_component_balances = HashMap::with_capacity(deltas.component_balances.len());
        for (pool_id, pool_balances) in &deltas.component_balances {
            let pool_balances = pool_balances
                .iter()
                .map(|(token, balance)| (token.clone(), balance.balance.clone()))
                .collect();
            all_component_balances.insert(pool_id.clone(), pool_balances);
        }
        let balances = Balances {
            component_balances: all_component_balances,
            account_balances: HashMap::new(),
        };
        Self { protocol_system, deltas, balances }
    }
}

/// Generate a proxy token address for a given token index
fn generate_proxy_token_address(idx: usize) -> Result<Address, StreamDecodeError> {
    let padded_idx = format!("{idx:x}");
    let padded_zeroes = "0".repeat(33 - padded_idx.len());
    let proxy_token_address = format!("{padded_zeroes}{padded_idx}BAdbaBe");
    let decoded = hex::decode(proxy_token_address).map_err(|e| {
        StreamDecodeError::Fatal(format!("Invalid proxy token address encoding: {e}"))
    })?;

    const ADDRESS_LENGTH: usize = 20;
    if decoded.len() != ADDRESS_LENGTH {
        return Err(StreamDecodeError::Fatal(format!(
            "Invalid proxy token address length: expected {}, got {}",
            ADDRESS_LENGTH,
            decoded.len(),
        )));
    }

    Ok(Address::from_slice(&decoded))
}

/// Create a proxy token account for a token at a given address
///
/// The proxy token account is created at the original token address and points to the new token
/// address.
fn create_proxy_token_account(
    addr: Address,
    new_address: Option<Address>,
    storage: &HashMap<U256, U256>,
    chain: Chain,
    balance: Option<U256>,
) -> AccountUpdate {
    let mut slots = storage.clone();
    if let Some(new_address) = new_address {
        slots.insert(*IMPLEMENTATION_SLOT, U256::from_be_slice(new_address.as_slice()));
    }

    AccountUpdate {
        address: addr,
        chain,
        slots,
        balance,
        code: Some(ERC20_PROXY_BYTECODE.to_vec()),
        change: ChangeType::Creation,
    }
}

#[cfg(test)]
#[expect(
    clippy::same_name_method,
    reason = "mockall generates the inherent methods the ProtocolSim impl forwards to"
)]
mod protocol_sim_mock {
    use super::*;

    mock! {
        #[derive(Debug)]
        pub ProtocolSim {
            pub fn fee(&self) -> f64;
            pub fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError>;
            pub fn get_amount_out(
                &self,
                amount_in: BigUint,
                token_in: &Token,
                token_out: &Token,
            ) -> Result<GetAmountOutResult, SimulationError>;
            pub fn get_limits(
                &self,
                sell_token: Bytes,
                buy_token: Bytes,
            ) -> Result<(BigUint, BigUint), SimulationError>;
            pub fn delta_transition(
                &mut self,
                delta: ProtocolStateDelta,
                tokens: &HashMap<Bytes, Token>,
                balances: &Balances,
            ) -> Result<(), TransitionError>;
            pub fn clone_box(&self) -> Box<dyn ProtocolSim>;
            pub fn eq(&self, other: &dyn ProtocolSim) -> bool;
            pub fn base_token(&self) -> &Token;
            pub fn quote_token(&self) -> &Token;
            pub fn directions(&self) -> Vec<(Bytes, Bytes)>;
            pub fn set_pending_overrides(
                &mut self,
                overrides: Arc<dyn Any + Send + Sync>,
            ) -> Result<(), SimulationError>;
        }
    }
}

#[cfg(test)]
pub use protocol_sim_mock::MockProtocolSim;

#[cfg(test)]
crate::impl_non_serializable_protocol!(MockProtocolSim, "test protocol");

#[cfg(test)]
impl ProtocolSim for MockProtocolSim {
    fn fee(&self) -> f64 {
        self.fee()
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        self.spot_price(base, quote)
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        self.get_amount_out(amount_in, token_in, token_out)
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        self.get_limits(sell_token, buy_token)
    }

    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        tokens: &HashMap<Bytes, Token>,
        balances: &Balances,
    ) -> Result<(), TransitionError> {
        self.delta_transition(delta, tokens, balances)
    }

    fn clone_box(&self) -> Box<dyn ProtocolSim> {
        self.clone_box()
    }

    fn set_pending_overrides(
        &mut self,
        overrides: Arc<dyn Any + Send + Sync>,
    ) -> Result<(), SimulationError> {
        self.set_pending_overrides(overrides)
    }

    fn as_any(&self) -> &dyn Any {
        panic!("MockProtocolSim does not support as_any")
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        panic!("MockProtocolSim does not support as_any_mut")
    }

    fn eq(&self, other: &dyn ProtocolSim) -> bool {
        self.eq(other)
    }

    fn typetag_name(&self) -> &'static str {
        // typetag reads the tag before Serialize, so a panic here would hide Serialize's error.
        "MockProtocolSim"
    }

    #[expect(clippy::unreachable, reason = "the mock is never deserialized through its typetag")]
    fn typetag_deserialize(&self) {
        unreachable!()
    }
}

/// Lets the mock stand in for a book's state wherever one pair's tokens and directions are
/// what the code under test reads.
#[cfg(test)]
impl crate::book::component::PairState for MockProtocolSim {
    fn base_token(&self) -> &Token {
        self.base_token()
    }

    fn quote_token(&self) -> &Token {
        self.quote_token()
    }

    fn directions(&self) -> Vec<(Bytes, Bytes)> {
        self.directions()
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use alloy::primitives::{address, aliases::U112};
    use mockall::predicate::*;
    use rstest::*;
    use tycho_client::feed::{BlockHeader, SynchronizerState};
    use tycho_common::{models::Chain, Bytes};

    use super::*;

    /// A block-sensitive state whose execution timestamp we can read back.
    fn block_sensitive_state() -> Box<dyn ProtocolSim> {
        block_sensitive_state_observed_at(500)
    }

    /// [`block_sensitive_state`] with its one observation at `observed_at`.
    fn block_sensitive_state_observed_at(observed_at: u32) -> Box<dyn ProtocolSim> {
        use crate::evm::protocol::{
            aerodrome_slipstreams::state::AerodromeSlipstreamsState,
            utils::{
                slipstreams::{dynamic_fee_module::DynamicFeeConfig, observations::Observation},
                uniswap::{tick_list::TickInfo, tick_math::get_sqrt_ratio_at_tick},
            },
        };

        Box::new(
            AerodromeSlipstreamsState::new(
                "block-sensitive".to_string(),
                0,
                1_000_000_000_000_000_000,
                get_sqrt_ratio_at_tick(0).unwrap(),
                0,
                1,
                3000,
                1,
                0,
                vec![TickInfo::new(-120, 0).unwrap(), TickInfo::new(120, 0).unwrap()],
                vec![Observation {
                    block_timestamp: observed_at,
                    initialized: true,
                    ..Default::default()
                }],
                DynamicFeeConfig::new(2700, 30_000, 0, true, 750),
            )
            .expect("state should build")
            // These fixtures exercise the fee-flip path, which needs the optimistic mode:
            // under the worst-case default a flat-fee pool never flips.
            .with_position_assumption(crate::protocol::models::BlockPositionAssumption::First),
        )
    }

    #[test]
    fn refresh_re_emits_a_state_whose_fee_flipped_without_a_delta() {
        // The pool traded in block 100 and has no delta afterwards. Crossing into block 101
        // flips its fee branch (dynamic -> initial), so the refresh must advance the stored
        // state in place and emit a copy to consumers.
        let mut stored = HashMap::from([("block-sensitive".to_string(), {
            let mut state = block_sensitive_state();
            state.apply_block(&BlockContext::new(100, 500));
            state
        })]);
        let mut updated: HashMap<String, Box<dyn ProtocolSim>> = HashMap::new();

        TychoStreamDecoder::<BlockHeader>::refresh_execution_block(
            &mut updated,
            &mut stored,
            &HashSet::new(),
            &HashMap::<String, ()>::new(),
            &BlockContext::new(101, 502),
        );

        let emitted = updated
            .get("block-sensitive")
            .expect("a fee flip must be emitted even without a delta");
        assert_eq!(emitted.fee(), 750.0 / 1_000_000.0);
        // The stored copy was advanced in place as well.
        assert_eq!(stored["block-sensitive"].fee(), 750.0 / 1_000_000.0);
    }

    #[test]
    fn refresh_never_re_emits_failed_components() {
        // A failed component's stored state may linger; the sweep must not resurrect it for
        // consumers that were told the component was removed — even when its fee flipped.
        let mut stored = HashMap::from([("zombie".to_string(), {
            let mut state = block_sensitive_state();
            state.apply_block(&BlockContext::new(100, 500));
            state
        })]);
        let failed = HashSet::from(["zombie".to_string()]);
        let mut updated: HashMap<String, Box<dyn ProtocolSim>> = HashMap::new();

        TychoStreamDecoder::<BlockHeader>::refresh_execution_block(
            &mut updated,
            &mut stored,
            &failed,
            &HashMap::<String, ()>::new(),
            &BlockContext::new(101, 502),
        );

        assert!(updated.is_empty());
    }

    #[test]
    fn refresh_never_re_emits_removed_components() {
        // The stored state of a component reported in `removed_pairs` stays in place; the sweep
        // must not surface it again, even when its fee flipped in the execution block.
        let mut stored = HashMap::from([("gone".to_string(), {
            let mut state = block_sensitive_state();
            state.apply_block(&BlockContext::new(100, 500));
            state
        })]);
        let removed = HashMap::from([("gone".to_string(), ())]);
        let mut updated: HashMap<String, Box<dyn ProtocolSim>> = HashMap::new();

        TychoStreamDecoder::<BlockHeader>::refresh_execution_block(
            &mut updated,
            &mut stored,
            &HashSet::new(),
            &removed,
            &BlockContext::new(101, 502),
        );

        assert!(updated.is_empty());
    }

    #[test]
    fn refresh_stays_quiet_when_no_fee_changed() {
        // An idle block-sensitive pool (fee branch unchanged) and a block-insensitive pool:
        // neither must be re-emitted.
        let mut stored: HashMap<String, Box<dyn ProtocolSim>> = HashMap::from([
            ("idle-sensitive".to_string(), {
                let mut state = block_sensitive_state();
                state.apply_block(&BlockContext::new(101, 502));
                state
            }),
            (
                "univ2".to_string(),
                Box::new(crate::evm::protocol::uniswap_v2::state::UniswapV2State::new(
                    U112::from(1_000_000u64),
                    U112::from(1_000_000u64),
                )) as Box<dyn ProtocolSim>,
            ),
        ]);
        let mut updated: HashMap<String, Box<dyn ProtocolSim>> = HashMap::new();

        TychoStreamDecoder::<BlockHeader>::refresh_execution_block(
            &mut updated,
            &mut stored,
            &HashSet::new(),
            &HashMap::<String, ()>::new(),
            &BlockContext::new(102, 504),
        );

        assert!(updated.is_empty());
    }
    use crate::evm::protocol::{curve::CurveState, uniswap_v2::state::UniswapV2State};

    #[test]
    fn curve_vm_adapter_registration_flagged_deprecated() {
        // The native decoder is the supported path — not flagged.
        assert!(!is_deprecated_curve_registration::<CurveState>("vm:curve"));
        // Any other type for vm:curve is the deprecated VM-adapter path.
        assert!(is_deprecated_curve_registration::<UniswapV2State>("vm:curve"));
        // Other exchanges are unaffected.
        assert!(!is_deprecated_curve_registration::<UniswapV2State>("uniswap_v2"));
    }

    async fn setup_decoder(set_tokens: bool) -> TychoStreamDecoder<BlockHeader> {
        let mut decoder = TychoStreamDecoder::new(Chain::Ethereum);
        decoder.register_decoder::<UniswapV2State>("uniswap_v2");
        if set_tokens {
            let tokens = [
                Bytes::from("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2").lpad(20, 0),
                Bytes::from("0xdac17f958d2ee523a2206206994597c13d831ec7").lpad(20, 0),
            ]
            .iter()
            .map(|addr| {
                let addr_str = format!("{addr:x}");
                (
                    addr.clone(),
                    Token::new(addr, &addr_str, 18, 100, &[Some(100_000)], Chain::Ethereum, 100),
                )
            })
            .collect();
            decoder.set_tokens(tokens).await;
        }
        decoder
    }

    fn load_test_msg(name: &str) -> FeedMessage<BlockHeader> {
        use std::{fs, path::Path};

        use tycho_client::feed::dto;
        let project_root = env!("CARGO_MANIFEST_DIR");
        let asset_path = Path::new(project_root).join(format!("tests/assets/decoder/{name}.json"));
        let json_data = fs::read_to_string(asset_path).expect("Failed to read test asset");
        let feed_msg: dto::FeedMessage<BlockHeader> =
            serde_json::from_str(&json_data).expect("Failed to deserialize FeedMsg json!");
        FeedMessage::from(feed_msg)
    }

    #[tokio::test]
    async fn test_decode() {
        let decoder = setup_decoder(true).await;

        let msg = load_test_msg("uniswap_v2_snapshot");
        let res1 = decoder
            .decode(&msg)
            .await
            .expect("decode failure");
        let msg = load_test_msg("uniswap_v2_delta");
        let res2 = decoder
            .decode(&msg)
            .await
            .expect("decode failure");

        assert_eq!(res1.states.len(), 1);
        assert_eq!(res2.states.len(), 1);
        assert_eq!(res1.sync_states.len(), 1);
        assert_eq!(res2.sync_states.len(), 1);
    }

    #[tokio::test]
    async fn test_decode_publishes_labelled_components() {
        let mut decoder = setup_decoder(true).await;
        decoder.label_components("uniswap_v2", "fallback:uniswap_v2".to_string());

        let msg = load_test_msg("uniswap_v2_snapshot");
        let update = decoder
            .decode(&msg)
            .await
            .expect("decode failure");

        // The label changes only the protocol system: the id and the decoded state stay.
        assert_eq!(update.states.len(), 1);
        let (id, component) = update
            .new_pairs
            .iter()
            .next()
            .expect("one new pair");
        assert_eq!(component.protocol_system, "fallback:uniswap_v2");
        assert_eq!(component.id.to_string(), *id);
        assert!(update.states.contains_key(id));
    }

    /// The delta round of `uniswap_v2` at block 21_284_148, with a second extractor whose
    /// message carries `lagging` and whose synchronizer is Delayed at it.
    fn round_with_a_lagging_extractor(lagging: BlockHeader) -> FeedMessage<BlockHeader> {
        let mut msg = load_test_msg("uniswap_v2_delta");
        let mut lagging_msg = msg
            .state_msgs
            .values()
            .next()
            .expect("the delta carries one extractor's message")
            .clone();
        lagging_msg.header = lagging.clone();
        lagging_msg.deltas = None;
        lagging_msg.snapshots = Default::default();
        lagging_msg.removed_components = Default::default();
        msg.state_msgs
            .insert("lagging_extractor".to_owned(), lagging_msg);
        msg.sync_states
            .insert("lagging_extractor".to_owned(), SynchronizerState::Delayed(lagging));
        msg
    }

    /// A round in which `uniswap_v2` delivered nothing and is Delayed at block 21_284_148, and
    /// only a lagging extractor sends its block 21_284_146.
    fn round_without_a_ready_extractor() -> FeedMessage<BlockHeader> {
        let mut msg = round_with_a_lagging_extractor(BlockHeader {
            number: 21_284_146,
            timestamp: 1_732_771_811,
            ..Default::default()
        });
        let delta = msg
            .state_msgs
            .remove("uniswap_v2")
            .expect("the delta's extractor");
        msg.sync_states
            .insert("uniswap_v2".to_owned(), SynchronizerState::Delayed(delta.header));
        msg
    }

    #[tokio::test]
    async fn test_decode_keeps_the_execution_block_in_a_round_without_a_ready_extractor() {
        let decoder = setup_decoder(true).await;
        decoder
            .decode(&load_test_msg("uniswap_v2_snapshot"))
            .await
            .expect("decode failure");
        decoder
            .decode(&load_test_msg("uniswap_v2_delta"))
            .await
            .expect("decode failure");

        let update = decoder
            .decode(&round_without_a_ready_extractor())
            .await
            .expect("decode failure");

        // The update names the lagging block, and keeps the delta's projection: 12 s after block
        // 21_284_148 at 1_732_771_835.
        assert_eq!(update.block_number, 21_284_146);
        assert_eq!(update.execution_block, Some(BlockContext::new(21_284_149, 1_732_771_847)));
    }

    /// The delta round again, one block on: `uniswap_v2` Ready at block 21_284_149, which Ethereum
    /// makes 12 s after block 21_284_148.
    fn next_ready_round() -> FeedMessage<BlockHeader> {
        let mut msg = load_test_msg("uniswap_v2_delta");
        let header =
            BlockHeader { number: 21_284_149, timestamp: 1_732_771_847, ..Default::default() };
        msg.state_msgs
            .get_mut("uniswap_v2")
            .expect("the delta's extractor")
            .header = header.clone();
        msg.sync_states
            .insert("uniswap_v2".to_owned(), SynchronizerState::Ready(header));
        msg
    }

    #[test]
    fn test_decode_leaves_the_projector_alone_in_a_round_without_a_ready_extractor() {
        use metrics_util::debugging::DebuggingRecorder;

        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a current-thread runtime builds");
        // `with_local_recorder` takes a sync closure, so the decoder runs on a runtime inside it.
        metrics::with_local_recorder(&recorder, || {
            runtime.block_on(async {
                let decoder = setup_decoder(true).await;
                for msg in [
                    load_test_msg("uniswap_v2_snapshot"),
                    load_test_msg("uniswap_v2_delta"),
                    round_without_a_ready_extractor(),
                    next_ready_round(),
                ] {
                    decoder
                        .decode(&msg)
                        .await
                        .expect("decode failure");
                }
            })
        });

        // The delta's projection of block 21_284_149 at 1_732_771_847 is scored against the next
        // Ready header, which names that block at that time. Had the lagging block 21_284_146
        // been projected, the projection would name block 21_284_147 and go unscored.
        assert_eq!(
            crate::evm::execution_block::projection_counts(&snapshotter),
            vec![
                ("chain=ethereum,outcome=early".to_owned(), 0),
                ("chain=ethereum,outcome=exact".to_owned(), 1),
                ("chain=ethereum,outcome=late".to_owned(), 0),
            ]
        );
    }

    #[tokio::test]
    async fn test_decode_prices_states_for_the_kept_execution_block() {
        let decoder = setup_decoder(true).await;
        for msg in [load_test_msg("uniswap_v2_snapshot"), load_test_msg("uniswap_v2_delta")] {
            decoder
                .decode(&msg)
                .await
                .expect("decode failure");
        }
        // A state the round has not priced yet, observed and last priced at 1_732_771_823, the
        // time of block 21_284_147 after the lagging header.
        decoder
            .state
            .write()
            .await
            .states
            .insert("block-sensitive".to_owned(), {
                let mut state = block_sensitive_state_observed_at(1_732_771_823);
                state.apply_block(&BlockContext::new(21_284_147, 1_732_771_823));
                state
            });

        let update = decoder
            .decode(&round_without_a_ready_extractor())
            .await
            .expect("decode failure");

        // Priced for the kept block 21_284_149 at 1_732_771_847, 24 s after the pool's
        // observation, the fee is the initial 750 pips. Priced for block 21_284_147, at the
        // observation's own second, it would not be.
        let state = update
            .states
            .get("block-sensitive")
            .expect("the state is priced for the kept block and emitted");
        assert_eq!(state.fee(), 750.0 / 1_000_000.0);
    }

    #[tokio::test]
    async fn test_decode_rejects_a_round_that_advanced_nothing_and_names_no_block() {
        let decoder = setup_decoder(true).await;
        let mut msg = load_test_msg("uniswap_v2_delta");
        let delta = msg
            .state_msgs
            .remove("uniswap_v2")
            .expect("the delta's extractor");
        msg.sync_states
            .insert("uniswap_v2".to_owned(), SynchronizerState::Delayed(delta.header));

        let error = decoder
            .decode(&msg)
            .await
            .expect_err("a round without a Ready synchronizer or a message");

        assert_eq!(
            error.to_string(),
            "the round advanced nothing and no message's header carries a block"
        );
    }

    #[tokio::test]
    async fn test_decode_rejects_a_message_without_synchronizer_states() {
        let decoder = setup_decoder(true).await;
        let mut msg = load_test_msg("uniswap_v2_delta");
        msg.sync_states.clear();

        let error = decoder
            .decode(&msg)
            .await
            .expect_err("a message without synchronizer states");

        assert_eq!(
            error.to_string(),
            "the message lists no synchronizer state: list each extractor as Ready at its \
             message's header"
        );
    }

    #[tokio::test]
    async fn test_decode_reports_no_execution_block_before_a_ready_extractor() {
        let decoder = setup_decoder(true).await;

        let update = decoder
            .decode(&round_without_a_ready_extractor())
            .await
            .expect("decode failure");

        assert_eq!(update.execution_block, None);
    }

    #[tokio::test]
    async fn test_decode_takes_the_revert_over_a_lagging_extractors_newer_header() {
        let decoder = setup_decoder(true).await;
        decoder
            .decode(&load_test_msg("uniswap_v2_snapshot"))
            .await
            .expect("decode failure");
        // `uniswap_v2` reverts to block 21_284_147, while the lagging extractor still sends block
        // 21_284_148 of the abandoned fork.
        let mut msg = round_with_a_lagging_extractor(BlockHeader {
            number: 21_284_148,
            timestamp: 1_732_771_835,
            ..Default::default()
        });
        let revert = BlockHeader {
            number: 21_284_147,
            timestamp: 1_732_771_823,
            revert: true,
            ..Default::default()
        };
        msg.state_msgs
            .get_mut("uniswap_v2")
            .expect("the delta's extractor")
            .header = revert.clone();
        msg.sync_states
            .insert("uniswap_v2".to_owned(), SynchronizerState::Ready(revert));

        let update = decoder
            .decode(&msg)
            .await
            .expect("decode failure");

        assert_eq!(update.block_number, 21_284_147);
        assert_eq!(update.execution_block, Some(BlockContext::new(21_284_148, 1_732_771_835)));
    }

    #[tokio::test]
    async fn test_decode_projects_the_ready_block_over_a_lagging_revert() {
        let decoder = setup_decoder(true).await;
        decoder
            .decode(&load_test_msg("uniswap_v2_snapshot"))
            .await
            .expect("decode failure");
        // `uniswap_v2` is Ready at block 21_284_148, while the lagging extractor replays a revert
        // to block 21_284_146.
        let msg = round_with_a_lagging_extractor(BlockHeader {
            number: 21_284_146,
            timestamp: 1_732_771_811,
            revert: true,
            ..Default::default()
        });

        let update = decoder
            .decode(&msg)
            .await
            .expect("decode failure");

        assert_eq!(update.block_number, 21_284_148);
        assert_eq!(update.execution_block, Some(BlockContext::new(21_284_149, 1_732_771_847)));
    }

    #[tokio::test]
    async fn test_decode_token_creation_delta_with_existing_proxy() {
        let decoder = setup_decoder(true).await;
        let msg = load_test_msg("uniswap_v2_delta_token_creation");

        // First decode: the token has no proxy yet, so the Creation delta takes the
        // proxy-creating branch.
        decoder
            .decode(&msg)
            .await
            .expect("first decode (proxy creation) failed");

        // Second decode: the proxy exists, so the same Creation delta must decode as a
        // storage update on the proxy account — not a code-less Creation, which the
        // engine rejects as "MissingCode".
        decoder
            .decode(&msg)
            .await
            .expect("decode of a token Creation delta with an existing proxy failed");
    }

    #[tokio::test]
    async fn test_decode_component_missing_token() {
        let decoder = setup_decoder(false).await;
        let tokens = [Bytes::from("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2").lpad(20, 0)]
            .iter()
            .map(|addr| {
                let addr_str = format!("{addr:x}");
                (
                    addr.clone(),
                    Token::new(addr, &addr_str, 18, 100, &[Some(100_000)], Chain::Ethereum, 100),
                )
            })
            .collect();
        decoder.set_tokens(tokens).await;

        let msg = load_test_msg("uniswap_v2_snapshot");
        let res1 = decoder
            .decode(&msg)
            .await
            .expect("decode failure");

        assert_eq!(res1.states.len(), 0);
        assert!(res1.removed_pairs.is_empty());
    }

    /// The decoder holds a pool, and a new snapshot of it gives no state.
    #[rstest]
    #[case::undecodable(|snapshot: &mut ComponentWithState| {
        snapshot.state.attributes.remove("reserve0");
        snapshot.component.static_attributes.insert("fee".to_string(), Bytes::from([9u8]));
    })]
    #[case::unknown_token(|snapshot: &mut ComponentWithState| {
        snapshot.component.tokens[0] = Bytes::from([1u8; 20].to_vec());
    })]
    #[case::rejected_by_filter(|snapshot: &mut ComponentWithState| {
        snapshot.component.static_attributes.insert("unsupported".to_string(), Bytes::new());
    })]
    #[tokio::test]
    async fn test_decode_removes_pool_without_new_state(
        #[case] change: fn(&mut ComponentWithState),
    ) {
        let mut decoder = setup_decoder(true).await;
        decoder.skip_state_decode_failures = true;
        decoder.register_filter("uniswap_v2", |snapshot| {
            !snapshot
                .component
                .static_attributes
                .contains_key("unsupported")
        });
        let mut msg = load_test_msg("uniswap_v2_snapshot");
        // The test message also lists the pool as removed.
        msg.state_msgs
            .get_mut("uniswap_v2")
            .unwrap()
            .removed_components
            .clear();
        let held = decoder.decode(&msg).await.unwrap();
        assert_eq!(held.states.len(), 1);
        for snapshot in msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap()
            .snapshots
            .states
            .values_mut()
        {
            change(snapshot);
        }

        let update = decoder.decode(&msg).await.unwrap();
        let after = decoder
            .decode(&load_test_msg("uniswap_v2_delta"))
            .await
            .unwrap();

        assert!(update.states.is_empty());
        assert!(update.new_pairs.is_empty());
        assert_eq!(update.removed_pairs, held.new_pairs);
        assert!(after.states.is_empty());
        assert!(after.removed_pairs.is_empty());
        let state = decoder.state.read().await;
        assert!(state.states.is_empty());
        assert!(state.components.is_empty());
    }

    /// The removal names a token that the decoder does not know. The consumer gets the pool as it
    /// knows it. A pool it never got is not reported.
    #[rstest]
    #[case::held(true)]
    #[case::never_held(false)]
    #[tokio::test]
    async fn test_decode_removal_names_an_unknown_token(#[case] is_held: bool) {
        let decoder = setup_decoder(true).await;
        let mut msg = load_test_msg("uniswap_v2_snapshot");
        let v2_msg = msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap();
        v2_msg.removed_components.clear();
        let mut removed: HashMap<_, _> = v2_msg
            .snapshots
            .states
            .iter()
            .map(|(id, snapshot)| (id.clone(), snapshot.component.clone()))
            .collect();
        for component in removed.values_mut() {
            component
                .tokens
                .push(Bytes::from([1u8; 20].to_vec()));
        }
        let mut held = HashMap::new();
        if is_held {
            held = decoder
                .decode(&msg)
                .await
                .unwrap()
                .new_pairs;
            assert_eq!(held.len(), 1);
        }
        let v2_msg = msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap();
        v2_msg.snapshots.states.clear();
        v2_msg.removed_components = removed;

        let update = decoder.decode(&msg).await.unwrap();

        assert_eq!(update.removed_pairs, held);
        let state = decoder.state.read().await;
        assert!(state.states.is_empty());
        assert!(state.components.is_empty());
    }

    #[rstest]
    #[case::unknown_token(false)]
    #[case::undecodable_address(true)]
    #[tokio::test]
    async fn test_dropping_decoder_keeps_component(#[case] bad_address: bool) {
        let weth = Bytes::from("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2").lpad(20, 0);
        // The unknown token is not in the decoder. The bad address is, but 21 bytes are no address.
        let other = match bad_address {
            true => Bytes::from([1u8; 21].to_vec()),
            false => Bytes::from("0xdac17f958d2ee523a2206206994597c13d831ec7").lpad(20, 0),
        };
        let mut decoder = TychoStreamDecoder::new(Chain::Ethereum);
        decoder.register_decoder_dropping_unknown_tokens::<UniswapV2State>("uniswap_v2");
        let token = |address: &Bytes, symbol| {
            let token =
                Token::new(address, symbol, 18, 100, &[Some(100_000)], Chain::Ethereum, 100);
            (address.clone(), token)
        };
        let mut known = HashMap::from([token(&weth, "WETH")]);
        if bad_address {
            known.extend([token(&other, "OTHER")]);
        }
        decoder.set_tokens(known).await;
        let mut msg = load_test_msg("uniswap_v2_snapshot");
        let (id, snapshot) = msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap()
            .snapshots
            .states
            .iter_mut()
            .next()
            .unwrap();
        snapshot.component.tokens = vec![weth, other];
        let id = id.clone();

        let update = decoder.decode(&msg).await.unwrap();

        let symbols: Vec<_> = update.new_pairs[&id]
            .tokens
            .iter()
            .map(|token| token.symbol.as_str())
            .collect();
        assert_eq!(symbols, ["WETH"]);
        assert_eq!(update.states.len(), 1);
    }

    #[tokio::test]
    async fn test_decode_component_bad_id() {
        let decoder = setup_decoder(true).await;
        let msg = load_test_msg("uniswap_v2_snapshot_broken_id");

        match decoder.decode(&msg).await {
            Err(StreamDecodeError::Fatal(msg)) => {
                assert_eq!(msg, "Component id mismatch");
            }
            Ok(_) => {
                panic!("Expected failures to be raised")
            }
        }
    }

    #[rstest]
    #[case(true)]
    #[case(false)]
    #[tokio::test]
    async fn test_decode_component_bad_state(#[case] skip_failures: bool) {
        let mut decoder = setup_decoder(true).await;
        decoder.skip_state_decode_failures = skip_failures;

        let msg = load_test_msg("uniswap_v2_snapshot_broken_state");
        match decoder.decode(&msg).await {
            Err(StreamDecodeError::Fatal(msg)) => {
                if !skip_failures {
                    assert_eq!(msg, "Missing attributes reserve0");
                } else {
                    panic!("Expected failures to be ignored. Err: {msg}")
                }
            }
            Ok(res) => {
                if !skip_failures {
                    panic!("Expected failures to be raised")
                }
                assert_eq!(res.states.len(), 0);
                assert!(res.new_pairs.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn test_decode_updates_state_on_contract_change() {
        let decoder = setup_decoder(true).await;

        // Create the mock instances
        let mut mock_state = MockProtocolSim::new();

        mock_state
            .expect_clone_box()
            .times(1)
            .returning(|| {
                let mut cloned_mock_state = MockProtocolSim::new();
                // Expect `delta_transition` to be called once with any parameters
                cloned_mock_state
                    .expect_delta_transition()
                    .times(1)
                    .returning(|_, _, _| Ok(()));
                cloned_mock_state
                    .expect_clone_box()
                    .times(1)
                    .returning(|| Box::new(MockProtocolSim::new()));
                Box::new(cloned_mock_state)
            });

        // Insert mock state into `updated_states`
        let pool_id =
            "0x93d199263632a4ef4bb438f1feb99e57b4b5f0bd0000000000000000000005c2".to_string();
        decoder
            .state
            .write()
            .await
            .states
            .insert(pool_id.clone(), Box::new(mock_state) as Box<dyn ProtocolSim>);
        decoder
            .state
            .write()
            .await
            .contracts_map
            .insert(
                Bytes::from("0xba12222222228d8ba445958a75a0704d566bf2c8").lpad(20, 0),
                HashSet::from([pool_id.clone()]),
            );

        // Load a test message containing a contract update
        let msg = load_test_msg("balancer_v2_delta");

        // Decode the message
        let _ = decoder
            .decode(&msg)
            .await
            .expect("decode failure");

        // The mock framework will assert that `delta_transition` was called exactly once
    }

    /// A failed delta reports the pool as removed. An undecodable snapshot that follows must not
    /// report it a second time.
    #[tokio::test]
    async fn test_decode_removes_a_failed_pool_once() {
        use tycho_common::models::blockchain::BlockAggregatedChanges;

        let mut decoder = setup_decoder(true).await;
        decoder.skip_state_decode_failures = true;
        let mut msg = load_test_msg("uniswap_v2_snapshot");
        let v2_msg = msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap();
        v2_msg.removed_components.clear();
        v2_msg.deltas = None;
        let snapshots = v2_msg.snapshots.clone();
        let pool_id = snapshots
            .states
            .keys()
            .next()
            .unwrap()
            .clone();
        decoder.decode(&msg).await.unwrap();

        let v2_msg = msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap();
        v2_msg.snapshots.states.clear();
        v2_msg.deltas = Some(BlockAggregatedChanges {
            state_deltas: reserves_delta(&pool_id),
            ..Default::default()
        });
        let failed = decoder.decode(&msg).await.unwrap();

        let v2_msg = msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap();
        v2_msg.deltas = None;
        v2_msg.snapshots = snapshots;
        for snapshot in v2_msg.snapshots.states.values_mut() {
            snapshot
                .state
                .attributes
                .remove("reserve0");
        }
        let after = decoder.decode(&msg).await.unwrap();

        assert!(failed
            .removed_pairs
            .contains_key(&pool_id));
        assert!(after.removed_pairs.is_empty());
    }

    /// A message that rejects a held pool and then fails reports nothing, so the decoder keeps the
    /// pool and its next delta reaches the consumer.
    #[tokio::test]
    async fn test_decode_keeps_a_rejected_pool_when_the_message_fails() {
        use tycho_common::models::{
            blockchain::BlockAggregatedChanges, protocol::ProtocolComponentStateDelta,
        };

        let mut decoder = setup_decoder(true).await;
        decoder.register_filter("uniswap_v2", |snapshot| {
            !snapshot
                .component
                .static_attributes
                .contains_key("unsupported")
        });
        let mut msg = load_test_msg("uniswap_v2_snapshot");
        let v2_msg = msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap();
        v2_msg.removed_components.clear();
        v2_msg.deltas = None;
        let states = &mut v2_msg.snapshots.states;
        let (rejected, snapshot) = states.iter().next().unwrap();
        let (rejected, mut other) = (rejected.clone(), snapshot.clone());
        other.component.id = "0x02".to_string();
        states.insert("0x02".to_string(), other);
        decoder.decode(&msg).await.unwrap();

        let reserves = |pool: &str, names: &[&str]| BlockAggregatedChanges {
            state_deltas: HashMap::from([(
                pool.to_string(),
                ProtocolComponentStateDelta {
                    component_id: pool.to_string(),
                    updated_attributes: names
                        .iter()
                        .map(|name| (name.to_string(), Bytes::from(vec![7u8])))
                        .collect(),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        let v2_msg = msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap();
        v2_msg.snapshots.states.remove("0x02");
        v2_msg
            .snapshots
            .states
            .get_mut(&rejected)
            .unwrap()
            .component
            .static_attributes
            .insert("unsupported".to_string(), Bytes::new());
        v2_msg.deltas = Some(reserves("0x02", &["reserve0"]));
        decoder
            .decode(&msg)
            .await
            .expect_err("the delta lacks a reserve");

        let v2_msg = msg
            .state_msgs
            .get_mut("uniswap_v2")
            .unwrap();
        v2_msg.snapshots.states.clear();
        v2_msg.deltas = Some(reserves(&rejected, &["reserve0", "reserve1"]));
        let update = decoder.decode(&msg).await.unwrap();

        assert!(update.states.contains_key(&rejected));
    }

    /// One protocol writes a contract that a pool of another protocol uses, and the same message
    /// removes that pool. The pool stays gone in whichever order the two protocols are decoded, and
    /// another pool that uses the contract is updated.
    #[rstest]
    #[case::removed_component(false)]
    #[case::rejected_snapshot(true)]
    #[tokio::test]
    async fn test_decode_removal_drops_the_update_of_another_protocol(#[case] by_snapshot: bool) {
        use tycho_client::feed::synchronizer::ComponentWithState;
        use tycho_common::models::{
            blockchain::BlockAggregatedChanges, protocol::ProtocolComponentState,
        };

        use crate::evm::protocol::uniswap_v4::state::{UniswapV4Fees, UniswapV4State};

        let (pool_id, kept_id, contract) = ("0x01", "0x02", Bytes::from(vec![9u8; 20]));
        let pool = UniswapV4State::new(
            1,
            U256::from(1u8) << 96,
            UniswapV4Fees::new(0, 0, 0),
            0,
            1,
            vec![],
        )
        .unwrap();
        let removed = tycho_common::models::protocol::ProtocolComponent {
            id: pool_id.to_string(),
            ..Default::default()
        };
        let header = BlockHeader { number: 1, ..Default::default() };
        let ready = SynchronizerState::Ready(header.clone());

        // Each message has its own `HashMap` seed, so the order of its protocols varies.
        for _ in 0..20 {
            let mut decoder = TychoStreamDecoder::<BlockHeader>::new(Chain::Ethereum);
            decoder.register_filter("uniswap_v4", |_| false);
            {
                let mut state = decoder.state.write().await;
                for id in [pool_id, kept_id] {
                    state
                        .states
                        .insert(id.to_string(), Box::new(pool.clone()));
                    state
                        .components
                        .insert(id.to_string(), component_with_protocol_system(id, "uniswap_v4"));
                }
                state.contracts_map.insert(
                    contract.clone(),
                    HashSet::from([pool_id, kept_id].map(str::to_string)),
                );
            }
            let mut msg = round_msg(&[
                ("uniswap_v4", header.clone(), ready.clone()),
                ("vm:curve", header.clone(), ready.clone()),
            ]);
            msg.state_msgs
                .get_mut("vm:curve")
                .unwrap()
                .deltas = Some(BlockAggregatedChanges {
                account_deltas: account_write(&contract, 1),
                ..Default::default()
            });
            let v4_msg = msg
                .state_msgs
                .get_mut("uniswap_v4")
                .unwrap();
            if by_snapshot {
                v4_msg.snapshots.states.insert(
                    pool_id.to_string(),
                    ComponentWithState {
                        state: ProtocolComponentState::new(pool_id, HashMap::new(), HashMap::new()),
                        component: removed.clone(),
                        component_tvl: None,
                        entrypoints: vec![],
                    },
                );
            } else {
                v4_msg
                    .removed_components
                    .insert(pool_id.to_string(), removed.clone());
            }

            let update = decoder.decode(&msg).await.unwrap();

            assert!(update
                .removed_pairs
                .contains_key(pool_id));
            assert_eq!(update.states.keys().collect::<Vec<_>>(), vec![kept_id]);
            let state = decoder.state.read().await;
            assert_eq!(state.states.keys().collect::<Vec<_>>(), vec![kept_id]);
        }
    }

    /// The pending block's account deltas must reach the clone of every pool linked to a written
    /// account, and never the stored confirmed state.
    #[tokio::test]
    async fn test_apply_deltas_ephemeral_sets_pending_overrides_on_the_clone_only() {
        use tycho_common::models::{
            blockchain::BlockAggregatedChanges, contract::AccountDelta,
            protocol::ProtocolComponentStateDelta, ChangeType as ModelChangeType,
        };

        use crate::evm::protocol::uniswap_v4::state::{UniswapV4Fees, UniswapV4State};

        let decoder = TychoStreamDecoder::<BlockHeader>::new(Chain::Ethereum);
        let pool_id = "0xhooked".to_string();
        let quiet_pool_id = "0xhooked-no-log".to_string();
        let pool = UniswapV4State::new(
            1000,
            U256::from(1u8) << 96,
            UniswapV4Fees::new(0, 0, 3000),
            0,
            60,
            vec![],
        )
        .unwrap();
        let hook = Bytes::from(vec![7u8; 20]);
        {
            let mut state = decoder.state.write().await;
            state
                .states
                .insert(pool_id.clone(), Box::new(pool.clone()));
            state
                .states
                .insert(quiet_pool_id.clone(), Box::new(pool));
            state
                .contracts_map
                .insert(hook.clone(), HashSet::from([pool_id.clone(), quiet_pool_id.clone()]));
            for id in [&pool_id, &quiet_pool_id] {
                state
                    .components
                    .insert(id.clone(), component_with_protocol_system(id, "uniswap_v4_hooks"));
            }
        }

        let deltas = BlockAggregatedChanges {
            extractor: "uniswap_v4_hooks".to_string(),
            state_deltas: HashMap::from([(
                pool_id.clone(),
                ProtocolComponentStateDelta {
                    component_id: pool_id.clone(),
                    updated_attributes: HashMap::from([(
                        "liquidity".to_string(),
                        Bytes::from(2000_u64.to_be_bytes().to_vec()),
                    )]),
                    deleted_attributes: HashSet::new(),
                    created_attributes: HashSet::new(),
                },
            )]),
            account_deltas: HashMap::from([(
                hook.clone(),
                AccountDelta::new(
                    Chain::Ethereum,
                    hook.clone(),
                    HashMap::from([(Bytes::from(vec![0u8]), Some(Bytes::from(vec![9u8])))]),
                    None,
                    None,
                    ModelChangeType::Update,
                ),
            )]),
            ..Default::default()
        };
        let header = BlockHeader { number: 10, timestamp: 20, ..Default::default() };

        let update = decoder
            .apply_deltas_ephemeral(
                &HashMap::from([("uniswap_v4_hooks".to_string(), deltas)]),
                header,
            )
            .await
            .unwrap();

        let clone = update.states[&pool_id]
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .unwrap();
        let pending = clone
            .pending_overrides()
            .expect("the clone carries the pending block's overrides");
        assert_eq!(
            pending.block,
            Some(BlockEnvOverrides { number: Some(10), timestamp: Some(20) })
        );
        assert_eq!(
            pending.storage.as_ref().unwrap()[&Address::from_slice(&hook)][&U256::ZERO],
            U256::from(9)
        );
        let quiet = update.states[&quiet_pool_id]
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .expect("a pool whose hook was written is cloned without a delta of its own");
        assert!(quiet.pending_overrides().is_some());

        let stored = decoder.state.read().await;
        for id in [&pool_id, &quiet_pool_id] {
            let stored = stored.states[id]
                .as_any()
                .downcast_ref::<UniswapV4State>()
                .unwrap();
            assert!(stored.pending_overrides().is_none(), "confirmed state is never overlaid");
        }
    }

    fn component_with_protocol_system(id: &str, protocol_system: &str) -> ProtocolComponent {
        ProtocolComponent::new(
            Bytes::from(id.as_bytes().to_vec()),
            protocol_system.to_string(),
            "test".to_string(),
            Chain::Ethereum,
            vec![],
            vec![],
            HashMap::new(),
            Bytes::default(),
            chrono::NaiveDateTime::default(),
        )
    }

    /// Builds account deltas that set slot 0 of `account` to `value`.
    fn account_write(
        account: &Bytes,
        value: u8,
    ) -> HashMap<Bytes, tycho_common::models::contract::AccountDelta> {
        use tycho_common::models::{contract::AccountDelta, ChangeType as ModelChangeType};

        HashMap::from([(
            account.clone(),
            AccountDelta::new(
                Chain::Ethereum,
                account.clone(),
                HashMap::from([(Bytes::from(vec![0u8]), Some(Bytes::from(vec![value])))]),
                None,
                None,
                ModelChangeType::Update,
            ),
        )])
    }

    /// Builds a state delta for `pool_id` that sets its `reserves` attribute.
    fn reserves_delta(
        pool_id: &str,
    ) -> HashMap<String, tycho_common::models::protocol::ProtocolComponentStateDelta> {
        use tycho_common::models::protocol::ProtocolComponentStateDelta;

        HashMap::from([(
            pool_id.to_string(),
            ProtocolComponentStateDelta {
                component_id: pool_id.to_string(),
                updated_attributes: HashMap::from([(
                    "reserves".to_string(),
                    Bytes::from(vec![1u8]),
                )]),
                deleted_attributes: HashSet::new(),
                created_attributes: HashSet::new(),
            },
        )])
    }

    /// Whether `overrides` are `PendingOverrides` that set slot 0 of `account` to `value`.
    fn sets_slot_zero(overrides: &Arc<dyn Any + Send + Sync>, account: &Bytes, value: u8) -> bool {
        overrides
            .downcast_ref::<PendingOverrides>()
            .and_then(|pending| pending.storage.as_ref())
            .and_then(|storage| storage.get(&Address::from_slice(account)))
            .and_then(|slots| slots.get(&U256::ZERO))
            .is_some_and(|slot| *slot == U256::from(value))
    }

    /// Builds a decoder that stores `stored` as `pool_id` and links it to `account`. Adds a
    /// component of `protocol_system` for the pool only when `protocol_system` is `Some`.
    async fn decoder_with_linked_pool(
        pool_id: &str,
        stored: MockProtocolSim,
        account: &Bytes,
        protocol_system: Option<&str>,
    ) -> TychoStreamDecoder<BlockHeader> {
        let decoder = TychoStreamDecoder::<BlockHeader>::new(Chain::Ethereum);
        {
            let mut state = decoder.state.write().await;
            state
                .states
                .insert(pool_id.to_string(), Box::new(stored));
            state
                .contracts_map
                .insert(account.clone(), HashSet::from([pool_id.to_string()]));
            if let Some(protocol_system) = protocol_system {
                state.components.insert(
                    pool_id.to_string(),
                    component_with_protocol_system(pool_id, protocol_system),
                );
            }
        }
        decoder
    }

    /// When one extractor has both a state delta for a pool and a write to an account linked to
    /// that pool, the decoder clones the pool once, applies the delta with the extractor's
    /// component balances, then sets the overrides on that clone.
    #[tokio::test]
    async fn test_apply_deltas_ephemeral_applies_state_delta_before_overrides() {
        use tycho_common::models::protocol::ComponentBalance;

        let pool_id = "0xpool";
        let account = Bytes::from(vec![5u8; 20]);
        let token = Bytes::from(vec![3u8; 20]);
        let mut sequence = mockall::Sequence::new();
        let mut clone = MockProtocolSim::new();
        let expected_token = token.clone();
        clone
            .expect_delta_transition()
            .withf(move |delta, _, balances| {
                delta
                    .updated_attributes
                    .contains_key("reserves") &&
                    balances.component_balances[pool_id][&expected_token] == vec![7u8]
            })
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|_, _, _| Ok(()));
        clone
            .expect_set_pending_overrides()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|_| Ok(()));
        let mut stored = MockProtocolSim::new();
        stored
            .expect_clone_box()
            .times(1)
            .return_once(move || Box::new(clone));
        let decoder =
            decoder_with_linked_pool(pool_id, stored, &account, Some("uniswap_v4_hooks")).await;
        let balance = ComponentBalance::new(
            token.clone(),
            Bytes::from(vec![7u8]),
            7.0,
            Bytes::default(),
            pool_id,
        );
        let pending = HashMap::from([(
            "uniswap_v4_hooks".to_string(),
            BlockAggregatedChanges {
                state_deltas: reserves_delta(pool_id),
                account_deltas: account_write(&account, 1),
                component_balances: HashMap::from([(
                    pool_id.to_string(),
                    HashMap::from([(token, balance)]),
                )]),
                ..Default::default()
            },
        )]);

        let update = decoder
            .apply_deltas_ephemeral(&pending, BlockHeader { number: 10, ..Default::default() })
            .await
            .unwrap();

        assert!(update.states.contains_key(pool_id));
    }

    #[tokio::test]
    async fn test_apply_deltas_ephemeral_reports_the_pending_block_as_the_execution_block() {
        let decoder = setup_decoder(true).await;
        let header = BlockHeader { number: 10, timestamp: 1_000, ..Default::default() };

        let update = decoder
            .apply_deltas_ephemeral(&HashMap::new(), header)
            .await
            .unwrap();

        assert_eq!(update.execution_block, Some(BlockContext::new(10, 1_000)));
    }

    /// When an extractor writes an account linked to a pool of another protocol system, or to a
    /// pool with no component, the decoder neither clones the pool nor sets overrides on it.
    #[rstest]
    #[case::other_protocol_system(Some("fluid_v1"), "vm:curve")]
    #[case::no_component(None, "fluid_v1")]
    #[tokio::test]
    async fn test_apply_deltas_ephemeral_skips_pools_of_other_protocol_systems(
        #[case] pool_protocol_system: Option<&str>,
        #[case] extractor_key: &str,
    ) {
        let account = Bytes::from(vec![6u8; 20]);
        let mut stored = MockProtocolSim::new();
        stored.expect_clone_box().times(0);
        let decoder =
            decoder_with_linked_pool("0xpool", stored, &account, pool_protocol_system).await;
        let pending = HashMap::from([(
            extractor_key.to_string(),
            BlockAggregatedChanges {
                account_deltas: account_write(&account, 1),
                ..Default::default()
            },
        )]);

        let update = decoder
            .apply_deltas_ephemeral(&pending, BlockHeader { number: 10, ..Default::default() })
            .await
            .unwrap();

        assert!(update.states.is_empty());
    }

    /// When two extractors write the same account, linked to one pool of each, each pool takes
    /// only its own extractor's overrides, whatever order the extractors run in.
    #[tokio::test]
    async fn test_apply_deltas_ephemeral_gives_each_pool_its_own_extractors_overrides() {
        let account = Bytes::from(vec![8u8; 20]);
        let pools = [("0xfluid", "fluid_v1", 1u8), ("0xhooked", "uniswap_v4_hooks", 2u8)];
        let decoder = TychoStreamDecoder::<BlockHeader>::new(Chain::Ethereum);
        {
            let mut state = decoder.state.write().await;
            for (pool_id, protocol_system, value) in pools {
                let expected_account = account.clone();
                let mut clone = MockProtocolSim::new();
                clone
                    .expect_delta_transition()
                    .returning(|_, _, _| Ok(()));
                clone
                    .expect_set_pending_overrides()
                    .withf(move |overrides| sets_slot_zero(overrides, &expected_account, value))
                    .times(1)
                    .returning(|_| Ok(()));
                let mut stored = MockProtocolSim::new();
                stored
                    .expect_clone_box()
                    .times(1)
                    .return_once(move || Box::new(clone));
                state
                    .states
                    .insert(pool_id.to_string(), Box::new(stored));
                state.components.insert(
                    pool_id.to_string(),
                    component_with_protocol_system(pool_id, protocol_system),
                );
            }
            state.contracts_map.insert(
                account.clone(),
                pools
                    .map(|(pool_id, ..)| pool_id.to_string())
                    .into(),
            );
        }
        let pending: HashMap<String, BlockAggregatedChanges> = pools
            .into_iter()
            .map(|(_, protocol_system, value)| {
                let changes = BlockAggregatedChanges {
                    account_deltas: account_write(&account, value),
                    ..Default::default()
                };
                (protocol_system.to_string(), changes)
            })
            .collect();

        let update = decoder
            .apply_deltas_ephemeral(&pending, BlockHeader { number: 10, ..Default::default() })
            .await
            .unwrap();

        assert_eq!(update.states.len(), 2);
    }

    /// The decoder links pools by the `pending_deltas` key and ignores
    /// `BlockAggregatedChanges::extractor`.
    #[tokio::test]
    async fn test_apply_deltas_ephemeral_links_pools_by_pending_deltas_key() {
        let pool_id = "0xfluid";
        let account = Bytes::from(vec![6u8; 20]);
        let mut clone = MockProtocolSim::new();
        clone
            .expect_delta_transition()
            .returning(|_, _, _| Ok(()));
        clone
            .expect_set_pending_overrides()
            .times(1)
            .returning(|_| Ok(()));
        let mut stored = MockProtocolSim::new();
        stored
            .expect_clone_box()
            .times(1)
            .return_once(move || Box::new(clone));
        let decoder = decoder_with_linked_pool(pool_id, stored, &account, Some("fluid_v1")).await;
        let pending = HashMap::from([(
            "fluid_v1".to_string(),
            BlockAggregatedChanges {
                extractor: "fluid".to_string(),
                account_deltas: account_write(&account, 1),
                ..Default::default()
            },
        )]);

        let update = decoder
            .apply_deltas_ephemeral(&pending, BlockHeader { number: 10, ..Default::default() })
            .await
            .unwrap();

        assert!(update.states.contains_key(pool_id));
    }

    /// When a pool's own state delta fails, the decoder leaves the pool out of the update, even
    /// when the same extractor writes an account linked to it.
    #[tokio::test]
    async fn test_apply_deltas_ephemeral_leaves_out_a_pool_whose_own_delta_failed() {
        let pool_id = "0xpool";
        let account = Bytes::from(vec![5u8; 20]);
        let mut stored = MockProtocolSim::new();
        stored
            .expect_clone_box()
            .times(1)
            .returning(|| {
                let mut clone = MockProtocolSim::new();
                clone
                    .expect_delta_transition()
                    .returning(|_, _, _| Err(TransitionError::DecodeError("reserves".to_string())));
                Box::new(clone)
            });
        let decoder = decoder_with_linked_pool(pool_id, stored, &account, Some("fluid_v1")).await;
        let pending = HashMap::from([(
            "fluid_v1".to_string(),
            BlockAggregatedChanges {
                state_deltas: reserves_delta(pool_id),
                account_deltas: account_write(&account, 1),
                ..Default::default()
            },
        )]);

        let update = decoder
            .apply_deltas_ephemeral(&pending, BlockHeader { number: 10, ..Default::default() })
            .await
            .unwrap();

        assert!(!update.states.contains_key(pool_id));
    }

    #[test]
    fn test_generate_proxy_token_address() {
        let idx = 1;
        let generated_address =
            generate_proxy_token_address(idx).expect("proxy token address should be valid");
        assert_eq!(generated_address, address!("000000000000000000000000000000001badbabe"));

        let idx = 123456;
        let generated_address =
            generate_proxy_token_address(idx).expect("proxy token address should be valid");
        assert_eq!(generated_address, address!("00000000000000000000000000001e240badbabe"));
    }

    /// A single-block feed message holding one tokenless Uniswap V4 pool whose `hooks` attribute
    /// points at an address no native handler is registered for.
    ///
    /// The component has no tokens and the message no VM storage, so decoding it neither reads
    /// nor writes the process-wide simulation engine and cannot disturb other tests.
    fn hooked_v4_msg() -> FeedMessage<BlockHeader> {
        use tycho_client::feed::synchronizer::{Snapshot, StateSyncMessage};
        use tycho_common::models::protocol::{ProtocolComponent, ProtocolComponentState};

        let id = "0x00000000000000000000000000000000000000000000000000000000000000c4";
        let static_attributes = HashMap::from([
            ("key_lp_fee".to_string(), Bytes::from(500_i32.to_be_bytes().to_vec())),
            ("tick_spacing".to_string(), Bytes::from(60_i32.to_be_bytes().to_vec())),
            (
                "hooks".to_string(),
                Bytes::from_str("0x00000000000000000000000000000000000000c4").unwrap(),
            ),
        ]);
        let attributes = HashMap::from([
            ("liquidity".to_string(), Bytes::from(100_u64.to_be_bytes().to_vec())),
            ("tick".to_string(), Bytes::from(300_i32.to_be_bytes().to_vec())),
            (
                "sqrt_price_x96".to_string(),
                Bytes::from(
                    79228162514264337593543950336_u128
                        .to_be_bytes()
                        .to_vec(),
                ),
            ),
            ("protocol_fees/zero2one".to_string(), Bytes::from(0_u32.to_be_bytes().to_vec())),
            ("protocol_fees/one2zero".to_string(), Bytes::from(0_u32.to_be_bytes().to_vec())),
            ("ticks/60/net_liquidity".to_string(), Bytes::from(400_i128.to_be_bytes().to_vec())),
        ]);

        let snapshot = ComponentWithState {
            state: ProtocolComponentState::new(id, attributes, HashMap::new()),
            component: ProtocolComponent {
                id: id.to_string(),
                static_attributes,
                ..Default::default()
            },
            component_tvl: None,
            entrypoints: Vec::new(),
        };

        let header = BlockHeader { number: 1, timestamp: 1_000, ..Default::default() };
        FeedMessage {
            state_msgs: HashMap::from([(
                "uniswap_v4_hooks".to_string(),
                StateSyncMessage {
                    header: header.clone(),
                    snapshots: Snapshot {
                        states: HashMap::from([(id.to_string(), snapshot)]),
                        vm_storage: HashMap::new(),
                    },
                    deltas: None,
                    removed_components: HashMap::new(),
                },
            )]),
            sync_states: HashMap::from([(
                "uniswap_v4_hooks".to_string(),
                SynchronizerState::Ready(header),
            )]),
        }
    }

    /// A decoder for `chain` that decodes [`hooked_v4_msg`].
    fn hooked_v4_decoder(chain: Chain, context: DecoderContext) -> TychoStreamDecoder<BlockHeader> {
        let mut decoder = TychoStreamDecoder::new(chain);
        decoder.register_decoder_with_context::<crate::evm::protocol::uniswap_v4::state::UniswapV4State>(
            "uniswap_v4_hooks", context
        );
        decoder
    }

    #[tokio::test]
    async fn test_unregistered_hook_is_rejected_off_the_generic_vm_chains() {
        let decoder = hooked_v4_decoder(Chain::Robinhood, DecoderContext::new());

        let Err(StreamDecodeError::Fatal(message)) = decoder.decode(&hooked_v4_msg()).await else {
            panic!("a hooked pool on robinhood must not decode");
        };

        assert!(message.contains("unsupported uniswap v4 hook"), "{message}");
        assert!(message.contains("robinhood"), "{message}");
    }

    #[tokio::test]
    async fn test_decoder_chain_overrides_the_registered_context_chain() {
        let decoder =
            hooked_v4_decoder(Chain::Robinhood, DecoderContext::new().chain(Chain::Ethereum));

        let Err(StreamDecodeError::Fatal(message)) = decoder.decode(&hooked_v4_msg()).await else {
            panic!("the decoder's chain must win over the context's");
        };

        assert!(message.contains("robinhood"), "{message}");
    }

    #[tokio::test]
    async fn test_unregistered_hook_takes_the_generic_path_on_ethereum() {
        let decoder = hooked_v4_decoder(Chain::Ethereum, DecoderContext::new());

        let Err(StreamDecodeError::Fatal(message)) = decoder.decode(&hooked_v4_msg()).await else {
            panic!("the generic VM creator has no balance_owner attribute to work from");
        };

        assert!(!message.contains("unsupported uniswap v4 hook"), "{message}");
        assert!(message.contains("balance_owner"), "{message}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_euler_hook_low_pool_manager_balance() {
        let mut decoder = TychoStreamDecoder::new(Chain::Ethereum);

        decoder.register_decoder_with_context::<crate::evm::protocol::uniswap_v4::state::UniswapV4State>(
            "uniswap_v4_hooks", DecoderContext::new().vm_traces(true)
        );

        let weth = Bytes::from_str("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2").unwrap();
        let teth = Bytes::from_str("0xd11c452fc99cf405034ee446803b6f6c1f6d5ed8").unwrap();
        let tokens = HashMap::from([
            (
                weth.clone(),
                Token::new(&weth, "WETH", 18, 100, &[Some(100_000)], Chain::Ethereum, 100),
            ),
            (
                teth.clone(),
                Token::new(&teth, "tETH", 18, 100, &[Some(100_000)], Chain::Ethereum, 100),
            ),
        ]);

        decoder.set_tokens(tokens.clone()).await;

        let msg = load_test_msg("euler_hook_snapshot");
        let res = decoder
            .decode(&msg)
            .await
            .expect("decode failure");

        let pool_state = res
            .states
            .get("0xc70d7fbd7fcccdf726e02fed78548b40dc52502b097c7a1ee7d995f4d4396134")
            .expect("Couldn't find target pool");
        let amount_out = pool_state
            .get_amount_out(
                BigUint::from_str("1000000000000000000").unwrap(),
                tokens.get(&teth).unwrap(),
                tokens.get(&weth).unwrap(),
            )
            .expect("Get amount out failed");

        assert_eq!(amount_out.amount, BigUint::from_str("1216190190361759119").unwrap());
    }

    /// A single-block feed message carrying `snapshot` as a `uniswap_v4_hooks` component.
    fn pons_feed_message(snapshot: ComponentWithState) -> FeedMessage<BlockHeader> {
        use tycho_client::feed::synchronizer::{Snapshot, StateSyncMessage};

        use crate::evm::protocol::uniswap_v4::pons_fixture;

        FeedMessage {
            state_msgs: HashMap::from([(
                "uniswap_v4_hooks".to_string(),
                StateSyncMessage {
                    header: pons_fixture::header(),
                    snapshots: Snapshot {
                        states: HashMap::from([(pons_fixture::POOL_ID.to_string(), snapshot)]),
                        vm_storage: HashMap::new(),
                    },
                    deltas: None,
                    removed_components: HashMap::new(),
                },
            )]),
            sync_states: HashMap::from([(
                "uniswap_v4_hooks".to_string(),
                SynchronizerState::Ready(pons_fixture::header()),
            )]),
        }
    }

    /// A decoder for Robinhood that knows the fixture pool's two tokens.
    async fn pons_stream_decoder() -> TychoStreamDecoder<BlockHeader> {
        use crate::evm::protocol::uniswap_v4::{
            hooks::hook_handler_creator::initialize_hook_handlers, pons_fixture,
            state::UniswapV4State,
        };

        initialize_hook_handlers().expect("hook handler registration should succeed");
        let mut decoder = TychoStreamDecoder::new(Chain::Robinhood);
        decoder.register_decoder::<UniswapV4State>("uniswap_v4_hooks");
        decoder
            .set_tokens(pons_fixture::tokens())
            .await;
        decoder
    }

    /// The whole stream path on Robinhood: a Pons pool arrives in a snapshot, is emitted as a
    /// `UniswapV4State` carrying the native handler, and quotes the hookless output less the fee
    /// and the tax `registerPool` froze for it.
    #[tokio::test]
    async fn test_pons_pool_decodes_through_the_stream_decoder_on_robinhood() {
        use crate::evm::protocol::uniswap_v4::{
            hooks::pons_v2::hook_handler::PonsV2HookHandler, pons_fixture, state::UniswapV4State,
        };

        let decoder = pons_stream_decoder().await;

        let result = decoder
            .decode(&pons_feed_message(pons_fixture::snapshot()))
            .await
            .expect("decode failure");

        let emitted = result
            .states
            .get(pons_fixture::POOL_ID)
            .expect("the Pons pool must reach consumers");
        let pool = emitted
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .expect("a uniswap_v4_hooks component decodes into a UniswapV4State");
        let handler = pool
            .hook
            .as_ref()
            .expect("a Pons pool must carry a hook handler");
        let pons = handler
            .as_any()
            .downcast_ref::<PonsV2HookHandler>()
            .expect("the registry must hand back the native Pons handler");
        assert_eq!(u32::from(pons.hook_fee_bps()), pons_fixture::HOOK_FEE_BPS);
        assert_eq!(u32::from(pons.creator_tax_bps()), pons_fixture::CREATOR_TAX_BPS);

        let core = pons_fixture::decode_on(pons_fixture::hookless_snapshot(), Chain::Robinhood)
            .await
            .expect("the same pool with no hook must decode too");
        let (xlg, nvda) = (pons_fixture::xlg(), pons_fixture::nvda());
        let amount_in = BigUint::from(10u64).pow(18);
        for (token_in, token_out) in [(&xlg, &nvda), (&nvda, &xlg)] {
            let core_out = core
                .get_amount_out(amount_in.clone(), token_in, token_out)
                .expect("the reference pool quotes one whole token")
                .amount;
            let hooked_out = emitted
                .get_amount_out(amount_in.clone(), token_in, token_out)
                .expect("the emitted pool quotes one whole token")
                .amount;

            let expected = pons_fixture::net_of_hook_take(&core_out);
            assert!(expected < core_out, "the hook must take something out of {core_out}");
            assert_eq!(hooked_out, expected, "{} -> {}", token_in.symbol, token_out.symbol);
        }
    }

    /// The same pool behind a hook with no native handler never reaches consumers, even when the
    /// stream is configured to carry on past a decode failure.
    #[tokio::test]
    async fn test_unknown_hook_component_is_not_emitted_on_robinhood() {
        use crate::evm::protocol::uniswap_v4::pons_fixture;

        let mut decoder = pons_stream_decoder().await;
        decoder.skip_state_decode_failures(true);

        let result = decoder
            .decode(&pons_feed_message(pons_fixture::unknown_hook_snapshot()))
            .await
            .expect("a skipped decode failure is not fatal");

        assert!(
            !result
                .states
                .contains_key(pons_fixture::POOL_ID),
            "a pool whose hook cannot be modelled must not be quoted"
        );
        assert!(result.states.is_empty());
    }

    fn component_with_id(id: &str) -> ComponentWithState {
        use tycho_common::models::protocol::{ProtocolComponent, ProtocolComponentState};

        ComponentWithState {
            state: ProtocolComponentState::new(id, HashMap::new(), HashMap::new()),
            component: ProtocolComponent { id: id.to_string(), ..Default::default() },
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    fn rejects_a(component: &ComponentWithState) -> bool {
        component.component.id != "a"
    }

    fn rejects_b(component: &ComponentWithState) -> bool {
        component.component.id != "b"
    }

    #[test]
    fn test_admits_requires_every_registered_filter() {
        // Two filters on one exchange both apply: the second registration does not replace the
        // first, and a component must pass both. An exchange without filters admits everything.
        let mut decoder = TychoStreamDecoder::<BlockHeader>::new(Chain::Ethereum);
        decoder.register_filter("x", rejects_a);
        decoder.register_filter("x", rejects_b);

        assert!(!decoder.admits("x", &component_with_id("a")));
        assert!(!decoder.admits("x", &component_with_id("b")));
        assert!(decoder.admits("x", &component_with_id("c")));
        assert!(decoder.admits("y", &component_with_id("a")));
    }

    fn header_at(number: u64, timestamp: u64) -> BlockHeader {
        BlockHeader { number, timestamp, ..Default::default() }
    }

    /// A message with one empty state message per entry, each at its own header and sync state.
    fn round_msg(entries: &[(&str, BlockHeader, SynchronizerState)]) -> FeedMessage<BlockHeader> {
        use tycho_client::feed::synchronizer::{Snapshot, StateSyncMessage};

        FeedMessage {
            state_msgs: entries
                .iter()
                .map(|(name, header, _)| {
                    (
                        name.to_string(),
                        StateSyncMessage {
                            header: header.clone(),
                            snapshots: Snapshot {
                                states: HashMap::new(),
                                vm_storage: HashMap::new(),
                            },
                            deltas: None,
                            removed_components: HashMap::new(),
                        },
                    )
                })
                .collect(),
            sync_states: entries
                .iter()
                .map(|(name, _, state)| (name.to_string(), state.clone()))
                .collect(),
        }
    }

    /// Decodes a fresh `round_msg(entries)` 20 times and returns the block of each update. Each
    /// message has its own `HashMap` seed, so the iteration order of its streams varies.
    async fn decoded_blocks(entries: &[(&str, BlockHeader, SynchronizerState)]) -> HashSet<u64> {
        let decoder = TychoStreamDecoder::<BlockHeader>::new(Chain::Ethereum);
        let mut blocks = HashSet::new();
        for _ in 0..20 {
            let update = decoder
                .decode(&round_msg(entries))
                .await
                .expect("decode failed");
            blocks.insert(update.block_number);
        }
        blocks
    }

    /// A stream far behind the tip, such as one replaying an extractor that is still syncing,
    /// must not set the block of the update.
    #[tokio::test]
    async fn test_decode_with_stream_behind_tip() {
        let tip = header_at(2_000, 24_000);
        let behind = header_at(1_000, 12_000);

        let blocks = decoded_blocks(&[
            ("uniswap_v2", tip.clone(), SynchronizerState::Ready(tip)),
            ("ekubo_v3", behind.clone(), SynchronizerState::Stale(behind)),
        ])
        .await;

        assert_eq!(blocks, HashSet::from([2_000]));
    }

    /// With no Ready stream, the update takes the newest header in the message.
    #[tokio::test]
    async fn test_decode_without_ready_stream() {
        let newer = header_at(2_000, 24_000);
        let older = header_at(1_000, 12_000);

        let blocks = decoded_blocks(&[
            ("uniswap_v2", newer.clone(), SynchronizerState::Delayed(newer)),
            ("ekubo_v3", older.clone(), SynchronizerState::Stale(older)),
        ])
        .await;

        assert_eq!(blocks, HashSet::from([2_000]));
    }

    /// A Ready stream's revert wins over another Ready stream's new block.
    #[tokio::test]
    async fn test_decode_ready_revert_and_new_block() {
        let revert = BlockHeader { revert: true, ..header_at(98, 1_176) };
        let next = header_at(101, 1_212);

        let blocks = decoded_blocks(&[
            ("uniswap_v2", revert.clone(), SynchronizerState::Ready(revert)),
            ("ekubo_v3", next.clone(), SynchronizerState::Ready(next)),
        ])
        .await;

        assert_eq!(blocks, HashSet::from([98]));
    }

    /// Ready streams reverting to different blocks: the deepest revert sets the block.
    #[tokio::test]
    async fn test_decode_ready_reverts_of_different_depths() {
        let deep = BlockHeader { revert: true, ..header_at(97, 1_164) };
        let shallow = BlockHeader { revert: true, ..header_at(99, 1_188) };

        let blocks = decoded_blocks(&[
            ("uniswap_v2", shallow.clone(), SynchronizerState::Ready(shallow)),
            ("ekubo_v3", deep.clone(), SynchronizerState::Ready(deep)),
        ])
        .await;

        assert_eq!(blocks, HashSet::from([97]));
    }
}
