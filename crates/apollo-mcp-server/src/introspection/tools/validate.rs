use crate::errors::client_diagnostics;
use crate::operations::client_operation_defs;
use crate::schema_from_type;
use apollo_compiler::Schema;
use apollo_compiler::parser::Parser;
use apollo_compiler::validation::Valid;
use rmcp::model::CallToolResult;
use rmcp::model::ContentBlock;
use rmcp::model::Tool;
use rmcp::schemars::JsonSchema;
use rmcp::serde_json::Value;
use rmcp::{schemars, serde_json};
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::RwLock;

use super::description::append_description_hint;

/// The name of the tool to validate an ad hoc GraphQL operation
pub const VALIDATE_TOOL_NAME: &str = "validate";

#[derive(Clone)]
pub struct Validate {
    pub tool: Tool,
    schema: Arc<RwLock<Valid<Schema>>>,
}

/// Input for the validate tool
#[derive(JsonSchema, Deserialize, Debug)]
pub struct Input {
    /// The GraphQL operation
    operation: String,
}

impl Validate {
    pub fn new(schema: Arc<RwLock<Valid<Schema>>>, description_hint: Option<&str>) -> Self {
        let default_description = "Validates a GraphQL operation against the schema. \
                Use the `introspect` tool first to get information about the GraphQL schema. \
                Operations should be validated prior to calling the `execute` tool.";
        let description = append_description_hint(default_description, description_hint);
        Self {
            schema,
            tool: super::titled(
                Tool::new(VALIDATE_TOOL_NAME, description, schema_from_type!(Input))
                    .annotate(super::schema_lookup_annotations()),
                "Validate GraphQL operation",
            ),
        }
    }

    /// Validates the provided GraphQL query
    #[tracing::instrument(skip(self))]
    pub async fn execute(&self, input: Value) -> CallToolResult {
        let input = match serde_json::from_value::<Input>(input) {
            Ok(i) => i,
            Err(e) => {
                return CallToolResult::error(vec![ContentBlock::text(format!(
                    "Invalid input: {e}"
                ))]);
            }
        };

        if let Err(e) = client_operation_defs(&input.operation, true) {
            return CallToolResult::error(vec![ContentBlock::text(e.client_message())]);
        }

        if client_operation_defs(&input.operation, true)
            .ok()
            .flatten()
            .is_none()
        {
            return CallToolResult::error(vec![ContentBlock::text("Invalid operation type")]);
        }

        let schema_guard = self.schema.read().await;
        match Parser::new()
            .parse_executable(&schema_guard, input.operation.as_str(), "operation.graphql")
            .and_then(|p| p.validate(&schema_guard))
        {
            Ok(_) => CallToolResult::success(vec![ContentBlock::text("Operation is valid")]),
            Err(e) => {
                CallToolResult::error(vec![ContentBlock::text(client_diagnostics(&e.errors))])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    static SCHEMA: std::sync::LazyLock<Arc<RwLock<Valid<Schema>>>> =
        std::sync::LazyLock::new(|| {
            Arc::new(RwLock::new(
                Schema::parse_and_validate(
                    "type Query { id: ID! hello(name: String!): String! }",
                    "schema.graphql",
                )
                .unwrap(),
            ))
        });

    #[tokio::test]
    async fn validate_valid_query() {
        let validate = Validate::new(SCHEMA.clone(), None);
        let input = json!({
            "operation": "query Test { id }"
        });
        let result = validate.execute(input).await;
        assert!(result.is_error.is_none() || !result.is_error.unwrap());
    }

    // Each comma is one token. `query Q { id }` is 10 tokens.
    #[rstest::rstest]
    #[case::at_limit(99_990, None)]
    #[case::over_limit(99_991, Some("Operation has more than 100000 tokens"))]
    #[tokio::test]
    async fn validate_limits_operation_tokens(#[case] commas: usize, #[case] error: Option<&str>) {
        let validate = Validate::new(SCHEMA.clone(), None);
        let operation = format!("query Q {{ id{} }}", ",".repeat(commas));

        let result = validate.execute(json!({ "operation": operation })).await;

        match error {
            Some(message) => {
                assert_eq!(result.is_error, Some(true));
                assert_eq!(result.content, vec![ContentBlock::text(message)]);
            }
            None => assert_ne!(result.is_error, Some(true)),
        }
    }

    #[tokio::test]
    async fn validate_invalid_graphql_query() {
        let validate = Validate::new(SCHEMA.clone(), None);
        let input = json!({
            "operation": "query {"
        });
        let result = validate.execute(input).await;
        assert!(result.is_error == Some(true));
    }

    #[tokio::test]
    async fn validate_invalid_query_field() {
        let validate = Validate::new(SCHEMA.clone(), None);
        let input = json!({
            "operation": "query { invalidField }"
        });
        let result = validate.execute(input).await;
        assert!(result.is_error == Some(true));
    }

    #[tokio::test]
    async fn validate_invalid_argument() {
        let validate = Validate::new(SCHEMA.clone(), None);
        let input = json!({
            "operation": "query { hello }"
        });
        let result = validate.execute(input).await;
        assert!(result.is_error == Some(true));
    }

    fn error_text(result: &CallToolResult) -> String {
        assert_eq!(result.is_error, Some(true));
        result.content[0]
            .as_text()
            .map(|content| content.text.clone())
            .unwrap_or_default()
    }

    #[rstest::rstest]
    #[case::syntax_errors(
        "query Q {\n  id\n  hello(name: \"a\"\n",
        "Could not parse GraphQL document:\n\
         3:19: syntax error: expected R_PAREN, got EOF\n\
         3:19: syntax error: expected R_CURLY, got EOF"
    )]
    #[case::schema_errors(
        "query Q {\n  nope\n  id { x }\n  other\n}",
        "2:3: type `Query` does not have a field `nope`\n\
         3:3: field selection of scalar type `ID` must not have subselections\n\
         4:3: type `Query` does not have a field `other`"
    )]
    #[tokio::test]
    async fn validate_lists_errors_with_positions(#[case] operation: &str, #[case] expected: &str) {
        let validate = Validate::new(SCHEMA.clone(), None);

        let result = validate.execute(json!({ "operation": operation })).await;

        assert_eq!(error_text(&result), expected);
    }

    #[rstest::rstest]
    #[case::syntax_errors("} ".repeat(16_384), "... and 16374 more errors")]
    #[case::schema_errors(
        format!("query Q {{ {}{}}}", "nope ".repeat(100), " ".repeat(32_768)),
        "... and 90 more errors"
    )]
    #[case::one_more_error(format!("query Q {{ {}}}", "nope ".repeat(11)), "... and 1 more error")]
    #[case::long_name(format!("query Q {{ {} }}", "a".repeat(32_768)), "aaa...")]
    #[tokio::test]
    async fn validate_bounds_error_size(#[case] operation: String, #[case] ending: &str) {
        let validate = Validate::new(SCHEMA.clone(), None);

        let text = error_text(&validate.execute(json!({ "operation": operation })).await);

        assert!(text.len() < 4096, "error is {} bytes", text.len());
        assert!(text.ends_with(ending), "{text}");
    }
}
