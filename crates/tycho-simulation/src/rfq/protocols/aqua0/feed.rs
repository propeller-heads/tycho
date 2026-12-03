use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::Arc,
    time::Duration,
};

use num_bigint::BigUint;
use tycho_common::Bytes;

use crate::{
    book::{chain_id, BookFeedConfig, BookSnapshot, ReceivedAt},
    rfq::{
        constants::DEFAULT_QUOTE_TIMEOUT,
        protocols::aqua0::{
            client::{Aqua0Client, AQUA0_API_URL},
            source::Aqua0BookSource,
        },
    },
    snapshot_feed::{
        errors::FeedError,
        http::{default_http_feed_config, run_http_poll_feed, HttpFeedConfig},
        Publisher, SnapshotFeed,
    },
};

/// Aqua0's book feed: every market Aqua0 lists on the chain whose tokens are in the configured
/// universe, each priced from the backend's sampled fills. Built through [`Aqua0FeedBuilder`].
#[derive(Clone, Debug)]
pub struct Aqua0Feed {
    feed_config: HttpFeedConfig,
    source: Aqua0BookSource,
}

/// Builds an [`Aqua0Feed`] from the shared [`BookFeedConfig`] and the USD stablecoins a market's
/// depth is valued in against `min_tvl_usd`. Aqua0's RFQ API takes no credentials.
pub struct Aqua0FeedBuilder {
    book_config: BookFeedConfig,
    usd_quote_tokens: Arc<HashSet<Bytes>>,
    base_url: String,
    feed_config: HttpFeedConfig,
    quote_timeout: Duration,
    markets_refresh: Duration,
    sample_sizes: HashMap<Bytes, Vec<BigUint>>,
}

impl Aqua0FeedBuilder {
    /// A market with neither token in `usd_quote_tokens` clears only a zero `min_tvl_usd`.
    pub fn new(
        book_config: BookFeedConfig,
        usd_quote_tokens: impl Into<Arc<HashSet<Bytes>>>,
    ) -> Self {
        Self {
            book_config,
            usd_quote_tokens: usd_quote_tokens.into(),
            base_url: AQUA0_API_URL.to_string(),
            feed_config: Self::default_feed_config(),
            quote_timeout: DEFAULT_QUOTE_TIMEOUT,
            markets_refresh: Duration::from_secs(60),
            sample_sizes: HashMap::new(),
        }
    }

    /// The shared HTTP feed tuning, with snapshots withdrawn after 10 seconds without a refresh:
    /// Aqua0's levels expire 10 seconds after the backend prices them, so an older snapshot
    /// refuses every amount. A poll interval above that leaves gaps where nothing is quotable.
    pub fn default_feed_config() -> HttpFeedConfig {
        HttpFeedConfig {
            max_snapshot_age: Some(Duration::from_secs(10)),
            ..default_http_feed_config()
        }
    }

    pub fn feed_config(mut self, feed_config: HttpFeedConfig) -> Self {
        self.feed_config = feed_config;
        self
    }

    /// Another Aqua0 deployment, e.g. a staging API or a local server.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Deadline for binding quote requests.
    pub fn quote_timeout(mut self, timeout: Duration) -> Self {
        self.quote_timeout = timeout;
        self
    }

    /// How often the market list is read again; markets it drops leave the book. One minute by
    /// default.
    pub fn markets_refresh(mut self, refresh: Duration) -> Self {
        self.markets_refresh = refresh;
        self
    }

    /// The input sizes, in the token's smallest unit, to sample when selling `token`; at most
    /// eight, the most Aqua0's `/state` takes per direction. A token without an entry samples 1,
    /// 10, 100, 1,000 and 10,000 whole units.
    pub fn sample_sizes(mut self, token: Bytes, sizes: Vec<BigUint>) -> Self {
        self.sample_sizes.insert(token, sizes);
        self
    }

    /// Fails for a chain with no numeric id, or an invalid sample list. Whether Aqua0 executes on
    /// the chain is the backend's answer, and the first poll carries it.
    pub fn build(self) -> Result<Aqua0Feed, FeedError> {
        let chain_id = chain_id(self.book_config.chain)?;
        for (token, sizes) in &self.sample_sizes {
            if sizes.is_empty() ||
                sizes.len() > 8 ||
                sizes
                    .iter()
                    .any(|size| size == &BigUint::default())
            {
                return Err(FeedError::InvalidInput(format!(
                    "Aqua0 sample sizes for {token} must be one to eight positive amounts"
                )));
            }
        }
        if self.markets_refresh.is_zero() {
            return Err(FeedError::InvalidInput("markets_refresh must not be zero".into()));
        }
        // Each request gets half the poll's deadline, so a hung pool times out with time left for
        // the others, which keep running meanwhile. A hung request that starts late in the poll
        // can still run the poll past its deadline.
        let client = Aqua0Client::new(
            &self.base_url,
            chain_id,
            self.feed_config.request_timeout / 2,
            self.quote_timeout,
        )?;
        Ok(Aqua0Feed {
            feed_config: self.feed_config,
            source: Aqua0BookSource::new(
                Arc::new(client),
                self.book_config,
                self.usd_quote_tokens,
                Arc::new(self.sample_sizes),
                self.markets_refresh,
            ),
        })
    }
}

impl SnapshotFeed for Aqua0Feed {
    type Snapshot = BookSnapshot<ReceivedAt>;
    type Error = FeedError;

    fn run(
        self,
        publisher: Publisher<Self::Snapshot>,
    ) -> impl Future<Output = Result<(), FeedError>> + Send + 'static {
        run_http_poll_feed(self.feed_config, publisher, self.source)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use tycho_common::models::Chain;

    use super::*;

    fn builder() -> Aqua0FeedBuilder {
        Aqua0FeedBuilder::new(
            BookFeedConfig {
                chain: Chain::Base,
                tokens: Arc::new(HashMap::new()),
                min_tvl_usd: 0.0,
            },
            HashSet::new(),
        )
    }

    #[test]
    fn build_refuses_invalid_samples_and_refresh() {
        let token = Bytes::zero(20);
        let one = BigUint::from(1u32);
        for (what, builder) in [
            ("no sizes", builder().sample_sizes(token.clone(), Vec::new())),
            ("nine sizes", builder().sample_sizes(token.clone(), vec![one.clone(); 9])),
            ("a zero size", builder().sample_sizes(token.clone(), vec![one, BigUint::default()])),
            ("zero refresh", builder().markets_refresh(Duration::ZERO)),
        ] {
            assert!(
                matches!(builder.build(), Err(FeedError::InvalidInput(_))),
                "{what} was accepted"
            );
        }
        assert!(builder()
            .sample_sizes(token, vec![BigUint::from(1u32); 8])
            .build()
            .is_ok());
    }
}
