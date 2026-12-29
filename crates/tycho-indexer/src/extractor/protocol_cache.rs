use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use async_trait::async_trait;
use chrono::{Local, NaiveDateTime};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, instrument, warn};
use tycho_common::{
    models::{
        protocol::{ProtocolComponent, QualityRange},
        token::Token,
        Address, Chain, ComponentId,
    },
    storage::{ProtocolGateway, StorageError},
    Bytes,
};
use tycho_storage::postgres::InstanceId;

#[async_trait]
pub trait ProtocolDataCache: Send + Sync {
    async fn get_token_prices<'a>(
        &'a self,
        addresses: &'a [Bytes],
    ) -> Result<Vec<Option<f64>>, StorageError>;

    async fn get_tokens<'a>(
        &'a self,
        addresses: &'a [Bytes],
    ) -> Result<Vec<Option<Token>>, StorageError>;

    async fn has_token(&self, addresses: &[Address]) -> Vec<bool>;

    async fn add_tokens<T: IntoIterator<Item = Token> + Send + Sync>(
        &self,
        tokens: T,
    ) -> Result<(), StorageError>;

    async fn get_protocol_components<'a>(
        &'a self,
        system: &'a str,
        component_ids: &'a [ComponentId],
    ) -> Result<HashMap<ComponentId, ProtocolComponent>, StorageError>;

    async fn add_components<T: IntoIterator<Item = ProtocolComponent> + Send + Sync>(
        &self,
        components: T,
    ) -> Result<(), StorageError>;

    /// Adds the components whose protocol has `instance` as its unit. Other components are
    /// skipped. Fails with `Unexpected`, and adds nothing, when the protocol of a component has
    /// no instance in the cache.
    async fn add_instance_components<T: IntoIterator<Item = ProtocolComponent> + Send + Sync>(
        &self,
        instance: InstanceId,
        components: T,
    ) -> Result<(), StorageError>;
}

/// Longest time a background price refresh may take before it is abandoned.
const PRICE_REFRESH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The components of the active instance of each protocol.
#[derive(Default)]
struct ProtocolComponentStore {
    by_system: HashMap<String, HashMap<ComponentId, ProtocolComponent>>,
    /// The protocol system and the id of each component whose id has an uppercase letter, by the
    /// lowercase id. Most ids have none, so `by_system` finds them without a second copy of every
    /// id. An entry can outlive its component, so check it with `holds`.
    mixed_case: HashMap<String, (String, ComponentId)>,
}

impl ProtocolComponentStore {
    fn insert(&mut self, component: ProtocolComponent) {
        let lowercase = component.id.to_ascii_lowercase();
        if lowercase != component.id {
            let live = self
                .mixed_case
                .get(&lowercase)
                .is_some_and(|(system, id)| self.holds(system, id));
            if !live {
                self.mixed_case
                    .insert(lowercase, (component.protocol_system.clone(), component.id.clone()));
            }
        }
        self.by_system
            .entry(component.protocol_system.clone())
            .or_default()
            .insert(component.id.clone(), component);
    }

    /// The `ids` that a protocol other than `system` has, with that protocol. Without the ids that
    /// `system` has itself.
    fn held_by_others<'a>(
        &self,
        system: &str,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<ComponentId, String> {
        ids.into_iter()
            .filter(|id| !self.holds(system, id))
            .filter_map(|id| {
                let holder = self.other_holder(system, id)?;
                Some((id.to_string(), holder.to_string()))
            })
            .collect()
    }

    fn holds(&self, system: &str, id: &str) -> bool {
        self.by_system
            .get(system)
            .is_some_and(|components| components.contains_key(id))
    }

    /// The protocol other than `system` that has a component with `id`, ignoring case.
    fn other_holder(&self, system: &str, id: &str) -> Option<&str> {
        let id = id.to_ascii_lowercase();
        self.by_system
            .iter()
            .find(|(other, components)| *other != system && components.contains_key(&id))
            .map(|(other, _)| other)
            .or_else(|| {
                let (other, id) = self.mixed_case.get(&id)?;
                (other != system && self.holds(other, id)).then_some(other)
            })
            .map(String::as_str)
    }
}

#[derive(Clone)]
pub struct ProtocolMemoryCache {
    chain: Chain,
    tokens: Arc<RwLock<HashMap<Bytes, Token>>>,
    token_prices: Arc<RwLock<TokenPrices>>,
    components: Arc<RwLock<ProtocolComponentStore>>,
    instances: HashMap<String, InstanceId>,
    max_price_age: chrono::Duration,
    gateway: Arc<dyn ProtocolGateway + Send + Sync>,
    /// Held while a price refresh runs, so that at most one runs at a time.
    price_refresh: Arc<Mutex<()>>,
}

#[derive(Default)]
struct TokenPrices {
    prices: HashMap<Bytes, f64>,
    /// `None` until the first load.
    last_price_update: Option<NaiveDateTime>,
}

impl ProtocolMemoryCache {
    /// `instances` maps each protocol to its active instance at startup: the instance whose
    /// components `add_instance_components` adds.
    pub fn new(
        chain: Chain,
        max_price_age: chrono::Duration,
        gateway: Arc<dyn ProtocolGateway + Send + Sync>,
        instances: HashMap<String, InstanceId>,
    ) -> Self {
        Self {
            chain,
            max_price_age,
            gateway,
            tokens: Arc::new(RwLock::new(HashMap::new())),
            components: Arc::new(RwLock::new(ProtocolComponentStore::default())),
            instances,
            token_prices: Arc::new(RwLock::new(TokenPrices::default())),
            price_refresh: Arc::new(Mutex::new(())),
        }
    }

    #[instrument(skip_all)]
    pub async fn populate(&self) -> Result<(), StorageError> {
        let mut n_tokens = 0;
        let mut n_components = 0;
        {
            let mut cached_tokens = self.tokens.write().await;
            self.gateway
                .get_tokens(self.chain, None, QualityRange::None(), None, None)
                .await?
                .entity
                .into_iter()
                .for_each(|t| {
                    n_tokens += 1;
                    cached_tokens.insert(t.address.clone(), t);
                });
        }
        {
            let mut cached_components = self.components.write().await;
            self.gateway
                .get_protocol_components(&self.chain, None, None, None, None)
                .await?
                .entity
                .into_iter()
                .for_each(|pc| {
                    n_components += 1;
                    cached_components.insert(pc);
                });
        }
        let n_prices = self.update_prices_cache().await?;
        info!(?n_tokens, ?n_components, ?n_prices, "ProtocolCachePopulated");
        Ok(())
    }

    /// Loads all token prices of the chain and replaces the cached prices.
    ///
    /// Takes the write lock only to swap the prices: readers keep the old prices during the
    /// load.
    #[instrument(skip_all)]
    async fn update_prices_cache(&self) -> Result<usize, StorageError> {
        let prices = self
            .gateway
            .get_token_prices(&self.chain)
            .await?;
        let n_fetched = prices.len();
        let old_prices = {
            let mut token_prices = self.token_prices.write().await;
            debug!(last_price_update = ?token_prices.last_price_update, ?n_fetched, resource = "prices", "CacheMiss");
            token_prices.last_price_update = Some(Local::now().naive_utc());
            std::mem::replace(&mut token_prices.prices, prices)
        };
        // Free the old prices after the write lock is released.
        drop(old_prices);
        Ok(n_fetched)
    }

    /// Refreshes the token prices on a new task, so the caller does not wait for the load.
    /// Does nothing when a refresh already runs. A refresh that fails or takes longer than
    /// [`PRICE_REFRESH_TIMEOUT`] logs a warning; the next call that finds the prices too old
    /// starts a new one.
    fn spawn_price_refresh(&self) {
        let Ok(running) = self
            .price_refresh
            .clone()
            .try_lock_owned()
        else {
            return;
        };
        let cache = self.clone();
        tokio::spawn(async move {
            match tokio::time::timeout(PRICE_REFRESH_TIMEOUT, cache.update_prices_cache()).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => warn!(%error, "Token price refresh failed"),
                Err(_) => warn!(
                    timeout_s = PRICE_REFRESH_TIMEOUT.as_secs(),
                    "Token price refresh timed out"
                ),
            }
            drop(running);
        });
    }

    /// Returns the time since the last price load, or `None` before the first load.
    pub async fn price_age(&self) -> Option<chrono::Duration> {
        let last_update = self
            .token_prices
            .read()
            .await
            .last_price_update?;
        Some(
            Local::now()
                .naive_utc()
                .signed_duration_since(last_update),
        )
    }

    /// Returns the number of cached tokens.
    pub async fn token_count(&self) -> usize {
        self.tokens.read().await.len()
    }

    /// Returns the number of cached protocol components, over all protocol systems.
    pub async fn component_count(&self) -> usize {
        self.components
            .read()
            .await
            .by_system
            .values()
            .map(HashMap::len)
            .sum()
    }

    /// Adds the `new` components of `system`, and returns the `changed` ids that another protocol
    /// has, with that protocol. Those are not added. Ignores case. An id that `system` has already
    /// is never returned. `changed` includes the ids of `new`.
    ///
    /// The check and the add are one step, so of two extractors that send one id at the same time
    /// only the first gets it.
    ///
    /// shortcut: a process sees only what it loaded at startup and streamed itself. Two processes
    /// can pick a different first extractor, and a follower misses the components a leader stores
    /// while the follower does not stream them. Reload the components when a follower opens such a
    /// stream or takes over, once a second process can start on the instance tables.
    pub async fn claim_components(
        &self,
        system: &str,
        changed: &HashSet<&str>,
        new: Vec<ProtocolComponent>,
    ) -> HashMap<ComponentId, String> {
        if changed.is_empty() {
            return HashMap::new();
        }
        let ids = changed.iter().copied();
        // Most blocks bring no new component. See `add_tokens` for the write lock.
        if new.is_empty() {
            return self
                .components
                .read()
                .await
                .held_by_others(system, ids);
        }
        let mut cached = self.components.write().await;
        let taken = cached.held_by_others(system, ids);
        for component in new {
            if !taken.contains_key(&component.id) {
                cached.insert(component);
            }
        }
        taken
    }

    /// Removes the components `ids` of `system`, whose creations a revert undid, so that another
    /// protocol can have the ids.
    pub async fn release_components<'a>(
        &self,
        system: &str,
        ids: impl IntoIterator<Item = &'a ComponentId>,
    ) {
        let mut cached = self.components.write().await;
        let Some(components) = cached.by_system.get_mut(system) else { return };
        for id in ids {
            components.remove(id);
        }
    }
}

#[async_trait]
impl ProtocolDataCache for ProtocolMemoryCache {
    async fn get_token_prices<'a>(
        &'a self,
        addresses: &'a [Bytes],
    ) -> Result<Vec<Option<f64>>, StorageError> {
        match self.price_age().await {
            // No prices loaded yet, so there are no prices to answer with during the load.
            None => {
                self.update_prices_cache().await?;
            }
            Some(age) if age > self.max_price_age => self.spawn_price_refresh(),
            Some(_) => {}
        }
        let mut res = Vec::with_capacity(addresses.len());
        let inner = self.token_prices.read().await;
        for addr in addresses.iter() {
            res.push(inner.prices.get(addr).copied());
        }
        Ok(res)
    }

    #[instrument(skip_all, fields(n_addresses=addresses.len()))]
    async fn get_tokens<'a>(
        &'a self,
        addresses: &'a [Bytes],
    ) -> Result<Vec<Option<Token>>, StorageError> {
        let missing = {
            let cached_tokens = self.tokens.read().await;
            addresses
                .iter()
                .filter(|&a| !cached_tokens.contains_key(a))
                .collect::<Vec<_>>()
        };
        if !missing.is_empty() {
            let mut cached_tokens = self.tokens.write().await;
            let mut n_fetched = 0;
            self.gateway
                .get_tokens(self.chain, Some(&missing), QualityRange::None(), None, None)
                .await?
                .entity
                .into_iter()
                .for_each(|t| {
                    n_fetched += 1;
                    cached_tokens.insert(t.address.clone(), t);
                });
            debug!(n_missing = missing.len(), n_fetched, resource = "token", "CacheMiss");
        }
        let cached_tokens = self.tokens.read().await;
        Ok(addresses
            .iter()
            .map(|addr| cached_tokens.get(addr).cloned())
            .collect::<Vec<_>>())
    }

    #[instrument(skip_all, fields(n_addresses = addresses.len()))]
    async fn has_token(&self, addresses: &[Address]) -> Vec<bool> {
        let guard = self.tokens.read().await;
        addresses
            .iter()
            .map(|address| guard.contains_key(address))
            .collect()
    }

    #[instrument(skip_all)]
    async fn add_tokens<T: IntoIterator<Item = Token> + Send + Sync>(
        &self,
        tokens: T,
    ) -> Result<(), StorageError> {
        let tokens = tokens
            .into_iter()
            .map(|t| (t.address.clone(), t))
            .collect::<Vec<_>>();
        // Most blocks bring no new token. Taking the write lock anyway would queue this
        // extractor behind any reader, and every later reader behind it.
        if tokens.is_empty() {
            return Ok(());
        }
        self.tokens.write().await.extend(tokens);
        Ok(())
    }

    #[instrument(skip_all, fields(n_component_ids=component_ids.len()))]
    async fn get_protocol_components<'a>(
        &'a self,
        system: &'a str,
        component_ids: &'a [ComponentId],
    ) -> Result<HashMap<ComponentId, ProtocolComponent>, StorageError> {
        let empty = HashMap::new();
        let missing = {
            let guard = self.components.read().await;
            let cached_components = guard
                .by_system
                .get(system)
                .unwrap_or(&empty);
            component_ids
                .iter()
                .filter(|&id| !cached_components.contains_key(id))
                .collect::<Vec<_>>()
        };
        if !missing.is_empty() {
            let mut guard = self.components.write().await;
            let mut n_fetched = 0;
            self.gateway
                .get_protocol_components(
                    &self.chain,
                    Some(system.to_string()),
                    Some(
                        &missing
                            .iter()
                            .map(|id| id.as_str())
                            .collect::<Vec<_>>(),
                    ),
                    None,
                    None,
                )
                .await?
                .entity
                .into_iter()
                .for_each(|c| {
                    n_fetched += 1;
                    guard.insert(c);
                });
            debug!(n_missing = missing.len(), n_fetched, resource = "component", "CacheMiss");
        }
        let guard = self.components.read().await;
        let cached_components = guard
            .by_system
            .get(system)
            .unwrap_or(&empty);
        Ok(component_ids
            .iter()
            .filter_map(|id| cached_components.get(id).cloned())
            .map(|c| (c.id.clone(), c))
            .collect())
    }

    #[instrument(skip_all)]
    async fn add_components<T: IntoIterator<Item = ProtocolComponent> + Send + Sync>(
        &self,
        components: T,
    ) -> Result<(), StorageError> {
        let components = components
            .into_iter()
            .collect::<Vec<_>>();
        // See `add_tokens`: skip the write lock when there is nothing to add.
        if components.is_empty() {
            return Ok(());
        }
        let mut guard = self.components.write().await;
        components
            .into_iter()
            .for_each(|pc| guard.insert(pc));
        Ok(())
    }

    async fn add_instance_components<T: IntoIterator<Item = ProtocolComponent> + Send + Sync>(
        &self,
        instance: InstanceId,
        components: T,
    ) -> Result<(), StorageError> {
        let components = components
            .into_iter()
            .collect::<Vec<_>>();
        if let Some(pc) = components.iter().find(|pc| {
            !self
                .instances
                .contains_key(&pc.protocol_system)
        }) {
            return Err(StorageError::Unexpected(format!(
                "protocol {} has no instance in the protocol cache",
                pc.protocol_system
            )));
        }
        let mut guard = self.components.write().await;
        let mut n_skipped = 0;
        components.into_iter().for_each(|pc| {
            if self.instances.get(&pc.protocol_system) == Some(&instance) {
                guard.insert(pc);
            } else {
                n_skipped += 1;
            }
        });
        if n_skipped > 0 {
            debug!(n_skipped, ?instance, "SkippedComponentsOfOtherInstances");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use mockall::predicate::*;
    use tycho_common::{models::ChangeType, storage::WithTotal};

    use super::*;
    use crate::testing::MockGateway;

    #[tokio::test]
    async fn test_get_token_prices() {
        let chain = Chain::Ethereum;
        let max_price_age = Duration::seconds(60);
        let mut gateway = MockGateway::new();

        let token_prices = prices();
        gateway
            .expect_get_token_prices()
            .with(eq(chain))
            .times(1)
            .return_once(move |_| Box::pin(async move { Ok(token_prices.clone()) }));

        let cache =
            ProtocolMemoryCache::new(chain, max_price_age, Arc::new(gateway), HashMap::new());

        let addresses = &[Bytes::from("0x01"), Bytes::from("0x02")];
        let prices = cache
            .get_token_prices(addresses)
            .await
            .unwrap();

        assert_eq!(prices, vec![Some(1.0), Some(2.0)]);
    }

    #[tokio::test]
    async fn test_empty_adds_do_not_wait_for_readers() {
        let cache = ProtocolMemoryCache::new(
            Chain::Ethereum,
            Duration::seconds(60),
            Arc::new(MockGateway::new()),
            HashMap::new(),
        );
        let wait = std::time::Duration::from_millis(100);

        let tokens_reader = cache.tokens.read().await;
        let components_reader = cache.components.read().await;

        tokio::time::timeout(wait, cache.add_tokens(Vec::<Token>::new()))
            .await
            .expect("empty add_tokens waited for a reader")
            .unwrap();
        tokio::time::timeout(wait, cache.add_components(Vec::<ProtocolComponent>::new()))
            .await
            .expect("empty add_components waited for a reader")
            .unwrap();

        drop((tokens_reader, components_reader));
    }

    #[tokio::test]
    async fn test_old_prices_are_served_during_refresh() {
        let chain = Chain::Ethereum;
        let (release_load, load_released) = tokio::sync::oneshot::channel::<()>();
        let load_released = std::sync::Mutex::new(Some(load_released));
        // Counted here, not with `times`: a mock panic inside the refresh task would be lost.
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut gateway = MockGateway::new();
        let counted_loads = loads.clone();
        gateway
            .expect_get_token_prices()
            .with(eq(chain))
            .returning(move |_| {
                counted_loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let load_released = load_released.lock().unwrap().take();
                Box::pin(async move {
                    if let Some(load_released) = load_released {
                        load_released.await.unwrap();
                    }
                    Ok(HashMap::from([(Bytes::from("0x01"), 10.0)]))
                })
            });
        let cache = ProtocolMemoryCache::new(
            chain,
            Duration::seconds(60),
            Arc::new(gateway),
            HashMap::new(),
        );
        {
            let mut token_prices = cache.token_prices.write().await;
            token_prices.prices = prices();
            token_prices.last_price_update =
                Some(Local::now().naive_utc() - Duration::seconds(120));
        }
        let addresses = &[Bytes::from("0x01")];
        let wait = std::time::Duration::from_millis(100);

        // The prices are too old: the call starts a refresh and answers with the old prices.
        let during_load = tokio::time::timeout(wait, cache.get_token_prices(addresses))
            .await
            .expect("get_token_prices waited for the price load")
            .unwrap();
        // A second call during the load does not start a second refresh.
        let second = tokio::time::timeout(wait, cache.get_token_prices(addresses))
            .await
            .expect("get_token_prices waited for the price load")
            .unwrap();
        release_load.send(()).unwrap();
        let after_load = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let prices = cache
                    .get_token_prices(addresses)
                    .await
                    .unwrap();
                if prices == vec![Some(10.0)] {
                    return prices;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the refresh did not replace the prices");

        assert_eq!(during_load, vec![Some(1.0)]);
        assert_eq!(second, vec![Some(1.0)]);
        assert_eq!(after_load, vec![Some(10.0)]);
        assert_eq!(loads.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_entry_counts() {
        let cache = ProtocolMemoryCache::new(
            Chain::Ethereum,
            Duration::seconds(60),
            Arc::new(MockGateway::new()),
            HashMap::new(),
        );
        let mut other_system = components()[0].clone();
        other_system.protocol_system = "sys2".to_string();

        cache
            .add_tokens(tokens())
            .await
            .unwrap();
        cache
            .add_components(
                components()
                    .into_iter()
                    .chain([other_system]),
            )
            .await
            .unwrap();

        assert_eq!(cache.token_count().await, 2);
        assert_eq!(cache.component_count().await, 3);
    }

    fn prices() -> HashMap<Bytes, f64> {
        HashMap::from([(Bytes::from("0x01"), 1.0), (Bytes::from("0x02"), 2.0)])
    }

    #[tokio::test]
    async fn test_get_tokens() {
        let chain = Chain::Ethereum;
        let max_price_age = Duration::seconds(60);
        let mut gateway = MockGateway::new();

        let tokens = tokens();
        let ret_tokens = tokens.clone();
        gateway
            .expect_get_tokens()
            .return_once(|_, _, _, _, _| {
                Box::pin(async move { Ok(WithTotal { entity: ret_tokens, total: Some(2) }) })
            });
        let cache =
            ProtocolMemoryCache::new(chain, max_price_age, Arc::new(gateway), HashMap::new());

        let addresses = tokens
            .iter()
            .map(|t| t.address.clone())
            .collect::<Vec<_>>();
        let cached_tokens = cache
            .get_tokens(&addresses)
            .await
            .unwrap();

        assert_eq!(cached_tokens.len(), 2);
        assert_eq!(
            cached_tokens[0]
                .as_ref()
                .unwrap()
                .address,
            Bytes::from("0x01")
        );
        assert_eq!(
            cached_tokens[1]
                .as_ref()
                .unwrap()
                .address,
            Bytes::from("0x02")
        );
    }

    fn tokens() -> Vec<Token> {
        vec![
            Token::new(&Bytes::from("0x01"), "T1", 18, 0, &[None], Chain::Ethereum, 100),
            Token::new(&Bytes::from("0x02"), "T2", 18, 0, &[None], Chain::Ethereum, 100),
        ]
    }

    fn components() -> Vec<ProtocolComponent> {
        vec![
            ProtocolComponent::new(
                "component1",
                "sys1",
                "pool1",
                Chain::Ethereum,
                Vec::new(),
                Vec::new(),
                HashMap::new(),
                ChangeType::Creation,
                Bytes::default(),
                NaiveDateTime::default(),
            ),
            ProtocolComponent::new(
                "component2",
                "sys1",
                "pool1",
                Chain::Ethereum,
                Vec::new(),
                Vec::new(),
                HashMap::new(),
                ChangeType::Creation,
                Bytes::default(),
                NaiveDateTime::default(),
            ),
        ]
    }

    fn component_of(id: &str, system: &str) -> ProtocolComponent {
        ProtocolComponent::new(
            id,
            system,
            "pool1",
            Chain::Ethereum,
            Vec::new(),
            Vec::new(),
            HashMap::new(),
            ChangeType::Creation,
            Bytes::default(),
            NaiveDateTime::default(),
        )
    }

    fn empty_cache() -> ProtocolMemoryCache {
        ProtocolMemoryCache::new(
            Chain::Ethereum,
            Duration::seconds(60),
            Arc::new(MockGateway::new()),
            HashMap::new(),
        )
    }

    #[rstest::rstest]
    #[case::same_case("0xab", "0xab")]
    #[case::stored_in_mixed_case("0xAb", "0xab")]
    #[case::sent_in_mixed_case("0xab", "0xAb")]
    #[tokio::test]
    async fn test_claim_components_refuses_an_id_of_another_protocol(
        #[case] stored: &str,
        #[case] sent: &str,
    ) {
        let cache = empty_cache();
        cache
            .add_components([component_of(stored, "old")])
            .await
            .unwrap();
        let new = vec![component_of(sent, "new"), component_of("0xcd", "new")];

        let taken = cache
            .claim_components("new", &HashSet::from([sent, "0xcd"]), new)
            .await;

        assert_eq!(taken, HashMap::from([(sent.to_string(), "old".to_string())]));
        let components = cache.components.read().await;
        assert!(components.holds("new", "0xcd"));
        assert!(!components.holds("new", sent));
    }

    #[tokio::test]
    async fn test_claim_components_keeps_an_id_the_protocol_has_already() {
        let cache = empty_cache();
        cache
            .add_components([component_of("0xab", "old"), component_of("0xab", "new")])
            .await
            .unwrap();

        let taken = cache
            .claim_components("new", &HashSet::from(["0xab"]), vec![])
            .await;

        assert!(taken.is_empty(), "{taken:?}");
    }

    #[tokio::test]
    async fn test_a_claimed_id_belongs_to_its_protocol_until_released() {
        let cache = empty_cache();
        let id = "0xAb".to_string();
        let changed = HashSet::from([id.as_str()]);
        let claim =
            |system| cache.claim_components(system, &changed, vec![component_of("0xAb", system)]);

        assert!(claim("a").await.is_empty());
        assert_eq!(claim("b").await, HashMap::from([(id.clone(), "a".to_string())]));

        cache
            .release_components("b", [&id])
            .await;
        assert_eq!(claim("b").await.len(), 1, "b has nothing to release");
        cache
            .release_components("a", [&id])
            .await;
        assert!(claim("b").await.is_empty());
        assert_eq!(claim("a").await, HashMap::from([(id.clone(), "b".to_string())]));
    }

    #[rstest::rstest]
    #[case::lowercase("0xab")]
    #[case::other_mixed_case("0xaB")]
    #[tokio::test]
    async fn test_release_of_one_spelling_keeps_the_other(#[case] released: &str) {
        let cache = empty_cache();
        cache
            .add_components([component_of("0xAb", "a"), component_of(released, "a")])
            .await
            .unwrap();

        cache
            .release_components("a", [&released.to_string()])
            .await;

        let taken = cache
            .claim_components("b", &HashSet::from(["0xab"]), vec![])
            .await;
        assert_eq!(taken, HashMap::from([("0xab".to_string(), "a".to_string())]));
    }

    #[tokio::test]
    async fn test_add_instance_components_adds_to_the_unit() {
        let cache = ProtocolMemoryCache::new(
            Chain::Ethereum,
            Duration::seconds(60),
            Arc::new(MockGateway::new()),
            HashMap::from([("vm:curve".to_string(), InstanceId(1))]),
        );

        cache
            .add_instance_components(InstanceId(1), [component_of("a", "vm:curve")])
            .await
            .unwrap();

        let components = cache.components.read().await;
        assert!(components.by_system["vm:curve"].contains_key("a"));
    }

    #[tokio::test]
    async fn test_add_instance_components_skips_other_instances() {
        let cache = ProtocolMemoryCache::new(
            Chain::Ethereum,
            Duration::seconds(60),
            Arc::new(MockGateway::new()),
            HashMap::from([("vm:curve".to_string(), InstanceId(1))]),
        );

        cache
            .add_instance_components(InstanceId(2), [component_of("a", "vm:curve")])
            .await
            .unwrap();

        assert_eq!(cache.component_count().await, 0);
    }

    #[tokio::test]
    async fn test_add_instance_components_fails_for_a_protocol_without_an_instance() {
        let cache = ProtocolMemoryCache::new(
            Chain::Ethereum,
            Duration::seconds(60),
            Arc::new(MockGateway::new()),
            HashMap::from([("vm:curve".to_string(), InstanceId(1))]),
        );

        let res = cache
            .add_instance_components(
                InstanceId(1),
                [component_of("a", "vm:curve"), component_of("b", "uniswap_v4")],
            )
            .await;

        assert!(matches!(res, Err(StorageError::Unexpected(_))), "{res:?}");
        assert_eq!(cache.component_count().await, 0);
    }

    #[tokio::test]
    async fn test_add_instance_components_fails_with_an_empty_map() {
        let cache = ProtocolMemoryCache::new(
            Chain::Ethereum,
            Duration::seconds(60),
            Arc::new(MockGateway::new()),
            HashMap::new(),
        );

        let res = cache
            .add_instance_components(InstanceId(1), [component_of("a", "vm:curve")])
            .await;

        assert!(matches!(res, Err(StorageError::Unexpected(_))), "{res:?}");
        assert_eq!(cache.component_count().await, 0);
    }

    #[tokio::test]
    async fn test_get_protocol_components() {
        let chain = Chain::Ethereum;
        let max_price_age = Duration::seconds(60);
        let mut gateway = MockGateway::new();

        let components = components();
        let ret_components = components.clone();
        gateway
            .expect_get_protocol_components()
            .return_once(move |_, _, _, _, _| {
                Box::pin(async { Ok(WithTotal { entity: ret_components, total: Some(10) }) })
            });

        let cache =
            ProtocolMemoryCache::new(chain, max_price_age, Arc::new(gateway), HashMap::new());
        let component_ids = components
            .iter()
            .map(|c| c.id.clone())
            .collect::<Vec<_>>();
        let cached_components = cache
            .get_protocol_components("sys1", &component_ids)
            .await
            .unwrap();

        assert_eq!(cached_components.len(), 2);
        assert!(cached_components.contains_key("component1"));
        assert!(cached_components.contains_key("component2"));
    }

    #[tokio::test]
    async fn test_populate() {
        let chain = Chain::Ethereum;
        let max_price_age = Duration::seconds(60);
        let mut gateway = MockGateway::new();
        gateway
            .expect_get_tokens()
            .return_once(|_, _, _, _, _| {
                Box::pin(async { Ok(WithTotal { entity: tokens(), total: Some(2) }) })
            });
        gateway
            .expect_get_protocol_components()
            .return_once(|_, _, _, _, _| {
                Box::pin(async { Ok(WithTotal { entity: components(), total: Some(10) }) })
            });
        gateway
            .expect_get_token_prices()
            .with(eq(chain))
            .times(1)
            .return_once(|_| Box::pin(async { Ok(prices()) }));
        let exp_tokens = tokens()
            .into_iter()
            .map(|t| (t.address.clone(), t))
            .collect();
        let exp_prices = prices();
        let mut exp_components: HashMap<String, HashMap<ComponentId, ProtocolComponent>> =
            HashMap::new();
        components().into_iter().for_each(|pc| {
            exp_components
                .entry(pc.protocol_system.clone())
                .or_default()
                .insert(pc.id.clone(), pc);
        });
        let cache =
            ProtocolMemoryCache::new(chain, max_price_age, Arc::new(gateway), HashMap::new());

        cache.populate().await.unwrap();

        let cached_tokens = cache.tokens.read().await.clone();
        assert_eq!(cached_tokens, exp_tokens);
        let cached_prices = cache
            .token_prices
            .read()
            .await
            .prices
            .clone();
        assert_eq!(cached_prices, exp_prices);
        let cached_components = cache.components.read().await;
        assert_eq!(cached_components.by_system, exp_components);
    }
}
