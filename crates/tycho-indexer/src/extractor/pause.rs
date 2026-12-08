//! Admin pauses known to this process, re-read from the pause table every [`REFRESH_INTERVAL`].
//!
//! An admin call writes only the pause table, and reaches only one of the processes that serve
//! clients. Each process therefore re-reads the table and keeps its own [`PauseRegistry`].

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, RwLock},
    time::Duration,
};

use tokio::{
    sync::watch,
    time::{interval_at, Instant, MissedTickBehavior},
};
use tracing::{info, warn};
use tycho_common::{
    models::{
        blockchain::BlockAggregatedChanges,
        protocol::{ComponentPause, PauseEvent},
        Chain, ComponentId, ProtocolSystem,
    },
    storage::{ComponentPauseGateway, StorageError},
};

/// How often [`PauseRefresher`] re-reads the pause table.
const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// The admin pauses this process knows of: the paused components of each protocol system, and
/// the pause events not yet sent to clients.
///
/// Events are queued only for the protocol systems this process extracts, since only their
/// extractors send events to clients.
#[derive(Debug, Default)]
pub struct PauseRegistry {
    systems: HashMap<ProtocolSystem, SystemPauses>,
    extracted_systems: HashSet<ProtocolSystem>,
}

/// The admin pause registry of this process and a receiver notified after each refresh that
/// changes a paused set. Only [`PauseRefresher::watch`] builds one, so the receiver always
/// belongs to the registry's refresher.
#[derive(Debug)]
pub struct PauseWatch {
    /// The admin pauses of this process.
    registry: Arc<RwLock<PauseRegistry>>,
    /// Notified after each refresh that changes a paused set.
    changes: watch::Receiver<()>,
}

impl PauseWatch {
    /// The admin pauses of this process.
    pub fn registry(&self) -> &Arc<RwLock<PauseRegistry>> {
        &self.registry
    }

    /// Returns a receiver that is notified after each refresh that changes a paused set.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changes.clone()
    }
}

#[derive(Debug, Default)]
struct SystemPauses {
    /// Components paused right now.
    paused: HashSet<ComponentId>,
    /// Events not yet sent to clients, oldest first.
    pending: VecDeque<PauseEvent>,
}

impl PauseRegistry {
    /// Builds the registry from the pauses in effect on `chain`. Later refreshes queue events
    /// for `extracted_systems`; the loaded pauses queue none, since they started before this
    /// process did.
    ///
    /// # Errors
    /// Returns the storage error if the pauses cannot be read.
    pub async fn load<G: ComponentPauseGateway>(
        gateway: &G,
        chain: &Chain,
        extracted_systems: HashSet<ProtocolSystem>,
    ) -> Result<Self, StorageError> {
        let pauses = gateway
            .get_component_pauses(chain)
            .await?;
        let systems = group_by_system(pauses)
            .into_iter()
            .map(|(system, paused)| (system, SystemPauses { paused, pending: VecDeque::new() }))
            .collect();
        Ok(Self { systems, extracted_systems })
    }

    /// Whether component `id` of protocol `system` is paused right now.
    pub fn is_paused(&self, system: &str, id: &str) -> bool {
        self.systems
            .get(system)
            .is_some_and(|pauses| pauses.paused.contains(id))
    }

    /// Whether protocol `system` has queued events.
    pub fn has_pending_events(&self, system: &str) -> bool {
        self.systems
            .get(system)
            .is_some_and(|pauses| !pauses.pending.is_empty())
    }

    /// Removes and returns the queued events of protocol `system`, oldest first.
    pub fn drain_events(&mut self, system: &str) -> Vec<PauseEvent> {
        self.systems
            .get_mut(system)
            .map(|pauses| pauses.pending.drain(..).collect())
            .unwrap_or_default()
    }

    /// Puts drained `events` of protocol `system` back at the front of its queue, ahead of any
    /// queued since, for events that never reached clients.
    pub fn requeue_events(&mut self, system: &str, events: Vec<PauseEvent>) {
        let pending = &mut self
            .systems
            .entry(system.to_string())
            .or_default()
            .pending;
        for event in events.into_iter().rev() {
            pending.push_front(event);
        }
    }

    /// Replaces the paused set of every system with `now_paused`. For each extracted system,
    /// queues one event for each component whose pause started or ended.
    ///
    /// Returns whether any paused set changed.
    fn replace_paused_sets(
        &mut self,
        mut now_paused: HashMap<ProtocolSystem, HashSet<ComponentId>>,
    ) -> bool {
        let mut changed = false;
        for (system, pauses) in &mut self.systems {
            let queue_events = self.extracted_systems.contains(system);
            changed |= pauses.replace_paused(
                now_paused
                    .remove(system)
                    .unwrap_or_default(),
                queue_events,
            );
        }
        for (system, paused) in now_paused {
            let queue_events = self.extracted_systems.contains(&system);
            changed |= self
                .systems
                .entry(system)
                .or_default()
                .replace_paused(paused, queue_events);
        }
        changed
    }
}

impl SystemPauses {
    /// Replaces the paused set with `now_paused`. With `queue_events`, also queues a `Pause` for
    /// each newly paused component and an `Unpause` for each one no longer paused.
    ///
    /// Returns whether the set changed.
    fn replace_paused(&mut self, now_paused: HashSet<ComponentId>, queue_events: bool) -> bool {
        if self.paused == now_paused {
            return false;
        }
        if queue_events {
            self.pending.extend(
                now_paused
                    .difference(&self.paused)
                    .cloned()
                    .map(PauseEvent::Pause),
            );
            self.pending.extend(
                self.paused
                    .difference(&now_paused)
                    .cloned()
                    .map(PauseEvent::Unpause),
            );
        }
        self.paused = now_paused;
        true
    }
}

#[cfg(test)]
impl PauseRegistry {
    /// Pauses or unpauses a component of protocol `system` as a refresh would, queuing the event.
    pub(crate) fn apply_for_test(&mut self, system: &str, event: PauseEvent) {
        let pauses = self
            .systems
            .entry(system.to_string())
            .or_default();
        let mut now_paused = pauses.paused.clone();
        match event {
            PauseEvent::Pause(id) => now_paused.insert(id),
            PauseEvent::Unpause(id) => now_paused.remove(&id),
        };
        pauses.replace_paused(now_paused, true);
    }
}

/// The pause events sent on partial messages since the last full message, with the TVL each
/// unpaused component was sent with.
///
/// Clients that subscribe to full blocks receive no partial messages, so these events go out again
/// on the next full message.
#[derive(Debug, Default)]
pub(crate) struct PartialPauseEvents {
    paused: HashSet<ComponentId>,
    unpaused: HashSet<ComponentId>,
    unpaused_tvl: HashMap<ComponentId, f64>,
}

impl PartialPauseEvents {
    /// Records the pause events of partial message `msg`.
    pub(crate) fn record(&mut self, msg: &BlockAggregatedChanges) {
        for id in &msg.paused_components {
            PauseEvent::Pause(id.clone()).apply(&mut self.paused, &mut self.unpaused);
        }
        for id in &msg.unpaused_components {
            PauseEvent::Unpause(id.clone()).apply(&mut self.paused, &mut self.unpaused);
            if let Some(tvl) = msg.component_tvl.get(id) {
                self.unpaused_tvl
                    .insert(id.clone(), *tvl);
            }
        }
    }

    /// Adds the recorded events to full message `msg` and forgets them. The events of `msg` are
    /// newer, so they win over the recorded ones, and so does a TVL that `msg` carries.
    pub(crate) fn add_to(&mut self, msg: &mut BlockAggregatedChanges) {
        let Self { mut paused, mut unpaused, unpaused_tvl } = std::mem::take(self);
        for id in msg.paused_components.drain() {
            PauseEvent::Pause(id).apply(&mut paused, &mut unpaused);
        }
        for id in msg.unpaused_components.drain() {
            PauseEvent::Unpause(id).apply(&mut paused, &mut unpaused);
        }
        for (id, tvl) in unpaused_tvl {
            if unpaused.contains(&id) {
                msg.component_tvl
                    .entry(id)
                    .or_insert(tvl);
            }
        }
        msg.paused_components = paused;
        msg.unpaused_components = unpaused;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.paused.is_empty() && self.unpaused.is_empty()
    }
}

fn group_by_system(pauses: Vec<ComponentPause>) -> HashMap<ProtocolSystem, HashSet<ComponentId>> {
    let mut grouped: HashMap<ProtocolSystem, HashSet<ComponentId>> = HashMap::new();
    for pause in pauses {
        grouped
            .entry(pause.protocol_system)
            .or_default()
            .insert(pause.record.component_id);
    }
    grouped
}

/// Re-reads the pause table into a [`PauseRegistry`] every [`REFRESH_INTERVAL`]. The only writer
/// of its paused sets.
pub struct PauseRefresher<G> {
    gateway: G,
    chain: Chain,
    registry: Arc<RwLock<PauseRegistry>>,
    changes: watch::Sender<()>,
}

impl<G: ComponentPauseGateway> PauseRefresher<G> {
    pub fn new(gateway: G, chain: Chain, registry: Arc<RwLock<PauseRegistry>>) -> Self {
        Self { gateway, chain, registry, changes: watch::Sender::new(()) }
    }

    /// Returns a receiver that is notified after each refresh that changes a paused set.
    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// Returns this refresher's registry, with a receiver notified after each refresh that
    /// changes a paused set.
    pub fn watch(&self) -> PauseWatch {
        PauseWatch { registry: self.registry.clone(), changes: self.subscribe() }
    }

    /// Refreshes the registry every [`REFRESH_INTERVAL`], forever.
    pub async fn run(self) {
        info!(chain = %self.chain, interval = ?REFRESH_INTERVAL, "Started the admin pause refresher");
        let mut ticks = interval_at(Instant::now() + REFRESH_INTERVAL, REFRESH_INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            self.refresh().await;
        }
    }

    /// Reads the pause table once and applies it to the registry. On a read error the registry
    /// keeps its state until the next refresh.
    async fn refresh(&self) {
        let pauses = match self
            .gateway
            .get_component_pauses(&self.chain)
            .await
        {
            Ok(pauses) => pauses,
            Err(error) => {
                warn!(%error, "Failed to read admin pauses; keeping the current ones");
                return;
            }
        };
        let changed = self
            .registry
            .write()
            .expect("pause registry lock poisoned")
            .replace_paused_sets(group_by_system(pauses));
        if changed {
            self.changes.send_replace(());
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDateTime;
    use tycho_common::models::protocol::PauseRecord;

    use super::*;
    use crate::testing::MockGateway;

    const EXTRACTED: &str = "uniswap_v2";

    fn pause(system: &str, id: &str) -> ComponentPause {
        ComponentPause {
            protocol_system: system.to_string(),
            record: PauseRecord {
                component_id: id.to_string(),
                reason: None,
                actor: None,
                evidence_url: None,
            },
            paused_at: NaiveDateTime::default(),
        }
    }

    /// A gateway whose reads return `reads` in order.
    fn gateway(reads: Vec<Result<Vec<ComponentPause>, StorageError>>) -> MockGateway {
        let mut gateway = MockGateway::new();
        let mut reads = reads.into_iter();
        gateway
            .expect_get_component_pauses()
            .times(reads.len())
            .returning(move |_| {
                reads
                    .next()
                    .expect("more reads than expected")
            });
        gateway
    }

    /// A refresher whose registry extracts [`EXTRACTED`], was loaded from `first`, and whose
    /// refreshes read `rest`.
    async fn refresher(
        first: Vec<ComponentPause>,
        rest: Vec<Result<Vec<ComponentPause>, StorageError>>,
    ) -> PauseRefresher<MockGateway> {
        let registry = PauseRegistry::load(
            &gateway(vec![Ok(first)]),
            &Chain::Ethereum,
            HashSet::from([EXTRACTED.to_string()]),
        )
        .await
        .expect("load");
        PauseRefresher::new(gateway(rest), Chain::Ethereum, Arc::new(RwLock::new(registry)))
    }

    fn is_paused(refresher: &PauseRefresher<MockGateway>, system: &str, id: &str) -> bool {
        refresher
            .registry
            .read()
            .expect("lock")
            .is_paused(system, id)
    }

    fn drain_events(refresher: &PauseRefresher<MockGateway>, system: &str) -> Vec<PauseEvent> {
        refresher
            .registry
            .write()
            .expect("lock")
            .drain_events(system)
    }

    #[tokio::test]
    async fn test_load() {
        let gateway = gateway(vec![Ok(vec![pause("uniswap_v2", "a"), pause("uniswap_v3", "b")])]);

        let mut registry =
            PauseRegistry::load(&gateway, &Chain::Ethereum, HashSet::from(["uniswap_v2".into()]))
                .await
                .expect("load");

        assert!(registry.is_paused("uniswap_v2", "a"));
        assert!(registry.is_paused("uniswap_v3", "b"));
        assert!(!registry.is_paused("uniswap_v2", "b"));
        assert!(!registry.is_paused("unknown", "a"));
        assert!(registry
            .drain_events("uniswap_v2")
            .is_empty());
        assert!(registry
            .drain_events("uniswap_v3")
            .is_empty());
    }

    #[tokio::test]
    async fn test_load_error() {
        let gateway = gateway(vec![Err(StorageError::Unexpected("db down".to_string()))]);

        let result = PauseRegistry::load(&gateway, &Chain::Ethereum, HashSet::new()).await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_refresh_pause_and_unpause() {
        let refresher =
            refresher(vec![pause(EXTRACTED, "a")], vec![Ok(vec![pause(EXTRACTED, "b")])]).await;
        let changes = refresher.subscribe();

        refresher.refresh().await;

        assert!(changes
            .has_changed()
            .expect("sender alive"));
        assert!(!is_paused(&refresher, EXTRACTED, "a"));
        assert!(is_paused(&refresher, EXTRACTED, "b"));
        let events = drain_events(&refresher, EXTRACTED);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events
                .into_iter()
                .collect::<HashSet<_>>(),
            HashSet::from([
                PauseEvent::Unpause("a".to_string()),
                PauseEvent::Pause("b".to_string())
            ])
        );
    }

    #[tokio::test]
    async fn test_refresh_new_system() {
        let refresher = refresher(vec![], vec![Ok(vec![pause(EXTRACTED, "a")])]).await;

        refresher.refresh().await;

        assert!(is_paused(&refresher, EXTRACTED, "a"));
        assert_eq!(drain_events(&refresher, EXTRACTED), vec![PauseEvent::Pause("a".to_string())]);
    }

    #[tokio::test]
    async fn test_refresh_last_pause_of_system_ends() {
        let refresher = refresher(vec![pause(EXTRACTED, "a")], vec![Ok(vec![])]).await;

        refresher.refresh().await;

        assert!(!is_paused(&refresher, EXTRACTED, "a"));
        assert_eq!(drain_events(&refresher, EXTRACTED), vec![PauseEvent::Unpause("a".to_string())]);
    }

    #[tokio::test]
    async fn test_refresh_system_not_extracted() {
        let refresher = refresher(vec![], vec![Ok(vec![pause("uniswap_v3", "a")])]).await;
        let changes = refresher.subscribe();

        refresher.refresh().await;

        assert!(changes
            .has_changed()
            .expect("sender alive"));
        assert!(is_paused(&refresher, "uniswap_v3", "a"));
        assert!(drain_events(&refresher, "uniswap_v3").is_empty());
    }

    #[tokio::test]
    async fn test_refresh_no_change() {
        let refresher =
            refresher(vec![pause(EXTRACTED, "a")], vec![Ok(vec![pause(EXTRACTED, "a")])]).await;
        let changes = refresher.subscribe();

        refresher.refresh().await;

        assert!(!changes
            .has_changed()
            .expect("sender alive"));
        assert!(is_paused(&refresher, EXTRACTED, "a"));
        assert!(drain_events(&refresher, EXTRACTED).is_empty());
    }

    #[tokio::test]
    async fn test_refresh_twice_before_drain() {
        let refresher = refresher(vec![], vec![Ok(vec![pause(EXTRACTED, "a")]), Ok(vec![])]).await;

        refresher.refresh().await;
        refresher.refresh().await;

        assert_eq!(
            drain_events(&refresher, EXTRACTED),
            vec![PauseEvent::Pause("a".to_string()), PauseEvent::Unpause("a".to_string())]
        );
    }

    #[tokio::test]
    async fn test_refresh_read_error() {
        let refresher = refresher(
            vec![pause(EXTRACTED, "a")],
            vec![Err(StorageError::Unexpected("db down".to_string()))],
        )
        .await;
        let changes = refresher.subscribe();

        refresher.refresh().await;

        assert!(!changes
            .has_changed()
            .expect("sender alive"));
        assert!(is_paused(&refresher, EXTRACTED, "a"));
        assert!(drain_events(&refresher, EXTRACTED).is_empty());
    }

    #[tokio::test]
    async fn test_drain_events_twice() {
        let refresher = refresher(vec![], vec![Ok(vec![pause(EXTRACTED, "a")])]).await;
        refresher.refresh().await;
        let mut registry = refresher
            .registry
            .write()
            .expect("lock");

        let first = registry.drain_events(EXTRACTED);
        let second = registry.drain_events(EXTRACTED);

        assert_eq!(first, vec![PauseEvent::Pause("a".to_string())]);
        assert!(second.is_empty());
    }

    #[test]
    fn test_has_pending_events() {
        let mut registry = PauseRegistry::default();
        assert!(!registry.has_pending_events(EXTRACTED));

        registry.apply_for_test(EXTRACTED, PauseEvent::Pause("a".to_string()));
        assert!(registry.has_pending_events(EXTRACTED));

        registry.drain_events(EXTRACTED);
        assert!(!registry.has_pending_events(EXTRACTED));
    }

    #[test]
    fn test_requeue_events() {
        let mut registry = PauseRegistry::default();
        registry.apply_for_test(EXTRACTED, PauseEvent::Pause("a".to_string()));
        registry.apply_for_test(EXTRACTED, PauseEvent::Pause("b".to_string()));
        let drained = registry.drain_events(EXTRACTED);
        registry.apply_for_test(EXTRACTED, PauseEvent::Pause("c".to_string()));

        registry.requeue_events(EXTRACTED, drained);

        assert_eq!(
            registry.drain_events(EXTRACTED),
            vec![
                PauseEvent::Pause("a".to_string()),
                PauseEvent::Pause("b".to_string()),
                PauseEvent::Pause("c".to_string())
            ]
        );
    }
}
