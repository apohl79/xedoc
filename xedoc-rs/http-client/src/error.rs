//! Errors returned by the shared Xedoc HTTP transport.

use http::HeaderMap;
use http::StatusCode;
use std::error::Error as StdError;
use std::io;
use thiserror::Error;

pub fn is_network_disconnect(source: &(dyn StdError + 'static)) -> bool {
    let mut source = Some(source);
    while let Some(error) = source {
        if error.to_string() == "connection closed before message completed" {
            return true;
        }
        if let Some(error) = error.downcast_ref::<io::Error>()
            && error.to_string().eq_ignore_ascii_case(
                "failed to lookup address information: temporary failure in name resolution",
            )
        {
            return true;
        }
        if let Some(error) = error.downcast_ref::<io::Error>()
            && matches!(
                error.kind(),
                io::ErrorKind::AddrNotAvailable
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::HostUnreachable
                    | io::ErrorKind::NetworkUnreachable
                    | io::ErrorKind::NotConnected
                    | io::ErrorKind::UnexpectedEof
            )
        {
            return true;
        }
        source = error.source();
    }

    false
}

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("http {status}: {body:?}")]
    Http {
        status: StatusCode,
        url: Option<String>,
        headers: Option<HeaderMap>,
        body: Option<String>,
    },
    #[error("retry limit reached")]
    RetryLimit,
    #[error("timeout")]
    Timeout,
    #[error("network error: {0}")]
    Network(String),
    #[error("network disconnected: {0}")]
    NetworkDisconnected(String),
    #[error("request build error: {0}")]
    Build(String),
}

#[derive(Debug, Error)]
pub enum StreamError {
    #[error("stream failed: {0}")]
    Stream(String),
    #[error("timeout")]
    Timeout,
}
