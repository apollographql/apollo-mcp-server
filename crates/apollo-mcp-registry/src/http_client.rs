//! HTTP clients that also work on hosts without CA certificates.

use std::error::Error;
use std::sync::{LazyLock, Once};

use reqwest::{Client, ClientBuilder};

/// Why the system's CA certificates can't be used, or `None` when they can.
static SYSTEM_CA_ERROR: LazyLock<Option<String>> =
    LazyLock::new(|| Client::builder().build().err().map(|e| error_chain(&e)));

/// Whether HTTPS connections can be verified with the system's CA certificates.
pub fn has_system_ca_certificates() -> bool {
    SYSTEM_CA_ERROR.is_none()
}

/// Starts an HTTP client that trusts the system's CA certificates.
///
/// reqwest can't build a client on Linux when the system has none. The client
/// then trusts no certificate, so plain HTTP works and HTTPS is refused.
pub fn client_builder() -> ClientBuilder {
    match &*SYSTEM_CA_ERROR {
        None => Client::builder(),
        Some(error) => {
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    "HTTPS requests that rely on the system's CA certificates will fail: {error}"
                );
            });
            Client::builder().tls_certs_only([])
        }
    }
}

/// Joins an error and its causes, because `reqwest::Error` displays only itself.
pub fn error_chain(error: &(dyn Error + 'static)) -> String {
    std::iter::successors(Some(error), |&e| e.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}
