//! The desks whose listings a feed serves.
//!
//! Anyone can open a listing on the front and post quotes to it, so a listing is served only
//! where its maker's desk contract is approved: the set given to
//! [`EfficientPropFeedBuilder::with_approved_desks`], or the list read from the protocol's URL, or
//! from [`EfficientPropFeedBuilder::with_approved_desks_url`], while that list is fresh. The
//! setter's doc says what the URL answers, when it is read and what rules while it is not.
//!
//! [`EfficientPropFeedBuilder::with_approved_desks`]:
//! crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::with_approved_desks
//! [`EfficientPropFeedBuilder::with_approved_desks_url`]:
//! crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::with_approved_desks_url

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alloy::primitives::Address;
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use tracing::{warn, Instrument as _};

use crate::{
    pamm::protocols::efficient_prop::overrides::{capped_body, endpoint_text},
    snapshot_feed::errors::FeedError,
};

/// How old the read of a list may be while the list rules, by default: a day.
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
/// serves nothing.
const RETRY_EVERY: Duration = Duration::from_secs(3);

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

/// The newest answer taken: its `updatedAt`, when it was read (both Unix seconds), its desks until
/// a poll finds the read too old, and those of them the builder's own set names, which rule from
/// then on.
#[derive(Debug)]
struct Taken {
    updated_at: u64,
    read_at: u64,
    desks: Option<Arc<BTreeSet<Address>>>,
    also_fixed: Arc<BTreeSet<Address>>,
}

/// What the last reads of the URL left: when it was last asked (Unix seconds), and the newest
/// answer taken.
#[derive(Debug, Default)]
struct Held {
    asked_at: Option<u64>,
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
    /// ruling between two reads.
    pub(super) fn new(
        fixed: BTreeSet<Address>,
        url: Option<Url>,
        chain_id: u64,
        max_age: Duration,
        first_wait: Duration,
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

    /// The desks approved now: the URL's list while its read is fresh, the builder's own set less
    /// the desks that list left out once a poll finds it too old, until a later read is taken, and
    /// the builder's set before any list. Reads the URL where it is due, in a task of its own, so a
    /// poll that ends early loses no read: the first poll waits a while for the answer, and a later
    /// one goes by what it holds, so a URL that hangs holds up no poll after the first. Never
    /// fails: a read that fails or is refused is logged, and leaves what ruled before it.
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
            let every = if held.list.is_some() { READ_EVERY } else { RETRY_EVERY };
            let due = held
                .asked_at
                .is_none_or(|asked| now.abs_diff(asked) >= every.as_secs());
            if due {
                held.asked_at = Some(now);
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
                Arc::clone(
                    taken
                        .desks
                        .as_ref()
                        .unwrap_or(&taken.also_fixed),
                )
            }
            None => Arc::clone(&self.fixed),
        }
    }

    /// Whether the last poll approved nobody for want of the URL's list: none rules, never read or
    /// too old, and the builder's set leaves no desk. An empty list that rules approves nobody by
    /// itself.
    pub(super) fn wants_a_list(&self) -> bool {
        self.remote
            .as_ref()
            .is_some_and(|remote| {
                let held = remote
                    .held
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match &held.list {
                    Some(taken) => taken.desks.is_none() && taken.also_fixed.is_empty(),
                    None => self.fixed.is_empty(),
                }
            })
    }
}

impl Remote {
    /// Reads the URL and takes its list, the builder's own set being `fixed` and the wall clock
    /// reading `now`.
    async fn refresh(self: Arc<Self>, fixed: Arc<BTreeSet<Address>>, now: u64) {
        let answer = self.read(now).await;
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match answer {
            Ok(list)
                if held
                    .list
                    .as_ref()
                    .is_some_and(|held| list.updated_at < held.updated_at) =>
            {
                warn!(
                    updated_at = list.updated_at,
                    "Efficient PropAMM desk list refused: stamped before the list held"
                );
            }
            Ok(list) => {
                let desks: BTreeSet<Address> = list.desks.into_iter().collect();
                held.list = Some(Taken {
                    updated_at: list.updated_at,
                    read_at: now,
                    also_fixed: Arc::new(
                        desks
                            .intersection(&fixed)
                            .copied()
                            .collect(),
                    ),
                    desks: Some(Arc::new(desks)),
                });
            }
            Err(error) => warn!(
                %error,
                last_read_secs_ago = ?held.list.as_ref().map(|list| now.abs_diff(list.read_at)),
                max_age_secs = self.max_age_secs,
                "Efficient PropAMM desk list not read"
            ),
        }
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
        if status != StatusCode::OK {
            return Err(FeedError::Connection(format!(
                "Efficient PropAMM desk list: HTTP {status}"
            )));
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
    const NOW: u64 = 1_800_000_000;
    /// The largest age the lists here are read under.
    const TEN_MINUTES: Duration = Duration::from_secs(600);

    fn list(chain: u64, updated_at: u64, desks: &[Address]) -> String {
        serde_json::json!({ "chainId": chain, "updatedAt": updated_at, "desks": desks }).to_string()
    }

    /// The desks approved through `url` beside the builder's own `[A]`, the clock reading `now`.
    /// The first poll waits for as long as the read may take.
    fn approved(url: &str, now: &Arc<AtomicU64>) -> ApprovedDesks {
        approved_waiting(url, now, 2 * READ_TIMEOUT)
    }

    /// The same, the first poll waiting `first_wait` for the read.
    fn approved_waiting(url: &str, now: &Arc<AtomicU64>, first_wait: Duration) -> ApprovedDesks {
        let mut desks = ApprovedDesks::new(
            BTreeSet::from([A]),
            Some(Url::parse(url).unwrap()),
            1,
            TEN_MINUTES,
            first_wait,
        )
        .unwrap();
        let now = Arc::clone(now);
        desks.clock = Arc::new(move || now.load(Ordering::Relaxed));
        desks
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
    /// builder's set, and a later one by the list.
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
        let desks = approved_waiting(&server.url(), &now, Duration::from_millis(50));

        assert_eq!(*desks.current().await, BTreeSet::from([A]));

        assert_eq!(settled(&desks).await, BTreeSet::from([B]));
        assert_eq!(server.request_count(), 1);
    }

    /// Until a first list was taken the URL is asked again after 3 seconds, so a restart while its
    /// host is down is over soon after the host is back; from then on every 15.
    #[tokio::test]
    async fn a_url_that_gave_no_list_yet_is_asked_again_sooner() {
        let up = Arc::new(AtomicU64::new(0));
        let served = Arc::clone(&up);
        let server = spawn_http_server(move |_| {
            (served.load(Ordering::Relaxed) == 1).then(|| ("200 OK", list(1, NOW, &[B])))
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);
        let at = |secs: u64| {
            now.store(NOW + secs, Ordering::Relaxed);
            settled(&desks)
        };

        assert_eq!(at(0).await, BTreeSet::from([A]));
        up.store(1, Ordering::Relaxed);
        assert_eq!(at(2).await, BTreeSet::from([A]));
        assert_eq!(at(3).await, BTreeSet::from([B]));
        let asked = server.request_count();
        at(17).await;
        assert_eq!(server.request_count(), asked);
        at(18).await;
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
            (served.load(Ordering::Relaxed) == 1).then(|| ("200 OK", list(1, NOW, &[B])))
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
            ApprovedDesks::new(BTreeSet::from([A]), None, 1, TEN_MINUTES, Duration::ZERO).unwrap();

        assert_eq!(*desks.current().await, BTreeSet::from([A]));
    }

    /// A list taken replaces the builder's set, desks it leaves out included, until its read is
    /// ten minutes old, however long ago it last changed. A read that fails meanwhile (a 503, as
    /// the list's server answers with no valid source) changes nothing, and once the read is too
    /// old the builder's set rules less what the list left out: the failing URL brings no desk in,
    /// and where that leaves nobody a list is wanted, as it is not while an empty one rules.
    #[rstest::rstest]
    #[case::a_list_dropping_the_builders_desk(&[B], BTreeSet::new())]
    #[case::a_list_keeping_it(&[A, B], BTreeSet::from([A]))]
    #[case::an_empty_list(&[], BTreeSet::new())]
    #[tokio::test]
    async fn a_list_rules_until_its_read_is_too_old(
        #[case] listed: &'static [Address],
        #[case] after: BTreeSet<Address>,
    ) {
        let up = Arc::new(AtomicU64::new(1));
        let served = Arc::clone(&up);
        let server = spawn_http_server(move |_| {
            Some(if served.load(Ordering::Relaxed) == 1 {
                ("200 OK", list(1, NOW - 86_400, listed))
            } else {
                ("503 Service Unavailable", list(1, NOW, &[A, B]))
            })
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);
        let listed: BTreeSet<Address> = listed.iter().copied().collect();

        assert_eq!(*desks.current().await, listed);
        assert!(!desks.wants_a_list());
        up.store(0, Ordering::Relaxed);
        now.store(NOW + 600, Ordering::Relaxed);
        assert_eq!(settled(&desks).await, listed);
        assert_eq!(server.request_count(), 2);
        now.store(NOW + 601, Ordering::Relaxed);
        assert_eq!(*desks.current().await, after);
        assert_eq!(desks.wants_a_list(), after.is_empty());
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

        // The builder's own desk, less those the list left out, until the read beside this poll.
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
            (served.load(Ordering::Relaxed) == 1).then(|| ("200 OK", list(1, NOW, &[B])))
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

    /// An answer that cannot be trusted leaves the builder's own set ruling: any status but 200
    /// whatever its body, another chain's, one stamped zero or ahead of the clock, one that is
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
        let desks = approved(&server.url(), &Arc::new(AtomicU64::new(NOW)));

        assert_eq!(*desks.current().await, BTreeSet::from([A]));
    }

    #[tokio::test]
    async fn an_unreachable_url_leaves_the_builders_set() {
        let desks = approved("http://127.0.0.1:1/desks", &Arc::new(AtomicU64::new(NOW)));

        assert_eq!(*desks.current().await, BTreeSet::from([A]));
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
        let desks = approved(&redirect.url(), &Arc::new(AtomicU64::new(NOW)));

        assert_eq!(*desks.current().await, BTreeSet::from([A]));
        assert_eq!(redirect.request_count(), 1);
        assert_eq!(target.request_count(), 0);
    }

    /// A list stamped before the one held does not replace it.
    #[tokio::test]
    async fn an_older_list_does_not_replace_a_newer_one() {
        let stamp = Arc::new(AtomicU64::new(NOW));
        let served = Arc::clone(&stamp);
        let server = spawn_http_server(move |_| {
            let at = served.load(Ordering::Relaxed);
            Some(("200 OK", list(1, at, if at == NOW { &[B] } else { &[A, B] })))
        })
        .await;
        let now = Arc::new(AtomicU64::new(NOW));
        let desks = approved(&server.url(), &now);

        desks.current().await;
        stamp.store(NOW - 1, Ordering::Relaxed);
        now.store(NOW + 60, Ordering::Relaxed);
        assert_eq!(settled(&desks).await, BTreeSet::from([B]));
        assert_eq!(server.request_count(), 2);
    }
}
