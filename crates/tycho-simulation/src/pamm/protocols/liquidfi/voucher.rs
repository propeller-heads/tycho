//! LiquidFi's discount vouchers: one reusable voucher per direction from PancakeSwap's voucher
//! service, held until shortly before it expires.
//!
//! A voucher the service signs without an `origin` names the contract that calls the entry, one
//! direction and a deadline (about 100 s after issue), and no amount: until the deadline it
//! serves any number of swaps of any size that this caller makes in that direction. The feed asks
//! for one per direction with the caller as the recipient too, since the caller is the router a
//! route settles through and the voucher serves every route, and quotes with it, so the states
//! price the discount. The request and response follow PancakeSwap's partner guide for the
//! voucher service (`POST /public/v1/{chainId}/vouchers/firm`).

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use alloy::{primitives::Address, sol_types::SolValue};
use futures::future::join_all;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use tracing::warn;
use tycho_common::Bytes;

use crate::{
    pamm::protocols::liquidfi::models::{DiscountVoucher, LiquidfiSupportedChain},
    snapshot_feed::{
        errors::FeedError,
        http::{fetch_json, nothing_refused},
    },
};

/// PancakeSwap's production voucher service.
pub const DEFAULT_VOUCHER_URL: &str = "https://propamm-voucher.pancakeswap.com";

/// The longest one firm request may take. Requests run concurrently with each other and with the
/// poll's chain reads, so a refresh adds at most this to a poll, well inside its 2 s budget.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);

/// A held voucher is replaced once it has less than this left. With vouchers lasting about 100 s,
/// each direction is asked for again about once a minute.
const REFRESH_BELOW_SECS: u64 = 45;

/// A held voucher is quoted with only while it has at least this left: a route priced with it
/// must still be encoded and land before the deadline, and tycho-execution's encoder leaves out a
/// voucher with less than `LIQUIDFI_VOUCHER_MIN_REMAINING_SECS` (15 s).
const USE_MIN_SECS: u64 = 30;

/// How long a direction the service declined, or whose voucher the entry refused, goes without
/// asking again. A grant changes only when PancakeSwap changes it.
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// How long the feed waits to ask again after a request failed.
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(15);

/// The least time between two vouchers for one direction. A service that issues vouchers with
/// less than [`REFRESH_BELOW_SECS`] left would otherwise be asked again on every poll.
const RENEW_AFTER: Duration = Duration::from_secs(15);

/// How long the feed waits before it asks for a direction's voucher again.
#[derive(Clone, Copy, Debug)]
struct Waits {
    /// After the service declined it or the entry refused its voucher.
    declined: Duration,
    /// After a request failed.
    failed: Duration,
    /// After a voucher was issued.
    issued: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self { declined: RETRY_AFTER, failed: RETRY_AFTER_FAILURE, issued: RENEW_AFTER }
    }
}

/// The most hops the service takes in one request, per the partner guide.
const MAX_HOPS: usize = 8;

/// What a feed needs to quote with LiquidFi's discount vouchers. `Debug` output omits the key.
#[derive(Clone, derive_more::Debug)]
pub struct DiscountVouchers {
    /// The key PancakeSwap issued, sent as `x-api-key`.
    #[debug(skip)]
    pub api_key: String,
    /// The contract that calls the entry, as PancakeSwap registered it for the key: the
    /// TychoRouter that settles the routes. A voucher serves only swaps it makes.
    pub caller: Address,
    /// The voucher service; [`DEFAULT_VOUCHER_URL`] when `None`.
    pub base_url: Option<String>,
}

/// One direction of one pair, as its tokens: the token sold and the token bought.
pub(super) type TokenDirection = (Address, Address);

/// Talks to the voucher service for one chain. `Debug` output omits the key.
#[derive(derive_more::Debug)]
pub(super) struct VoucherClient {
    #[debug(skip)]
    http: Client,
    firm_url: Url,
    #[debug(skip)]
    api_key: String,
    caller: Address,
    entry: Address,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FirmRequest {
    caller: String,
    recipient: String,
    hops: Vec<FirmHop>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FirmHop {
    entry: String,
    from_token: String,
    to_token: String,
}

#[derive(Deserialize)]
struct FirmResponse {
    hops: Vec<FirmAnswer>,
}

/// One hop's answer: a voucher, or the reason the service declined.
#[derive(Deserialize)]
struct FirmAnswer {
    voucher: Option<IssuedVoucher>,
    declined: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssuedVoucher {
    pricing_data: Bytes,
}

/// What the service answered for one hop.
enum Answer {
    Issued(Bytes),
    Declined(String),
}

impl VoucherClient {
    /// Fails for an empty key or a service URL that is not `http` or `https`.
    pub(super) fn new(
        config: DiscountVouchers,
        chain: LiquidfiSupportedChain,
    ) -> Result<Self, FeedError> {
        let invalid =
            |reason: String| FeedError::InvalidInput(format!("LiquidFi vouchers: {reason}"));
        if config.api_key.is_empty() {
            return Err(invalid("the API key is empty".to_string()));
        }
        let base = config
            .base_url
            .as_deref()
            .unwrap_or(DEFAULT_VOUCHER_URL);
        let firm_url = Url::parse(base)
            .and_then(|base| base.join(&format!("public/v1/{}/vouchers/firm", chain.chain().id())))
            .map_err(|e| invalid(format!("service URL {base}: {e}")))?;
        if !matches!(firm_url.scheme(), "http" | "https") {
            return Err(invalid(format!("service URL {base} is not http or https")));
        }
        Ok(Self {
            http: Client::new(),
            firm_url,
            caller: config.caller,
            api_key: config.api_key,
            entry: chain.entry(),
        })
    }

    /// One firm request for `hops`, at most [`MAX_HOPS`]: each hop's answer, in order.
    async fn firm(&self, hops: &[TokenDirection]) -> Result<Vec<Answer>, FeedError> {
        let caller = self.caller.to_string();
        let body = FirmRequest {
            caller: caller.clone(),
            recipient: caller,
            hops: hops
                .iter()
                .map(|(from, to)| FirmHop {
                    entry: self.entry.to_string(),
                    from_token: from.to_string(),
                    to_token: to.to_string(),
                })
                .collect(),
        };
        let request = self
            .http
            .post(self.firm_url.clone())
            .header("x-api-key", &self.api_key)
            .json(&body);
        let response: FirmResponse = timeout(
            REQUEST_TIMEOUT,
            fetch_json(request, "LiquidFi firm vouchers", nothing_refused),
        )
        .await
        .map_err(|_elapsed| {
            FeedError::Connection(format!(
                "LiquidFi firm vouchers took longer than {REQUEST_TIMEOUT:?}"
            ))
        })??;
        if response.hops.len() != hops.len() {
            return Err(FeedError::Parsing(format!(
                "LiquidFi firm vouchers answered {} hops for {}",
                response.hops.len(),
                hops.len()
            )));
        }
        response
            .hops
            .into_iter()
            .map(|answer| match (answer.voucher, answer.declined) {
                (Some(voucher), _) => Ok(Answer::Issued(voucher.pricing_data)),
                (None, Some(reason)) => Ok(Answer::Declined(reason)),
                // Neither key: the response format changed, which must not pass as a decline.
                (None, None) => Err(FeedError::Parsing(
                    "LiquidFi firm vouchers answered a hop with neither a voucher nor a decline"
                        .to_string(),
                )),
            })
            .collect()
    }

    /// The deadline of `pricing_data` when it is a voucher the entry accepts from this caller in
    /// `direction`, or why it is not.
    fn deadline_if_usable(
        &self,
        pricing_data: &Bytes,
        (from, to): TokenDirection,
    ) -> Result<u64, String> {
        let (voucher, _signature) =
            <(DiscountVoucher, alloy::primitives::Bytes)>::abi_decode_params(pricing_data)
                .map_err(|e| format!("does not decode: {e}"))?;
        if !voucher.nonce.is_zero() {
            return Err("is single-use".to_string());
        }
        if voucher.origin != Address::ZERO {
            return Err(format!("is bound to the transaction sender {}", voucher.origin));
        }
        if voucher.caller != self.caller {
            return Err(format!("is for caller {}", voucher.caller));
        }
        let matches = |bound: Address, token: Address| bound == Address::ZERO || bound == token;
        if !matches(voucher.fromToken, from) || !matches(voucher.toToken, to) {
            return Err("is for another direction".to_string());
        }
        u64::try_from(voucher.deadline)
            .map_err(|_overflow| format!("has deadline {}, past any clock", voucher.deadline))
    }
}

/// What the feed knows about one direction's voucher.
#[derive(Clone, Debug)]
enum Held {
    Voucher {
        pricing_data: Bytes,
        deadline: u64,
        issued: Instant,
    },
    /// Declined by the service, refused by the entry or failing a check; asked for again from
    /// `until`.
    Without {
        until: Instant,
    },
}

/// The vouchers of one feed, by direction, refreshed before they expire.
#[derive(derive_more::Debug)]
pub(super) struct Vouchers {
    client: VoucherClient,
    #[debug(skip)]
    held: Mutex<HashMap<TokenDirection, Held>>,
    /// No request before this, after one failed.
    #[debug(skip)]
    retry_at: Mutex<Option<Instant>>,
    waits: Waits,
}

/// The guarded value, also after a thread panicked holding the lock: the maps hold no invariant a
/// half-done update could break.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Vouchers {
    pub(super) fn new(client: VoucherClient) -> Self {
        Self { client, held: Mutex::default(), retry_at: Mutex::default(), waits: Waits::default() }
    }

    /// Asks the service for a voucher in each of `directions` that has none with at least
    /// [`REFRESH_BELOW_SECS`] left, was not declined lately and got no voucher in the last
    /// [`RENEW_AFTER`], in concurrent requests of at most [`MAX_HOPS`] hops. A failed request is
    /// logged and leaves the held vouchers as they are: the feed quotes on without the missing ones
    /// and asks again after [`RETRY_AFTER_FAILURE`].
    pub(super) async fn refresh(&self, directions: &[TokenDirection]) {
        let now = Instant::now();
        if lock(&self.retry_at).is_some_and(|retry_at| now < retry_at) {
            return;
        }
        let Some(now_secs) = unix_now() else {
            warn!("the system clock reads before 1970; not asking for LiquidFi vouchers");
            return;
        };
        let due: Vec<TokenDirection> = {
            let held = lock(&self.held);
            let renew_by = now_secs + REFRESH_BELOW_SECS;
            directions
                .iter()
                .filter(|direction| match held.get(*direction) {
                    None => true,
                    Some(Held::Voucher { deadline, issued, pricing_data: _ }) => {
                        *deadline < renew_by && now >= *issued + self.waits.issued
                    }
                    Some(Held::Without { until }) => *until <= now,
                })
                .copied()
                .collect()
        };
        let chunks: Vec<&[TokenDirection]> = due.chunks(MAX_HOPS).collect();
        let answers = join_all(
            chunks
                .iter()
                .map(|hops| self.client.firm(hops)),
        )
        .await;
        let mut without = Vec::new();
        for (hops, answers) in chunks.into_iter().zip(answers) {
            match answers {
                Ok(answers) => without.extend(self.store(hops, answers)),
                Err(error) => {
                    warn!(%error, "LiquidFi vouchers unavailable; quoting without the missing ones");
                    *lock(&self.retry_at) = Some(Instant::now() + self.waits.failed);
                }
            }
        }
        if let Some(first) = without.first() {
            warn!(
                directions = without.len(),
                first = %first,
                "LiquidFi vouchers not held; those directions quote at the standard price"
            );
        }
    }

    /// Holds each issued voucher that passes the checks; returns why each other hop goes without.
    fn store(&self, hops: &[TokenDirection], answers: Vec<Answer>) -> Vec<String> {
        let mut held = lock(&self.held);
        let mut without = Vec::new();
        for (direction, answer) in hops.iter().zip(answers) {
            let (from, to) = direction;
            let entry = match answer {
                Answer::Issued(data) => match self
                    .client
                    .deadline_if_usable(&data, *direction)
                {
                    Ok(deadline) => {
                        Held::Voucher { pricing_data: data, deadline, issued: Instant::now() }
                    }
                    Err(reason) => {
                        without.push(format!("{from}->{to}: the voucher {reason}"));
                        Held::Without { until: Instant::now() + self.waits.declined }
                    }
                },
                Answer::Declined(reason) => {
                    without.push(format!("{from}->{to}: declined ({reason})"));
                    Held::Without { until: Instant::now() + self.waits.declined }
                }
            };
            held.insert(*direction, entry);
        }
        without
    }

    /// The `pricingData` of `direction`'s voucher, while it has at least [`USE_MIN_SECS`] left.
    pub(super) fn pricing_data(&self, direction: TokenDirection) -> Option<Bytes> {
        match lock(&self.held).get(&direction)? {
            Held::Voucher { pricing_data, deadline, issued: _ }
                if unix_now().is_some_and(|now| *deadline >= now + USE_MIN_SECS) =>
            {
                Some(pricing_data.clone())
            }
            Held::Voucher { pricing_data: _, deadline: _, issued: _ } |
            Held::Without { until: _ } => None,
        }
    }

    /// Drops `direction`'s voucher after the entry refused `pricing_data` (revoked, or no longer
    /// signed by a signer it trusts), and asks for another after [`RETRY_AFTER`]. Keeps a voucher
    /// renewed since that one was probed.
    pub(super) fn forget(&self, direction: TokenDirection, pricing_data: &Bytes) {
        let mut held = lock(&self.held);
        let Some(Held::Voucher { pricing_data: held_data, deadline: _, issued: _ }) =
            held.get(&direction)
        else {
            return;
        };
        if held_data != pricing_data {
            return;
        }
        warn!(from = %direction.0, to = %direction.1, "the LiquidFi entry refused a voucher; quoting without it");
        held.insert(direction, Held::Without { until: Instant::now() + self.waits.declined });
    }
}

/// Seconds since the epoch; `None` when the clock reads earlier, which holds no voucher usable.
fn unix_now() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pamm::protocols::liquidfi::test_support::{voucher_service, ROUTER, USDC, USDT, WBNB},
        snapshot_feed::http::test_support::spawn_http_server,
    };

    const SELL_WBNB: TokenDirection = (WBNB, USDT);
    const SELL_USDC: TokenDirection = (USDC, USDT);

    /// Every wait, short enough for a test to sleep through.
    const WAIT: Duration = Duration::from_millis(100);

    fn vouchers(url: String, caller: Address) -> Vouchers {
        let config = DiscountVouchers { api_key: "key".to_string(), caller, base_url: Some(url) };
        Vouchers {
            waits: Waits { declined: WAIT, failed: WAIT, issued: WAIT },
            ..Vouchers::new(VoucherClient::new(config, LiquidfiSupportedChain::Bsc).unwrap())
        }
    }

    /// One request covers every direction due, and a voucher with time left is not asked again.
    #[tokio::test]
    async fn fresh_vouchers_are_held_and_not_asked_again() {
        let service = voucher_service(100, vec![]).await;
        let vouchers = vouchers(service.url(), ROUTER);

        vouchers
            .refresh(&[SELL_WBNB, SELL_USDC])
            .await;
        vouchers
            .refresh(&[SELL_WBNB, SELL_USDC])
            .await;

        assert_eq!(service.request_count(), 1);
        assert!(vouchers
            .pricing_data(SELL_WBNB)
            .is_some());
        assert!(vouchers
            .pricing_data(SELL_USDC)
            .is_some());
        assert!(vouchers
            .pricing_data((USDT, WBNB))
            .is_none());
    }

    /// A voucher with less than the refresh margin left is quoted with while it still has the
    /// margin of use, and asked for again once the wait after an issue has passed: a service that
    /// issues such vouchers is not asked on every poll.
    #[tokio::test]
    async fn a_voucher_near_its_deadline_is_renewed_after_a_wait() {
        let service = voucher_service(REFRESH_BELOW_SECS - 5, vec![]).await;
        let vouchers = vouchers(service.url(), ROUTER);

        vouchers.refresh(&[SELL_WBNB]).await;
        assert!(vouchers
            .pricing_data(SELL_WBNB)
            .is_some());
        vouchers.refresh(&[SELL_WBNB]).await;
        assert_eq!(service.request_count(), 1);
        tokio::time::sleep(WAIT).await;
        vouchers.refresh(&[SELL_WBNB]).await;

        assert_eq!(service.request_count(), 2);
    }

    /// A voucher with less than the margin of use left is not quoted with.
    #[tokio::test]
    async fn a_voucher_too_close_to_its_deadline_is_not_used() {
        let service = voucher_service(USE_MIN_SECS - 5, vec![]).await;
        let vouchers = vouchers(service.url(), ROUTER);

        vouchers.refresh(&[SELL_WBNB]).await;

        assert!(vouchers
            .pricing_data(SELL_WBNB)
            .is_none());
    }

    /// A declined direction goes without, and is asked again once the retry delay passes.
    #[tokio::test]
    async fn a_declined_direction_goes_without_for_a_while() {
        let service = voucher_service(100, vec![USDC]).await;
        let vouchers = vouchers(service.url(), ROUTER);

        vouchers
            .refresh(&[SELL_WBNB, SELL_USDC])
            .await;
        vouchers
            .refresh(&[SELL_WBNB, SELL_USDC])
            .await;
        assert!(vouchers
            .pricing_data(SELL_WBNB)
            .is_some());
        assert!(vouchers
            .pricing_data(SELL_USDC)
            .is_none());
        assert_eq!(service.request_count(), 1);
        tokio::time::sleep(WAIT).await;
        vouchers
            .refresh(&[SELL_WBNB, SELL_USDC])
            .await;

        assert_eq!(service.request_count(), 2);
    }

    /// A voucher issued to another caller would revert every swap; it is dropped.
    #[tokio::test]
    async fn a_voucher_for_another_caller_is_dropped() {
        let service = voucher_service(100, vec![]).await;
        let vouchers = vouchers(service.url(), USDC);

        vouchers.refresh(&[SELL_WBNB]).await;

        assert!(vouchers
            .pricing_data(SELL_WBNB)
            .is_none());
    }

    /// A failing service leaves the feed without vouchers, and is asked again only once the
    /// retry delay passes.
    #[tokio::test]
    async fn a_failing_service_is_retried_after_a_delay() {
        let service = spawn_http_server(|_| {
            Some(("503 Service Unavailable", r#"{"error":"config_stale"}"#.to_string()))
        })
        .await;
        let vouchers = vouchers(service.url(), ROUTER);

        vouchers.refresh(&[SELL_WBNB]).await;
        vouchers.refresh(&[SELL_WBNB]).await;
        assert!(vouchers
            .pricing_data(SELL_WBNB)
            .is_none());
        assert_eq!(service.request_count(), 1);
        tokio::time::sleep(WAIT).await;
        vouchers.refresh(&[SELL_WBNB]).await;

        assert_eq!(service.request_count(), 2);
    }

    /// A hop answered with neither a voucher nor a decline is a change of the response format,
    /// which fails the request rather than passing as a decline.
    #[tokio::test]
    async fn a_hop_with_neither_voucher_nor_decline_fails_the_request() {
        let service = spawn_http_server(|_| {
            let answer = r#"{"chainId":56,"signer":"0x00","hops":[{"entry":"0x00","denied":"x"}]}"#;
            Some(("200 OK", answer.to_string()))
        })
        .await;
        let vouchers = vouchers(service.url(), ROUTER);

        let error = vouchers
            .client
            .firm(&[SELL_WBNB])
            .await
            .err()
            .unwrap();

        assert!(matches!(error, FeedError::Parsing(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("neither a voucher nor a decline"),
            "{error}"
        );
    }

    /// The feed stops quoting with a voucher well before the encoder stops sending it, so a
    /// route priced on a fresh snapshot carries the voucher its quote included.
    #[test]
    fn the_feed_stops_using_a_voucher_before_the_encoder_does() {
        let encoder_margin = tycho_execution::encoding::evm::LIQUIDFI_VOUCHER_MIN_REMAINING_SECS;

        assert!(USE_MIN_SECS >= 2 * encoder_margin, "{USE_MIN_SECS} vs {encoder_margin}");
    }

    #[tokio::test]
    async fn a_forgotten_voucher_is_not_used() {
        let service = voucher_service(100, vec![]).await;
        let vouchers = vouchers(service.url(), ROUTER);
        vouchers.refresh(&[SELL_WBNB]).await;

        let refused = vouchers
            .pricing_data(SELL_WBNB)
            .unwrap();

        vouchers.forget(SELL_WBNB, &refused);

        assert!(vouchers
            .pricing_data(SELL_WBNB)
            .is_none());
    }

    /// A refusal of an earlier voucher leaves the one renewed since in place.
    #[tokio::test]
    async fn a_renewed_voucher_outlives_the_refusal_of_its_predecessor() {
        let service = voucher_service(100, vec![]).await;
        let vouchers = vouchers(service.url(), ROUTER);
        vouchers.refresh(&[SELL_WBNB]).await;
        let renewed = vouchers.pricing_data(SELL_WBNB);

        vouchers.forget(SELL_WBNB, &Bytes::from(vec![1u8; 32]));

        assert_eq!(vouchers.pricing_data(SELL_WBNB), renewed);
        assert!(renewed.is_some());
    }

    /// The service's answer to a firm request for both WETH/USDC directions on Base, recorded on
    /// 2026-12-10 for the Base TychoRouter: both vouchers decode, are reusable, are for that
    /// router and their direction, and expire 100 s after issue.
    #[test]
    fn a_recorded_service_answer_holds_usable_vouchers() {
        const BASE_ROUTER: Address =
            alloy::primitives::address!("d374c00614f95492d816b5957e3797ce3f0c445c");
        const WETH: Address =
            alloy::primitives::address!("4200000000000000000000000000000000000006");
        const BASE_USDC: Address =
            alloy::primitives::address!("833589fcd6edb6e08f4c7c32d4f71b54bda02913");
        let response: FirmResponse =
            serde_json::from_str(include_str!("testdata/firm_base_1796908896.json")).unwrap();
        let config =
            DiscountVouchers { api_key: "key".to_string(), caller: BASE_ROUTER, base_url: None };
        let client = VoucherClient::new(config, LiquidfiSupportedChain::Base).unwrap();

        let directions = [(WETH, BASE_USDC), (BASE_USDC, WETH)];
        assert_eq!(response.hops.len(), directions.len());
        for (answer, direction) in response
            .hops
            .into_iter()
            .zip(directions)
        {
            let data = answer.voucher.unwrap().pricing_data;
            assert_eq!(client.deadline_if_usable(&data, direction), Ok(1_796_908_896 + 100));
        }
    }

    /// The service's answer to a firm request for every BSC direction, recorded on 2026-12-14
    /// for the BSC TychoRouter with a key that has no BSC grant: each hop declines with a reason
    /// string, which the client reads as a declined direction.
    #[tokio::test]
    async fn a_recorded_decline_reads_as_declined_directions() {
        let service = spawn_http_server(|_request| {
            let answer = include_str!("testdata/firm_bsc_declined_1797243966.json");
            Some(("200 OK", answer.to_string()))
        })
        .await;
        let config = DiscountVouchers {
            api_key: "key".to_string(),
            caller: ROUTER,
            base_url: Some(service.url()),
        };
        let client = VoucherClient::new(config, LiquidfiSupportedChain::Bsc).unwrap();

        let answers = client
            .firm(&[(USDT, WBNB), (WBNB, USDT), (USDT, USDC), (USDC, USDT)])
            .await
            .unwrap();

        assert_eq!(answers.len(), 4);
        for answer in answers {
            let Answer::Declined(reason) = answer else {
                panic!("the recorded answer issues no voucher");
            };
            assert_eq!(reason, "no_grant");
        }
    }

    /// Asks the live service for vouchers for both WETH/USDC directions on Base, for the Base
    /// TychoRouter, and holds both. Needs `LIQUIDFI_VOUCHER_API_KEY` (a key with a Base grant).
    #[tokio::test]
    #[ignore = "calls the live voucher service"]
    async fn the_live_service_issues_usable_vouchers() {
        const WETH: Address =
            alloy::primitives::address!("4200000000000000000000000000000000000006");
        const BASE_USDC: Address =
            alloy::primitives::address!("833589fcd6edb6e08f4c7c32d4f71b54bda02913");
        let api_key =
            std::env::var("LIQUIDFI_VOUCHER_API_KEY").expect("LIQUIDFI_VOUCHER_API_KEY is not set");
        let router =
            tycho_execution::encoding::evm::get_router_address(&tycho_common::models::Chain::Base)
                .unwrap()
                .clone();
        let config =
            DiscountVouchers { api_key, caller: Address::from_slice(&router), base_url: None };
        let vouchers =
            Vouchers::new(VoucherClient::new(config, LiquidfiSupportedChain::Base).unwrap());

        vouchers
            .refresh(&[(WETH, BASE_USDC), (BASE_USDC, WETH)])
            .await;

        assert!(vouchers
            .pricing_data((WETH, BASE_USDC))
            .is_some());
        assert!(vouchers
            .pricing_data((BASE_USDC, WETH))
            .is_some());
    }

    #[test]
    fn settings_the_service_cannot_take_are_refused() {
        let good = DiscountVouchers { api_key: "key".to_string(), caller: ROUTER, base_url: None };
        for config in [
            DiscountVouchers { api_key: String::new(), ..good.clone() },
            DiscountVouchers {
                base_url: Some("ftp://vouchers.example".to_string()),
                ..good.clone()
            },
        ] {
            let error = VoucherClient::new(config, LiquidfiSupportedChain::Bsc).unwrap_err();
            assert!(matches!(error, FeedError::InvalidInput(_)), "{error}");
        }
        let client = VoucherClient::new(good.clone(), LiquidfiSupportedChain::Bsc).unwrap();
        assert_eq!(
            client.firm_url.as_str(),
            "https://propamm-voucher.pancakeswap.com/public/v1/56/vouchers/firm"
        );
        assert!(!format!("{client:?}").contains("key"));
        assert!(!format!("{good:?}").contains("key"));
    }

    /// A voucher's `pricingData` with a dummy signature and a deadline far ahead.
    fn voucher_data(
        caller: Address,
        origin: Address,
        nonce: u64,
        (from, to): TokenDirection,
    ) -> Bytes {
        let voucher = DiscountVoucher {
            caller,
            origin,
            fromToken: from,
            toToken: to,
            discountMillibps: alloy::primitives::U256::from(2_000u16),
            nonce: alloy::primitives::U256::from(nonce),
            deadline: alloy::primitives::U256::from(4_000_000_000u64),
        };
        Bytes::from((voucher, alloy::primitives::Bytes::from(vec![7u8; 65])).abi_encode_params())
    }

    /// A deadline past what a `u64` holds is refused, not truncated.
    #[test]
    fn a_deadline_past_any_clock_is_refused() {
        let config =
            DiscountVouchers { api_key: "key".to_string(), caller: ROUTER, base_url: None };
        let client = VoucherClient::new(config, LiquidfiSupportedChain::Bsc).unwrap();
        let voucher = DiscountVoucher {
            caller: ROUTER,
            origin: Address::ZERO,
            fromToken: WBNB,
            toToken: USDT,
            discountMillibps: alloy::primitives::U256::from(2_000u16),
            nonce: alloy::primitives::U256::ZERO,
            deadline: alloy::primitives::U256::from(u64::MAX) + alloy::primitives::U256::from(1u8),
        };
        let data = Bytes::from(
            (voucher, alloy::primitives::Bytes::from(vec![7u8; 65])).abi_encode_params(),
        );

        let error = client
            .deadline_if_usable(&data, SELL_WBNB)
            .unwrap_err();

        assert!(error.contains("past any clock"), "{error}");
    }

    /// The feed and tycho-execution's encoder each check a voucher's terms. They agree on every
    /// case, so the feed never quotes with a voucher the encoder would leave out.
    #[test]
    fn the_feed_and_the_encoder_accept_the_same_vouchers() {
        use tycho_common::models::{protocol::ProtocolComponent, token::Token, Chain};
        use tycho_execution::encoding::{
            evm::swap_encoder::swap_encoder_registry::SwapEncoderRegistry,
            models::{EncodingContext, Swap},
        };

        let config =
            DiscountVouchers { api_key: "key".to_string(), caller: ROUTER, base_url: None };
        let client = VoucherClient::new(config, LiquidfiSupportedChain::Bsc).unwrap();
        let executors = format!(
            r#"{{"bsc": {{"{}": "{}"}}}}"#,
            crate::pamm::protocols::liquidfi::PROTOCOL_SYSTEM,
            Bytes::zero(20)
        );
        let registry = SwapEncoderRegistry::new(Chain::Bsc)
            .add_default_encoders(Some(executors))
            .unwrap();
        let encoder = registry
            .get_encoder(crate::pamm::protocols::liquidfi::PROTOCOL_SYSTEM)
            .unwrap();
        let token = |address: Address| {
            Token::new(&Bytes::from(address.to_vec()), "T", 18, 0, &[Some(10_000)], Chain::Bsc, 100)
        };
        let context = EncodingContext {
            router_address: Some(Bytes::from(ROUTER.to_vec())),
            group_token_in: Bytes::from(WBNB.to_vec()),
            group_token_out: Bytes::from(USDT.to_vec()),
            origin: None,
        };
        let zero = Address::ZERO;

        for (case, data, usable) in [
            ("usable", voucher_data(ROUTER, zero, 0, SELL_WBNB), true),
            ("wildcard tokens", voucher_data(ROUTER, zero, 0, (zero, zero)), true),
            ("single-use", voucher_data(ROUTER, zero, 1, SELL_WBNB), false),
            ("bound to a sender", voucher_data(ROUTER, USDC, 0, SELL_WBNB), false),
            ("another caller", voucher_data(USDC, zero, 0, SELL_WBNB), false),
            ("another direction", voucher_data(ROUTER, zero, 0, (USDT, WBNB)), false),
            ("another bought token", voucher_data(ROUTER, zero, 0, (WBNB, USDC)), false),
        ] {
            let component = ProtocolComponent {
                id: "liquidfi".to_string(),
                protocol_system: crate::pamm::protocols::liquidfi::PROTOCOL_SYSTEM.to_string(),
                chain: Chain::Bsc,
                tokens: vec![Bytes::from(USDT.to_vec()), Bytes::from(WBNB.to_vec())],
                static_attributes: [(
                    format!(
                        "{}{}",
                        crate::pamm::protocols::liquidfi::VOUCHER_ATTRIBUTE_PREFIX,
                        Bytes::from(WBNB.to_vec())
                    ),
                    data.clone(),
                )]
                .into(),
                ..Default::default()
            };
            let swap = Swap::new(component, token(WBNB), token(USDT), Default::default());
            let sent = encoder
                .encode_swap(&swap, &context)
                .unwrap()
                .len() >
                40;

            assert_eq!(
                client
                    .deadline_if_usable(&data, SELL_WBNB)
                    .is_ok(),
                usable,
                "feed: {case}"
            );
            assert_eq!(sent, usable, "encoder: {case}");
        }
    }

    /// A reusable voucher for the caller in the direction, or one whose tokens are wildcards, is
    /// usable; one bound to a transaction sender, a single-use one, one for the other direction
    /// and bytes that are not a voucher are not.
    #[test]
    fn only_reusable_vouchers_for_the_caller_and_direction_are_usable() {
        let config =
            DiscountVouchers { api_key: "key".to_string(), caller: ROUTER, base_url: None };
        let client = VoucherClient::new(config, LiquidfiSupportedChain::Bsc).unwrap();
        let voucher = |origin, nonce: u64, from, to| {
            let voucher = DiscountVoucher {
                caller: ROUTER,
                origin,
                fromToken: from,
                toToken: to,
                discountMillibps: alloy::primitives::U256::from(2_000u16),
                nonce: alloy::primitives::U256::from(nonce),
                deadline: alloy::primitives::U256::from(4_000_000_000u64),
            };
            Bytes::from(
                (voucher, alloy::primitives::Bytes::from(vec![7u8; 65])).abi_encode_params(),
            )
        };
        let zero = Address::ZERO;

        for usable in [voucher(zero, 0, WBNB, USDT), voucher(zero, 0, zero, zero)] {
            assert_eq!(client.deadline_if_usable(&usable, SELL_WBNB), Ok(4_000_000_000));
        }
        for (data, reason) in [
            (voucher(zero, 1, WBNB, USDT), "single-use"),
            (voucher(USDC, 0, WBNB, USDT), "bound to the transaction sender"),
            (voucher(zero, 0, USDT, WBNB), "another direction"),
            (Bytes::from(vec![1u8; 31]), "does not decode"),
        ] {
            let error = client
                .deadline_if_usable(&data, SELL_WBNB)
                .unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }
}
