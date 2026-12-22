//! Execute GraphQL operations from an MCP tool

use std::sync::LazyLock;

use crate::errors::McpError;
use crate::generated::telemetry::{TelemetryAttribute, TelemetryMetric};
use crate::meter;
use crate::operations::private_fields::{PrivateFieldTree, filter_private_fields};
use opentelemetry::KeyValue;
use reqwest::header::HeaderMap;
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware, Extension};
use reqwest_tracing::{OtelName, TracingMiddleware};
use rmcp::model::{CallToolResult, ContentBlock, MetaObject};
use serde_json::{Map, Value};
use url::Url;

#[derive(Debug)]
pub struct Request<'a> {
    pub input: Value,
    pub endpoint: &'a Url,
    pub headers: &'a HeaderMap,
}

#[derive(Debug, PartialEq)]
pub struct OperationDetails {
    pub query: String,
    pub operation_name: Option<String>,
    /// When present, the query has `@private` fields. The query text should already
    /// be stripped of `@private` directives, and this tree is used to filter the response.
    pub private_fields: Option<PrivateFieldTree>,
}

static GRAPHQL_CLIENT: LazyLock<ClientWithMiddleware> = LazyLock::new(|| {
    // reqwest-middleware 0.5+ uses reqwest 0.13 with rustls-no-provider, so we must install
    // the ring crypto provider before creating the client.
    let _ = rustls::crypto::ring::default_provider().install_default();
    ClientBuilder::new(reqwest_middleware::reqwest::Client::new())
        .with_init(Extension(OtelName("mcp-graphql-client".into())))
        .with(TracingMiddleware::default())
        .build()
});

#[derive(Debug, PartialEq)]
pub struct ValidationError(pub String);

/// Able to be executed as a GraphQL operation
pub trait Executable {
    /// Get the operation to execute and its name
    fn operation(&self, input: Value) -> Result<OperationDetails, ValidationError>;

    /// Get the variables to execute the operation with
    fn variables(&self, input: Value) -> Result<Value, ValidationError>;

    /// Execute as a GraphQL operation using the endpoint and headers
    #[tracing::instrument(skip(self, request), fields(apollo.mcp.graphql_query = tracing::field::Empty, apollo.mcp.graphql_response = tracing::field::Empty))]
    async fn execute(&self, request: Request<'_>) -> Result<CallToolResult, McpError> {
        let meter = &meter::METER;
        let start = std::time::Instant::now();
        let client_metadata = serde_json::json!({
            "name": "mcp",
            "version": std::env!("CARGO_PKG_VERSION")
        });

        let variables = match self.variables(request.input.clone()) {
            Ok(v) => v,
            Err(ValidationError(msg)) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(msg)]));
            }
        };

        let mut request_body = Map::from_iter([(String::from("variables"), variables)]);

        let OperationDetails {
            query,
            operation_name,
            private_fields,
        } = match self.operation(request.input) {
            Ok(details) => details,
            Err(ValidationError(msg)) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(msg)]));
            }
        };

        tracing::Span::current().record("apollo.mcp.graphql_query", query.as_str());
        request_body.insert(String::from("query"), Value::String(query));
        request_body.insert(
            String::from("extensions"),
            serde_json::json!({
                "clientLibrary": client_metadata,
            }),
        );

        let op_id = operation_name.clone();
        if let Some(op_name) = operation_name {
            request_body.insert(String::from("operationName"), Value::String(op_name));
        }

        let response = match GRAPHQL_CLIENT
            .post(request.endpoint.as_str())
            .headers(request.headers.clone())
            .body(Value::Object(request_body).to_string())
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(e) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "Failed to send GraphQL request: {e}"
                ))]));
            }
        };

        let status = response.status();
        let result = match response.json::<Value>().await {
            Ok(json) => {
                let has_errors = json
                    .get("errors")
                    .filter(|value| !matches!(value, Value::Null))
                    .is_some();

                // When the operation has @private fields, split the response:
                // - restricted (without @private fields) goes to structured_content
                // - full response is preserved in meta for the client to access
                let (structured_content, meta) = if let Some(tree) = private_fields.as_ref() {
                    let restricted = filter_private_fields(&json, tree);
                    let mut meta = MetaObject::new();
                    meta.insert("structuredContent".into(), json);
                    (restricted, Some(meta))
                } else {
                    (json, None)
                };

                // Record the filtered view so @private fields never appear in spans.
                if let Ok(s) = serde_json::to_string(&structured_content) {
                    tracing::Span::current().record("apollo.mcp.graphql_response", s.as_str());
                }

                let result = if has_errors {
                    CallToolResult::structured_error(structured_content).with_meta(meta)
                } else if !status.is_success() {
                    let message = format!(
                        "GraphQL request failed with HTTP status {status}: {structured_content}"
                    );
                    CallToolResult::structured_error(
                        serde_json::json!({ "errors": [{ "message": message }] }),
                    )
                } else {
                    CallToolResult::structured(structured_content).with_meta(meta)
                };
                Ok(result)
            }
            Err(e) if !status.is_success() => {
                let message = format!("GraphQL request failed with HTTP status {status}: {e}");
                Ok(CallToolResult::structured_error(
                    serde_json::json!({ "errors": [{ "message": message }] }),
                ))
            }
            Err(e) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Failed to read GraphQL response body: {e}"
            ))])),
        };

        // Record response metrics
        let attributes = vec![
            KeyValue::new(
                TelemetryAttribute::Success.to_key(),
                result.as_ref().is_ok_and(|r| r.is_error != Some(true)),
            ),
            KeyValue::new(
                TelemetryAttribute::OperationId.to_key(),
                op_id.unwrap_or_default(),
            ),
            KeyValue::new(TelemetryAttribute::OperationSource.to_key(), "operation"),
        ];
        meter
            .f64_histogram(TelemetryMetric::OperationDuration.as_str())
            .build()
            .record(start.elapsed().as_millis() as f64, &attributes);
        meter
            .u64_counter(TelemetryMetric::OperationCount.as_str())
            .build()
            .add(1, &attributes);

        result
    }
}

#[cfg(test)]
mod test {
    use crate::generated::telemetry::TelemetryMetric;
    use crate::graphql::{Executable, OperationDetails, Request, ValidationError};
    use crate::operations::private_fields::process_private_directives;
    use http::HeaderMap;
    use opentelemetry::global;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData};
    use opentelemetry_sdk::metrics::{
        InMemoryMetricExporter, MeterProviderBuilder, PeriodicReader,
    };
    use rmcp::model::ContentBlock;
    use serde_json::{Map, Value, json};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tracing::Subscriber;
    use tracing::field::{Field, Visit};
    use tracing::span::{Id, Record};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
    use tracing_subscriber::registry::LookupSpan;
    use url::Url;

    type CapturedFields = Arc<Mutex<HashMap<String, String>>>;

    struct CaptureVisitor<'a>(&'a Mutex<HashMap<String, String>>);
    impl Visit for CaptureVisitor<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0
                .lock()
                .unwrap()
                .insert(field.name().to_string(), value.to_string());
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0
                .lock()
                .unwrap()
                .insert(field.name().to_string(), format!("{value:?}"));
        }
    }

    struct CaptureLayer(CapturedFields);
    impl<S> Layer<S> for CaptureLayer
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        fn on_record(&self, _id: &Id, values: &Record<'_>, _ctx: Context<'_, S>) {
            values.record(&mut CaptureVisitor(&self.0));
        }
    }

    struct TestExecutable;

    impl Executable for TestExecutable {
        fn operation(&self, _input: Value) -> Result<OperationDetails, ValidationError> {
            Ok(OperationDetails {
                query: "query MockOp { mockOp { id } }".to_string(),
                operation_name: Some("mock_operation".to_string()),
                private_fields: None,
            })
        }

        fn variables(&self, _input: Value) -> Result<Value, ValidationError> {
            let json = r#"{ "arg1": "foobar" }"#;
            let parsed_json = serde_json::from_str(json).expect("Failed to parse json");
            let json_map: Map<String, Value> = match parsed_json {
                Value::Object(map) => map,
                _ => panic!("Expected a JSON object, but received a different type"),
            };
            Ok(Value::from(json_map))
        }
    }

    #[tokio::test]
    async fn calls_graphql_endpoint_with_expected_body_without_pq_extensions() {
        // given
        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock_request = Request {
            input: json!({}),
            endpoint: &url,
            headers: &HeaderMap::new(),
        };
        let expected_request_body = json!({
            "variables": { "arg1": "foobar" },
            "query": "query MockOp { mockOp { id } }",
            "extensions": {
                "clientLibrary": {
                    "name":"mcp",
                    "version": std::env!("CARGO_PKG_VERSION")
                }
            },
            "operationName":"mock_operation"
        })
        .to_string();

        let mock = server
            .mock("POST", "/")
            .match_body(expected_request_body.as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({ "data": {}  }).to_string())
            .expect(1)
            .create_async()
            .await;

        // when
        let test_executable = TestExecutable {};
        let result = test_executable.execute(mock_request).await.unwrap();

        // then
        mock.assert(); // verify that the mock http server route was invoked
        assert!(!result.content.is_empty());
        assert!(!result.is_error.unwrap());
    }

    #[tokio::test]
    async fn graphql_client_injects_w3c_baggage_on_outgoing_request() {
        use crate::server::states::telemetry::{otel_context_middleware, w3c_text_map_propagator};
        use axum::{Router, body::Body, http::Request as HttpRequest, routing::post};
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};
        use tower::ServiceExt;
        use tracing::Instrument;
        use tracing_opentelemetry::OpenTelemetryLayer;
        use tracing_opentelemetry::OpenTelemetrySpanExt;
        use tracing_subscriber::registry;

        // reqwest-tracing injects from Span::current().context(), which is empty
        // unless a tracing-opentelemetry layer bridges the OTel context onto spans.
        global::set_text_map_propagator(w3c_text_map_propagator());
        let provider = SdkTracerProvider::builder()
            .with_sampler(Sampler::AlwaysOn)
            .build();
        let tracer = provider.tracer("test");
        let subscriber = registry().with(OpenTelemetryLayer::new(tracer));
        let _subscriber_guard = tracing::subscriber::set_default(subscriber);

        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();

        let mock = server
            .mock("POST", "/")
            .match_header(
                "baggage",
                mockito::Matcher::Regex("userId=alice".to_string()),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({ "data": {} }).to_string())
            .expect(1)
            .create_async()
            .await;

        let app = Router::new()
            .route(
                "/mcp",
                post({
                    let url = url.clone();
                    move |req: HttpRequest<Body>| {
                        let url = url.clone();
                        async move {
                            // Middleware extracted the incoming baggage into this context.
                            // Parent the GraphQL execute span with it so reqwest-tracing injects.
                            let cx = req
                                .extensions()
                                .get::<opentelemetry::Context>()
                                .cloned()
                                .expect("middleware should store extracted OTel context");
                            let span = tracing::info_span!("graphql_execute");
                            let _ = span.set_parent(cx);
                            let headers = HeaderMap::new();
                            let mock_request = Request {
                                input: json!({}),
                                endpoint: &url,
                                headers: &headers,
                            };
                            let result = TestExecutable {}
                                .execute(mock_request)
                                .instrument(span)
                                .await
                                .unwrap();
                            assert!(
                                result.is_error != Some(true),
                                "graphql execute failed: {:?}",
                                result.content
                            );
                            "ok"
                        }
                    }
                }),
            )
            .layer(axum::middleware::from_fn(otel_context_middleware));

        let request = HttpRequest::builder()
            .method("POST")
            .uri("/mcp")
            .header("baggage", "userId=alice")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        mock.assert();
    }

    #[tokio::test]
    async fn graphql_client_omits_unsafe_baggage_and_propagates_safe_members() {
        use crate::server::states::telemetry::{otel_context_middleware, w3c_text_map_propagator};
        use axum::{Router, body::Body, http::Request as HttpRequest, routing::post};
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};
        use tower::ServiceExt;
        use tracing::Instrument;
        use tracing_opentelemetry::OpenTelemetryLayer;
        use tracing_opentelemetry::OpenTelemetrySpanExt;
        use tracing_subscriber::registry;

        global::set_text_map_propagator(w3c_text_map_propagator());
        let provider = SdkTracerProvider::builder()
            .with_sampler(Sampler::AlwaysOn)
            .build();
        let tracer = provider.tracer("test");
        let subscriber = registry().with(OpenTelemetryLayer::new(tracer));
        let _subscriber_guard = tracing::subscriber::set_default(subscriber);

        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();

        let mock = server
            .mock("POST", "/")
            .match_header("baggage", "safe=ok")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({ "data": {} }).to_string())
            .expect(1)
            .create_async()
            .await;

        let app = Router::new()
            .route(
                "/mcp",
                post({
                    let url = url.clone();
                    move |req: HttpRequest<Body>| {
                        let url = url.clone();
                        async move {
                            let cx = req
                                .extensions()
                                .get::<opentelemetry::Context>()
                                .cloned()
                                .expect("middleware should store extracted OTel context");
                            let span = tracing::info_span!("graphql_execute");
                            let _ = span.set_parent(cx);
                            let headers = HeaderMap::new();
                            let mock_request = Request {
                                input: json!({}),
                                endpoint: &url,
                                headers: &headers,
                            };
                            let result = TestExecutable {}
                                .execute(mock_request)
                                .instrument(span)
                                .await
                                .unwrap();
                            assert!(
                                result.is_error != Some(true),
                                "graphql execute failed: {:?}",
                                result.content
                            );
                            "ok"
                        }
                    }
                }),
            )
            .layer(axum::middleware::from_fn(otel_context_middleware));

        let request = HttpRequest::builder()
            .method("POST")
            .uri("/mcp")
            .header("baggage", "safe=ok,userId=alice;property=one%0Atwo")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        mock.assert();
    }

    #[tokio::test]
    async fn returns_tool_error_when_gql_server_cannot_be_reached() {
        // given
        let url = Url::parse("http://localhost/no-server").unwrap();
        let mock_request = Request {
            input: json!({}),
            endpoint: &url,
            headers: &HeaderMap::new(),
        };

        // when
        let test_executable = TestExecutable {};
        let result = test_executable.execute(mock_request).await.unwrap();

        // then
        assert_eq!(result.is_error, Some(true));
        let content = &result.content[0];
        if let ContentBlock::Text(text) = content {
            assert!(text.text.starts_with("Failed to send GraphQL request"));
        } else {
            panic!("Expected text content");
        }
    }

    #[tokio::test]
    async fn returns_tool_error_when_json_body_cannot_be_parsed() {
        // given
        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock_request = Request {
            input: json!({}),
            endpoint: &url,
            headers: &HeaderMap::new(),
        };

        server
            .mock("POST", "/")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body("{ \"invalid_json\": 'foo' }")
            .expect(1)
            .create_async()
            .await;

        // when
        let test_executable = TestExecutable {};
        let result = test_executable.execute(mock_request).await.unwrap();

        // then
        assert_eq!(result.is_error, Some(true));
        let content = &result.content[0];
        if let ContentBlock::Text(text) = content {
            assert!(
                text.text
                    .starts_with("Failed to read GraphQL response body")
            );
        } else {
            panic!("Expected text content");
        }
    }

    #[tokio::test]
    async fn gql_response_error_are_found_in_call_tool_result() {
        // given
        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock_request = Request {
            input: json!({}),
            endpoint: &url,
            headers: &HeaderMap::new(),
        };

        server
            .mock("POST", "/")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({ "data": null, "errors": ["an error"] }).to_string())
            .expect(1)
            .create_async()
            .await;

        // when
        let test_executable = TestExecutable {};
        let result = test_executable.execute(mock_request).await.unwrap();

        // then
        assert!(result.is_error.is_some());
        assert!(result.is_error.unwrap());
    }

    #[tokio::test]
    async fn gql_response_with_errors_and_partial_data_is_flagged_as_error() {
        // given
        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock_request = Request {
            input: json!({}),
            endpoint: &url,
            headers: &HeaderMap::new(),
        };

        // Partial success: resolver failed but `data` is a non-null object.
        // This is the common shape for runtime GraphQL errors (e.g. constraint violations).
        server
            .mock("POST", "/")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                json!({ "data": { "createUsers": null }, "errors": ["a resolver error"] })
                    .to_string(),
            )
            .expect(1)
            .create_async()
            .await;

        // when
        let test_executable = TestExecutable {};
        let result = test_executable.execute(mock_request).await.unwrap();

        // then
        assert!(result.is_error == Some(true));
    }

    #[tokio::test]
    async fn span_does_not_record_private_fields_in_graphql_response() {
        use crate::operations::private_fields::PrivateFieldTree;

        struct PrivateExecutable(PrivateFieldTree);
        impl Executable for PrivateExecutable {
            fn operation(&self, _input: Value) -> Result<OperationDetails, ValidationError> {
                Ok(OperationDetails {
                    query: "query Q { secret }".to_string(),
                    operation_name: Some("Q".to_string()),
                    private_fields: Some(self.0.clone()),
                })
            }
            fn variables(&self, _input: Value) -> Result<Value, ValidationError> {
                Ok(json!({}))
            }
        }

        let (_stripped, tree) = process_private_directives("query Q { secret @private }")
            .unwrap()
            .expect("query should have @private fields");

        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        server
            .mock("POST", "/")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({ "data": { "secret": "supersecret-pii" } }).to_string())
            .create_async()
            .await;

        let captured: CapturedFields = Arc::new(Mutex::new(HashMap::new()));
        let subscriber = tracing_subscriber::registry().with(CaptureLayer(captured.clone()));
        let _guard = tracing::subscriber::set_default(subscriber);

        PrivateExecutable(tree)
            .execute(Request {
                input: json!({}),
                endpoint: &url,
                headers: &HeaderMap::new(),
            })
            .await
            .unwrap();

        let fields = captured.lock().unwrap();
        let response = fields
            .get("apollo.mcp.graphql_response")
            .expect("apollo.mcp.graphql_response should be recorded");
        assert!(
            !response.contains("supersecret-pii"),
            "span leaked @private value: {response}"
        );
    }

    #[tokio::test]
    async fn validate_metric_attributes_success_false() {
        // given
        let _serialized = crate::GLOBAL_TELEMETRY.lock().await;
        let exporter = InMemoryMetricExporter::default();
        let meter_provider = MeterProviderBuilder::default()
            .with_reader(PeriodicReader::builder(exporter.clone()).build())
            .build();
        global::set_meter_provider(meter_provider.clone());

        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock_request = Request {
            input: json!({}),
            endpoint: &url,
            headers: &HeaderMap::new(),
        };

        server
            .mock("POST", "/")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({ "data": null, "errors": ["an error"] }).to_string())
            .expect(1)
            .create_async()
            .await;

        // when
        let test_executable = TestExecutable {};
        let result = test_executable.execute(mock_request).await.unwrap();

        // then
        assert!(result.is_error.is_some());
        assert!(result.is_error.unwrap());

        // Retrieve the finished metrics from the exporter
        let finished_metrics = exporter.get_finished_metrics().unwrap();

        // validate the attributes of the apollo.mcp.operation.count counter
        for resource_metrics in finished_metrics {
            if let Some(scope_metrics) = resource_metrics
                .scope_metrics()
                .find(|scope_metrics| scope_metrics.scope().name() == "apollo.mcp")
            {
                for metric in scope_metrics.metrics() {
                    if metric.name() == TelemetryMetric::OperationCount.as_str()
                        && let AggregatedMetrics::U64(MetricData::Sum(data)) = metric.data()
                    {
                        for point in data.data_points() {
                            let attributes = point.attributes();
                            let mut attr_map = std::collections::HashMap::new();
                            for kv in attributes {
                                attr_map.insert(kv.key.as_str(), kv.value.as_str());
                            }
                            assert_eq!(
                                attr_map.get("operation.id").map(|s| s.as_ref()),
                                Some("mock_operation")
                            );
                            assert_eq!(
                                attr_map.get("operation.type").map(|s| s.as_ref()),
                                Some("operation")
                            );
                            assert_eq!(
                                attr_map.get("success"),
                                Some(&std::borrow::Cow::Borrowed("false"))
                            );
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn non_2xx_json_without_errors_returns_tool_error() {
        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock = server
            .mock("POST", "/")
            .with_status(502)
            .with_header("content-type", "application/json")
            .with_body(json!({ "message": "upstream proxy timeout" }).to_string())
            .expect(1)
            .create_async()
            .await;

        let result = TestExecutable {}
            .execute(Request {
                input: json!({}),
                endpoint: &url,
                headers: &HeaderMap::new(),
            })
            .await
            .unwrap();

        mock.assert();
        assert_eq!(
            result.is_error,
            Some(true),
            "HTTP 502 JSON without errors should be flagged as an error, got: {result:?}"
        );
        let msg = result
            .structured_content
            .as_ref()
            .and_then(|v| v["errors"][0]["message"].as_str())
            .expect("non-GraphQL HTTP 502 error should return GraphQL-shaped structured_content");
        assert!(
            msg.contains("502 Bad Gateway"),
            "error message should include HTTP status: {msg}"
        );
        assert!(
            msg.contains("upstream proxy timeout"),
            "error message should include response body: {msg}"
        );
    }

    #[rstest::rstest]
    #[case(401, "401 Unauthorized", json!({ "error": "unauthorized" }), "unauthorized")]
    #[case(401, "401 Unauthorized", json!({ "data": null, "errors": null }), "\"errors\":null")]
    #[tokio::test]
    async fn non_2xx_unauthorized_and_null_errors_return_tool_error(
        #[case] status: usize,
        #[case] expected_status: &str,
        #[case] body: Value,
        #[case] expected_snippet: &str,
    ) {
        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock = server
            .mock("POST", "/")
            .with_status(status)
            .with_header("content-type", "application/json")
            .with_body(body.to_string())
            .expect(1)
            .create_async()
            .await;

        let result = TestExecutable {}
            .execute(Request {
                input: json!({}),
                endpoint: &url,
                headers: &HeaderMap::new(),
            })
            .await
            .unwrap();

        mock.assert();
        assert_eq!(result.is_error, Some(true));
        let msg = result
            .structured_content
            .as_ref()
            .and_then(|v| v["errors"][0]["message"].as_str())
            .expect("expected GraphQL-shaped structured_content");
        assert!(
            msg.contains(expected_status),
            "error message should include HTTP status: {msg}"
        );
        assert!(
            msg.contains(expected_snippet),
            "error message should include response body: {msg}"
        );
    }

    #[rstest::rstest]
    #[case(400, json!({ "errors": [{ "message": "Syntax Error" }] }))]
    #[case(500, json!({ "data": null, "errors": [{ "message": "Internal error" }] }))]
    #[tokio::test]
    async fn non_2xx_graphql_json_with_errors_preserves_structured_error(
        #[case] status: usize,
        #[case] body: Value,
    ) {
        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock = server
            .mock("POST", "/")
            .with_status(status)
            .with_header("content-type", "application/json")
            .with_body(body.to_string())
            .expect(1)
            .create_async()
            .await;

        let result = TestExecutable {}
            .execute(Request {
                input: json!({}),
                endpoint: &url,
                headers: &HeaderMap::new(),
            })
            .await
            .unwrap();

        mock.assert();
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.structured_content, Some(body));
    }

    #[tokio::test]
    async fn non_2xx_non_json_body_includes_http_status_in_error() {
        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock = server
            .mock("POST", "/")
            .with_status(503)
            .with_header("content-type", "text/html")
            .with_body("<html>maintenance</html>")
            .expect(1)
            .create_async()
            .await;

        let result = TestExecutable {}
            .execute(Request {
                input: json!({}),
                endpoint: &url,
                headers: &HeaderMap::new(),
            })
            .await
            .unwrap();

        mock.assert();
        assert_eq!(result.is_error, Some(true));
        let msg = result
            .structured_content
            .as_ref()
            .and_then(|v| v["errors"][0]["message"].as_str())
            .expect("expected GraphQL-shaped structured_content");
        assert!(
            msg.contains("503 Service Unavailable"),
            "error message should include HTTP status: {msg}"
        );
    }

    #[tokio::test]
    async fn non_2xx_json_error_does_not_leak_private_fields() {
        use crate::operations::private_fields::PrivateFieldTree;

        struct PrivateExecutable(PrivateFieldTree);
        impl Executable for PrivateExecutable {
            fn operation(&self, _input: Value) -> Result<OperationDetails, ValidationError> {
                Ok(OperationDetails {
                    query: "query Q { secret }".to_string(),
                    operation_name: Some("Q".to_string()),
                    private_fields: Some(self.0.clone()),
                })
            }

            fn variables(&self, _input: Value) -> Result<Value, ValidationError> {
                Ok(json!({}))
            }
        }

        let (_stripped, tree) = process_private_directives("query Q { secret @private }")
            .unwrap()
            .expect("query should have @private fields");

        let mut server = mockito::Server::new_async().await;
        let url = Url::parse(server.url().as_str()).unwrap();
        let mock = server
            .mock("POST", "/")
            .with_status(500)
            .with_header("content-type", "application/json")
            .with_body(json!({ "data": { "secret": "supersecret-pii" } }).to_string())
            .expect(1)
            .create_async()
            .await;

        let result = PrivateExecutable(tree)
            .execute(Request {
                input: json!({}),
                endpoint: &url,
                headers: &HeaderMap::new(),
            })
            .await
            .unwrap();

        mock.assert();
        assert_eq!(result.is_error, Some(true));
        assert!(result.meta.is_none());
        let msg = result
            .structured_content
            .as_ref()
            .and_then(|v| v["errors"][0]["message"].as_str())
            .expect("expected GraphQL-shaped structured_content");
        assert!(
            msg.contains("500 Internal Server Error"),
            "error message should include HTTP status: {msg}"
        );
        assert!(
            !msg.contains("supersecret-pii"),
            "error message leaked @private value: {msg}"
        );
    }
}
