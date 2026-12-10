//! LiquidFi's discount vouchers: one reusable voucher per direction from PancakeSwap's voucher
//! service, held until shortly before it expires.
//!
//! A voucher the service signs without an `origin` names the contract that calls the entry, one
//! direction and a deadline (about 100 s after issue), and no amount: until the deadline it
//! serves any number of swaps of any size that this caller makes in that direction. The feed asks
//! for one per direction with the caller as the recipient too, since the caller is the router a
//! route settles through and the voucher serves every route, and quotes with it, so the states
//! price the discount.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use alloy::{primitives::Address, sol_types::SolValue};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use tracing::{debug, warn};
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

/// The longest a firm request may take before the poll goes on without new vouchers.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(1_500);

/// A held voucher is replaced once it has less than this left. With vouchers lasting about 100 s,
/// each direction is asked for again about once a minute.
const REFRESH_BELOW_SECS: u64 = 45;

/// A held voucher is quoted with only while it has at least this left: a route priced with it
/// must still be encoded and land before the deadline, and the encoder leaves out a voucher with
/// less than 15 s.
const USE_MIN_SECS: u64 = 30;

/// How long a direction the service declined, or whose voucher the entry refused, goes without
/// asking again; and how long the feed waits after a failed request.
const RETRY_AFTER: Duration = Duration::from_secs(60);
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(15);

/// The most hops the service takes in one request.
const MAX_HOPS: usize = 8;

/// What a feed needs to quote with LiquidFi's discount vouchers. `Debug` output omits the key.
#[derive(Clone, derive_more::Debug)]
pub struct DiscountVouchers {
    /// The key PancakeSwap issued, sent as `x-api-key`.
    #[debug(skip)]
    pub api_key: String,
    /// The contract that calls the entry, as PancakeSwap registered it for the key: the
    /// TychoRouter that settles the routes. A voucher serves only swaps it makes.
    pub caller: Bytes,
    /// The voucher service; [`DEFAULT_VOUCHER_URL`] when `None`.
    pub base_url: Option<String>,
}

/// One direction of one pair: the token sold and the token bought.
pub(super) type Direction = (Address, Address);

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

impl VoucherClient {
    /// Fails for an empty key, a caller that is not an address, or a service URL that is not
    /// `http` or `https`.
    pub(super) fn new(
        config: &DiscountVouchers,
        chain: LiquidfiSupportedChain,
    ) -> Result<Self, FeedError> {
        let invalid =
            |reason: String| FeedError::InvalidInput(format!("LiquidFi vouchers: {reason}"));
        if config.api_key.is_empty() {
            return Err(invalid("the API key is empty".to_string()));
        }
        if config.caller.len() != 20 {
            return Err(invalid(format!("caller {} is not an address", config.caller)));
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
            api_key: config.api_key.clone(),
            caller: Address::from_slice(&config.caller),
            entry: chain.entry(),
        })
    }

    /// One firm request for `hops`, at most [`MAX_HOPS`]: each hop's `pricingData`, or `None`
    /// where the service declined it.
    async fn firm(&self, hops: &[Direction]) -> Result<Vec<Option<Bytes>>, FeedError> {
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
        Ok(response
            .hops
            .into_iter()
            .zip(hops)
            .map(|(answer, (from, to))| match (answer.voucher, answer.declined) {
                (Some(voucher), _) => Some(voucher.pricing_data),
                (None, reason) => {
                    debug!(%from, %to, reason = reason.as_deref().unwrap_or("none given"), "LiquidFi voucher declined");
                    None
                }
            })
            .collect())
    }

    /// The deadline of `pricing_data` when it is a voucher the entry accepts from this caller in
    /// `direction`, or why it is not.
    fn check(&self, pricing_data: &Bytes, (from, to): Direction) -> Result<u64, String> {
        let (voucher, _signature) =
            <(DiscountVoucher, alloy::primitives::Bytes)>::abi_decode_params(pricing_data)
                .map_err(|e| format!("does not decode: {e}"))?;
        if !voucher.nonce.is_zero() || voucher.origin != Address::ZERO {
            return Err("is single-use".to_string());
        }
        if voucher.caller != self.caller {
            return Err(format!("is for caller {}", voucher.caller));
        }
        let matches = |bound: Address, token: Address| bound == Address::ZERO || bound == token;
        if !matches(voucher.fromToken, from) || !matches(voucher.toToken, to) {
            return Err("is for another direction".to_string());
        }
        u64::try_from(voucher.deadline)
            .map_err(|_overflow| format!("deadline {} is past any clock", voucher.deadline))
    }
}

/// What the feed knows about one direction's voucher.
#[derive(Clone, Debug)]
enum Held {
    Voucher {
        pricing_data: Bytes,
        deadline: u64,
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
    held: Mutex<HashMap<Direction, Held>>,
    /// No request before this, after one failed.
    #[debug(skip)]
    retry_at: Mutex<Option<Instant>>,
}

impl Vouchers {
    pub(super) fn new(client: VoucherClient) -> Self {
        Self { client, held: Mutex::default(), retry_at: Mutex::default() }
    }

    /// Asks the service for a voucher in each of `directions` that has none with at least
    /// [`REFRESH_BELOW_SECS`] left and was not declined lately. A failed request is logged and
    /// leaves the held vouchers as they are: the feed quotes on without the missing ones.
    pub(super) async fn refresh(&self, directions: &[Direction]) {
        let now = Instant::now();
        if self
            .retry_at
            .lock()
            .ok()
            .and_then(|retry_at| *retry_at)
            .is_some_and(|retry_at| now < retry_at)
        {
            return;
        }
        let due: Vec<Direction> = {
            let Ok(held) = self.held.lock() else { return };
            let renew_by = unix_now() + REFRESH_BELOW_SECS;
            directions
                .iter()
                .filter(|direction| match held.get(*direction) {
                    None => true,
                    Some(Held::Voucher { deadline, .. }) => *deadline < renew_by,
                    Some(Held::Without { until }) => *until <= now,
                })
                .copied()
                .collect()
        };
        for hops in due.chunks(MAX_HOPS) {
            match self.client.firm(hops).await {
                Ok(answers) => self.store(hops, answers),
                Err(error) => {
                    warn!(%error, "LiquidFi vouchers unavailable; quoting without the missing ones");
                    if let Ok(mut retry_at) = self.retry_at.lock() {
                        *retry_at = Some(Instant::now() + RETRY_AFTER_FAILURE);
                    }
                    return;
                }
            }
        }
    }

    fn store(&self, hops: &[Direction], answers: Vec<Option<Bytes>>) {
        let Ok(mut held) = self.held.lock() else { return };
        let without = Held::Without { until: Instant::now() + RETRY_AFTER };
        for (direction, answer) in hops.iter().zip(answers) {
            let entry = match answer.map(|data| (self.client.check(&data, *direction), data)) {
                Some((Ok(deadline), pricing_data)) => Held::Voucher { pricing_data, deadline },
                Some((Err(reason), _)) => {
                    warn!(from = %direction.0, to = %direction.1, reason, "dropping a LiquidFi voucher");
                    without.clone()
                }
                None => without.clone(),
            };
            held.insert(*direction, entry);
        }
    }

    /// The `pricingData` of `direction`'s voucher, while it has at least [`USE_MIN_SECS`] left.
    pub(super) fn usable(&self, direction: Direction) -> Option<Bytes> {
        let held = self.held.lock().ok()?;
        match held.get(&direction)? {
            Held::Voucher { pricing_data, deadline } if *deadline >= unix_now() + USE_MIN_SECS => {
                Some(pricing_data.clone())
            }
            Held::Voucher { .. } | Held::Without { .. } => None,
        }
    }

    /// Drops `direction`'s voucher after the entry refused it (revoked, or no longer signed by a
    /// signer it trusts), and asks for another after [`RETRY_AFTER`].
    pub(super) fn forget(&self, direction: Direction) {
        warn!(from = %direction.0, to = %direction.1, "the LiquidFi entry refused a voucher; quoting without it");
        if let Ok(mut held) = self.held.lock() {
            held.insert(direction, Held::Without { until: Instant::now() + RETRY_AFTER });
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pamm::protocols::liquidfi::test_support::{
        bytes, voucher_service, ROUTER, USDC, USDT, WBNB,
    };

    const SELL_WBNB: Direction = (WBNB, USDT);
    const SELL_USDC: Direction = (USDC, USDT);

    fn vouchers(url: String, caller: Address) -> Vouchers {
        let config = DiscountVouchers {
            api_key: "key".to_string(),
            caller: bytes(caller),
            base_url: Some(url),
        };
        Vouchers::new(VoucherClient::new(&config, LiquidfiSupportedChain::Bsc).unwrap())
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
        assert!(vouchers.usable(SELL_WBNB).is_some());
        assert!(vouchers.usable(SELL_USDC).is_some());
        assert!(vouchers.usable((USDT, WBNB)).is_none());
    }

    /// A voucher with less than the refresh margin left is asked for again, and quoted with while
    /// it still has the margin of use.
    #[tokio::test]
    async fn a_voucher_near_its_deadline_is_renewed() {
        let service = voucher_service(REFRESH_BELOW_SECS - 5, vec![]).await;
        let vouchers = vouchers(service.url(), ROUTER);

        vouchers.refresh(&[SELL_WBNB]).await;
        assert!(vouchers.usable(SELL_WBNB).is_some());
        vouchers.refresh(&[SELL_WBNB]).await;

        assert_eq!(service.request_count(), 2);
    }

    /// A voucher with less than the margin of use left is not quoted with.
    #[tokio::test]
    async fn a_voucher_too_close_to_its_deadline_is_not_used() {
        let service = voucher_service(USE_MIN_SECS - 5, vec![]).await;
        let vouchers = vouchers(service.url(), ROUTER);

        vouchers.refresh(&[SELL_WBNB]).await;

        assert!(vouchers.usable(SELL_WBNB).is_none());
    }

    /// A declined direction goes without, and is not asked again until the retry delay passes.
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

        assert!(vouchers.usable(SELL_WBNB).is_some());
        assert!(vouchers.usable(SELL_USDC).is_none());
        assert_eq!(service.request_count(), 1);
    }

    /// A voucher issued to another caller would revert every swap; it is dropped.
    #[tokio::test]
    async fn a_voucher_for_another_caller_is_dropped() {
        let service = voucher_service(100, vec![]).await;
        let vouchers = vouchers(service.url(), USDC);

        vouchers.refresh(&[SELL_WBNB]).await;

        assert!(vouchers.usable(SELL_WBNB).is_none());
    }

    /// A failing service leaves the feed without vouchers and is not asked again at once.
    #[tokio::test]
    async fn a_failing_service_is_retried_after_a_delay() {
        let service = crate::snapshot_feed::http::test_support::spawn_http_server(|_| {
            Some(("503 Service Unavailable", r#"{"error":"config_stale"}"#.to_string()))
        })
        .await;
        let vouchers = vouchers(service.url(), ROUTER);

        vouchers.refresh(&[SELL_WBNB]).await;
        vouchers.refresh(&[SELL_WBNB]).await;

        assert!(vouchers.usable(SELL_WBNB).is_none());
        assert_eq!(service.request_count(), 1);
    }

    #[tokio::test]
    async fn a_forgotten_voucher_is_not_used() {
        let service = voucher_service(100, vec![]).await;
        let vouchers = vouchers(service.url(), ROUTER);
        vouchers.refresh(&[SELL_WBNB]).await;

        vouchers.forget(SELL_WBNB);

        assert!(vouchers.usable(SELL_WBNB).is_none());
    }

    #[test]
    fn settings_the_service_cannot_take_are_refused() {
        let good =
            DiscountVouchers { api_key: "key".to_string(), caller: bytes(ROUTER), base_url: None };
        for config in [
            DiscountVouchers { api_key: String::new(), ..good.clone() },
            DiscountVouchers { caller: Bytes::from(vec![1u8; 19]), ..good.clone() },
            DiscountVouchers {
                base_url: Some("ftp://vouchers.example".to_string()),
                ..good.clone()
            },
        ] {
            let error = VoucherClient::new(&config, LiquidfiSupportedChain::Bsc).unwrap_err();
            assert!(matches!(error, FeedError::InvalidInput(_)), "{error}");
        }
        let client = VoucherClient::new(&good, LiquidfiSupportedChain::Bsc).unwrap();
        assert_eq!(
            client.firm_url.as_str(),
            "https://propamm-voucher.pancakeswap.com/public/v1/56/vouchers/firm"
        );
        assert!(!format!("{client:?}").contains("key"));
    }
}
