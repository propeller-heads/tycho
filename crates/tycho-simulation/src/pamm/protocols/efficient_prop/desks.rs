//! The desks whose listings a feed serves.
//!
//! Anyone can open a listing on the front and post quotes to it, so a listing is served only
//! where its maker's desk contract is approved: the list read from the protocol's URL (or
//! [`EfficientPropFeedBuilder::with_approved_desks_url`]) where no caller set is given, or the
//! desks in both [`EfficientPropFeedBuilder::with_approved_desks`] and that list where one is
//! given (before any list is read, the caller's set alone). Without a list URL
//! ([`EfficientPropFeedBuilder::without_approved_desks_url`]), the caller's set is the whole set.
//! The setters' docs say what the URL answers, when it is read and what rules on expiry.
//!
//! [`EfficientPropFeedBuilder::with_approved_desks`]:
//! crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::with_approved_desks
//! [`EfficientPropFeedBuilder::with_approved_desks_url`]:
//! crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::with_approved_desks_url
//! [`EfficientPropFeedBuilder::without_approved_desks_url`]:
//! crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::without_approved_desks_url

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alloy::primitives::Address;
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use tracing::{debug, info, warn, Instrument as _};

use crate::{
    pamm::protocols::efficient_prop::{
        overrides::{capped_body, endpoint_text, Backoff},
        telemetry::{Fault, Warned},
    },
    snapshot_feed::errors::FeedError,
};

/// How old the read of a list may be while the list rules, by default: a day. It only counts while
/// the URL does not answer, since a list that answers is read every [`READ_EVERY`] (15 seconds),
/// so a desk taken off the list is served on for up to a day only through an outage.
pub(super) const DEFAULT_MAX_AGE: Duration = Duration::from_secs(86_400);

/// The largest answer read, and the most desks one may name.
pub(super) const MAX_BODY: usize = 64 * 1024;
pub(super) const MAX_DESKS: usize = 1024;

/// How far ahead of the wall clock an answer's `updatedAt` may be, seconds.
const MAX_AHEAD_SECS: u64 = 60;

/// How often the list is read at most. A desk it drops is served until a later read is in: while
/// the URL fails, up to the list's largest age, or for as long as it fails where the builder names
/// the desk too.
pub(super) const READ_EVERY: Duration = Duration::from_secs(15);

/// How often it is read while no list was taken yet: until then a feed whose builder names no desk
/// serves nothing. Longer than one read may take, so that no two run at once.
const RETRY_EVERY: Duration = Duration::from_secs(6);

/// How long one read of the list may take. It runs beside the polls, so it need not end within one.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// The URL's answer.
#[derive(Debug, Deserialize)]
struct DeskList {
    #[serde(rename = "chainId")]
    chain_id: u64,
    #[serde(rename = "updatedAt")]
    updated_at: u64,
    desks: Vec<Address>,
}

/// The last answer taken: its `updatedAt`, when it was read (both Unix seconds), the approved
/// desks while the read is fresh (`None` once a poll finds the read too old), and those of them
/// the caller's own set also names, which rule after expiry (empty where no caller set was given).
#[derive(Debug)]
struct Taken {
    updated_at: u64,
    read_at: u64,
    desks: Option<Arc<BTreeSet<Address>>>,
    also_fixed: Arc<BTreeSet<Address>>,
}

/// What the last reads of the URL left: when it was last asked (Unix seconds), how long it is left
/// alone from then for an error it answered, and the last answer taken.
#[derive(Debug, Default)]
struct Held {
    asked_at: Option<u64>,
    backoff: Backoff,
    wait: Duration,
    list: Option<Taken>,
}

/// The list read from a URL. Neither its `Debug` output nor its errors carry the URL, which may
/// carry a key.
#[derive(derive_more::Debug)]
struct Remote {
    #[debug(skip)]
    client: Client,
    #[debug(skip)]
    url: Url,
    chain_id: u64,
    max_age_secs: u64,
    /// How long the first poll waits for its read.
    first_wait: Duration,
    held: Mutex<Held>,
    warned: Warned,
}

/// The desk contracts approved, read by every poll.
#[derive(Clone, derive_more::Debug)]
pub(super) struct ApprovedDesks {
    fixed: Arc<BTreeSet<Address>>,
    remote: Option<Arc<Remote>>,
    /// The wall clock, Unix seconds.
    #[debug(skip)]
    pub(super) clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl ApprovedDesks {
    /// The desks `fixed` and, where `url` is given, the list it answers for chain `chain_id`,
    /// ruling until its read is `max_age` old. The first poll waits up to `first_wait` for it.
    /// Refuses a `max_age` under twice [`READ_EVERY`], with which a list that answers could stop
    /// ruling between two reads. The URL is asked as `user_agent`.
    pub(super) fn new(
        fixed: BTreeSet<Address>,
        url: Option<Url>,
        chain_id: u64,
        max_age: Duration,
        first_wait: Duration,
        user_agent: &str,
    ) -> Result<Self, FeedError> {
        let remote = url
            .map(|url| {
                if max_age < 2 * READ_EVERY {
                    return Err(FeedError::InvalidInput(format!(
                        "Efficient PropAMM desk list's largest age must be at least {:?}, not \
                         {max_age:?}",
                        2 * READ_EVERY
                    )));
                }
                // A redirect is not followed: the URL answers for itself, or the read fails.
                let client = Client::builder()
                    .timeout(READ_TIMEOUT)
                    .user_agent(user_agent)
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|e| {
                        FeedError::InvalidInput(format!("Efficient PropAMM desk list client: {e}"))
                    })?;
                Ok(Arc::new(Remote {
                    client,
                    url,
                    chain_id,
                    max_age_secs: max_age.as_secs(),
                    first_wait,
                    held: Mutex::default(),
                    warned: Warned::default(),
                }))
            })
            .transpose()?;
        Ok(Self {
            fixed: Arc::new(fixed),
            remote,
            clock: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs())
            }),
        })
    }

    /// The desks approved now: where no caller set was given, the URL's list while its read is
    /// fresh and empty once a poll finds it expired; where a caller set was given, only desks in
    /// both that set and the list (while fresh and after expiry), and the caller's set before any
    /// list is read. Reads the URL where it is due, in a task of its own, so a poll that ends early
    /// loses no read: the first poll waits a while for the answer, and a later one goes by what it
    /// holds, so a URL that hangs holds up no poll after the first. Never fails: a read that fails
    /// or is refused is logged (rate-limited), and leaves what ruled before it. A 404 is an answer:
    /// the list names no desk on this chain.
    pub(super) async fn current(&self) -> Arc<BTreeSet<Address>> {
        let Some(remote) = &self.remote else {
            return Arc::clone(&self.fixed);
        };
        let now = (self.clock)();
        let (due, first) = {
            let mut held = remote
                .held
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let first = held.asked_at.is_none();
            let every = if held.list.is_some() { READ_EVERY } else { RETRY_EVERY }.max(held.wait);
            let due = held
                .asked_at
                .is_none_or(|asked| now.abs_diff(asked) >= every.as_secs());
            if due {
                held.asked_at = Some(now);
                held.wait = Duration::ZERO;
            }
            (due, first)
        };
        if due {
            let read = Arc::clone(remote).refresh(Arc::clone(&self.fixed), now);
            let read = tokio::spawn(read.in_current_span());
            if first {
                if let Ok(Err(error)) = tokio::time::timeout(remote.first_wait, read).await {
                    warn!(%error, "Efficient PropAMM desk list read ended early");
                }
            }
        }
        let mut held = remote
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match &mut held.list {
            Some(taken) => {
                if now.abs_diff(taken.read_at) > remote.max_age_secs {
                    taken.desks = None;
                }
                if let Some(desks) = &taken.desks {
                    Arc::clone(desks)
                } else {
                    let last_read_secs_ago = now.abs_diff(taken.read_at);
                    let remaining_desks = taken.also_fixed.len();
                    if remote
                        .warned
                        .due(Fault::DeskListExpired)
                    {
                        warn!(
                            last_read_secs_ago,
                            max_age_secs = remote.max_age_secs,
                            remaining_desks,
                            "Efficient PropAMM desk list expired"
                        );
                    } else {
                        debug!(
                            last_read_secs_ago,
                            max_age_secs = remote.max_age_secs,
                            remaining_desks,
                            "Efficient PropAMM desk list expired"
                        );
                    }
                    Arc::clone(&taken.also_fixed)
                }
            }
            None => Arc::clone(&self.fixed),
        }
    }

    /// The desks approved now without reading the URL: the caller's set where no URL is configured
    /// or before a first list is taken, the fresh approved set while fresh, and the post-expiry
    /// set once expired.
    pub(super) fn snapshot(&self) -> Arc<BTreeSet<Address>> {
        let Some(remote) = &self.remote else {
            return Arc::clone(&self.fixed);
        };
        let now = (self.clock)();
        let held = remote
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match &held.list {
            Some(taken) if now.abs_diff(taken.read_at) <= remote.max_age_secs => Arc::clone(
                taken
                    .desks
                    .as_ref()
                    .unwrap_or(&taken.also_fixed),
            ),
            Some(taken) => Arc::clone(&taken.also_fixed),
            None => Arc::clone(&self.fixed),
        }
    }

    /// Whether the feed has never read a list yet and has no caller-approved desk of its own:
    /// there is nothing to serve yet. Once a list has been taken, even an empty one or one that
    /// later expires, this is false.
    pub(super) fn wants_a_list(&self) -> bool {
        self.fixed.is_empty() &&
            self.remote
                .as_ref()
                .is_some_and(|remote| {
                    remote
                        .held
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .list
                        .is_none()
                })
    }
}

impl Remote {
    /// Reads the URL and takes its list, the caller's own set being `fixed` and the wall clock
    /// reading `now`.
    async fn refresh(self: Arc<Self>, fixed: Arc<BTreeSet<Address>>, now: u64) {
        let answer = self.read(now).await;
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match answer {
            Ok(list) => {
                if let Some(previous_updated_at) = held
                    .list
                    .as_ref()
                    .map(|held| held.updated_at)
                    .filter(|&previous| list.updated_at < previous)
                {
                    warn!(
                        previous_updated_at,
                        updated_at = list.updated_at,
                        "Efficient PropAMM desk list stamped before the list held: taking it"
                    );
                }
                let api_desks: BTreeSet<Address> = list.desks.into_iter().collect();
                let also_fixed: Arc<BTreeSet<Address>> = Arc::new(
                    api_desks
                        .intersection(&fixed)
                        .copied()
                        .collect(),
                );
                let approved: Arc<BTreeSet<Address>> =
                    if fixed.is_empty() { Arc::new(api_desks) } else { Arc::clone(&also_fixed) };
                let previous: &BTreeSet<Address> = match &held.list {
                    Some(taken) => taken
                        .desks
                        .as_deref()
                        .unwrap_or_else(|| taken.also_fixed.as_ref()),
                    None => fixed.as_ref(),
                };
                let added: Vec<Address> = approved
                    .difference(previous)
                    .copied()
                    .collect();
                let removed: Vec<Address> = previous
                    .difference(&approved)
                    .copied()
                    .collect();
                if !added.is_empty() || !removed.is_empty() {
                    let left_out_from_caller: Vec<Address> = if fixed.is_empty() {
                        Vec::new()
                    } else {
                        fixed
                            .difference(&approved)
                            .copied()
                            .collect()
                    };
                    info!(
                        updated_at = list.updated_at,
                        ?added,
                        ?removed,
                        ?left_out_from_caller,
                        "Efficient PropAMM approved desks updated"
                    );
                }
                held.list = Some(Taken {
                    updated_at: list.updated_at,
                    read_at: now,
                    desks: Some(approved),
                    also_fixed,
                });
            }
            Err(error) => {
                let last_read_secs_ago = held
                    .list
                    .as_ref()
                    .map(|list| now.abs_diff(list.read_at));
                if self.warned.due(Fault::DeskListNotRead) {
                    warn!(
                        %error,
                        ?last_read_secs_ago,
                        max_age_secs = self.max_age_secs,
                        "Efficient PropAMM desk list not read"
                    );
                } else {
                    debug!(
                        %error,
                        ?last_read_secs_ago,
                        max_age_secs = self.max_age_secs,
                        "Efficient PropAMM desk list not read"
                    );
                }
            }
        }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// One read of the URL, the wall clock reading `now`.
    async fn read(&self, now: u64) -> Result<DeskList, FeedError> {
        let connection = |e: reqwest::Error| {
            FeedError::Connection(format!("Efficient PropAMM desk list: {}", e.without_url()))
        };
        let response = self
            .client
            .get(self.url.clone())
            .send()
            .await
            .map_err(connection)?;
        let status = response.status();
        if !matches!(status, StatusCode::OK | StatusCode::NOT_FOUND) {
            let mut held = self.held();
            held.wait = held.backoff.wait_after(&response);
            return Err(FeedError::Connection(format!(
                "Efficient PropAMM desk list: HTTP {status}"
            )));
        }
        {
            let mut held = self.held();
            (held.backoff, held.wait) = Default::default();
        }
        if status == StatusCode::NOT_FOUND {
            if self.warned.due(Fault::NoDeskList) {
                warn!(
                    chain_id = self.chain_id,
                    "Efficient PropAMM desk list: none on this chain, so no desk is approved by it"
                );
            }
            let updated_at = self
                .held()
                .list
                .as_ref()
                .map_or(0, |list| list.updated_at);
            return Ok(DeskList { chain_id: self.chain_id, updated_at, desks: Vec::new() });
        }
        let body = capped_body(response, MAX_BODY, "Efficient PropAMM desk list").await?;
        let list: DeskList = serde_json::from_slice(&body).map_err(|e| {
            FeedError::Parsing(format!(
                "Efficient PropAMM desk list: {}",
                endpoint_text(e.to_string(), &self.url, "<list url>")
            ))
        })?;
        if list.chain_id != self.chain_id {
            return Err(FeedError::Parsing(format!(
                "Efficient PropAMM desk list is for chain {}, not {}",
                list.chain_id, self.chain_id
            )));
        }
        if list.updated_at == 0 || list.updated_at > now.saturating_add(MAX_AHEAD_SECS) {
            return Err(FeedError::Parsing(format!(
                "Efficient PropAMM desk list is stamped {}, the clock reading {now}",
                list.updated_at
            )));
        }
        if list.desks.len() > MAX_DESKS || list.desks.contains(&Address::ZERO) {
            return Err(FeedError::Parsing(format!(
                "Efficient PropAMM desk list names {} desks: more than {MAX_DESKS}, or the zero \
                 address among them",
                list.desks.len()
            )));
        }
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use tracing::error_span;

    use super::*;
    use crate::{
        pamm::protocols::efficient_prop::test_support::Logs,
        snapshot_feed::http::test_support::{spawn_http_server, MockResponse},
    };

    const A: Address = Address::repeat_byte(0xa);
    const B: Address = Address::repeat_byte(0xb);
    const C: Address = Address::repeat_byte(0xc);
    const NOW: u64 = 1_800_000_000;
    /// The largest age the lists here are read under.
    const TEN_MINUTES: Duration = Duration::from_secs(600);

    fn list(chain: u64, updated_at: u64, desks: &[Address]) -> String {
        serde_json::json!({ "chainId": chain, "updatedAt": updated_at, "desks": desks }).to_string()
    }

    /// The desks approved through `url` with no caller set, the clock reading `now`.
    /// The first poll waits for as long as the read may take.
    fn approved(url: &str, now: &Arc<AtomicU64>) -> ApprovedDesks {
        approved_with(BTreeSet::new(), url, now, 2 * READ_TIMEOUT)
    }

    /// The desks approved through `url` bounded by `fixed`, the first poll waiting `first_wait`.
    fn approved_with(
        fixed: BTreeSet<Address>,
        url: &str,
        now: &Arc<AtomicU64>,
        first_wait: Duration,
    ) -> ApprovedDesks {
        let mut desks = ApprovedDesks::new(
            fixed,
            Some(Url::parse(url).unwrap()),
            1,
            TEN_MINUTES,
            first_wait,
            "test",
        )
        .unwrap();
        let now = Arc::clone(now);
        desks.clock = Arc::new(move || now.load(Ordering::Relaxed));
        desks
    }

    /// Captures logs at INFO or above on this thread until the guard is dropped.
    fn info_logs(logs: &Logs) -> tracing::subscriber::DefaultGuard {
        let writer = logs.clone();
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::INFO)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        )
    }

    /// The desks a poll goes by once the read it may have started is over, which holds the URL's
    /// state until then.
    async fn settled(desks: &ApprovedDesks) -> BTreeSet<Address> {
        desks.current().await;
        while Arc::strong_count(desks.remote.as_ref().unwrap()) > 1 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        (*desks.current().await).clone()
    }

    /// Only the first poll waits for the URL: once it holds a list, one that finds the URL hanging
    /// goes by that list at once.
    #[tokio::test]
    async fn a_url_that_hangs_holds_up_no_poll_after_the_first() {
        let hangs = Arc::new(AtomicU64::new(0));
        let served = Arc::clone(&hangs);
        let server = spawn_http_server(move |_| {
            Some(MockResponse {
                status: "200 OK",
                body: list(1, NOW, &[B]),
                delay: Duration::from_secs(60 * served.load(Ordering::Relaxed)),
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);
        assert_eq!(*desks.current().await, BTreeSet::from([B]));

        hangs.store(1, Ordering::Relaxed);
        now.store(NOW + READ_EVERY.as_secs(), Ordering::Relaxed);
        let held = tokio::time::timeout(Duration::from_millis(100), desks.current()).await;

        assert_eq!(*held.unwrap(), BTreeSet::from([B]));
    }

    /// A poll that ends before the first read is answered leaves that read running: a later poll
    /// goes by its list, with the URL asked once.
    #[tokio::test]
    async fn a_poll_cut_short_leaves_the_first_read_running() {
        let server = spawn_http_server(|_| Some(("200 OK", list(1, NOW, &[B])))).await;
        let desks = approved(&server.url(), &Arc::new(AtomicU64::new(NOW)));

        assert!(futures::poll!(std::pin::pin!(desks.current())).is_pending());

        assert_eq!(settled(&desks).await, BTreeSet::from([B]));
        assert_eq!(server.request_count(), 1);
    }

    /// A list slower than the first poll waits for is taken when it comes: that poll goes by the
    /// caller's set, and a later one by the intersection with the list.
    #[tokio::test]
    async fn a_list_slower_than_the_first_poll_waits_is_taken() {
        let server = spawn_http_server(|_| {
            Some(MockResponse {
                status: "200 OK",
                body: list(1, NOW, &[B]),
                delay: Duration::from_millis(500),
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks =
            approved_with(BTreeSet::from([A, B]), &server.url(), &now, Duration::from_millis(50));

        assert_eq!(*desks.current().await, BTreeSet::from([A, B]));

        assert_eq!(settled(&desks).await, BTreeSet::from([B]));
        assert_eq!(server.request_count(), 1);
    }

    /// Until a first list was taken the URL is asked again after 6 seconds, so a restart while its
    /// host is down is over soon after the host is back; from then on every 15.
    #[tokio::test]
    async fn a_url_that_gave_no_list_yet_is_asked_again_sooner() {
        let up = Arc::new(AtomicU64::new(0));
        let served = Arc::clone(&up);
        let server = spawn_http_server(move |_| {
            Some(if served.load(Ordering::Relaxed) == 1 {
                ("200 OK", list(1, NOW, &[B]))
            } else {
                ("503 Service Unavailable", String::new())
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);
        let at = |secs: u64| {
            now.store(NOW + secs, Ordering::Relaxed);
            settled(&desks)
        };

        assert_eq!(at(0).await, BTreeSet::new());
        assert!(desks.wants_a_list());
        up.store(1, Ordering::Relaxed);
        assert_eq!(at(5).await, BTreeSet::new());
        assert_eq!(at(6).await, BTreeSet::from([B]));
        assert!(!desks.wants_a_list());
        let asked = server.request_count();
        at(20).await;
        assert_eq!(server.request_count(), asked);
        at(21).await;
        assert_eq!(server.request_count(), asked + 1);
    }

    /// A read beside a later poll warns inside the span of the feed that asked for it, which names
    /// whose list was not read, and tells how old the list held is.
    #[tokio::test]
    async fn a_later_reads_warning_names_its_feed() {
        let logs = Logs::default();
        let _logging = logs.warnings();
        let up = Arc::new(AtomicU64::new(1));
        let served = Arc::clone(&up);
        let server = spawn_http_server(move |_| {
            Some(if served.load(Ordering::Relaxed) == 1 {
                ("200 OK", list(1, NOW, &[B]))
            } else {
                ("503 Service Unavailable", String::new())
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);
        desks.current().await;

        up.store(0, Ordering::Relaxed);
        now.store(NOW + READ_EVERY.as_secs(), Ordering::Relaxed);
        settled(&desks)
            .instrument(error_span!("snapshot_feed", provider = "test"))
            .await;

        let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let warning = logged
            .lines()
            .find(|line| line.contains("desk list not read"))
            .unwrap();
        assert!(warning.contains(r#"snapshot_feed{provider="test"}"#), "{warning}");
        assert!(warning.contains("last_read_secs_ago=Some(15) max_age_secs=600"), "{warning}");
    }

    /// What a list that does not read repeats of its URL, which may be a key, is not logged.
    #[tokio::test]
    async fn a_list_that_repeats_its_url_is_warned_of_without_it() {
        let logs = Logs::default();
        let _logging = logs.warnings();
        let body = serde_json::json!({ "chainId": 1, "updatedAt": NOW, "desks": "/secret_key" });
        let server = spawn_http_server(move |_| Some(("200 OK", body.to_string()))).await;
        let url = format!("{}/secret_key", server.url());

        settled(&approved(&url, &Arc::new(AtomicU64::new(NOW)))).await;

        let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("invalid type: string \"/<list url>\""), "{logged}");
        assert!(!logged.contains("secret_key"), "{logged}");
    }

    /// A panic while the list's state is held leaves it readable: the next poll takes it as it
    /// stands, as the reader's own locks do, and does not panic.
    #[tokio::test]
    async fn a_poisoned_lock_does_not_end_the_desk_reads() {
        let server = spawn_http_server(|_| Some(("200 OK", list(1, NOW, &[B])))).await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);
        let remote = Arc::clone(desks.remote.as_ref().unwrap());
        assert!(std::thread::spawn(move || {
            let _held = remote.held.lock().unwrap();
            panic!("poison the lock");
        })
        .join()
        .is_err());

        assert_eq!(*desks.current().await, BTreeSet::from([B]));
    }

    #[tokio::test]
    async fn without_a_url_the_builders_own_set_rules() {
        let desks =
            ApprovedDesks::new(BTreeSet::from([A]), None, 1, TEN_MINUTES, Duration::ZERO, "test")
                .unwrap();

        assert_eq!(*desks.current().await, BTreeSet::from([A]));
    }

    /// Without a caller set, the list rules until its read is too old and expiry leaves an empty
    /// set with a rate-limited warning (not `wants_a_list`). With a caller set, only the
    /// intersection rules both while fresh and after expiry: the list can drop a desk, never add
    /// one.
    #[rstest::rstest]
    #[case::default_list(&[], &[A, B], &[A, B], &[])]
    #[case::default_empty_list(&[], &[], &[], &[])]
    #[case::caller_set_bounded_and_dropped(&[A, B], &[A, C], &[A], &[A])]
    #[case::caller_set_all_dropped(&[A], &[B], &[], &[])]
    #[case::caller_set_empty_list(&[A], &[], &[], &[])]
    #[tokio::test]
    async fn a_list_rules_until_its_read_is_too_old(
        #[case] fixed: &'static [Address],
        #[case] listed: &'static [Address],
        #[case] fresh: &'static [Address],
        #[case] after: &'static [Address],
    ) {
        let logs = Logs::default();
        let _logging = logs.warnings();
        let up = Arc::new(AtomicU64::new(1));
        let served = Arc::clone(&up);
        let server = spawn_http_server(move |_| {
            Some(if served.load(Ordering::Relaxed) == 1 {
                ("200 OK", list(1, NOW - 86_400, listed))
            } else {
                ("503 Service Unavailable", list(1, NOW, &[A, B, C]))
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks =
            approved_with(fixed.iter().copied().collect(), &server.url(), &now, 2 * READ_TIMEOUT);
        let fresh: BTreeSet<Address> = fresh.iter().copied().collect();
        let after: BTreeSet<Address> = after.iter().copied().collect();

        assert_eq!(*desks.current().await, fresh);
        assert!(!desks.wants_a_list());
        up.store(0, Ordering::Relaxed);
        now.store(NOW + 600, Ordering::Relaxed);
        assert_eq!(settled(&desks).await, fresh);
        assert_eq!(server.request_count(), 2);
        now.store(NOW + 601, Ordering::Relaxed);
        assert_eq!(*desks.current().await, after);
        assert_eq!(*desks.current().await, after);
        assert!(!desks.wants_a_list());
        assert_eq!(logs.count("desk list expired"), 1);
    }

    /// A clock set back an hour, having run fast, leaves the list read on the fast clock neither
    /// ruling nor waited out: it is read again at once.
    #[tokio::test]
    async fn a_clock_set_back_leaves_the_list_due_and_no_longer_ruling() {
        let server = spawn_http_server(|_| Some(("200 OK", list(1, NOW - 86_400, &[B])))).await;
        let now = Arc::new(AtomicU64::new(NOW + 3_600));
        let desks = approved(&server.url(), &now);
        assert_eq!(*desks.current().await, BTreeSet::from([B]));

        now.store(NOW, Ordering::Relaxed);

        // Expired (empty set) until the read beside this poll.
        assert_eq!(*desks.current().await, BTreeSet::new());
        assert_eq!(settled(&desks).await, BTreeSet::from([B]));
        assert_eq!(server.request_count(), 2);
    }

    /// A list found too old does not rule again before a read is taken, whatever the clock reads
    /// later: here one read on a clock an hour fast, once the clock is set right and an hour after
    /// that.
    #[tokio::test]
    async fn a_list_found_too_old_stays_out_until_a_read_is_taken() {
        let up = Arc::new(AtomicU64::new(1));
        let served = Arc::clone(&up);
        let server = spawn_http_server(move |_| {
            Some(if served.load(Ordering::Relaxed) == 1 {
                ("200 OK", list(1, NOW, &[B]))
            } else {
                ("503 Service Unavailable", String::new())
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW + 3_600));
        let desks = approved(&server.url(), &now);
        assert_eq!(*desks.current().await, BTreeSet::from([B]));

        up.store(0, Ordering::Relaxed);
        for later in [0, 3_600] {
            now.store(NOW + later, Ordering::Relaxed);
            assert_eq!(settled(&desks).await, BTreeSet::new(), "{later} s after the clock was set");
        }
        up.store(1, Ordering::Relaxed);
        now.store(NOW + 3_615, Ordering::Relaxed);
        assert_eq!(settled(&desks).await, BTreeSet::from([B]));
    }

    /// The list is asked again only once fifteen seconds have passed.
    #[tokio::test]
    async fn the_list_is_read_every_fifteen_seconds_at_most() {
        let server = spawn_http_server(|_| Some(("200 OK", list(1, NOW, &[B])))).await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);

        desks.current().await;
        now.store(NOW + 14, Ordering::Relaxed);
        settled(&desks).await;
        assert_eq!(server.request_count(), 1);
        now.store(NOW + 15, Ordering::Relaxed);
        settled(&desks).await;
        assert_eq!(server.request_count(), 2);
    }

    /// The list's server sends fields beside the three read, and addresses in lower case; a
    /// checksummed address reads the same.
    #[rstest::rstest]
    #[case::lower_case(false)]
    #[case::checksummed(true)]
    #[tokio::test]
    async fn unknown_fields_are_ignored_and_an_address_reads_in_either_case(
        #[case] checksummed: bool,
    ) {
        let address = Address::repeat_byte(0xab);
        let desk = if checksummed { address.to_checksum(None) } else { format!("{address:#x}") };
        let body = format!(
            r#"{{"chainId":1,"updatedAt":{NOW},"version":7,"bundleSha256":"0x{}","desks":["{desk}"]}}"#,
            "ab".repeat(32)
        );
        let server = spawn_http_server(move |_| Some(("200 OK", body.clone()))).await;
        let desks = approved(&server.url(), &Arc::new(AtomicU64::new(NOW)));

        assert_eq!(*desks.current().await, BTreeSet::from([address]));
    }

    /// A URL with no list for the chain names no desk there, which takes the desks of the last list
    /// off and bounds the builder's own set to none, until it answers a list again. It is asked as
    /// often as one that has a list.
    #[tokio::test]
    async fn a_chain_without_a_list_has_no_approved_desk() {
        let none = Arc::new(AtomicU64::new(1));
        let served = Arc::clone(&none);
        let server = spawn_http_server(move |_| {
            Some(if served.load(Ordering::Relaxed) == 1 {
                ("404 Not Found", String::new())
            } else {
                ("200 OK", list(1, NOW, &[A, B]))
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let any = approved(&server.url(), &now);
        let own = approved_with(BTreeSet::from([A]), &server.url(), &now, 2 * READ_TIMEOUT);

        assert!(any.current().await.is_empty() && own.current().await.is_empty());
        assert!(!any.wants_a_list());

        now.store(NOW + RETRY_EVERY.as_secs(), Ordering::Relaxed);
        settled(&any).await;
        assert_eq!(server.request_count(), 2);

        none.store(0, Ordering::Relaxed);
        now.store(NOW + READ_EVERY.as_secs(), Ordering::Relaxed);
        assert_eq!(settled(&any).await, BTreeSet::from([A, B]));
        assert_eq!(settled(&own).await, BTreeSet::from([A]));

        none.store(1, Ordering::Relaxed);
        now.store(NOW + 2 * READ_EVERY.as_secs(), Ordering::Relaxed);
        assert!(settled(&any).await.is_empty() && settled(&own).await.is_empty());
    }

    /// A URL that answers an error keeps the last list ruling, and is asked again once the time its
    /// `Retry-After` names is over, where that is longer than the list's own pace.
    #[rstest::rstest]
    #[case::longer_than_its_pace("429 Too Many Requests\r\nRetry-After: 40", 40)]
    #[case::shorter("503 Service Unavailable\r\nRetry-After: 5", 15)]
    #[case::none_named("503 Service Unavailable", 15)]
    #[tokio::test]
    async fn a_list_url_that_answers_an_error_is_left_alone_for_the_time_it_names(
        #[case] status: &'static str,
        #[case] wait: u64,
    ) {
        let refuses = Arc::new(AtomicU64::new(0));
        let served = Arc::clone(&refuses);
        let server = spawn_http_server(move |_| {
            Some(if served.load(Ordering::Relaxed) == 1 {
                (status, String::new())
            } else {
                ("200 OK", list(1, NOW, &[B]))
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);
        assert_eq!(settled(&desks).await, BTreeSet::from([B]));

        refuses.store(1, Ordering::Relaxed);
        now.store(NOW + 15, Ordering::Relaxed);
        assert_eq!(settled(&desks).await, BTreeSet::from([B]));
        assert_eq!(server.request_count(), 2);

        now.store(NOW + 15 + wait - 1, Ordering::Relaxed);
        assert_eq!(settled(&desks).await, BTreeSet::from([B]));
        assert_eq!(server.request_count(), 2);

        now.store(NOW + 15 + wait, Ordering::Relaxed);
        assert_eq!(settled(&desks).await, BTreeSet::from([B]));
        assert_eq!(server.request_count(), 3);
    }

    /// No read begins while the one before it may still be under way, so an older answer never
    /// replaces a newer one.
    #[tokio::test]
    async fn no_list_is_read_while_a_read_is_under_way() {
        const { assert!(RETRY_EVERY.as_secs() > READ_TIMEOUT.as_secs()) };
        const { assert!(READ_EVERY.as_secs() > READ_TIMEOUT.as_secs()) };
        let server = spawn_http_server(|_| Some(("503 Service Unavailable", String::new()))).await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);
        settled(&desks).await;

        now.store(NOW + READ_TIMEOUT.as_secs(), Ordering::Relaxed);
        settled(&desks).await;
        assert_eq!(server.request_count(), 1);

        now.store(NOW + READ_TIMEOUT.as_secs() + 1, Ordering::Relaxed);
        settled(&desks).await;
        assert_eq!(server.request_count(), 2);
    }

    /// The time an error names is waited for once: a read after it that fails without an answer
    /// leaves the list to its own pace.
    #[tokio::test]
    async fn a_failed_read_does_not_wait_for_an_older_errors_time() {
        let asked = AtomicU64::new(0);
        let server = spawn_http_server(move |_| match asked.fetch_add(1, Ordering::Relaxed) {
            0 => Some(("200 OK", list(1, NOW, &[B]))),
            1 => Some(("429 Too Many Requests\r\nRetry-After: 40", String::new())),
            // No status line an HTTP client reads.
            2 => Some(("unread", String::new())),
            _ => Some(("200 OK", list(1, NOW, &[A]))),
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);
        settled(&desks).await;

        for (after, expected) in [(15, B), (55, B), (70, A)] {
            now.store(NOW + after, Ordering::Relaxed);
            assert_eq!(settled(&desks).await, BTreeSet::from([expected]), "{after} s on");
        }
    }

    /// An answer that cannot be trusted leaves the builder's own set ruling: any status but 200 and
    /// 404 whatever its body, another chain's, one stamped zero or ahead of the clock, one that is
    /// not the shape, one naming the zero address or too many desks, and one too large.
    #[rstest::rstest]
    #[case::no_valid_source("503 Service Unavailable", list(1, NOW, &[B]))]
    #[case::another_success_status("203 Non-Authoritative Information", list(1, NOW, &[B]))]
    #[case::another_chain("200 OK", list(8453, NOW, &[B]))]
    #[case::stamped_zero("200 OK", list(1, 0, &[B]))]
    #[case::ahead_of_the_clock("200 OK", list(1, NOW + 61, &[B]))]
    #[case::not_the_shape("200 OK", r#"{"chainId":1,"desks":["0x0b"]}"#.to_string())]
    #[case::no_desks_named("200 OK", format!(r#"{{"chainId":1,"updatedAt":{NOW}}}"#))]
    #[case::the_zero_address("200 OK", list(1, NOW, &[B, Address::ZERO]))]
    #[case::too_many_desks("200 OK", list(1, NOW, &[B; MAX_DESKS + 1]))]
    #[case::too_large(
        "200 OK",
        format!(r#"{{"chainId":1,"updatedAt":{NOW},"desks":[],"pad":"{}"}}"#, "0".repeat(MAX_BODY))
    )]
    #[tokio::test]
    async fn a_refused_answer_leaves_the_builders_set(
        #[case] status: &'static str,
        #[case] body: String,
    ) {
        let server = spawn_http_server(move |_| Some((status, body.clone()))).await;
        let desks = approved_with(
            BTreeSet::from([A]),
            &server.url(),
            &Arc::new(AtomicU64::new(NOW)),
            2 * READ_TIMEOUT,
        );

        assert_eq!(*desks.current().await, BTreeSet::from([A]));
    }

    #[tokio::test]
    async fn an_unreachable_url_leaves_the_builders_set() {
        let now = Arc::new(AtomicU64::new(NOW));
        let with_fixed =
            approved_with(BTreeSet::from([A]), "http://127.0.0.1:1/desks", &now, 2 * READ_TIMEOUT);
        assert_eq!(*with_fixed.current().await, BTreeSet::from([A]));
        assert!(!with_fixed.wants_a_list());

        let without_fixed = approved("http://127.0.0.1:1/desks", &now);
        assert_eq!(*without_fixed.current().await, BTreeSet::new());
        assert!(without_fixed.wants_a_list());
    }

    /// The URL may carry a key: the error of a read that fails, which is logged, holds no part of
    /// it.
    #[tokio::test]
    async fn the_error_of_a_failed_read_holds_no_part_of_the_url() {
        let desks = approved(
            "http://user_key:password_key@127.0.0.1:1/path_key?apikey=query_key",
            &Arc::new(AtomicU64::new(NOW)),
        );

        let error = desks
            .remote
            .as_ref()
            .unwrap()
            .read(NOW)
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("desk list"), "{error}");
        assert!(!error.contains("_key") && !error.contains("127.0.0.1"), "{error}");
    }

    /// A redirect is not followed: it is a failed read, and the server it names gets no request.
    #[tokio::test]
    async fn a_redirected_list_url_leaves_the_builders_set() {
        let target = spawn_http_server(|_| Some(("200 OK", list(1, NOW, &[B])))).await;
        // The mock server writes its status line as given, so a header may follow it.
        let status: &'static str =
            format!("307 Temporary Redirect\r\nLocation: {}", target.url()).leak();
        let redirect = spawn_http_server(move |_| Some((status, String::new()))).await;
        let desks = approved_with(
            BTreeSet::from([A]),
            &redirect.url(),
            &Arc::new(AtomicU64::new(NOW)),
            2 * READ_TIMEOUT,
        );

        assert_eq!(*desks.current().await, BTreeSet::from([A]));
        assert_eq!(redirect.request_count(), 1);
        assert_eq!(target.request_count(), 0);
    }

    /// A list stamped before the one held is taken (allowing rollbacks) and logged.
    #[tokio::test]
    async fn an_older_list_replaces_a_newer_one_and_is_logged() {
        let logs = Logs::default();
        let _logging = info_logs(&logs);
        let stamp = Arc::new(AtomicU64::new(NOW));
        let served = Arc::clone(&stamp);
        let server = spawn_http_server(move |_| {
            let at = served.load(Ordering::Relaxed);
            Some(("200 OK", list(1, at, if at == NOW { &[A, B] } else { &[A] })))
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);

        assert_eq!(*desks.current().await, BTreeSet::from([A, B]));
        stamp.store(NOW - 1, Ordering::Relaxed);
        now.store(NOW + READ_EVERY.as_secs(), Ordering::Relaxed);
        assert_eq!(settled(&desks).await, BTreeSet::from([A]));
        assert_eq!(server.request_count(), 2);

        let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let rollback = logged
            .lines()
            .find(|line| line.contains("stamped before the list held: taking it"))
            .unwrap();
        assert!(rollback.contains(&format!("previous_updated_at={NOW}")), "{rollback}");
        assert!(rollback.contains(&format!("updated_at={}", NOW - 1)), "{rollback}");
    }

    /// Taking a list that adds or removes desks logs them at INFO, and dropping a desk from the
    /// caller's set logs it too; unchanged refreshes log nothing.
    #[tokio::test]
    async fn desk_changes_and_dropped_caller_desks_are_logged_at_info() {
        let logs = Logs::default();
        let _logging = info_logs(&logs);
        let step = Arc::new(AtomicU64::new(0));
        let served = Arc::clone(&step);
        let server = spawn_http_server(move |_| {
            let body = match served.load(Ordering::Relaxed) {
                0 => list(1, NOW, &[A, B]),
                1 => list(1, NOW + 1, &[A]),
                _ => list(1, NOW + 2, &[A, C]),
            };
            Some(("200 OK", body))
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);

        assert_eq!(*desks.current().await, BTreeSet::from([A, B]));
        assert_eq!(logs.count("approved desks updated"), 1);
        let initial = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        assert!(initial.contains(&format!("{A:?}")), "{initial}");
        assert!(initial.contains(&format!("{B:?}")), "{initial}");

        // Unchanged refresh logs nothing.
        now.store(NOW + 15, Ordering::Relaxed);
        assert_eq!(settled(&desks).await, BTreeSet::from([A, B]));
        assert_eq!(logs.count("approved desks updated"), 1);

        // Removing B logs B in removed.
        step.store(1, Ordering::Relaxed);
        now.store(NOW + 30, Ordering::Relaxed);
        assert_eq!(settled(&desks).await, BTreeSet::from([A]));
        assert_eq!(logs.count("approved desks updated"), 2);
        let after_drop = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let drop_line = after_drop
            .lines()
            .rfind(|line| line.contains("approved desks updated"))
            .unwrap();
        assert!(drop_line.contains(&format!("{B:?}")), "{drop_line}");

        // Caller set [A, B] with list [A, C]: drops B (logged in removed & left_out_from_caller)
        // and never adds C.
        drop(_logging);
        step.store(2, Ordering::Relaxed);
        let caller_logs = Logs::default();
        let _caller_logging = info_logs(&caller_logs);
        let bounded = approved_with(BTreeSet::from([A, B]), &server.url(), &now, 2 * READ_TIMEOUT);
        assert_eq!(*bounded.current().await, BTreeSet::from([A]));
        assert_eq!(caller_logs.count("approved desks updated"), 1);
        let logged = String::from_utf8(caller_logs.0.lock().unwrap().clone()).unwrap();
        assert!(logged.contains(&format!("{B:?}")), "{logged}");
        assert!(!logged.contains(&format!("{C:?}")), "{logged}");

        // Unchanged refresh for the bounded feed logs nothing further.
        now.store(NOW + 45, Ordering::Relaxed);
        assert_eq!(settled(&bounded).await, BTreeSet::from([A]));
        assert_eq!(caller_logs.count("approved desks updated"), 1);
    }

    /// Repeated "not read" and refused-answer warnings are rate-limited through `Warned`.
    #[tokio::test]
    async fn not_read_and_refused_warnings_are_rate_limited() {
        let logs = Logs::default();
        let _logging = logs.warnings();
        let calls = Arc::new(AtomicU64::new(0));
        let served = Arc::clone(&calls);
        let server = spawn_http_server(move |_| {
            let n = served.fetch_add(1, Ordering::Relaxed);
            Some(if n == 1 {
                ("200 OK", list(8453, NOW, &[B]))
            } else {
                ("503 Service Unavailable", String::new())
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);

        for offset in [0, 6, 12] {
            now.store(NOW + offset, Ordering::Relaxed);
            settled(&desks).await;
        }
        assert_eq!(server.request_count(), 3);
        assert_eq!(logs.count("desk list not read"), 1);
    }
}
