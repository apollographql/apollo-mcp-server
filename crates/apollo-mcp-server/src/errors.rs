use std::net::SocketAddr;

use crate::introspection::tools::search::IndexingError;
use crate::operations::{PrivateFieldsError, UnmirrorableVariable};
pub use crate::schema_tree_shake::SelectionLimitError;
use apollo_compiler::{
    Schema,
    ast::Document,
    validation::{DiagnosticList, WithErrors},
};
use apollo_federation::error::FederationError;
use apollo_mcp_registry::platform_api::operation_collections::error::CollectionError;
use reqwest::header::{InvalidHeaderName, InvalidHeaderValue};
use rmcp::serde_json;
use tokio::task::JoinError;
use url::ParseError;

/// An error in operation parsing
#[derive(Debug, thiserror::Error)]
pub enum OperationError {
    #[error("Could not parse GraphQL document: {0}")]
    GraphQLDocument(Box<WithErrors<Document>>),

    #[error("Internal error: {0}")]
    Internal(String),

    #[error("{0}Operation is missing its required name: {1}", .source_path.as_ref().map(|s| format!("{s}: ")).unwrap_or_default(), operation)]
    MissingName {
        source_path: Option<String>,
        operation: String,
    },

    #[error("{0}No operations defined", .source_path.as_ref().map(|s| format!("{s}: ")).unwrap_or_default())]
    NoOperations { source_path: Option<String> },

    #[error("Invalid JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("{0}Too many operations. Expected 1 but got {1}", .source_path.as_ref().map(|s| format!("{s}: ")).unwrap_or_default(), count)]
    TooManyOperations {
        source_path: Option<String>,
        count: usize,
    },

    #[error("Operation has more than {limit} tokens")]
    TokenLimit { limit: usize },

    #[error(transparent)]
    File(#[from] std::io::Error),

    #[error("Error loading collection: {0}")]
    Collection(CollectionError),

    #[error("Error fetching persisted-query manifest: {0}")]
    Manifest(Box<dyn std::error::Error + Send + Sync + 'static>),

    #[error("Operation {operation}: {source}")]
    ParamHeader {
        operation: String,
        source: UnmirrorableVariable,
    },

    #[error("Operation {operation}: {source}")]
    SelectionLimit {
        operation: String,
        source: SelectionLimitError,
    },

    #[error("Operation {operation}: {source}")]
    PrivateFields {
        operation: String,
        source: PrivateFieldsError,
    },
}

/// The most diagnostics shown to a client for one document.
const CLIENT_DIAGNOSTIC_LIMIT: usize = 10;

/// The most characters of one diagnostic message shown to a client.
const CLIENT_DIAGNOSTIC_MESSAGE_LIMIT: usize = 200;

impl OperationError {
    /// The message for an error in a document sent by a client. Diagnostics are summarized by
    /// [`client_diagnostics`].
    pub(crate) fn client_message(&self) -> String {
        match self {
            Self::GraphQLDocument(e) => format!(
                "Could not parse GraphQL document:\n{}",
                client_diagnostics(&e.errors)
            ),
            other => other.to_string(),
        }
    }
}

/// Summarizes the diagnostics of a document sent by a client: one `line:column: message` line for
/// each of the first [`CLIENT_DIAGNOSTIC_LIMIT`] diagnostics, then a count of the rest. Line
/// breaks in a message are shown as spaces.
pub(crate) fn client_diagnostics(errors: &DiagnosticList) -> String {
    let mut lines: Vec<String> = errors
        .iter()
        .take(CLIENT_DIAGNOSTIC_LIMIT)
        .map(|diagnostic| {
            let full_message = diagnostic.error.to_string();
            let mut message: String = full_message
                .chars()
                .take(CLIENT_DIAGNOSTIC_MESSAGE_LIMIT)
                .map(|c| if matches!(c, '\n' | '\r') { ' ' } else { c })
                .collect();
            if message.len() < full_message.len() {
                message.push_str("...");
            }
            match diagnostic.line_column_range() {
                Some(range) => format!("{}:{}: {message}", range.start.line, range.start.column),
                None => message,
            }
        })
        .collect();

    let remaining = errors.len().saturating_sub(CLIENT_DIAGNOSTIC_LIMIT);
    if remaining > 0 {
        let noun = if remaining == 1 { "error" } else { "errors" };
        lines.push(format!("... and {remaining} more {noun}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_error_manifest_display() {
        let err = OperationError::Manifest("connection refused".into());
        assert_eq!(
            err.to_string(),
            "Error fetching persisted-query manifest: connection refused"
        );
    }

    #[test]
    fn operation_error_selection_limit_display() {
        let err = OperationError::SelectionLimit {
            operation: "GetUser".to_string(),
            source: SelectionLimitError::TooLarge,
        };
        assert_eq!(
            err.to_string(),
            "Operation GetUser: fragments are followed more than 10000 times"
        );
    }

    #[test]
    fn operation_error_private_fields_display() {
        let err = OperationError::PrivateFields {
            operation: "GetUser".to_string(),
            source: PrivateFieldsError::FragmentCycle,
        };
        assert_eq!(
            err.to_string(),
            "Operation GetUser: @private is not supported when fragments form a cycle"
        );
    }

    #[rstest::rstest]
    #[case::line_feed("\\n")]
    #[case::carriage_return("\\r")]
    fn client_diagnostics_keeps_each_message_on_one_line(#[case] escape: &str) {
        let schema = Schema::parse_and_validate(
            "directive @defer(label: String) on INLINE_FRAGMENT type Query { id: ID }",
            "schema.graphql",
        )
        .unwrap();
        let spread = format!("... @defer(label: \"x{escape}y\") {{ id }}");
        let errors = apollo_compiler::parser::Parser::new()
            .parse_executable(
                &schema,
                format!("query Q {{ {spread} {spread} }}"),
                "operation.graphql",
            )
            .and_then(|document| document.validate(&schema))
            .unwrap_err()
            .errors;

        assert_eq!(
            client_diagnostics(&errors),
            "1:62: `@defer` label `x y` is not unique within the document"
        );
    }
}

/// An error in server initialization
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("Could not parse GraphQL document: {0}")]
    GraphQLDocument(Box<WithErrors<Document>>),

    #[error("Could not parse GraphQL schema: {0}")]
    GraphQLSchema(Box<WithErrors<Schema>>),

    #[error("Could not parse the API schema derived from the supergraph: {0}")]
    ApiSchema(Box<WithErrors<Schema>>),

    #[error("Could not parse GraphQL schema: {0}")]
    GraphQLDocumentSchema(Box<WithErrors<Document>>),

    #[error("Federation error in GraphQL schema: {0}")]
    Federation(Box<FederationError>),

    #[error("Invalid JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Failed to create operation: {0}")]
    Operation(#[from] OperationError),

    #[error("Could not open file: {0}")]
    ReadFile(#[from] std::io::Error),

    #[error(
        "health check path {health_path} conflicts with the MCP endpoint path {endpoint_path}; \
         change health_check.path or transport.path, or set health_check.listen"
    )]
    HealthPathConflict {
        health_path: String,
        endpoint_path: crate::server::EndpointPath,
    },

    #[error("Failed to bind listener on {0}: {1}")]
    Bind(SocketAddr, #[source] std::io::Error),

    #[error("invalid header value: {0}")]
    HeaderValue(#[from] InvalidHeaderValue),

    #[error("invalid header name: {0}")]
    HeaderName(#[from] InvalidHeaderName),

    #[error("invalid header: {0}")]
    Header(String),

    #[error("invalid custom_scalar_config: {0}")]
    CustomScalarConfig(serde_json::Error),

    #[error("invalid json schema: {0}")]
    CustomScalarJsonSchema(String),

    #[error("Missing environment variable: {0}")]
    EnvironmentVariable(String),

    #[error("You must define operations or enable introspection")]
    NoOperations,

    #[error("No valid schema was supplied")]
    NoSchema,

    #[error("Failed to start server")]
    StartupError(#[from] JoinError),

    #[error("Failed to initialize MCP server")]
    McpInitializeError(#[from] Box<rmcp::service::ServerInitializeError>),

    #[error(transparent)]
    UrlParseError(ParseError),

    #[error("Failed to index schema: {0}")]
    Indexing(#[from] IndexingError),

    #[error("CORS configuration error: {0}")]
    Cors(String),

    #[error("Failed to load apps: {0}")]
    Apps(String),

    #[error("Failed to load prompts: {0}")]
    Prompts(String),

    #[error("TLS configuration error: {0}")]
    Tls(#[from] crate::auth::TlsConfigError),

    #[error("There was a problem parsing Rhai scripts on startup.")]
    RhaiError,
}

/// An MCP tool error
pub type McpError = rmcp::model::ErrorData;
