//! Which `tools/call` outcomes count towards the readiness check.

use std::time::Duration;

use axum::http::StatusCode;
use rmcp::model::{CallToolRequestParams, CallToolResult, ErrorCode, Extensions};

use super::test_support::create_test_running_with_operation;
use super::*;
use crate::health::{HealthCheck, HealthCheckConfig, ReadinessConfig, ReadinessIntervalConfig};

/// A server that turns unready on the first rejection and stays unready.
fn running_with_health_check(endpoint: Url) -> (Running, HealthCheck) {
    let health_check = HealthCheck::new(HealthCheckConfig {
        enabled: true,
        readiness: ReadinessConfig {
            allowed: 0,
            interval: ReadinessIntervalConfig {
                sampling: Duration::from_secs(1),
                unready: Some(Duration::from_secs(3600)),
            },
        },
        ..Default::default()
    });
    let running = Running {
        health_check: Some(health_check.clone()),
        ..create_test_running_with_operation(endpoint)
    };
    (running, health_check)
}

async fn call(running: &Running, tool_name: &'static str) -> Result<CallToolResult, McpError> {
    let operation = running
        .operations
        .read()
        .await
        .iter()
        .find(|operation| operation.as_ref().name == tool_name)
        .cloned();
    running
        .call_tool_impl(
            CallToolRequestParams::new(tool_name),
            &Extensions::new(),
            None,
            operation,
        )
        .await
}

async fn readiness_after_sampling(health_check: &HealthCheck) -> StatusCode {
    tokio::time::sleep(Duration::from_millis(2500)).await;
    health_check.get_health_state(Some("ready")).1
}

#[tokio::test(start_paused = true)]
async fn unknown_tool_does_not_affect_readiness() {
    let (running, health_check) =
        running_with_health_check(Url::parse("http://localhost:4000").unwrap());

    let error = call(&running, "Unknown").await.unwrap_err();

    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(
        readiness_after_sampling(&health_check).await,
        StatusCode::OK
    );
}

#[rstest::rstest]
#[case::invalid_request(
    r#"throw #{ message: "rejected", code: ErrorCode::INVALID_REQUEST };"#,
    ErrorCode::INVALID_REQUEST,
    StatusCode::OK
)]
#[case::internal_error(
    r#"throw #{ message: "failed", code: ErrorCode::INTERNAL_ERROR };"#,
    ErrorCode::INTERNAL_ERROR,
    StatusCode::SERVICE_UNAVAILABLE
)]
#[case::plain_string(
    r#"throw "failed";"#,
    ErrorCode::INTERNAL_ERROR,
    StatusCode::SERVICE_UNAVAILABLE
)]
#[tokio::test(start_paused = true)]
async fn hook_errors_affect_readiness_only_when_internal(
    #[case] throw: &str,
    #[case] code: ErrorCode,
    #[case] readiness: StatusCode,
) {
    let scripts = tempfile::tempdir().unwrap();
    std::fs::write(
        scripts.path().join("main.rhai"),
        format!("fn on_execute_graphql_operation(ctx) {{ {throw} }}"),
    )
    .unwrap();
    let (mut running, health_check) =
        running_with_health_check(Url::parse("http://localhost:4000").unwrap());
    running.rhai_engine = SharedRhaiEngine::load(scripts.path()).unwrap();

    let error = call(&running, "Hello").await.unwrap_err();

    assert_eq!(error.code, code);
    assert_eq!(readiness_after_sampling(&health_check).await, readiness);
}

#[tokio::test(start_paused = true)]
async fn downstream_failure_in_a_tool_result_does_not_affect_readiness() {
    let mut upstream = mockito::Server::new_async().await;
    let mock = upstream
        .mock("POST", "/")
        .with_status(500)
        .with_body("not JSON")
        .expect(1)
        .create_async()
        .await;
    let (running, health_check) = running_with_health_check(upstream.url().parse().unwrap());

    let result = call(&running, "Hello").await.unwrap();

    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        readiness_after_sampling(&health_check).await,
        StatusCode::OK
    );
    mock.assert_async().await;
}
