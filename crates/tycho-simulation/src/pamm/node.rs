//! The JSON-RPC transport the pAMM feeds that read a chain read it through, and the block number a
//! node names on each chain.

use alloy::{
    primitives::{address, Address},
    providers::RootProvider,
    rpc::{
        client::RpcClient,
        json_rpc::{RequestPacket, ResponsePacket},
    },
    sol,
    transports::{utils::guess_local_url, TransportError, TransportErrorKind, TransportFut},
};
use reqwest::Url;

use crate::snapshot_feed::errors::FeedError;

sol! {
    /// Arbitrum Nitro and Orbit chains' own block number, answered by the precompile at
    /// [`ARBSYS_ADDRESS`].
    function arbBlockNumber() external view returns (uint256);
}

/// `ArbSys`, the precompile of Arbitrum Nitro and Orbit chains that answers the chain's own block
/// number inside an EVM call.
pub(super) const ARBSYS_ADDRESS: Address = address!("0000000000000000000000000000000000000064");

/// Whether `chain_id` is an Arbitrum Nitro or Orbit chain, whose EVM answers its parent chain's
/// block as `block.number` while its node names blocks by the chain's own height.
pub(super) fn is_arbitrum_stack(chain_id: u64) -> bool {
    matches!(chain_id, 42161 | 4663)
}

/// A provider of the node at `url` over HTTP, through [`NodeTransport`].
pub(super) fn node_provider(url: Url) -> Result<RootProvider, FeedError> {
    let is_local = guess_local_url(url.as_str());
    // A redirect is not followed: the node answers for itself, or the request fails.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| FeedError::InvalidInput(format!("Efficient PropAMM node client: {e}")))?;
    Ok(RootProvider::new(RpcClient::new(NodeTransport { client, url }, is_local)))
}

/// The node's JSON-RPC transport over HTTP: alloy's own, less the URL it records on every
/// request's span. A node's URL commonly carries a key, in its query or its userinfo, and that
/// span would print it to any log at debug level; nor does a failure here quote the URL.
#[derive(Clone)]
struct NodeTransport {
    client: reqwest::Client,
    url: Url,
}

impl tower_service::Service<RequestPacket> for NodeTransport {
    type Response = ResponsePacket;
    type Error = TransportError;
    type Future = TransportFut<'static>;

    fn poll_ready(
        &mut self,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: RequestPacket) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let response = this
                .client
                .post(this.url)
                .json(&req)
                .headers(req.headers())
                .send()
                .await
                .map_err(|e| TransportErrorKind::custom(e.without_url()))?;
            let status = response.status();
            let body = response
                .bytes()
                .await
                .map_err(|e| TransportErrorKind::custom(e.without_url()))?;
            if !status.is_success() {
                return Err(TransportErrorKind::http_error(
                    status.as_u16(),
                    String::from_utf8_lossy(&body).into_owned(),
                ));
            }
            serde_json::from_slice(&body)
                .map_err(|e| TransportError::deser_err(e, String::from_utf8_lossy(&body)))
        })
    }
}

#[cfg(test)]
mod tests {
    use alloy::providers::Provider;

    use super::*;
    use crate::snapshot_feed::http::test_support::spawn_http_server;

    /// A redirect is not followed: it is a failed request, and the server it names gets none.
    #[tokio::test]
    async fn a_node_that_redirects_is_a_failed_request() {
        let block = r#"{"jsonrpc":"2.0","id":0,"result":"0x1"}"#;
        let target = spawn_http_server(move |_| Some(("200 OK", block.to_string()))).await;
        // The mock server writes its status line as given, so a header may follow it.
        let status: &'static str =
            format!("307 Temporary Redirect\r\nLocation: {}", target.url()).leak();
        let redirect = spawn_http_server(move |_| Some((status, String::new()))).await;
        let provider = node_provider(Url::parse(&redirect.url()).unwrap()).unwrap();

        let error = provider
            .get_block_number()
            .await
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("HTTP error 307"),
            "{error}"
        );
        assert_eq!(redirect.request_count(), 1);
        assert_eq!(target.request_count(), 0);
    }
}
