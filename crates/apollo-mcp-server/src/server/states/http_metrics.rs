//! HTTP server metrics from the OpenTelemetry [HTTP metrics conventions].
//!
//! A Streamable HTTP `POST` returns its head as soon as the transport accepts
//! the request, then does the work while the SSE body streams. So a request
//! ends, for these metrics, when its response body ends or is dropped, not
//! when the handler returns the head.
//!
//! [HTTP metrics conventions]: https://opentelemetry.io/docs/specs/semconv/http/http-metrics/

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use axum::body::Body;
use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use http::StatusCode;
use http_body::{Body as HttpBody, Frame, SizeHint};
use opentelemetry::KeyValue;
use opentelemetry::metrics::{Histogram, Meter, UpDownCounter};
use opentelemetry_semantic_conventions::attribute::{
    HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, URL_SCHEME,
};
use opentelemetry_semantic_conventions::metric::{
    HTTP_SERVER_ACTIVE_REQUESTS, HTTP_SERVER_REQUEST_BODY_SIZE, HTTP_SERVER_REQUEST_DURATION,
    HTTP_SERVER_RESPONSE_BODY_SIZE,
};

use super::telemetry::KNOWN_METHODS;

/// The bucket boundaries the conventions advise for `http.server.request.duration`.
const DURATION_BOUNDARIES: [f64; 14] = [
    0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
];

const KB: f64 = 1024.0;
const MB: f64 = 1024.0 * KB;
const SIZE_BOUNDARIES: [f64; 10] = [
    KB,
    2.0 * KB,
    5.0 * KB,
    10.0 * KB,
    100.0 * KB,
    500.0 * KB,
    MB,
    2.5 * MB,
    5.0 * MB,
    10.0 * MB,
];

/// The instruments every request records into.
pub(super) struct HttpMetrics {
    duration: Histogram<f64>,
    request_size: Histogram<u64>,
    response_size: Histogram<u64>,
    active: UpDownCounter<i64>,
}

impl HttpMetrics {
    pub(super) fn new(meter: &Meter) -> Self {
        Self {
            duration: meter
                .f64_histogram(HTTP_SERVER_REQUEST_DURATION)
                .with_unit("s")
                .with_description("Duration of HTTP server requests.")
                .with_boundaries(DURATION_BOUNDARIES.to_vec())
                .build(),
            request_size: meter
                .u64_histogram(HTTP_SERVER_REQUEST_BODY_SIZE)
                .with_unit("By")
                .with_description("Size of HTTP server request bodies.")
                .with_boundaries(SIZE_BOUNDARIES.to_vec())
                .build(),
            response_size: meter
                .u64_histogram(HTTP_SERVER_RESPONSE_BODY_SIZE)
                .with_unit("By")
                .with_description("Size of HTTP server response bodies.")
                .with_boundaries(SIZE_BOUNDARIES.to_vec())
                .build(),
            active: meter
                .i64_up_down_counter(HTTP_SERVER_ACTIVE_REQUESTS)
                .with_unit("{request}")
                .with_description("Number of active HTTP server requests.")
                .build(),
        }
    }
}

/// Middleware that records [`HttpMetrics`] for each request once its response
/// body ends.
pub(super) async fn record_http_metrics(
    State(metrics): State<Arc<HttpMetrics>>,
    request: Request,
    next: Next,
) -> Response {
    let mut exchange = Exchange::start(metrics, &request);
    let response = next.run(request).await;
    exchange.status = Some(response.status());
    response.map(|inner| Body::new(MeteredBody { inner, exchange }))
}

/// One request in flight. It records its metrics exactly once: when its
/// response body ends, or when it is dropped first, which covers a client
/// that disconnects mid-stream.
struct Exchange {
    metrics: Arc<HttpMetrics>,
    start: Instant,
    method: &'static str,
    route: Option<String>,
    request_size: u64,
    /// Unset until the handler returns a response head. A request dropped
    /// before that only leaves the active count.
    status: Option<StatusCode>,
    response_size: u64,
    finished: bool,
}

impl Exchange {
    fn start(metrics: Arc<HttpMetrics>, request: &Request) -> Self {
        let method = KNOWN_METHODS
            .into_iter()
            .find(|known| *known == request.method().as_str())
            .unwrap_or("_OTHER");
        let exchange = Self {
            metrics,
            start: Instant::now(),
            method,
            route: request
                .extensions()
                .get::<MatchedPath>()
                .map(|route| route.as_str().to_owned()),
            request_size: content_length(request),
            status: None,
            response_size: 0,
            finished: false,
        };
        exchange
            .metrics
            .active
            .add(1, &exchange.active_attributes());
        exchange
    }

    /// The attributes the conventions require on `http.server.active_requests`.
    fn active_attributes(&self) -> [KeyValue; 2] {
        [
            KeyValue::new(HTTP_REQUEST_METHOD, self.method),
            // This server never terminates TLS, the same as its request span.
            KeyValue::new(URL_SCHEME, "http"),
        ]
    }

    fn finish(&mut self) {
        if std::mem::replace(&mut self.finished, true) {
            return;
        }
        self.metrics.active.add(-1, &self.active_attributes());
        let Some(status) = self.status else {
            return;
        };

        let mut attributes = Vec::from(self.active_attributes());
        attributes.push(KeyValue::new(
            HTTP_RESPONSE_STATUS_CODE,
            i64::from(status.as_u16()),
        ));
        if let Some(route) = &self.route {
            attributes.push(KeyValue::new(HTTP_ROUTE, route.clone()));
        }
        self.metrics
            .duration
            .record(self.start.elapsed().as_secs_f64(), &attributes);
        self.metrics
            .request_size
            .record(self.request_size, &attributes);
        self.metrics
            .response_size
            .record(self.response_size, &attributes);
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.finish();
    }
}

fn content_length(request: &Request) -> u64 {
    request
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// Counts the bytes of a response body as they are sent, and finishes its
/// [`Exchange`] when the body ends.
struct MeteredBody {
    inner: Body,
    exchange: Exchange,
}

impl HttpBody for MeteredBody {
    type Data = <Body as HttpBody>::Data;
    type Error = <Body as HttpBody>::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let frame = Pin::new(&mut this.inner).poll_frame(cx);
        match &frame {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.exchange.response_size += data.len() as u64;
                }
            }
            Poll::Ready(Some(Err(_)) | None) => this.exchange.finish(),
            Poll::Pending => {}
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::Router;
    use axum::routing::post;
    use futures::StreamExt as _;
    use http_body_util::BodyExt as _;
    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData};
    use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
    use tower::ServiceExt as _;

    use super::*;

    const DELAY: Duration = Duration::from_millis(50);

    struct Recorded {
        exporter: InMemoryMetricExporter,
        provider: SdkMeterProvider,
    }

    impl Recorded {
        /// Reads the latest export of the metric `name` with `read`.
        fn latest<T>(&self, name: &str, read: impl FnOnce(&AggregatedMetrics) -> T) -> T {
            self.provider.force_flush().expect("flush metrics");
            let exports = self.exporter.get_finished_metrics().expect("read metrics");
            let metric = exports
                .last()
                .into_iter()
                .flat_map(|resource| resource.scope_metrics())
                .flat_map(|scope| scope.metrics())
                .find(|metric| metric.name() == name)
                .unwrap_or_else(|| panic!("{name} was not exported"));
            read(metric.data())
        }

        /// The count and sum of the one data point of the histogram `name`.
        fn histogram_f64(&self, name: &str) -> (u64, f64) {
            self.latest(name, |data| {
                let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = data else {
                    panic!("{name} is not an f64 histogram");
                };
                let point = histogram.data_points().next().expect("one data point");
                (point.count(), point.sum())
            })
        }

        /// The count and sum of the one data point of the histogram `name`.
        fn histogram_u64(&self, name: &str) -> (u64, u64) {
            self.latest(name, |data| {
                let AggregatedMetrics::U64(MetricData::Histogram(histogram)) = data else {
                    panic!("{name} is not a u64 histogram");
                };
                let point = histogram.data_points().next().expect("one data point");
                (point.count(), point.sum())
            })
        }

        fn active_requests(&self) -> i64 {
            self.latest(HTTP_SERVER_ACTIVE_REQUESTS, |data| {
                let AggregatedMetrics::I64(MetricData::Sum(sum)) = data else {
                    panic!("active requests is not an i64 sum");
                };
                sum.data_points().map(|point| point.value()).sum()
            })
        }
    }

    /// A router whose one route streams two chunks, the first after [`DELAY`],
    /// the way an SSE body streams a tool result after its head.
    fn streaming_router() -> (Router, Recorded) {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_reader(PeriodicReader::builder(exporter.clone()).build())
            .build();
        let metrics = Arc::new(HttpMetrics::new(&provider.meter("test")));
        let router = Router::new()
            .route(
                "/mcp",
                post(|| async {
                    let chunks =
                        futures::stream::iter(["hello ", "world"]).then(|chunk| async move {
                            tokio::time::sleep(DELAY).await;
                            Ok::<_, std::convert::Infallible>(chunk)
                        });
                    Body::from_stream(chunks)
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                metrics,
                record_http_metrics,
            ));
        (router, Recorded { exporter, provider })
    }

    fn post_mcp() -> Request {
        Request::post("/mcp")
            .header(http::header::CONTENT_LENGTH, "2")
            .body(Body::from("{}"))
            .expect("valid request")
    }

    async fn stream_to_end(router: Router) {
        let response = router.oneshot(post_mcp()).await.expect("router responds");
        response.into_body().collect().await.expect("read body");
    }

    #[tokio::test]
    async fn duration_covers_the_streamed_body() {
        let (router, recorded) = streaming_router();

        stream_to_end(router).await;

        let (count, seconds) = recorded.histogram_f64(HTTP_SERVER_REQUEST_DURATION);
        assert_eq!(count, 1);
        assert!(
            seconds >= (DELAY * 2).as_secs_f64(),
            "recorded {seconds}s for a body that took at least {DELAY:?} per chunk"
        );
    }

    #[tokio::test]
    async fn response_size_counts_the_streamed_bytes() {
        let (router, recorded) = streaming_router();

        stream_to_end(router).await;

        assert_eq!(
            recorded.histogram_u64(HTTP_SERVER_RESPONSE_BODY_SIZE),
            (1, "hello world".len() as u64)
        );
    }

    #[tokio::test]
    async fn request_size_reads_content_length() {
        let (router, recorded) = streaming_router();

        stream_to_end(router).await;

        assert_eq!(
            recorded.histogram_u64(HTTP_SERVER_REQUEST_BODY_SIZE),
            (1, 2)
        );
    }

    #[tokio::test]
    async fn request_stays_active_until_its_body_ends() {
        let (router, recorded) = streaming_router();

        let response = router.oneshot(post_mcp()).await.expect("router responds");

        assert_eq!(recorded.active_requests(), 1);
        drop(response);
    }

    #[tokio::test]
    async fn dropped_body_records_the_bytes_sent_so_far() {
        let (router, recorded) = streaming_router();
        let response = router.oneshot(post_mcp()).await.expect("router responds");
        let mut body = response.into_body();
        body.frame().await.expect("first frame").expect("frame");

        drop(body);

        assert_eq!(
            recorded.histogram_u64(HTTP_SERVER_RESPONSE_BODY_SIZE),
            (1, "hello ".len() as u64)
        );
    }

    #[tokio::test]
    async fn dropped_body_leaves_no_active_request() {
        let (router, recorded) = streaming_router();
        let response = router.oneshot(post_mcp()).await.expect("router responds");

        drop(response);

        assert_eq!(recorded.active_requests(), 0);
    }

    #[rstest::rstest]
    #[case::known("PATCH", "PATCH")]
    #[case::extension("PURGE", "_OTHER")]
    fn method_attribute_caps_cardinality(#[case] method: &str, #[case] expected: &str) {
        let metrics = Arc::new(HttpMetrics::new(&opentelemetry::global::meter("test")));
        let request = Request::builder()
            .method(method)
            .body(Body::empty())
            .expect("valid request");

        let exchange = Exchange::start(metrics, &request);

        assert_eq!(exchange.method, expected);
    }
}
