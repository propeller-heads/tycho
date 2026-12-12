//! Substreams Client
//!
//! This module contains a substreams client. Taken from the
//! Rust Sink template repo.
pub mod stream;

#[cfg(test)]
pub mod mock;
use std::{fmt, fmt::Display, sync::Arc, time::Duration};

use anyhow::Context;
use http::{uri::Scheme, Uri};
use tonic::{
    codegen::http,
    metadata::{Ascii, MetadataValue},
    transport::{Channel, ClientTlsConfig},
};

use crate::pb::sf::substreams::rpc::{
    v2::Response,
    v3::{stream_client::StreamClient, Request},
};

/// The credential sent with every Substreams request.
#[derive(Clone, PartialEq, Eq)]
pub enum SubstreamsAuth {
    /// A JWT, sent as the `authorization` header.
    Jwt(String),
    /// An API key, sent as the `x-api-key` header.
    ApiKey(String),
}

impl fmt::Debug for SubstreamsAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SubstreamsAuth::Jwt(_) => f.write_str("Jwt(..)"),
            SubstreamsAuth::ApiKey(_) => f.write_str("ApiKey(..)"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SubstreamsEndpoint {
    uri: String,
    /// Name and value of the header carrying the credential. The value is marked sensitive, so
    /// it is redacted in `Debug` output.
    auth_header: (&'static str, MetadataValue<Ascii>),
    channel: Channel,
}

impl Display for SubstreamsEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.uri.as_str(), f)
    }
}

impl SubstreamsEndpoint {
    pub async fn new<S: AsRef<str>>(url: S, auth: &SubstreamsAuth) -> Result<Self, anyhow::Error> {
        let uri = url
            .as_ref()
            .parse::<Uri>()
            .expect("the url should have been validated by now, so it is a valid Uri");

        let endpoint = match uri
            .scheme()
            .unwrap_or(&Scheme::HTTP)
            .as_str()
        {
            "http" => Channel::builder(uri),
            "https" => Channel::builder(uri)
                .tls_config(ClientTlsConfig::new())
                .expect("TLS config on this host is invalid"),
            _ => panic!("invalid uri scheme for firehose endpoint"),
        }
        .connect_timeout(Duration::from_secs(10))
        .http2_adaptive_window(false) // Prevent unexpected end of file errors: https://github.com/streamingfast/substreams/issues/277#issuecomment-1690904141
        .tcp_keepalive(Some(Duration::from_secs(30)));

        let uri = endpoint.uri().to_string();
        let channel = endpoint.connect_lazy();

        let (header, credential) = match auth {
            SubstreamsAuth::Jwt(token) => ("authorization", token),
            SubstreamsAuth::ApiKey(key) => ("x-api-key", key),
        };
        let mut value = MetadataValue::try_from(credential.as_str()).with_context(|| {
            format!("the Substreams credential is not a valid `{header}` value")
        })?;
        value.set_sensitive(true);

        Ok(SubstreamsEndpoint { uri, channel, auth_header: (header, value) })
    }

    pub async fn substreams(
        self: Arc<Self>,
        request: Request,
    ) -> Result<tonic::Streaming<Response>, anyhow::Error> {
        let (header, value) = self.auth_header.clone();

        // The interceptor's error type is tonic's `Status`, which is large; it is only built once
        // when the stream is created.
        #[expect(
            clippy::result_large_err,
            reason = "tonic's interceptor closure must return `Result<_, tonic::Status>`"
        )]
        let mut client = StreamClient::with_interceptor(
            self.channel.clone(),
            move |mut r: tonic::Request<()>| {
                r.metadata_mut()
                    .insert(header, value.clone());
                Ok(r)
            },
        )
        .accept_compressed(tonic::codec::CompressionEncoding::Gzip);

        let response_stream = client.blocks(request).await?;
        let block_stream = response_stream.into_inner();

        Ok(block_stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn jwt_is_sent_as_authorization() {
        let endpoint = SubstreamsEndpoint::new(
            "http://localhost:1",
            &SubstreamsAuth::Jwt("a.b.c".to_string()),
        )
        .await
        .expect("endpoint");

        let (header, value) = &endpoint.auth_header;
        assert_eq!(*header, "authorization");
        assert_eq!(value.to_str().expect("ascii"), "a.b.c");
    }

    #[tokio::test]
    async fn api_key_is_sent_as_x_api_key() {
        let endpoint = SubstreamsEndpoint::new(
            "http://localhost:1",
            &SubstreamsAuth::ApiKey("server_0123456789abcdef".to_string()),
        )
        .await
        .expect("endpoint");

        let (header, value) = &endpoint.auth_header;
        assert_eq!(*header, "x-api-key");
        assert_eq!(value.to_str().expect("ascii"), "server_0123456789abcdef");
    }

    #[tokio::test]
    async fn debug_output_omits_the_credential() {
        let auth = SubstreamsAuth::ApiKey("server_0123456789abcdef".to_string());
        let endpoint = SubstreamsEndpoint::new("http://localhost:1", &auth)
            .await
            .expect("endpoint");

        assert_eq!(format!("{auth:?}"), "ApiKey(..)");
        assert!(!format!("{endpoint:?}").contains("0123456789abcdef"));
    }
}
