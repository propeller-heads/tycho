//! Election of the process that writes extraction results to the database.
//!
//! Every `index` process extracts and serves, and only the leader commits. A process that starts
//! while another holds the leader lock follows. It publishes the leader's committed blocks to its
//! extractors and retries the lock until it gets it. A leader that loses its lock session ends
//! with an error, so the process exits instead of writing next to a new leader. A process that
//! shuts down releases the lock, so a follower can take over before this process exits.
use std::{collections::HashMap, future::Future, time::Duration};

use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
    time::Instant,
};
use tracing::{error, info, warn};
use tycho_common::models::Chain;
use tycho_storage::postgres::{
    cache::{CachedGateway, CommittedBlock},
    leader_lock::LeaderLock,
};

use crate::extractor::{
    writer_status::{Role, WriterStatus},
    ExtractionError,
};

/// How often a follower polls the committed blocks and retries the lock, and how often a
/// leader checks its lock session.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How long a leader waits for its lock session to answer before it gives up the lead.
///
/// Shorter than the server-side TCP timeouts of the lock session, so a leader that cannot
/// reach the database stops before Postgres can hand the lock to another process.
const LOCK_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Decides whether this process leads, and keeps that decision current in the background.
///
/// Returns the [`WriterStatus`] for the extractors and the background task. A process that gets
/// the lock at once increments the writer epoch on `gateway` and is leader from the start.
/// Otherwise it is a follower. The task then polls the committed blocks of `chain` and retries
/// the lock. When it gets the lock, it increments the writer epoch and only then switches the
/// role, so no extractor commits before the former leader is fenced. A leader's lock checks start
/// after the epoch increment.
///
/// `prepare` runs once, when this process becomes the leader: after the epoch increment and
/// before the role switches, so it runs before any extractor commits and its writes are fenced
/// on the new epoch. It readies the instances the extractors run. When it fails, the election
/// fails with its error: at startup from this call, later from the task.
///
/// A send on `release` ends the task with `Ok`. A leader closes its lock session, which releases
/// the lock at once. A follower stops retrying the lock, so a process that shuts down never
/// becomes the leader. A dropped `release` releases nothing. Otherwise the task ends only with an
/// error: when the leader's lock session is lost or fails, or when a promoted follower cannot
/// increment the writer epoch.
///
/// # Errors
///
/// Returns an error when the lock session cannot connect, when the first lock attempt fails, when
/// a process that gets the lock at once cannot increment the writer epoch or `prepare` fails, or
/// when a follower cannot read the committed blocks for the first time.
pub async fn elect<P, F>(
    database_url: &str,
    gateway: CachedGateway,
    chain: Chain,
    release: oneshot::Receiver<()>,
    prepare: P,
) -> Result<(WriterStatus, JoinHandle<Result<(), ExtractionError>>), ExtractionError>
where
    P: FnOnce() -> F + Send + 'static,
    F: Future<Output = Result<(), ExtractionError>> + Send,
{
    let release = Box::pin(released(release));
    let mut lock = LeaderLock::connect(database_url).await?;
    let (committed_tx, committed_rx) = watch::channel(HashMap::new());
    let (confirmed_tx, confirmed_rx) = watch::channel(Instant::now());

    if lock.try_acquire().await? {
        let epoch = gateway.increment_writer_epoch().await?;
        info!(epoch, "Elected database writer at startup");
        prepare().await?;
        metrics::gauge!("tycho_leader").set(1.0);
        let (_role_tx, role_rx) = watch::channel(Role::Leader);
        confirmed_tx.send_replace(Instant::now());
        let task = tokio::spawn(hold_lead(lock, confirmed_tx, release));
        return Ok((WriterStatus::new(role_rx, committed_rx, confirmed_rx), task));
    }

    info!("Another process writes the database; following it");
    metrics::gauge!("tycho_leader").set(0.0);
    publish_committed_blocks(&gateway, &chain, &committed_tx).await?;
    let (role_tx, role_rx) = watch::channel(Role::Follower);
    let database_url = database_url.to_string();
    let task = tokio::spawn(async move {
        let mut release = release;
        let lock = tokio::select! {
            lock = follow_until_elected(lock, &database_url, &gateway, &chain, &committed_tx) => lock,
            () = &mut release => {
                info!("Stopped retrying the leader lock: this process shuts down");
                return Ok(());
            }
        };
        let epoch = gateway.increment_writer_epoch().await?;
        info!(epoch, "Elected database writer; taking over commits");
        prepare().await?;
        confirmed_tx.send_replace(Instant::now());
        metrics::gauge!("tycho_leader").set(1.0);
        role_tx
            .send(Role::Leader)
            .map_err(|_unreceived| {
                ExtractionError::Unknown("Every writer status was dropped".into())
            })?;
        hold_lead(lock, confirmed_tx, release).await
    });
    Ok((WriterStatus::new(role_rx, committed_rx, confirmed_rx), task))
}

/// Resolves once `release` receives, and never when its sender is dropped without a send.
async fn released(release: oneshot::Receiver<()>) {
    if release.await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Publishes the committed blocks and retries the lock until this process holds it.
async fn follow_until_elected(
    mut lock: LeaderLock,
    database_url: &str,
    gateway: &CachedGateway,
    chain: &Chain,
    committed_tx: &watch::Sender<HashMap<String, CommittedBlock>>,
) -> LeaderLock {
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        if let Err(err) = publish_committed_blocks(gateway, chain, committed_tx).await {
            warn!(error = %err, "Failed to poll the leader's committed blocks");
        }
        match lock.try_acquire().await {
            Ok(true) => return lock,
            Ok(false) => {}
            Err(err) => {
                warn!(error = %err, "Leader lock session failed; reconnecting");
                match LeaderLock::connect(database_url).await {
                    Ok(new_lock) => lock = new_lock,
                    Err(err) => warn!(error = %err, "Failed to reconnect the leader lock session"),
                }
            }
        }
    }
}

async fn publish_committed_blocks(
    gateway: &CachedGateway,
    chain: &Chain,
    committed_tx: &watch::Sender<HashMap<String, CommittedBlock>>,
) -> Result<(), ExtractionError> {
    let committed = gateway
        .get_committed_blocks(chain)
        .await?;
    committed_tx.send_replace(committed);
    Ok(())
}

/// Checks the lock session until it fails, and returns that failure.
///
/// Returns `Ok` once `release` resolves. It closes the lock session first, which releases the
/// lock.
///
/// Publishes the time of each successful check on `confirmed_tx`. With it, the health endpoint
/// reports a leader whose checks stopped, for example because its runtime is stuck while it still
/// holds the lock.
///
/// Records the duration of each check in `leader_lock_check_duration_seconds`. The check runs on
/// the main runtime, so a busy runtime makes it slower. A check that does not end within
/// [`LOCK_CHECK_TIMEOUT`] makes the leader give up the lead.
async fn hold_lead(
    mut lock: LeaderLock,
    confirmed_tx: watch::Sender<Instant>,
    release: impl std::future::Future<Output = ()>,
) -> Result<(), ExtractionError> {
    tokio::pin!(release);
    loop {
        tokio::select! {
            () = tokio::time::sleep(POLL_INTERVAL) => {}
            () = &mut release => {
                drop(lock);
                info!("Released the leader lock: this process shuts down");
                metrics::gauge!("tycho_leader").set(0.0);
                return Ok(());
            }
        }
        let check_started = Instant::now();
        let check = tokio::time::timeout(LOCK_CHECK_TIMEOUT, lock.check_alive()).await;
        metrics::histogram!("leader_lock_check_duration_seconds")
            .record(check_started.elapsed().as_secs_f64());
        let failure = match check {
            Ok(Ok(())) => {
                confirmed_tx.send_replace(Instant::now());
                continue;
            }
            Ok(Err(err)) => ExtractionError::Storage(err),
            Err(_) => ExtractionError::Unknown(format!(
                "Leader lock session did not answer within {LOCK_CHECK_TIMEOUT:?}"
            )),
        };
        error!(error = %failure, "Lost the leader lock; stopping so another process can lead");
        metrics::gauge!("tycho_leader").set(0.0);
        return Err(failure);
    }
}

#[cfg(test)]
mod test_serial_db {
    use tycho_common::{
        models::ExtractionState,
        storage::{ChainGateway, ExtractionStateGateway, StorageError},
    };
    use tycho_storage::postgres::{builder::GatewayBuilder, testing::run_against_db};

    use super::*;
    use crate::testing::block;

    fn database_url() -> String {
        std::env::var("DATABASE_URL").expect("DATABASE_URL must be set")
    }

    async fn writer_gateway() -> (CachedGateway, JoinHandle<()>) {
        GatewayBuilder::new(&database_url())
            .set_chains(&[Chain::Ethereum])
            .build()
            .await
            .expect("gateway should build")
    }

    /// Commits block `number` and an extraction state named `extractor` pointing at it.
    async fn commit_block(
        gateway: &CachedGateway,
        extractor: &str,
        number: u64,
    ) -> Result<(), StorageError> {
        let block = block(number);
        gateway
            .start_transaction(&block, Some(extractor))
            .await;
        gateway
            .upsert_block(std::slice::from_ref(&block))
            .await?;
        gateway
            .save_state(&ExtractionState::new(
                extractor.to_string(),
                Chain::Ethereum,
                None,
                b"cursor",
                block.hash.clone(),
            ))
            .await?;
        gateway.commit_transaction(0).await
    }

    /// A release whose sender is dropped, so it never releases.
    fn never_released() -> oneshot::Receiver<()> {
        oneshot::channel().1
    }

    /// A new leader's preparation that has nothing to ready.
    async fn no_preparation() -> Result<(), ExtractionError> {
        Ok(())
    }

    async fn wait_until(condition: impl Fn() -> bool) -> bool {
        for _ in 0..100 {
            if condition() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    #[tokio::test]
    async fn test_startup_leader_prepares_with_its_epoch_before_it_returns() {
        run_against_db(|_| async move {
            let (gateway, _executor) = GatewayBuilder::new(&database_url())
                .set_chains(&[Chain::Ethereum])
                .set_protocol_systems(&["vm:test".to_string()])
                .build()
                .await
                .expect("gateway should build");
            // Creating an instance fails before the epoch claim.
            let prepare = {
                let gateway = gateway.clone();
                move || async move {
                    gateway
                        .ensure_instance("vm:test", "v0.0.1")
                        .await?;
                    Ok(())
                }
            };

            let (status, _task) =
                elect(&database_url(), gateway.clone(), Chain::Ethereum, never_released(), prepare)
                    .await
                    .expect("the election should succeed");

            assert_eq!(status.role(), Role::Leader);
            let active = gateway
                .active_protocols()
                .await
                .unwrap();
            assert_eq!(active.len(), 1, "the instance must be active: {active:?}");
        })
        .await;
    }

    #[tokio::test]
    async fn test_startup_election_fails_when_the_preparation_fails() {
        run_against_db(|_| async move {
            let (gateway, _executor) = writer_gateway().await;

            let result =
                elect(&database_url(), gateway, Chain::Ethereum, never_released(), || async {
                    Err(ExtractionError::Setup("instance refused".to_string()))
                })
                .await;

            let Err(err) = result else {
                panic!("the election must fail with the preparation's error");
            };
            assert!(matches!(err, ExtractionError::Setup(_)), "{err:?}");
        })
        .await;
    }

    #[tokio::test]
    async fn test_leader_records_the_duration_of_each_lock_check() {
        let recorder = metrics_util::debugging::DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _recorder_guard = metrics::set_default_local_recorder(&recorder);
        let mut lock = LeaderLock::connect(&database_url())
            .await
            .expect("the lock session should open");
        lock.try_acquire()
            .await
            .expect("the lock query should run");
        let (confirmed_tx, _confirmed_rx) = watch::channel(Instant::now());

        let held = tokio::time::timeout(
            POLL_INTERVAL * 3,
            hold_lead(lock, confirmed_tx, std::future::pending()),
        )
        .await;

        assert!(held.is_err(), "a leader with a live lock session keeps the lead");
        let durations: Vec<f64> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|(key, _, _, _)| key.key().name() == "leader_lock_check_duration_seconds")
            .flat_map(|(_, _, _, value)| {
                let metrics_util::debugging::DebugValue::Histogram(samples) = value else {
                    panic!("leader_lock_check_duration_seconds must be a histogram");
                };
                samples
                    .into_iter()
                    .map(|sample| sample.into_inner())
            })
            .collect();
        assert!(durations.len() >= 2, "expected one sample per check, got {durations:?}");
        assert!(
            durations
                .iter()
                .all(|seconds| *seconds < LOCK_CHECK_TIMEOUT.as_secs_f64()),
            "unexpected durations: {durations:?}"
        );
    }

    #[tokio::test]
    #[ignore = "a follower reads the committed blocks, which are not ported to the instance tables"]
    async fn test_follower_takes_over_when_the_leader_session_ends() {
        run_against_db(|_| async move {
            let (leader_gw, _leader_executor) = writer_gateway().await;
            let (leader_status, leader_task) = elect(
                &database_url(),
                leader_gw.clone(),
                Chain::Ethereum,
                never_released(),
                no_preparation,
            )
            .await
            .expect("first process should be elected");
            assert_eq!(leader_status.role(), Role::Leader);
            tokio::time::sleep(POLL_INTERVAL * 3).await;
            let since_confirmed = leader_status
                .time_since_lead_confirmed()
                .expect("a leader tracks its lock confirmations");
            assert!(
                since_confirmed < POLL_INTERVAL * 2,
                "the leader must keep confirming its lock, last confirmed {since_confirmed:?} ago"
            );
            commit_block(&leader_gw, "uniswap_v2", 1)
                .await
                .expect("the leader should write");

            let (follower_gw, _follower_executor) = writer_gateway().await;
            let (preparing_tx, preparing) = oneshot::channel();
            let (finish_preparing, finish_rx) = oneshot::channel();
            let prepare = move || async move {
                preparing_tx.send(()).unwrap();
                finish_rx.await.unwrap();
                Ok(())
            };
            let (follower_status, _follower_task) = elect(
                &database_url(),
                follower_gw.clone(),
                Chain::Ethereum,
                never_released(),
                prepare,
            )
            .await
            .expect("second process should start");
            assert_eq!(follower_status.role(), Role::Follower);
            assert_eq!(follower_status.time_since_lead_confirmed(), None);
            assert_eq!(follower_status.committed_height("uniswap_v2"), Some(1));

            commit_block(&leader_gw, "uniswap_v2", 2)
                .await
                .expect("the leader keeps writing");
            assert!(
                wait_until(|| follower_status.committed_height("uniswap_v2") == Some(2)).await,
                "the follower must see the leader's new commit"
            );

            leader_task.abort();
            tokio::time::timeout(Duration::from_secs(10), preparing)
                .await
                .expect("the follower must prepare once the leader's session ends")
                .unwrap();
            assert_eq!(follower_status.role(), Role::Follower, "no commit before the preparation");
            finish_preparing.send(()).unwrap();
            assert!(
                wait_until(|| follower_status.role() == Role::Leader).await,
                "the follower must take over once the leader's session ends"
            );

            commit_block(&follower_gw, "uniswap_v2", 3)
                .await
                .expect("the new leader should write");
            let stale = commit_block(&leader_gw, "uniswap_v2", 4).await;
            assert!(
                matches!(stale, Err(StorageError::Fenced { .. })),
                "the former leader must be fenced, got {stale:?}"
            );
        })
        .await;
    }
    #[tokio::test]
    #[ignore = "a follower reads the committed blocks, which are not ported to the instance tables"]
    async fn test_released_leader_hands_the_lock_to_the_follower_at_once() {
        run_against_db(|_| async move {
            let (leader_gw, _leader_executor) = writer_gateway().await;
            let (release_leader, leader_release) = oneshot::channel();
            let (leader_status, leader_task) = elect(
                &database_url(),
                leader_gw.clone(),
                Chain::Ethereum,
                leader_release,
                no_preparation,
            )
            .await
            .expect("first process should be elected");
            assert_eq!(leader_status.role(), Role::Leader);
            let (follower_gw, _follower_executor) = writer_gateway().await;
            let (follower_status, _follower_task) = elect(
                &database_url(),
                follower_gw,
                Chain::Ethereum,
                never_released(),
                no_preparation,
            )
            .await
            .expect("second process should start");
            assert_eq!(follower_status.role(), Role::Follower);

            release_leader
                .send(())
                .expect("the leader task should wait for the release");
            let ended = tokio::time::timeout(POLL_INTERVAL * 2, leader_task)
                .await
                .expect("a released leader task should end at once")
                .expect("the leader task should not panic");

            assert!(ended.is_ok(), "a release is no failure, got {ended:?}");
            let released_at = Instant::now();
            assert!(
                wait_until(|| follower_status.role() == Role::Leader).await,
                "the follower must take over once the leader released the lock"
            );
            assert!(
                released_at.elapsed() < POLL_INTERVAL * 3,
                "the follower must take over within a few polls, took {:?}",
                released_at.elapsed()
            );
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "a follower reads the committed blocks, which are not ported to the instance tables"]
    async fn test_released_follower_stops_retrying_the_lock() {
        run_against_db(|_| async move {
            let (leader_gw, _leader_executor) = writer_gateway().await;
            let (_leader_status, leader_task) = elect(
                &database_url(),
                leader_gw,
                Chain::Ethereum,
                never_released(),
                no_preparation,
            )
            .await
            .expect("first process should be elected");
            let (follower_gw, _follower_executor) = writer_gateway().await;
            let (release_follower, follower_release) = oneshot::channel();
            let (follower_status, follower_task) = elect(
                &database_url(),
                follower_gw,
                Chain::Ethereum,
                follower_release,
                no_preparation,
            )
            .await
            .expect("second process should start");

            release_follower
                .send(())
                .expect("the follower task should wait for the release");
            let ended = tokio::time::timeout(POLL_INTERVAL * 2, follower_task)
                .await
                .expect("a released follower task should end at once")
                .expect("the follower task should not panic");
            leader_task.abort();
            tokio::time::sleep(POLL_INTERVAL * 3).await;

            assert!(ended.is_ok(), "a release is no failure, got {ended:?}");
            assert_eq!(
                follower_status.role(),
                Role::Follower,
                "a released follower must not take the lock the leader left"
            );
            let (next_gw, _next_executor) = writer_gateway().await;
            let (next_status, _next_task) =
                elect(&database_url(), next_gw, Chain::Ethereum, never_released(), no_preparation)
                    .await
                    .expect("third process should start");
            assert_eq!(next_status.role(), Role::Leader, "the lock must stay free for others");
        })
        .await;
    }
}
