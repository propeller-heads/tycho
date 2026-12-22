//! The JSON-RPC calls the feed makes: the node's chain id, once, and Multicall3 batches.

use alloy::{
    eips::BlockId,
    primitives::U256,
    providers::{
        bindings::IMulticall3::{aggregate3Call, Call3, Result as Result3},
        Provider, RootProvider, MULTICALL3_ADDRESS,
    },
    rpc::types::{BlockOverrides, TransactionInput, TransactionRequest},
    sol_types::SolCall,
    transports::{RpcError, TransportErrorKind},
};
use reqwest::Url;
use tokio::sync::OnceCell;

use crate::{
    pamm::protocols::liquidfi::models::LiquidfiSupportedChain, snapshot_feed::errors::FeedError,
};

/// The JSON-RPC error code for parameters the node does not take.
const INVALID_PARAMS: i64 = -32602;

/// Which state a batch reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadAt {
    /// The node's latest block.
    Latest,
    /// The state after block `n`, with `block.number` set to `n + 1`: what a swap in the next
    /// block sees, before any other transaction of that block.
    NextBlockAfter(u64),
}

/// Talks to one chain's node. `Debug` output and every error leave the RPC URL out, since it
/// commonly carries an API key.
#[derive(derive_more::Debug)]
pub(super) struct LiquidfiClient {
    #[debug(skip)]
    provider: RootProvider,
    /// The URL as given and as parsed, which may differ (a trailing slash), so either spelling is
    /// removed from errors.
    #[debug(skip)]
    rpc_urls: [String; 2],
    chain: LiquidfiSupportedChain,
    /// Set once the node has answered with the expected chain id; never set by a mismatch, which
    /// ends the feed.
    #[debug(skip)]
    chain_verified: OnceCell<()>,
}

impl LiquidfiClient {
    /// Fails for a URL that does not parse or is not `http`/`https`.
    pub(super) fn new(rpc_url: String, chain: LiquidfiSupportedChain) -> Result<Self, FeedError> {
        let invalid = |reason: &dyn std::fmt::Display| {
            FeedError::InvalidInput(format!("LiquidFi RPC URL (omitted): {reason}"))
        };
        // A URL parse error names what is wrong, never the URL.
        let url = Url::parse(&rpc_url).map_err(|error| invalid(&error))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(invalid(&"the scheme must be http or https"));
        }
        Ok(Self {
            rpc_urls: [rpc_url, url.to_string()],
            provider: RootProvider::new_http(url),
            chain,
            chain_verified: OnceCell::new(),
        })
    }

    /// Checks the node serves the configured chain, asking it on the first call that gets an
    /// answer only. A node on another chain is [`FeedError::Fatal`]: no retry changes it.
    pub(super) async fn verify_chain(&self) -> Result<(), FeedError> {
        self.chain_verified
            .get_or_try_init(|| async {
                let served = self
                    .provider
                    .get_chain_id()
                    .await
                    .map_err(|e| self.rpc_error("eth_chainId", &e))?;
                let expected = self.chain.chain().id();
                if served != expected {
                    return Err(FeedError::Fatal(format!(
                        "LiquidFi: the RPC node serves chain {served}, not {} ({expected})",
                        self.chain.chain()
                    )));
                }
                Ok(())
            })
            .await
            .map(drop)
    }

    /// Runs `calls` in one Multicall3 `aggregate3` at `at`, one result per call in order. The
    /// call names no caller: the entry's quotes do not depend on one.
    pub(super) async fn aggregate(
        &self,
        calls: Vec<Call3>,
        at: ReadAt,
    ) -> Result<Vec<Result3>, FeedError> {
        let expected = calls.len();
        let request = TransactionRequest::default()
            .to(MULTICALL3_ADDRESS)
            .input(TransactionInput::new(
                aggregate3Call { calls }
                    .abi_encode()
                    .into(),
            ));
        let call = self.provider.call(request);
        let call = match at {
            ReadAt::Latest => call.block(BlockId::latest()),
            ReadAt::NextBlockAfter(block) => call
                .block(BlockId::number(block))
                .with_block_overrides(BlockOverrides {
                    number: Some(U256::from(block) + U256::from(1u8)),
                    ..Default::default()
                }),
        };
        let raw = call.await.map_err(|e| match (at, &e) {
            // The batch differs from the one at the latest block only by the override.
            (ReadAt::NextBlockAfter(_), RpcError::ErrorResp(payload))
                if payload.code == INVALID_PARAMS =>
            {
                FeedError::Fatal(format!(
                    "{}; the RPC node must accept block overrides on eth_call",
                    self.rpc_detail("eth_call", &e)
                ))
            }
            _ => self.rpc_error("eth_call", &e),
        })?;
        let results = aggregate3Call::abi_decode_returns(&raw)
            .map_err(|e| FeedError::Parsing(format!("LiquidFi aggregate3: {e}")))?;
        if results.len() != expected {
            return Err(FeedError::Parsing(format!(
                "LiquidFi aggregate3 answered {} results for {expected} calls",
                results.len()
            )));
        }
        Ok(results)
    }

    /// A failed call as a retryable [`FeedError::Connection`].
    fn rpc_error(&self, method: &str, error: &RpcError<TransportErrorKind>) -> FeedError {
        FeedError::Connection(self.rpc_detail(method, error))
    }

    /// What failed in a call, keeping what classifies it (the JSON-RPC error code, the HTTP
    /// status, or the transport failure) and dropping the URL.
    fn rpc_detail(&self, method: &str, error: &RpcError<TransportErrorKind>) -> String {
        let detail = match error {
            RpcError::ErrorResp(payload) => {
                format!("JSON-RPC error {}: {}", payload.code, payload.message)
            }
            RpcError::Transport(TransportErrorKind::HttpError(http)) => {
                format!("HTTP {}: {}", http.status, http.body)
            }
            other @ (RpcError::Transport(_) |
            RpcError::NullResp |
            RpcError::UnsupportedFeature(_) |
            RpcError::LocalUsageError(_) |
            RpcError::SerError(_) |
            RpcError::DeserError { .. }) => other.to_string(),
        };
        let mut detail = detail;
        for url in &self.rpc_urls {
            detail = detail.replace(url.as_str(), "<rpc url>");
        }
        format!("LiquidFi {method}: {detail}")
    }
}
