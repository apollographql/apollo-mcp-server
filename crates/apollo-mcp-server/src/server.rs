use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;

use futures::{StreamExt as _, stream};

use apollo_mcp_registry::uplink::schema::SchemaSource;
use bon::bon;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use schemars::JsonSchema;
use serde::Deserialize;
use url::Url;

use crate::auth;
use crate::caching::Caching;
use crate::cors::CorsConfig;
use crate::custom_scalar_map::CustomScalarMap;
use crate::errors::ServerError;
use crate::event::Event as ServerEvent;
use crate::headers::ForwardHeaders;
use crate::health::HealthCheckConfig;
use crate::host_validation::HostValidationConfig;
use crate::operations::{AnnotationOverrides, MutationMode, OperationSource, ParamHeaders};
use crate::scope_requirements::{OperationRequiredScopes, OperationScopeRequirements};
use crate::server_info::{IconConfig, ServerInfoConfig};
use crate::trusted_proxies::TrustedProxies;

mod endpoint_path;
pub(crate) mod states;

pub use crate::introspection::tools::search::SearchLimits;
pub use endpoint_path::{EndpointPath, EndpointPathError};

pub use states::telemetry::w3c_text_map_propagator;
pub use states::{MCP_SERVER_OPERATION_DURATION, MCP_SERVER_OPERATION_DURATION_KEYS};

use states::StateMachine;

/// A callback that builds a server from the current configuration. See
/// [`Server::start_reloading`].
pub type ConfigReloader =
    Arc<dyn Fn() -> Result<Server, Box<dyn std::error::Error + Send + Sync>> + Send + Sync>;

/// An Apollo MCP Server
pub struct Server {
    config_path: Option<PathBuf>,
    rhai_dir: PathBuf,
    apps_dir: PathBuf,
    expose_without_app_param: crate::apps::AppAllowlist,
    prompts_dir: PathBuf,
    transport: Transport,
    schema_source: SchemaSource,
    operation_source: OperationSource,
    endpoint: Url,
    headers: HeaderMap,
    forward_headers: ForwardHeaders,
    execute_introspection: bool,
    split_execute: bool,
    validate_introspection: bool,
    introspect_introspection: bool,
    introspect_minify: bool,
    search_minify: bool,
    search_introspection: bool,
    execute_tool_hint: Option<String>,
    introspect_tool_hint: Option<String>,
    search_tool_hint: Option<String>,
    validate_tool_hint: Option<String>,
    explorer_graph_ref: Option<String>,
    custom_scalar_map: Option<CustomScalarMap>,
    mutation_mode: MutationMode,
    disable_type_description: bool,
    disable_schema_description: bool,
    enable_output_schema: bool,
    disable_auth_token_passthrough: bool,
    gen_ai_content: bool,
    client_address: bool,
    descriptions: HashMap<String, String>,
    annotations: HashMap<String, AnnotationOverrides>,
    param_headers: HashMap<String, ParamHeaders>,
    tool_icons: HashMap<String, Vec<IconConfig>>,
    required_scopes: HashMap<String, OperationRequiredScopes>,
    search_leaf_depth: usize,
    index_memory_bytes: usize,
    search_limits: SearchLimits,
    health_check: HealthCheckConfig,
    cors: CorsConfig,
    server_info: ServerInfoConfig,
    instructions: Option<String>,
    caching: Caching,
    tasks: crate::tasks::TasksConfig,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Transport {
    /// Use standard IO for server <> client communication.
    /// Authentication middleware is not available for this transport.
    // Struct variant, not unit: `deny_unknown_fields` only rejects misplaced keys
    // (e.g. a stdio `auth` block) on struct variants, not unit ones.
    Stdio {},

    /// Host the MCP server on the configuration, using streamable HTTP messages.
    StreamableHttp {
        /// Authentication configuration for Streamable HTTP requests.
        #[serde(default)]
        auth: Option<Box<auth::Config>>,

        /// The IP address to bind to
        #[serde(default = "Transport::default_address")]
        address: IpAddr,

        /// The port to bind to
        #[serde(default = "Transport::default_port")]
        port: u16,

        /// The URL path to serve MCP requests on. Defaults to `/mcp`.
        #[serde(default)]
        path: EndpointPath,

        /// Enable legacy HTTP sessions for clients on protocol versions before
        /// 2026-07-28. Sessionless requests do not receive unsolicited
        /// notifications. Clients on 2026-07-28 or later are always sessionless.
        #[serde(default = "Transport::default_stateful_mode")]
        stateful_mode: bool,

        /// Host and Origin header validation configuration for DNS rebinding
        /// and cross-origin protection.
        #[serde(default)]
        host_validation: HostValidationConfig,

        /// Reverse proxies and load balancers in front of the server, as CIDR
        /// ranges or single IP addresses. When a request comes from one of
        /// them, spans record the client it names in `X-Forwarded-For` as
        /// `client.address`. Empty by default, so the TCP peer is the client.
        #[serde(default)]
        trusted_proxies: TrustedProxies,
    },
}

impl Default for Transport {
    fn default() -> Self {
        Transport::Stdio {}
    }
}

impl Transport {
    fn default_address() -> IpAddr {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }

    fn default_port() -> u16 {
        8000
    }

    fn default_stateful_mode() -> bool {
        true
    }
}

#[bon]
impl Server {
    #[builder]
    pub fn new(
        config_path: Option<PathBuf>,
        rhai_dir: PathBuf,
        #[builder(default = PathBuf::from("apps"))] apps_dir: PathBuf,
        #[builder(default)] expose_without_app_param: crate::apps::AppAllowlist,
        #[builder(default = PathBuf::from("prompts"))] prompts_dir: PathBuf,
        transport: Transport,
        schema_source: SchemaSource,
        operation_source: OperationSource,
        endpoint: Url,
        headers: HeaderMap,
        forward_headers: ForwardHeaders,
        execute_introspection: bool,
        #[builder(default)] split_execute: bool,
        validate_introspection: bool,
        introspect_introspection: bool,
        search_introspection: bool,
        introspect_minify: bool,
        search_minify: bool,
        execute_tool_hint: Option<String>,
        introspect_tool_hint: Option<String>,
        search_tool_hint: Option<String>,
        validate_tool_hint: Option<String>,
        explorer_graph_ref: Option<String>,
        #[builder(required)] custom_scalar_map: Option<CustomScalarMap>,
        mutation_mode: MutationMode,
        disable_type_description: bool,
        disable_schema_description: bool,
        enable_output_schema: bool,
        disable_auth_token_passthrough: bool,
        #[builder(default)] gen_ai_content: bool,
        #[builder(default)] client_address: bool,
        descriptions: HashMap<String, String>,
        annotations: HashMap<String, AnnotationOverrides>,
        #[builder(default)] param_headers: HashMap<String, ParamHeaders>,
        #[builder(default)] tool_icons: HashMap<String, Vec<IconConfig>>,
        #[builder(into)] required_scopes: OperationScopeRequirements,
        search_leaf_depth: usize,
        index_memory_bytes: usize,
        #[builder(default)] search_limits: SearchLimits,
        health_check: HealthCheckConfig,
        cors: CorsConfig,
        server_info: ServerInfoConfig,
        instructions: Option<String>,
        #[builder(default)] caching: Caching,
        #[builder(default)] tasks: crate::tasks::TasksConfig,
    ) -> Self {
        let headers = {
            let mut headers = headers.clone();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            headers
        };
        Self {
            config_path,
            rhai_dir,
            apps_dir,
            expose_without_app_param,
            prompts_dir,
            transport,
            schema_source,
            operation_source,
            endpoint,
            headers,
            forward_headers,
            execute_introspection,
            split_execute,
            validate_introspection,
            introspect_introspection,
            search_introspection,
            introspect_minify,
            search_minify,
            execute_tool_hint,
            introspect_tool_hint,
            search_tool_hint,
            validate_tool_hint,
            explorer_graph_ref,
            custom_scalar_map,
            mutation_mode,
            disable_type_description,
            disable_schema_description,
            enable_output_schema,
            disable_auth_token_passthrough,
            gen_ai_content,
            client_address,
            descriptions,
            annotations,
            param_headers,
            tool_icons,
            required_scopes: required_scopes.into_inner(),
            search_leaf_depth,
            index_memory_bytes,
            search_limits,
            health_check,
            cors,
            server_info,
            instructions,
            caching,
            tasks,
        }
    }

    /// Runs the server until it shuts down.
    pub async fn start(self) -> Result<(), ServerError> {
        StateMachine::new(self)
            .await
            .run(stream::empty().boxed())
            .await
    }

    /// Runs the server until it shuts down, restarting it in place when the configuration
    /// file changes or the process receives `SIGHUP`. The server calls `reloader` on each
    /// change, and is replaced only if the server it returns passes startup.
    pub async fn start_reloading(self, reloader: ConfigReloader) -> Result<(), ServerError> {
        let reloads = StateMachine::reloads(self.config_path.as_deref(), reloader);
        StateMachine::new(self).await.run(reloads).await
    }
}

#[cfg(test)]
mod tests {
    use super::Transport;

    #[test]
    fn sse_transport_is_rejected_at_parse_time() {
        let yaml = "type: sse\nport: 8000";
        let result = yaml_serde::from_str::<Transport>(yaml);
        assert!(result.is_err(), "Expected SSE transport to be rejected");
    }

    #[test]
    fn stdio_transport_parses() {
        let yaml = "type: stdio";
        let result = yaml_serde::from_str::<Transport>(yaml);
        assert!(result.is_ok(), "Expected stdio transport to parse");
    }

    #[test]
    fn streamable_http_transport_parses() {
        let yaml = "type: streamable_http\nport: 9000";
        let result = yaml_serde::from_str::<Transport>(yaml);
        assert!(
            result.is_ok(),
            "Expected streamable_http transport to parse"
        );
    }
}
