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
pub(super) fn node_provider(url: Url) -> RootProvider {
    let is_local = guess_local_url(url.as_str());
    RootProvider::new(RpcClient::new(
        NodeTransport { client: reqwest::Client::new(), url },
        is_local,
    ))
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
