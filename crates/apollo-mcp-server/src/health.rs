//! Health Check module for Apollo MCP Server
//!
//! Provides liveness and readiness checks for the MCP server, inspired by Apollo Router's health check implementation.
//!
//! The health check is exposed via HTTP endpoints and can be used by load balancers, container orchestrators, and monitoring systems to determine server health.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    extract::{Query, State},
    http::StatusCode,
    response::Json,
    routing::get,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;
use tracing::{info, trace, warn};

/// Health status enumeration
#[derive(Debug, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HealthStatus {
    Up,
    Down,
}

/// Health response structure
#[derive(Debug, Serialize)]
pub struct Health {
    status: HealthStatus,
}

/// Configuration options for the readiness health interval sub-component.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[serde(default)]
pub struct ReadinessIntervalConfig {
    #[serde(deserialize_with = "humantime_serde::deserialize", default)]
    #[serde(serialize_with = "humantime_serde::serialize")]
    #[schemars(with = "Option<String>", default)]
    /// The sampling interval (default: 5s)
    pub sampling: Duration,

    #[serde(deserialize_with = "humantime_serde::deserialize")]
    #[serde(serialize_with = "humantime_serde::serialize")]
    #[schemars(with = "Option<String>")]
    /// The unready interval (default: 2 * sampling interval)
    pub unready: Option<Duration>,
}

impl Default for ReadinessIntervalConfig {
    fn default() -> Self {
        Self {
            sampling: Duration::from_secs(5),
            unready: None,
        }
    }
}

/// Configuration options for the readiness health sub-component.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[serde(default)]
pub struct ReadinessConfig {
    /// The readiness interval configuration
    pub interval: ReadinessIntervalConfig,

    /// How many rejections are allowed in an interval (default: 100)
    /// If this number is exceeded, the server will start to report unready.
    pub allowed: usize,
}

impl Default for ReadinessConfig {
    fn default() -> Self {
        Self {
            interval: Default::default(),
            allowed: 100,
        }
    }
}

/// Configuration options for the health check component.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[serde(default)]
pub struct HealthCheckConfig {
    /// Set to false to disable the health check
    pub enabled: bool,

    /// Optionally set a custom healthcheck path
    /// Defaults to /health
    pub path: String,

    /// Optionally serve the health check on its own address/port instead of the main
    /// transport's listener. Defaults to unset, which serves the health check on the same
    /// port as the rest of the server.
    pub listen: Option<SocketAddr>,

    /// Optionally specify readiness configuration
    pub readiness: ReadinessConfig,
}

impl HealthCheckConfig {
    /// The path the health check is routed at. Trailing slashes are trimmed, as they are
    /// from requests, so `/health/` is the same as `/health`.
    pub fn route_path(&self) -> &str {
        match self.path.trim_end_matches('/') {
            "" => "/",
            path => path,
        }
    }
}

impl Default for HealthCheckConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path: "/health".to_string(),
            listen: None,
            readiness: Default::default(),
        }
    }
}

#[derive(Clone)]
pub struct HealthCheck {
    config: HealthCheckConfig,
    live: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    rejected: Arc<AtomicUsize>,
    /// Held only so the sampling task is aborted when the last clone drops.
    _ticker: Arc<AbortOnDropHandle<()>>,
}

impl HealthCheck {
    pub fn new(config: HealthCheckConfig) -> Self {
        let live = Arc::new(AtomicBool::new(true)); // Start as live
        let ready = Arc::new(AtomicBool::new(true)); // Start as ready
        let rejected = Arc::new(AtomicUsize::new(0));

        let allowed = config.readiness.allowed;
        let sampling_interval = config.readiness.interval.sampling;
        let recovery_interval = config
            .readiness
            .interval
            .unready
            .unwrap_or(2 * sampling_interval);

        let my_rejected = rejected.clone();
        let my_ready = ready.clone();

        let ticker = tokio::spawn(async move {
            loop {
                let start = Instant::now() + sampling_interval;
                let mut interval = tokio::time::interval_at(start, sampling_interval);
                loop {
                    interval.tick().await;
                    // Take the count, so each sampling interval is judged on its own rejections
                    if my_rejected.swap(0, Ordering::Relaxed) > allowed {
                        warn!("Health check readiness threshold exceeded, marking as unready");
                        my_ready.store(false, Ordering::SeqCst);
                        tokio::time::sleep(recovery_interval).await;
                        // Rejections during the unready period don't count towards the next one
                        my_rejected.store(0, Ordering::Relaxed);
                        my_ready.store(true, Ordering::SeqCst);
                        info!("Health check readiness restored");
                        break;
                    }
                }
            }
        });

        Self {
            config,
            live,
            ready,
            rejected,
            _ticker: Arc::new(AbortOnDropHandle::new(ticker)),
        }
    }

    pub fn record_rejection(&self) {
        self.rejected.fetch_add(1, Ordering::Relaxed);
    }

    pub fn config(&self) -> &HealthCheckConfig {
        &self.config
    }

    pub fn get_health_state(&self, query: Option<&str>) -> (Health, StatusCode) {
        let mut status_code = StatusCode::OK;

        let health = if let Some(query) = query {
            let query_upper = query.to_ascii_uppercase();

            if query_upper.starts_with("READY") {
                let status = if self.ready.load(Ordering::SeqCst) {
                    HealthStatus::Up
                } else {
                    status_code = StatusCode::SERVICE_UNAVAILABLE;
                    HealthStatus::Down
                };
                Health { status }
            } else if query_upper.starts_with("LIVE") {
                let status = if self.live.load(Ordering::SeqCst) {
                    HealthStatus::Up
                } else {
                    status_code = StatusCode::SERVICE_UNAVAILABLE;
                    HealthStatus::Down
                };
                Health { status }
            } else {
                Health {
                    status: HealthStatus::Up,
                }
            }
        } else {
            Health {
                status: HealthStatus::Up,
            }
        };

        (health, status_code)
    }

    /// Build a router containing just the health check endpoint.
    ///
    /// Used on its own when `HealthCheckConfig::listen` is set, so the health check is served
    /// on its own socket instead of on the main router. See [`Self::enable_router`] for the
    /// shared case.
    pub fn router(&self) -> Router {
        self.enable_router(Router::new())
    }

    /// Add the health check endpoint to the provided router.
    ///
    /// The route is added directly, not merged in from a second router: a merge swaps the
    /// router's fallback for the other router's, dropping any layers already applied to it.
    pub fn enable_router(&self, router: Router) -> Router {
        /// Health check endpoint handler
        async fn health_endpoint(
            State(health_check): State<HealthCheck>,
            Query(params): Query<HashMap<String, String>>,
        ) -> Result<(StatusCode, Json<serde_json::Value>), StatusCode> {
            let query = params.keys().next().map(|k| k.as_str());
            let (health, status_code) = health_check.get_health_state(query);

            trace!(?health, query = ?query, "health check");

            Ok((status_code, Json(json!(health))))
        }

        router.route(
            self.config.route_path(),
            get(health_endpoint).with_state(self.clone()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Duration, sleep};

    #[test]
    fn health_check_default_config() {
        let config = HealthCheckConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.path, "/health");
        assert_eq!(config.listen, None);
        assert_eq!(config.readiness.allowed, 100);
        assert_eq!(config.readiness.interval.sampling, Duration::from_secs(5));
        assert!(config.readiness.interval.unready.is_none());
    }

    #[tokio::test]
    async fn health_check_rejection_tracking() {
        let mut config = HealthCheckConfig::default();
        config.readiness.allowed = 2;
        config.readiness.interval.sampling = Duration::from_millis(50);
        config.readiness.interval.unready = Some(Duration::from_millis(100));

        let health_check = HealthCheck::new(config);

        // Should be live and ready initially
        assert!(health_check.live.load(Ordering::SeqCst));
        assert!(health_check.ready.load(Ordering::SeqCst));

        // Record rejections beyond threshold
        for _ in 0..5 {
            health_check.record_rejection();
        }

        // Wait for the ticker to process
        sleep(Duration::from_millis(100)).await;

        // Should be still live but unready now
        assert!(health_check.live.load(Ordering::SeqCst));
        assert!(!health_check.ready.load(Ordering::SeqCst));
    }

    fn quick_sampling_config() -> HealthCheckConfig {
        let mut config = HealthCheckConfig::default();
        config.readiness.allowed = 2;
        config.readiness.interval.sampling = Duration::from_millis(50);
        config.readiness.interval.unready = Some(Duration::from_millis(300));
        config
    }

    // `readiness.allowed` is a limit per sampling interval, so rejections spread thinly over
    // many intervals must not add up to an unready server.
    mod per_interval_limit {
        use super::*;

        #[tokio::test(start_paused = true)]
        async fn stays_ready_when_each_interval_is_within_allowed() {
            let health_check = HealthCheck::new(quick_sampling_config());

            // Two rejections (the limit) in each of four consecutive sampling intervals (50ms).
            // Each wait ends after one new sample and before the following tick.
            for _ in 0..4 {
                for _ in 0..2 {
                    health_check.record_rejection();
                }
                sleep(Duration::from_millis(60)).await;

                let (_, status) = health_check.get_health_state(Some("ready"));
                assert_eq!(status, StatusCode::OK);
            }
        }

        #[tokio::test(start_paused = true)]
        async fn marks_unready_when_one_interval_exceeds_allowed() {
            let health_check = HealthCheck::new(quick_sampling_config());

            // Quiet intervals first, then one more rejection than allowed in a single interval
            sleep(Duration::from_millis(120)).await;
            for _ in 0..3 {
                health_check.record_rejection();
            }
            sleep(Duration::from_millis(60)).await;

            let (_, status) = health_check.get_health_state(Some("ready"));
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        }

        #[tokio::test(start_paused = true)]
        async fn discards_rejections_recorded_while_unready() {
            let health_check = HealthCheck::new(quick_sampling_config());
            let ready = || health_check.get_health_state(Some("ready")).1;

            // Exceed the limit in the first interval: unready from 50ms until 350ms
            for _ in 0..3 {
                health_check.record_rejection();
            }
            sleep(Duration::from_millis(60)).await;
            assert_eq!(ready(), StatusCode::SERVICE_UNAVAILABLE);

            // More than allowed, but all during the unready period
            for _ in 0..3 {
                health_check.record_rejection();
            }

            // Ready again once the unready interval is over (360ms)
            sleep(Duration::from_millis(300)).await;
            assert_eq!(ready(), StatusCode::OK);

            // The next sample (400ms) must not see the discarded rejections
            sleep(Duration::from_millis(50)).await;
            assert_eq!(ready(), StatusCode::OK);

            // Sampling carries on, so a second outage is reported too
            for _ in 0..3 {
                health_check.record_rejection();
            }
            sleep(Duration::from_millis(50)).await;
            assert_eq!(ready(), StatusCode::SERVICE_UNAVAILABLE);
        }
    }

    mod sampler_lifetime {
        use super::*;

        // The sampling task must end with the last owner, or every `HealthCheck` the server
        // builds (for example on a config reload) would leak a task.
        #[tokio::test(start_paused = true)]
        async fn ends_only_after_the_last_clone_is_dropped() {
            let health_check = HealthCheck::new(quick_sampling_config());
            let sampler = health_check._ticker.abort_handle();
            let clone = health_check.clone();

            drop(health_check);
            // Give the runtime time to (wrongly) end the task
            sleep(Duration::from_millis(200)).await;
            assert!(!sampler.is_finished(), "a clone is still alive");

            drop(clone);
            // Poll in virtual time, so a slow abort fails the test instead of hanging it
            for _ in 0..20 {
                if sampler.is_finished() {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
            panic!("the sampling task outlived every owner");
        }
    }

    mod enable_router {
        use super::*;
        use axum::{body::Body, http::Request};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        #[tokio::test]
        async fn returns_up_status_by_default() {
            let health_check = HealthCheck::new(HealthCheckConfig::default());
            let app = health_check.enable_router(Router::new());

            let req = Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();

            assert_eq!(res.status(), StatusCode::OK);
            let body = res.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["status"], "UP");
        }

        #[tokio::test]
        async fn ready_query_returns_up_when_ready() {
            let health_check = HealthCheck::new(HealthCheckConfig::default());
            let app = health_check.enable_router(Router::new());

            let req = Request::builder()
                .uri("/health?ready")
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();

            assert_eq!(res.status(), StatusCode::OK);
            let body = res.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["status"], "UP");
        }

        #[tokio::test]
        async fn live_query_returns_up_when_live() {
            let health_check = HealthCheck::new(HealthCheckConfig::default());
            let app = health_check.enable_router(Router::new());

            let req = Request::builder()
                .uri("/health?live")
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();

            assert_eq!(res.status(), StatusCode::OK);
            let body = res.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["status"], "UP");
        }

        #[tokio::test]
        async fn ready_query_returns_down_when_unready() {
            let mut config = HealthCheckConfig::default();
            config.readiness.allowed = 0;
            config.readiness.interval.sampling = Duration::from_millis(10);
            config.readiness.interval.unready = Some(Duration::from_secs(10));

            let health_check = HealthCheck::new(config);
            health_check.record_rejection();

            // Wait for ticker to mark as unready
            sleep(Duration::from_millis(50)).await;

            let app = health_check.enable_router(Router::new());
            let req = Request::builder()
                .uri("/health?ready")
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();

            assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
            let body = res.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["status"], "DOWN");
        }

        #[tokio::test]
        async fn uses_configured_path() {
            let config = HealthCheckConfig {
                path: "/custom-health".to_string(),
                ..Default::default()
            };
            let health_check = HealthCheck::new(config);
            let app = health_check.enable_router(Router::new());

            let req = Request::builder()
                .uri("/custom-health")
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();

            assert_eq!(res.status(), StatusCode::OK);
        }

        #[rstest::rstest]
        #[case::trailing_slash("/custom-health/", "/custom-health")]
        #[case::root("/", "/")]
        #[case::well_known("/.well-known/health", "/.well-known/health")]
        fn route_path_trims_trailing_slashes(#[case] path: &str, #[case] expected: &str) {
            let config = HealthCheckConfig {
                path: path.to_string(),
                ..Default::default()
            };

            assert_eq!(config.route_path(), expected);
        }

        #[tokio::test]
        async fn merges_with_existing_router() {
            async fn existing_handler() -> &'static str {
                "existing"
            }

            let health_check = HealthCheck::new(HealthCheckConfig::default());
            let existing_router =
                Router::new().route("/existing", axum::routing::get(existing_handler));
            let app = health_check.enable_router(existing_router);

            // Health endpoint should work
            let req = Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);

            // Existing endpoint should still work
            let req = Request::builder()
                .uri("/existing")
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
        }
    }

    mod router {
        use super::*;
        use axum::{body::Body, http::Request};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        // The server hands clones of the health check to the router and the transport and drops
        // the original, so the probe must keep sampling what the surviving clones record.
        #[tokio::test(start_paused = true)]
        async fn samples_rejections_from_the_surviving_writer() {
            let health_check = HealthCheck::new(quick_sampling_config());
            let app = health_check.router();
            let writer = health_check.clone();
            drop(health_check);

            let probe = || {
                app.clone().oneshot(
                    Request::builder()
                        .uri("/health?ready")
                        .body(Body::empty())
                        .unwrap(),
                )
            };
            assert_eq!(probe().await.unwrap().status(), StatusCode::OK);
            for _ in 0..3 {
                writer.record_rejection();
            }
            sleep(Duration::from_millis(60)).await;
            assert_eq!(
                probe().await.unwrap().status(),
                StatusCode::SERVICE_UNAVAILABLE
            );
            sleep(Duration::from_millis(300)).await;
            assert_eq!(probe().await.unwrap().status(), StatusCode::OK);
        }

        #[tokio::test]
        async fn serves_the_health_endpoint_standalone() {
            let health_check = HealthCheck::new(HealthCheckConfig::default());
            let app = health_check.router();

            let req = Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();

            assert_eq!(res.status(), StatusCode::OK);
            let body = res.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["status"], "UP");
        }

        #[tokio::test]
        async fn does_not_expose_any_other_routes() {
            let health_check = HealthCheck::new(HealthCheckConfig::default());
            let app = health_check.router();

            let req = Request::builder().uri("/mcp").body(Body::empty()).unwrap();
            let res = app.oneshot(req).await.unwrap();

            assert_eq!(res.status(), StatusCode::NOT_FOUND);
        }
    }
}
