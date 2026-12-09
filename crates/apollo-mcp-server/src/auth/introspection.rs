//! Validates opaque access tokens with OAuth 2.0 Token Introspection
//! (RFC 7662).
//!
//! The introspection endpoint comes from the authorization server's RFC 8414
//! metadata. An active response then passes the same audience, issuer, and
//! expiry rules as a JWT. Active results are cached by a SHA-256 hash of the
//! token, never the token itself, and concurrent lookups for one token share a
//! single call. At most `MAX_INFLIGHT` calls run at once.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use headers::{Authorization, authorization::Bearer};
use parking_lot::Mutex;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;
use url::Url;
use url::form_urlencoded;

use super::log_throttle::LogThrottle;
use super::networked_key_resolver::{discover_metadata, issuer_matches};
use super::valid_token::{Principal, ValidToken, deserialize_audience};

/// The longest an active introspection result is reused. A token revoked at
/// the authorization server keeps working here for up to this long.
const CACHE_TTL: Duration = Duration::from_secs(60);

/// Bounds the cache. Only active tokens are cached, so reaching it needs that
/// many distinct valid tokens within one `CACHE_TTL`.
const CACHE_CAPACITY: usize = 10_000;

/// Clock skew allowed when checking `exp`, matching the JWT path's default.
const EXP_LEEWAY_SECS: u64 = 60;

/// The most introspection calls that run at once. Any client can start one per
/// made-up token, and the rate limiter only charges it once the 401 is sent, so
/// this is what bounds a burst of them.
const MAX_INFLIGHT: usize = 100;

/// How long a failed endpoint discovery stands before the next attempt. Until
/// then every token is rejected without another round of discovery requests.
const DISCOVERY_RETRY_INTERVAL: Duration = Duration::from_secs(10);

/// Validate opaque access tokens with OAuth 2.0 Token Introspection (RFC 7662).
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntrospectionConfig {
    /// Client ID this server uses to authenticate to the introspection endpoint.
    pub client_id: String,

    /// Client secret this server uses to authenticate to the introspection
    /// endpoint.
    #[schemars(with = "String")]
    pub client_secret: SecretString,

    /// How the client credentials are sent: `client_secret_basic` (default) or
    /// `client_secret_post`.
    #[serde(default)]
    pub auth_method: ClientAuthMethod,
}

/// Client authentication method for the introspection request (RFC 6749 §2.3.1).
#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClientAuthMethod {
    /// HTTP Basic authentication.
    #[default]
    ClientSecretBasic,
    /// `client_id` and `client_secret` in the form body.
    ClientSecretPost,
}

type TokenKey = [u8; 32];

/// An accepted token, as stored in the cache.
#[derive(Clone)]
struct Introspected {
    scopes: Vec<String>,
    principal: Principal,
    expires_at: Instant,
}

type InflightIntrospection = Shared<BoxFuture<'static, Option<Introspected>>>;

/// `MAX_INFLIGHT` calls were running, so the token was not looked up and
/// nothing is known about it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Overloaded;

/// Result of [`Introspector::join_or_start`].
enum Lookup {
    /// A call finished between the caller's cache miss and taking the lock.
    Cached(Introspected),
    /// The call to await, joined or newly started.
    Pending(InflightIntrospection),
}

/// The fields of the authorization server metadata introspection needs. Both
/// are required, so discovery skips a document that lacks the endpoint and
/// tries the next well-known URL.
#[derive(Deserialize)]
struct IntrospectionMetadata {
    issuer: String,
    introspection_endpoint: Url,
}

struct Endpoint {
    url: Url,
    /// The issuer the server advertises, which scopes the token's subject.
    issuer: String,
}

/// The fields of an RFC 7662 §2.2 response this server checks.
#[derive(Debug, Default, Deserialize)]
struct IntrospectionResponse {
    active: bool,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    sub: Option<String>,
    #[serde(default, deserialize_with = "deserialize_audience")]
    aud: Vec<String>,
    #[serde(default)]
    iss: Option<String>,
    #[serde(default)]
    exp: Option<u64>,
    #[serde(default)]
    token_type: Option<String>,
    /// Not in RFC 7662. Servers built on Ory Fosite, such as Hydra, report
    /// `Bearer` as the `token_type` of a refresh token and tell the two apart
    /// here.
    #[serde(default)]
    token_use: Option<String>,
}

/// Why an introspection response was not accepted.
#[derive(Debug, PartialEq, Eq)]
enum Rejection {
    Inactive,
    NotBearer,
    NotAccessToken,
    MissingSubject,
    Expired,
    MissingAudience,
    AudienceMismatch,
    MissingIssuer,
    IssuerMismatch,
}

/// What an accepted response grants.
#[derive(Debug, PartialEq)]
struct Grant {
    scopes: Vec<String>,
    principal: Principal,
    /// Time left until `exp`, when the response has one.
    remaining: Option<Duration>,
}

/// Coalesces introspection warnings, which a client can trigger at will.
#[derive(Default)]
struct Reporter {
    rejected: LogThrottle,
    request_failed: LogThrottle,
    overloaded: LogThrottle,
}

/// Validates opaque tokens against one authorization server's introspection
/// endpoint.
pub(super) struct Introspector {
    client: reqwest::Client,
    server: Url,
    timeout: Duration,
    credentials: IntrospectionConfig,
    audiences: Vec<String>,
    issuers: Vec<String>,
    allow_any_audience: bool,
    endpoint: OnceCell<Endpoint>,
    /// When endpoint discovery last failed.
    discovery_failed_at: Mutex<Option<Instant>>,
    cache: Mutex<HashMap<TokenKey, Introspected>>,
    inflight: Mutex<HashMap<TokenKey, InflightIntrospection>>,
    reporter: Reporter,
}

impl Introspector {
    pub(super) fn new(
        client: reqwest::Client,
        server: Url,
        timeout: Duration,
        credentials: IntrospectionConfig,
        auth: &super::Config,
    ) -> Self {
        Self {
            client,
            server,
            timeout,
            credentials,
            audiences: auth.audiences.clone(),
            issuers: auth.issuers.clone(),
            allow_any_audience: auth.allow_any_audience,
            endpoint: OnceCell::new(),
            discovery_failed_at: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
            inflight: Mutex::new(HashMap::new()),
            reporter: Reporter::default(),
        }
    }

    /// Validates `token`, from the cache when a fresh result exists. `Ok(None)`
    /// means the token was looked up and is not valid.
    pub(super) async fn validate(
        self: &Arc<Self>,
        token: Authorization<Bearer>,
    ) -> Result<Option<ValidToken>, Overloaded> {
        let key: TokenKey = Sha256::digest(token.token().as_bytes()).into();

        let introspected = match self.cached(&key) {
            Some(hit) => Some(hit),
            None => match self.join_or_start(key, token.token())? {
                Lookup::Cached(hit) => Some(hit),
                Lookup::Pending(fetch) => fetch.await,
            },
        };
        Ok(introspected.map(|hit| hit.into_valid_token(token)))
    }

    fn cached(&self, key: &TokenKey) -> Option<Introspected> {
        let now = Instant::now();
        self.cache
            .lock()
            .get(key)
            .filter(|entry| entry.expires_at > now)
            .cloned()
    }

    /// Joins the call in flight for `key`, or starts one unless `MAX_INFLIGHT`
    /// are already running.
    fn join_or_start(self: &Arc<Self>, key: TokenKey, token: &str) -> Result<Lookup, Overloaded> {
        // Lock order: inflight, then cache. The call below writes the cache
        // and releases it before taking inflight.
        let mut inflight = self.inflight.lock();
        if let Some(existing) = inflight.get(&key) {
            return Ok(Lookup::Pending(existing.clone()));
        }
        if let Some(hit) = self.cached(&key) {
            return Ok(Lookup::Cached(hit));
        }
        if inflight.len() >= MAX_INFLIGHT {
            drop(inflight);
            if let Some(suppressed) = self.reporter.overloaded.record(Instant::now()) {
                tracing::warn!(
                    limit = MAX_INFLIGHT,
                    suppressed,
                    "Too many introspection calls in flight; refusing to look up more tokens"
                );
            }
            return Err(Overloaded);
        }

        let this = Arc::clone(self);
        let token = token.to_owned();
        let fetch = async move {
            let result = this.introspect(&token).await;
            if let Some(entry) = &result {
                this.store(key, entry.clone());
            }
            this.inflight.lock().remove(&key);
            result
        }
        .boxed()
        .shared();
        inflight.insert(key, fetch.clone());
        // Slots are keyed by a client-chosen token, so a call must finish and
        // free its slot even when every caller disconnects.
        tokio::spawn(fetch.clone());
        Ok(Lookup::Pending(fetch))
    }

    fn store(&self, key: TokenKey, entry: Introspected) {
        let mut cache = self.cache.lock();
        if cache.len() >= CACHE_CAPACITY {
            let now = Instant::now();
            cache.retain(|_, cached| cached.expires_at > now);
        }
        if cache.len() < CACHE_CAPACITY {
            cache.insert(key, entry);
        }
    }

    async fn introspect(&self, token: &str) -> Option<Introspected> {
        let endpoint = self.endpoint().await?;
        let response = self.request(&endpoint.url, token).await?;
        match self.evaluate(response, &endpoint.issuer, SystemTime::now()) {
            Ok(grant) => {
                let ttl = grant
                    .remaining
                    .map_or(CACHE_TTL, |left| left.min(CACHE_TTL));
                Some(Introspected {
                    scopes: grant.scopes,
                    principal: grant.principal,
                    expires_at: Instant::now() + ttl,
                })
            }
            // Expired and revoked tokens are routine, so only debug.
            Err(Rejection::Inactive) => {
                tracing::debug!("Introspection reports the token is not active");
                None
            }
            Err(reason) => {
                if let Some(suppressed) = self.reporter.rejected.record(Instant::now()) {
                    tracing::warn!(?reason, suppressed, "Introspected token failed validation");
                } else {
                    tracing::debug!(?reason, "Introspected token failed validation");
                }
                None
            }
        }
    }

    /// Discovers the introspection endpoint once. A failed attempt stands for
    /// `DISCOVERY_RETRY_INTERVAL`, so a broken authorization server costs one
    /// attempt per interval however many tokens arrive.
    async fn endpoint(&self) -> Option<&Endpoint> {
        self.endpoint
            .get_or_try_init(|| async {
                // Attempts run one at a time. A caller that waited behind a
                // failed one arrives here inside the interval and fails with it.
                let failed_recently = self
                    .discovery_failed_at
                    .lock()
                    .is_some_and(|at| at.elapsed() < DISCOVERY_RETRY_INTERVAL);
                if failed_recently {
                    return Err(());
                }
                let endpoint = self.discover().await;
                if endpoint.is_none() {
                    *self.discovery_failed_at.lock() = Some(Instant::now());
                }
                endpoint.ok_or(())
            })
            .await
            .ok()
    }

    async fn discover(&self) -> Option<Endpoint> {
        let Some(metadata) =
            discover_metadata::<IntrospectionMetadata>(&self.client, &self.server, self.timeout)
                .await
        else {
            tracing::warn!(
                server = %self.server,
                "Found no authorization server metadata with an `introspection_endpoint`"
            );
            return None;
        };
        if !issuer_matches(&self.server, &metadata.issuer) {
            tracing::warn!(
                server = %self.server,
                advertised_issuer = %metadata.issuer,
                "Authorization server metadata advertises an issuer that does not match the requested server; rejecting metadata"
            );
            return None;
        }
        if downgrades_to_cleartext(&self.server, &metadata.introspection_endpoint) {
            tracing::warn!(
                server = %self.server,
                introspection_endpoint = %metadata.introspection_endpoint,
                "Authorization server metadata advertises an introspection endpoint that is not HTTPS; rejecting metadata"
            );
            return None;
        }
        Some(Endpoint {
            url: metadata.introspection_endpoint,
            issuer: metadata.issuer,
        })
    }

    /// Sends the RFC 7662 §2.1 request. Returns `None` on any transport,
    /// status, or parse error, so the token is never accepted on failure.
    async fn request(&self, endpoint: &Url, token: &str) -> Option<IntrospectionResponse> {
        let mut request = self
            .client
            .post(endpoint.clone())
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(ACCEPT, "application/json")
            .body(self.request_body(token));
        let credentials = &self.credentials;
        if credentials.auth_method == ClientAuthMethod::ClientSecretBasic {
            // RFC 6749 §2.3.1 form-encodes both values before Basic encoding.
            request = request.basic_auth(
                form_encode(&credentials.client_id),
                Some(form_encode(credentials.client_secret.expose_secret())),
            );
        }

        let send = async {
            request
                .send()
                .await?
                .error_for_status()?
                .json::<IntrospectionResponse>()
                .await
        };
        let error = match tokio::time::timeout(self.timeout, send).await {
            Ok(Ok(response)) => return Some(response),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "timed out".to_string(),
        };
        if let Some(suppressed) = self.reporter.request_failed.record(Instant::now()) {
            tracing::warn!(endpoint = %endpoint, %error, suppressed, "Token introspection request failed");
        } else {
            tracing::debug!(endpoint = %endpoint, %error, "Token introspection request failed");
        }
        None
    }

    /// The form body of the introspection request, with the client credentials
    /// when they go in the body.
    fn request_body(&self, token: &str) -> String {
        let mut form = form_urlencoded::Serializer::new(String::new());
        form.append_pair("token", token)
            .append_pair("token_type_hint", "access_token");
        if self.credentials.auth_method == ClientAuthMethod::ClientSecretPost {
            form.append_pair("client_id", &self.credentials.client_id)
                .append_pair(
                    "client_secret",
                    self.credentials.client_secret.expose_secret(),
                );
        }
        form.finish()
    }

    /// Applies the same rules as JWT validation to an introspection response.
    fn evaluate(
        &self,
        response: IntrospectionResponse,
        server_issuer: &str,
        now: SystemTime,
    ) -> Result<Grant, Rejection> {
        if !response.active {
            return Err(Rejection::Inactive);
        }
        // A refresh token can be active too. Only accept access tokens.
        if response
            .token_type
            .as_deref()
            .is_some_and(|token_type| !token_type.eq_ignore_ascii_case("bearer"))
        {
            return Err(Rejection::NotBearer);
        }
        if response
            .token_use
            .as_deref()
            .is_some_and(|token_use| token_use != "access_token")
        {
            return Err(Rejection::NotAccessToken);
        }
        let subject = response
            .sub
            .filter(|sub| !sub.is_empty())
            .ok_or(Rejection::MissingSubject)?;

        let now_secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let remaining = match response.exp {
            Some(exp) if exp.saturating_add(EXP_LEEWAY_SECS) < now_secs => {
                return Err(Rejection::Expired);
            }
            Some(exp) => Some(Duration::from_secs(exp.saturating_sub(now_secs))),
            None => None,
        };

        if !self.allow_any_audience {
            if response.aud.is_empty() {
                return Err(Rejection::MissingAudience);
            }
            if !response.aud.iter().any(|aud| self.audiences.contains(aud)) {
                return Err(Rejection::AudienceMismatch);
            }
        }

        if !self.issuers.is_empty() {
            let issuer = response.iss.as_deref().ok_or(Rejection::MissingIssuer)?;
            if issuer != server_issuer || !self.issuers.iter().any(|allowed| allowed == issuer) {
                return Err(Rejection::IssuerMismatch);
            }
        }

        Ok(Grant {
            scopes: response
                .scope
                .as_deref()
                .unwrap_or_default()
                .split_whitespace()
                .map(String::from)
                .collect(),
            principal: Principal {
                issuer: server_issuer.to_owned(),
                subject,
            },
            remaining,
        })
    }
}

impl Introspected {
    fn into_valid_token(self, token: Authorization<Bearer>) -> ValidToken {
        ValidToken {
            token,
            scopes: self.scopes,
            principal: self.principal,
        }
    }
}

/// Whether calling `endpoint` would send the client secret and the token in
/// cleartext although the configured server is reached over TLS.
fn downgrades_to_cleartext(server: &Url, endpoint: &Url) -> bool {
    server.scheme() == "https" && endpoint.scheme() != "https"
}

fn form_encode(value: &str) -> String {
    form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use mockito::Matcher;
    use rstest::rstest;

    use super::*;

    const ISSUER: &str = "https://idp.example.com";
    const NOW_SECS: u64 = 1_000_000;

    fn auth_config(server: &str, extra: &str) -> super::super::Config {
        yaml_serde::from_str(&format!(
            "servers: [\"{server}\"]\naudiences: [mcp]\nresource: http://localhost:4000\n{extra}"
        ))
        .expect("valid auth config")
    }

    fn credentials(auth_method: ClientAuthMethod) -> IntrospectionConfig {
        IntrospectionConfig {
            client_id: "my client".to_string(),
            client_secret: SecretString::from("s3cr:t&"),
            auth_method,
        }
    }

    fn introspector(server: &str, extra: &str, auth_method: ClientAuthMethod) -> Arc<Introspector> {
        Arc::new(Introspector::new(
            reqwest::Client::new(),
            Url::parse(server).expect("valid server URL"),
            Duration::from_secs(5),
            credentials(auth_method),
            &auth_config(server, extra),
        ))
    }

    fn bearer(token: &str) -> Authorization<Bearer> {
        Authorization::bearer(token).expect("valid bearer token")
    }

    /// Looks `token` up where the in-flight limit is not what is being tested.
    async fn lookup(introspector: &Arc<Introspector>, token: &str) -> Option<ValidToken> {
        introspector
            .validate(bearer(token))
            .await
            .expect("under the in-flight limit")
    }

    fn active() -> IntrospectionResponse {
        IntrospectionResponse {
            active: true,
            scope: Some("read write".to_string()),
            sub: Some("user-1".to_string()),
            aud: vec!["mcp".to_string()],
            iss: Some(ISSUER.to_string()),
            exp: Some(NOW_SECS + 30),
            token_type: Some("Bearer".to_string()),
            token_use: None,
        }
    }

    fn evaluate(extra: &str, response: IntrospectionResponse) -> Result<Grant, Rejection> {
        introspector(ISSUER, extra, ClientAuthMethod::default()).evaluate(
            response,
            ISSUER,
            UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        )
    }

    #[test]
    fn active_response_grants_scopes_and_principal() {
        assert_eq!(
            evaluate("", active()),
            Ok(Grant {
                scopes: vec!["read".to_string(), "write".to_string()],
                principal: Principal {
                    issuer: ISSUER.to_string(),
                    subject: "user-1".to_string(),
                },
                remaining: Some(Duration::from_secs(30)),
            })
        );
    }

    #[rstest]
    #[case::inactive(IntrospectionResponse { active: false, ..active() }, Rejection::Inactive)]
    #[case::refresh_token(
        IntrospectionResponse { token_type: Some("refresh_token".to_string()), ..active() },
        Rejection::NotBearer
    )]
    #[case::refresh_token_labelled_bearer(
        IntrospectionResponse { token_use: Some("refresh_token".to_string()), ..active() },
        Rejection::NotAccessToken
    )]
    #[case::missing_subject(IntrospectionResponse { sub: None, ..active() }, Rejection::MissingSubject)]
    #[case::empty_subject(
        IntrospectionResponse { sub: Some(String::new()), ..active() },
        Rejection::MissingSubject
    )]
    #[case::expired_past_leeway(
        IntrospectionResponse { exp: Some(NOW_SECS - EXP_LEEWAY_SECS - 1), ..active() },
        Rejection::Expired
    )]
    #[case::missing_audience(IntrospectionResponse { aud: vec![], ..active() }, Rejection::MissingAudience)]
    #[case::other_audience(
        IntrospectionResponse { aud: vec!["other".to_string()], ..active() },
        Rejection::AudienceMismatch
    )]
    fn evaluate_rejects(#[case] response: IntrospectionResponse, #[case] expected: Rejection) {
        assert_eq!(evaluate("", response), Err(expected));
    }

    #[rstest]
    #[case::lowercase_bearer(IntrospectionResponse { token_type: Some("bearer".to_string()), ..active() })]
    #[case::no_token_type(IntrospectionResponse { token_type: None, ..active() })]
    #[case::access_token_use(
        IntrospectionResponse { token_use: Some("access_token".to_string()), ..active() },
    )]
    #[case::one_of_several_audiences(
        IntrospectionResponse { aud: vec!["other".to_string(), "mcp".to_string()], ..active() },
    )]
    #[case::expired_within_leeway(
        IntrospectionResponse { exp: Some(NOW_SECS - EXP_LEEWAY_SECS), ..active() },
    )]
    fn evaluate_accepts(#[case] response: IntrospectionResponse) {
        assert!(evaluate("", response).is_ok());
    }

    #[test]
    fn no_exp_leaves_remaining_unset() {
        let grant = evaluate(
            "",
            IntrospectionResponse {
                exp: None,
                ..active()
            },
        )
        .expect("accepted");
        assert_eq!(grant.remaining, None);
    }

    #[test]
    fn allow_any_audience_accepts_missing_audience() {
        let response = IntrospectionResponse {
            aud: vec![],
            ..active()
        };
        assert!(evaluate("allow_any_audience: true", response).is_ok());
    }

    #[rstest]
    #[case::missing(None, Err(Rejection::MissingIssuer))]
    #[case::not_allowed(Some("https://other.example.com"), Err(Rejection::IssuerMismatch))]
    #[case::allowed(Some(ISSUER), Ok(()))]
    fn configured_issuers_check_iss(
        #[case] iss: Option<&str>,
        #[case] expected: Result<(), Rejection>,
    ) {
        let response = IntrospectionResponse {
            iss: iss.map(String::from),
            ..active()
        };
        let result = evaluate(&format!("issuers: [\"{ISSUER}\"]"), response).map(|_| ());
        assert_eq!(result, expected);
    }

    #[test]
    fn configured_issuer_must_also_match_the_server() {
        // Listed in `issuers`, but not the issuer of the server that answered.
        let other = "https://other.example.com";
        let response = IntrospectionResponse {
            iss: Some(other.to_string()),
            ..active()
        };
        let result = evaluate(&format!("issuers: [\"{ISSUER}\", \"{other}\"]"), response);
        assert_eq!(result, Err(Rejection::IssuerMismatch));
    }

    #[test]
    fn deserializes_minimal_inactive_response() {
        let response: IntrospectionResponse =
            serde_json::from_str(r#"{"active":false}"#).expect("valid response");
        assert!(!response.active);
    }

    #[test]
    fn deserializes_single_string_audience() {
        let response: IntrospectionResponse =
            serde_json::from_str(r#"{"active":true,"aud":"mcp"}"#).expect("valid response");
        assert_eq!(response.aud, vec!["mcp".to_string()]);
    }

    #[test]
    fn config_defaults_to_client_secret_basic() {
        let config: IntrospectionConfig =
            yaml_serde::from_str("client_id: id\nclient_secret: secret").expect("valid config");
        assert_eq!(config.auth_method, ClientAuthMethod::ClientSecretBasic);
    }

    #[test]
    fn config_debug_redacts_secret() {
        let config = credentials(ClientAuthMethod::ClientSecretPost);
        assert!(!format!("{config:?}").contains("s3cr:t&"));
    }

    /// A mock authorization server. Mockito drops a route with its handle, so
    /// keep this alive while the server is used.
    struct MockServer {
        server: mockito::ServerGuard,
        metadata: mockito::Mock,
    }

    impl MockServer {
        async fn new() -> Self {
            Self::with_metadata(|url| {
                format!(r#"{{"issuer":"{url}","introspection_endpoint":"{url}/introspect"}}"#)
            })
            .await
        }

        async fn with_metadata(metadata: impl FnOnce(&str) -> String) -> Self {
            let mut server = mockito::Server::new_async().await;
            let body = metadata(&server.url());
            let metadata = server
                .mock("GET", "/.well-known/oauth-authorization-server")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(body)
                .create_async()
                .await;
            Self { server, metadata }
        }

        fn introspection(&mut self, token: &str) -> mockito::Mock {
            self.server
                .mock("POST", "/introspect")
                .match_body(Matcher::AllOf(vec![
                    Matcher::UrlEncoded("token".into(), token.into()),
                    Matcher::UrlEncoded("token_type_hint".into(), "access_token".into()),
                ]))
        }

        fn introspector(&self, auth_method: ClientAuthMethod) -> Arc<Introspector> {
            introspector(&self.server.url(), "", auth_method)
        }
    }

    fn active_body(exp_in: i64) -> String {
        let exp = chrono::Utc::now().timestamp() + exp_in;
        format!(r#"{{"active":true,"sub":"user-1","aud":"mcp","scope":"read","exp":{exp}}}"#)
    }

    #[tokio::test]
    async fn client_secret_basic_sends_form_encoded_credentials_in_header() {
        let mut server = MockServer::new().await;
        // RFC 6749 §2.3.1: form-encode each value, then Base64 `id:secret`.
        let basic = STANDARD.encode("my+client:s3cr%3At%26");
        let mock = server
            .introspection("opaque")
            .match_header("authorization", format!("Basic {basic}").as_str())
            .match_header("content-type", "application/x-www-form-urlencoded")
            .with_body(active_body(300))
            .create_async()
            .await;

        lookup(
            &server.introspector(ClientAuthMethod::ClientSecretBasic),
            "opaque",
        )
        .await;

        mock.assert_async().await;
    }

    #[tokio::test]
    async fn accepted_token_carries_introspected_scopes_and_principal() {
        let mut server = MockServer::new().await;
        let _mock = server
            .introspection("opaque")
            .with_body(active_body(300))
            .create_async()
            .await;

        let valid = lookup(&server.introspector(ClientAuthMethod::default()), "opaque").await;

        assert_eq!(
            valid,
            Some(ValidToken {
                token: bearer("opaque"),
                scopes: vec!["read".to_string()],
                principal: Principal {
                    issuer: server.server.url(),
                    subject: "user-1".to_string(),
                },
            })
        );
    }

    #[tokio::test]
    async fn client_secret_post_sends_credentials_in_body() {
        let mut server = MockServer::new().await;
        let mock = server
            .server
            .mock("POST", "/introspect")
            .match_header("authorization", Matcher::Missing)
            .match_body(Matcher::AllOf(vec![
                Matcher::UrlEncoded("token".into(), "opaque".into()),
                Matcher::UrlEncoded("client_id".into(), "my client".into()),
                Matcher::UrlEncoded("client_secret".into(), "s3cr:t&".into()),
            ]))
            .with_body(active_body(300))
            .create_async()
            .await;

        let valid = lookup(
            &server.introspector(ClientAuthMethod::ClientSecretPost),
            "opaque",
        )
        .await;

        mock.assert_async().await;
        assert!(valid.is_some());
    }

    #[tokio::test]
    async fn active_result_is_cached() {
        let mut server = MockServer::new().await;
        let mock = server
            .introspection("opaque")
            .with_body(active_body(300))
            .expect(1)
            .create_async()
            .await;
        let introspector = server.introspector(ClientAuthMethod::default());

        assert!(lookup(&introspector, "opaque").await.is_some());
        assert!(lookup(&introspector, "opaque").await.is_some());

        mock.assert_async().await;
    }

    #[tokio::test]
    async fn cache_never_outlives_exp() {
        let mut server = MockServer::new().await;
        // Inside the leeway, so accepted, but with no time left to cache.
        let mock = server
            .introspection("opaque")
            .with_body(active_body(-1))
            .expect(2)
            .create_async()
            .await;
        let introspector = server.introspector(ClientAuthMethod::default());

        assert!(lookup(&introspector, "opaque").await.is_some());
        assert!(lookup(&introspector, "opaque").await.is_some());

        mock.assert_async().await;
    }

    #[tokio::test]
    async fn cache_is_per_token() {
        let mut server = MockServer::new().await;
        let first = server
            .introspection("first")
            .with_body(active_body(300))
            .expect(1)
            .create_async()
            .await;
        let second = server
            .introspection("second")
            .with_body(r#"{"active":false}"#)
            .expect(1)
            .create_async()
            .await;
        let introspector = server.introspector(ClientAuthMethod::default());

        assert!(lookup(&introspector, "first").await.is_some());
        assert!(lookup(&introspector, "second").await.is_none());

        first.assert_async().await;
        second.assert_async().await;
    }

    #[tokio::test]
    async fn inactive_result_is_not_cached() {
        let mut server = MockServer::new().await;
        let mock = server
            .introspection("opaque")
            .with_body(r#"{"active":false}"#)
            .expect(2)
            .create_async()
            .await;
        let introspector = server.introspector(ClientAuthMethod::default());

        assert!(lookup(&introspector, "opaque").await.is_none());
        assert!(lookup(&introspector, "opaque").await.is_none());

        mock.assert_async().await;
    }

    #[tokio::test]
    async fn concurrent_lookups_share_one_call() {
        let mut server = MockServer::new().await;
        let mock = server
            .introspection("opaque")
            .with_body(active_body(300))
            .expect(1)
            .create_async()
            .await;
        let introspector = server.introspector(ClientAuthMethod::default());

        let results =
            futures::future::join_all((0..10).map(|_| lookup(&introspector, "opaque"))).await;

        mock.assert_async().await;
        assert!(results.iter().all(Option::is_some));
        assert!(introspector.inflight.lock().is_empty());
    }

    #[tokio::test]
    async fn cancelled_lookup_frees_its_inflight_slot() {
        let mut server = MockServer::new().await;
        let _mock = server
            .introspection("opaque")
            .with_body(active_body(300))
            .create_async()
            .await;
        let introspector = server.introspector(ClientAuthMethod::default());

        // Poll once so the call starts, then drop it as a client disconnect would.
        let mut lookup = Box::pin(lookup(&introspector, "opaque"));
        assert!(futures::poll!(lookup.as_mut()).is_pending());
        drop(lookup);

        tokio::time::timeout(Duration::from_secs(5), async {
            while !introspector.inflight.lock().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the abandoned call should finish and free its slot");
    }

    #[rstest]
    #[case::server_error(500, "{}")]
    #[case::unparsable_body(200, "not json")]
    #[tokio::test]
    async fn failed_request_rejects_token(#[case] status: usize, #[case] body: &str) {
        let mut server = MockServer::new().await;
        let mock = server
            .introspection("opaque")
            .with_status(status)
            .with_body(body)
            .create_async()
            .await;

        let valid = lookup(&server.introspector(ClientAuthMethod::default()), "opaque").await;

        mock.assert_async().await;
        assert!(valid.is_none());
    }

    #[tokio::test]
    async fn metadata_without_introspection_endpoint_rejects_token() {
        let server = MockServer::with_metadata(|url| {
            format!(r#"{{"issuer":"{url}","jwks_uri":"{url}/jwks"}}"#)
        })
        .await;

        let valid = lookup(&server.introspector(ClientAuthMethod::default()), "opaque").await;

        assert!(valid.is_none());
    }

    #[tokio::test]
    async fn metadata_for_another_issuer_rejects_token() {
        let mut server = MockServer::with_metadata(|url| {
            format!(r#"{{"issuer":"https://other.example.com","introspection_endpoint":"{url}/introspect"}}"#)
        })
        .await;
        let mock = server
            .introspection("opaque")
            .with_body(active_body(300))
            .expect(0)
            .create_async()
            .await;

        let valid = lookup(&server.introspector(ClientAuthMethod::default()), "opaque").await;

        mock.assert_async().await;
        assert!(valid.is_none());
    }

    #[tokio::test]
    async fn endpoint_is_read_from_a_later_discovery_document() {
        let mut server = MockServer::with_metadata(|url| format!(r#"{{"issuer":"{url}"}}"#)).await;
        let url = server.server.url();
        let _openid_configuration = server
            .server
            .mock("GET", "/.well-known/openid-configuration")
            .with_body(format!(
                r#"{{"issuer":"{url}","introspection_endpoint":"{url}/introspect"}}"#
            ))
            .create_async()
            .await;
        let _mock = server
            .introspection("opaque")
            .with_body(active_body(300))
            .create_async()
            .await;

        let valid = lookup(&server.introspector(ClientAuthMethod::default()), "opaque").await;

        assert!(valid.is_some());
    }

    #[tokio::test]
    async fn failed_discovery_is_not_retried_within_the_retry_interval() {
        let server = MockServer::with_metadata(|url| format!(r#"{{"issuer":"{url}"}}"#)).await;
        let introspector = server.introspector(ClientAuthMethod::default());

        lookup(&introspector, "first").await;
        lookup(&introspector, "second").await;

        // Mockito expects exactly one call unless told otherwise.
        server.metadata.assert_async().await;
    }

    #[tokio::test]
    async fn discovery_is_retried_after_the_retry_interval() {
        let mut server = MockServer::new().await;
        let _mock = server
            .introspection("opaque")
            .with_body(active_body(300))
            .create_async()
            .await;
        let introspector = server.introspector(ClientAuthMethod::default());
        *introspector.discovery_failed_at.lock() =
            Instant::now().checked_sub(DISCOVERY_RETRY_INTERVAL);

        let valid = lookup(&introspector, "opaque").await;

        assert!(valid.is_some());
    }

    fn fill_cache(introspector: &Introspector, expires_at: Instant) {
        let mut cache = introspector.cache.lock();
        for i in 0..CACHE_CAPACITY {
            let mut key = [0u8; 32];
            key[..8].copy_from_slice(&(i as u64).to_be_bytes());
            cache.insert(
                key,
                Introspected {
                    scopes: vec![],
                    principal: Principal::default(),
                    expires_at,
                },
            );
        }
    }

    impl Introspector {
        /// Occupies every in-flight slot with a call that never finishes.
        pub(in crate::auth) fn saturate(&self) {
            let mut inflight = self.inflight.lock();
            for i in 0..MAX_INFLIGHT {
                let mut key = [0u8; 32];
                key[..8].copy_from_slice(&(i as u64).to_be_bytes());
                inflight.insert(key, futures::future::pending().boxed().shared());
            }
        }
    }

    #[tokio::test]
    async fn new_token_is_refused_at_the_inflight_limit() {
        let introspector = introspector(ISSUER, "", ClientAuthMethod::default());
        introspector.saturate();

        let result = introspector.validate(bearer("opaque")).await;

        assert_eq!(result, Err(Overloaded));
    }

    #[tokio::test]
    async fn cached_token_is_accepted_at_the_inflight_limit() {
        let introspector = introspector(ISSUER, "", ClientAuthMethod::default());
        introspector.store(Sha256::digest(b"opaque").into(), fresh_entry());
        introspector.saturate();

        let result = introspector.validate(bearer("opaque")).await;

        assert!(matches!(result, Ok(Some(_))));
    }

    #[tokio::test]
    async fn token_with_a_call_in_flight_joins_it_at_the_inflight_limit() {
        let introspector = introspector(ISSUER, "", ClientAuthMethod::default());
        introspector.saturate();
        introspector.inflight.lock().insert(
            Sha256::digest(b"opaque").into(),
            async { None }.boxed().shared(),
        );

        let result = introspector.validate(bearer("opaque")).await;

        assert_eq!(result, Ok(None));
    }

    fn fresh_entry() -> Introspected {
        Introspected {
            scopes: vec![],
            principal: Principal::default(),
            expires_at: Instant::now() + CACHE_TTL,
        }
    }

    #[test]
    fn full_cache_drops_expired_entries_before_inserting() {
        let introspector = introspector(ISSUER, "", ClientAuthMethod::default());
        fill_cache(&introspector, Instant::now());

        introspector.store([0xff; 32], fresh_entry());

        let cache = introspector.cache.lock();
        assert_eq!(cache.len(), 1);
        assert!(cache.contains_key(&[0xff; 32]));
    }

    #[test]
    fn full_cache_of_fresh_entries_skips_insert() {
        let introspector = introspector(ISSUER, "", ClientAuthMethod::default());
        fill_cache(&introspector, Instant::now() + CACHE_TTL);

        introspector.store([0xff; 32], fresh_entry());

        let cache = introspector.cache.lock();
        assert_eq!(cache.len(), CACHE_CAPACITY);
        assert!(!cache.contains_key(&[0xff; 32]));
    }

    #[rstest]
    #[case::https_server_http_endpoint(
        "https://idp.example.com",
        "http://idp.example.com/introspect",
        true
    )]
    #[case::https_server_https_endpoint(
        "https://idp.example.com",
        "https://idp.example.com/introspect",
        false
    )]
    #[case::http_server_http_endpoint(
        "http://localhost:8080",
        "http://localhost:8080/introspect",
        false
    )]
    fn downgrades_to_cleartext_only_from_an_https_server(
        #[case] server: &str,
        #[case] endpoint: &str,
        #[case] expected: bool,
    ) {
        let server = Url::parse(server).expect("valid server URL");
        let endpoint = Url::parse(endpoint).expect("valid endpoint URL");

        assert_eq!(downgrades_to_cleartext(&server, &endpoint), expected);
    }

    #[test]
    fn form_encode_matches_rfc_6749() {
        assert_eq!(form_encode("a b:c&d"), "a+b%3Ac%26d");
    }
}
