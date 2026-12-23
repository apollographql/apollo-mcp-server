//! Runs in its own process, because the environment variables apply to the
//! whole process and the CA certificates are checked once.
#![cfg(target_os = "linux")]

use apollo_mcp_registry::http_client::{client_builder, has_system_ca_certificates};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

#[tokio::test]
async fn sends_plain_http_without_ca_certificates() {
    // SAFETY: this is the only test in the process, and nothing else reads the
    // environment yet.
    unsafe {
        std::env::set_var("SSL_CERT_FILE", "/dev/null");
        std::env::remove_var("SSL_CERT_DIR");
    }
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    assert!(!has_system_ca_certificates());
    let response = client_builder()
        .build()
        .unwrap()
        .get(server.uri())
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 204);
}
