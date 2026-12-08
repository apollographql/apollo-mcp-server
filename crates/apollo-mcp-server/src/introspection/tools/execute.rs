use crate::apps::tool::make_tool_private;
use crate::operations::private_fields::process_private_directives;
use crate::operations::{MutationMode, client_operation_defs, operation_name};
use crate::{
    graphql::{self, OperationDetails, ValidationError},
    schema_from_type,
};
use apollo_compiler::ast::OperationType;
use reqwest::header::{HeaderMap, HeaderValue};
use rmcp::model::{Tool, ToolAnnotations};
use rmcp::schemars::JsonSchema;
use rmcp::serde_json::Value;
use rmcp::{schemars, serde_json};
use serde::Deserialize;

use super::description::append_description_hint;

/// The name of the tool to execute an ad hoc GraphQL operation
pub const EXECUTE_TOOL_NAME: &str = "execute";

/// The name of the tool to execute an ad hoc GraphQL query when `execute` is split
pub const EXECUTE_QUERY_TOOL_NAME: &str = "execute_query";

/// The name of the tool to execute an ad hoc GraphQL mutation when `execute` is split
pub const EXECUTE_MUTATION_TOOL_NAME: &str = "execute_mutation";

const QUERIES_ONLY: &str =
    "`execute_query` runs queries only. Run mutations with `execute_mutation`, if it's available.";
const MUTATIONS_ONLY: &str =
    "`execute_mutation` runs mutations only. Run queries with `execute_query`.";

const USAGE: &str = "Use the `introspect` tool to get information about the GraphQL schema. Always use the schema to create operations - do not try arbitrary operations. If available, first use the `validate` tool to validate operations. DO NOT try to execute introspection queries.";

/// Executes an ad hoc GraphQL operation against the configured endpoint.
///
/// The tool parses one operation and enforces subscription and mutation-mode restrictions, but it
/// does not validate the document against the configured schema. Schema validation is a separate
/// `validate` tool call or an upstream GraphQL endpoint responsibility.
#[derive(Clone)]
pub struct Execute {
    pub tool: Tool,
    allows_queries: bool,
    allows_mutations: bool,
    /// What the caller is told when the tool doesn't run the operation's type.
    rejection: &'static str,
}

/// Input for the execute tool.
#[derive(JsonSchema, Deserialize)]
pub struct Input {
    /// The GraphQL operation
    query: String,

    /// The variable values represented as JSON
    #[schemars(schema_with = "String::json_schema", default)]
    variables: Option<Value>,
}

impl Execute {
    /// The `execute` tool, which runs queries, and mutations only in `MutationMode::All`.
    pub fn new(mutation_mode: MutationMode, description_hint: Option<&str>) -> Self {
        Self::build(
            EXECUTE_TOOL_NAME,
            "Execute GraphQL operation",
            "Execute a GraphQL operation.",
            true,
            mutation_mode == MutationMode::All,
            "Invalid operation type",
            description_hint,
        )
    }

    /// The `execute_query` tool, which runs queries only.
    pub fn query(description_hint: Option<&str>) -> Self {
        Self::build(
            EXECUTE_QUERY_TOOL_NAME,
            "Execute GraphQL query",
            "Execute a GraphQL query. Mutations are not allowed.",
            true,
            false,
            QUERIES_ONLY,
            description_hint,
        )
    }

    /// The `execute_mutation` tool, which runs mutations only. Create it only in `MutationMode::All`.
    pub fn mutation(description_hint: Option<&str>) -> Self {
        Self::build(
            EXECUTE_MUTATION_TOOL_NAME,
            "Execute GraphQL mutation",
            "Execute a GraphQL mutation. Queries are not allowed.",
            false,
            true,
            MUTATIONS_ONLY,
            description_hint,
        )
    }

    /// Hides the tool from the model, so only MCP Apps can call it.
    pub fn app_only(mut self) -> Self {
        self.tool = make_tool_private(self.tool);
        self
    }

    fn build(
        name: &'static str,
        title: &str,
        summary: &str,
        allows_queries: bool,
        allows_mutations: bool,
        rejection: &'static str,
        description_hint: Option<&str>,
    ) -> Self {
        let description =
            append_description_hint(&format!("{summary} {USAGE}"), description_hint).into_owned();
        let annotations = ToolAnnotations::new()
            .read_only(!allows_mutations)
            .destructive(allows_mutations)
            .idempotent(!allows_mutations)
            // Unlike the schema-only tools, this one calls the configured GraphQL endpoint.
            .open_world(true);

        Self {
            allows_queries,
            allows_mutations,
            rejection,
            tool: super::titled(
                Tool::new(name, description, schema_from_type!(Input)).annotate(annotations),
                title,
            ),
        }
    }
}

impl graphql::Executable for Execute {
    fn operation(&self, input: Value) -> Result<OperationDetails, ValidationError> {
        let input = serde_json::from_value::<Input>(input)
            .map_err(|e| ValidationError(format!("Invalid input: {e}")))?;

        let (_, operation_def, source_path) =
            client_operation_defs(&input.query, self.allows_mutations)
                .map_err(|e| ValidationError(e.client_message()))?
                .filter(|(_, def, _)| {
                    self.allows_queries || def.operation_type != OperationType::Query
                })
                .ok_or_else(|| ValidationError(self.rejection.into()))?;

        let op_name = operation_name(&operation_def, source_path).ok();

        // Check for @private directives and strip them from the query sent downstream
        let (query, private_fields) = match process_private_directives(&input.query)
            .map_err(|e| ValidationError(format!("Invalid operation: {e}")))?
        {
            Some((stripped_query, tree)) => (stripped_query, Some(tree)),
            None => (input.query, None),
        };

        Ok(OperationDetails {
            query,
            operation_name: op_name,
            private_fields,
        })
    }

    fn variables(&self, input: Value) -> Result<Value, ValidationError> {
        let input = serde_json::from_value::<Input>(input)
            .map_err(|e| ValidationError(format!("Invalid input: {e}")))?;
        match input.variables {
            None => Ok(Value::Null),
            Some(Value::Null) => Ok(Value::Null),
            Some(Value::String(s)) => serde_json::from_str(&s)
                .map_err(|e| ValidationError(format!("Invalid variables: {e}"))),
            Some(obj) if obj.is_object() => Ok(obj),
            _ => Err(ValidationError(
                "Variables must be a JSON object or string".into(),
            )),
        }
    }

    fn headers(&self, default_headers: &HeaderMap<HeaderValue>) -> HeaderMap<HeaderValue> {
        default_headers.clone()
    }
}

#[cfg(test)]
mod tests {
    use crate::graphql::{Executable, OperationDetails, ValidationError};
    use crate::introspection::tools::execute::{
        EXECUTE_MUTATION_TOOL_NAME, EXECUTE_QUERY_TOOL_NAME, EXECUTE_TOOL_NAME, Execute,
        MUTATIONS_ONLY, QUERIES_ONLY,
    };
    use crate::operations::MutationMode;
    use rmcp::serde_json::{Value, json};
    use rstest::rstest;

    #[test]
    fn execute_query_with_variables_as_string() {
        let execute = Execute::new(MutationMode::None, None);

        let query = "query GetUser($id: ID!) { user(id: $id) { id name } }";
        let variables = json!({ "id": "123" });

        let input = json!({
            "query": query,
            "variables": variables.to_string()
        });

        assert_eq!(
            Executable::operation(&execute, input.clone()),
            Ok(OperationDetails {
                query: query.to_string(),
                operation_name: Some("GetUser".to_string()),
                private_fields: None,
            })
        );
        assert_eq!(Executable::variables(&execute, input), Ok(variables));
    }

    #[test]
    fn execute_rejects_private_query_with_too_many_nested_fragments() {
        let execute = Execute::new(MutationMode::None, None);

        let mut query = String::from("query Q { ...F0 }");
        for i in 0..5_000 {
            query.push_str(&format!(" fragment F{i} on Query {{ ...F{} }}", i + 1));
        }
        query.push_str(" fragment F5000 on Query { secret @private }");

        assert_eq!(
            Executable::operation(&execute, json!({ "query": query })),
            Err(ValidationError(
                "Invalid operation: @private is not supported when fields and fragments nest more than 200 levels deep"
                    .to_string()
            ))
        );
    }

    // Each comma is one token. `query Q { secret }` is 10 tokens and ` @private` adds 3.
    #[rstest]
    #[case::at_limit("secret", 99_990, false)]
    #[case::over_limit("secret", 99_991, true)]
    #[case::private_at_limit("secret @private", 99_987, false)]
    #[case::private_over_limit("secret @private", 99_988, true)]
    fn execute_limits_query_tokens(
        #[case] field: &str,
        #[case] commas: usize,
        #[case] rejected: bool,
    ) {
        let execute = Execute::new(MutationMode::None, None);
        let query = format!("query Q {{ {field}{} }}", ",".repeat(commas));

        let result = Executable::operation(&execute, json!({ "query": query }));

        if rejected {
            assert_eq!(
                result,
                Err(ValidationError(
                    "Operation has more than 100000 tokens".to_string()
                ))
            );
        } else {
            assert!(result.is_ok());
        }
    }

    #[test]
    fn execute_lists_syntax_errors_with_positions() {
        let execute = Execute::new(MutationMode::None, None);

        let result = Executable::operation(
            &execute,
            json!({ "query": "query Q {\n  id\n  hello(name: \"a\"\n" }),
        );

        assert_eq!(
            result,
            Err(ValidationError(
                "Could not parse GraphQL document:\n\
                 3:19: syntax error: expected R_PAREN, got EOF\n\
                 3:19: syntax error: expected R_CURLY, got EOF"
                    .to_string()
            ))
        );
    }

    #[test]
    fn execute_bounds_syntax_error_size() {
        let execute = Execute::new(MutationMode::None, None);

        let result = Executable::operation(&execute, json!({ "query": "} ".repeat(16_384) }));

        let Err(ValidationError(message)) = result else {
            panic!("expected a validation error");
        };
        assert!(message.len() < 4096, "error is {} bytes", message.len());
        assert!(message.ends_with("... and 16374 more errors"), "{message}");
    }

    #[test]
    fn execute_query_with_variables_as_json() {
        let execute = Execute::new(MutationMode::None, None);

        let query = "query GetUser($id: ID!) { user(id: $id) { id name } }";
        let variables = json!({ "id": "123" });

        let input = json!({
            "query": query,
            "variables": variables
        });

        assert_eq!(
            Executable::operation(&execute, input.clone()),
            Ok(OperationDetails {
                query: query.to_string(),
                operation_name: Some("GetUser".to_string()),
                private_fields: None,
            })
        );
        assert_eq!(Executable::variables(&execute, input), Ok(variables));
    }

    #[test]
    fn execute_query_without_variables() {
        let execute = Execute::new(MutationMode::None, None);

        let query = "query GetUser($id: ID!) { user(id: $id) { id name } }";

        let input = json!({
            "query": query,
        });

        assert_eq!(
            Executable::operation(&execute, input.clone()),
            Ok(OperationDetails {
                query: query.to_string(),
                operation_name: Some("GetUser".to_string()),
                private_fields: None,
            })
        );
        assert_eq!(Executable::variables(&execute, input), Ok(Value::Null));
    }

    #[test]
    fn execute_query_anonymous_operation() {
        let execute = Execute::new(MutationMode::None, None);

        let query = "{ user(id: \"123\") { id name } }";
        let input = json!({
            "query": query,
        });

        assert_eq!(
            Executable::operation(&execute, input.clone()),
            Ok(OperationDetails {
                query: query.to_string(),
                operation_name: None,
                private_fields: None,
            })
        );
    }

    #[test]
    fn execute_query_err_with_mutation_when_mutation_mode_is_none() {
        let execute = Execute::new(MutationMode::None, None);

        let query = "mutation MutationName { id }".to_string();
        let input = json!({
            "query": query,
        });

        let result = Executable::operation(&execute, input);
        assert!(matches!(result, Err(ValidationError(msg)) if msg == "Invalid operation type"));
    }

    #[test]
    fn execute_query_ok_with_mutation_when_mutation_mode_is_all() {
        let execute = Execute::new(MutationMode::All, None);

        let query = "mutation MutationName { id }".to_string();
        let input = json!({
            "query": query,
        });

        assert_eq!(
            Executable::operation(&execute, input),
            Ok(OperationDetails {
                query: query.to_string(),
                operation_name: Some("MutationName".to_string()),
                private_fields: None,
            })
        );
    }

    #[test]
    fn execute_query_err_with_subscription_regardless_of_mutation_mode() {
        for mutation_mode in [
            MutationMode::None,
            MutationMode::Explicit,
            MutationMode::All,
        ] {
            let execute = Execute::new(mutation_mode, None);

            let input = json!({
                "query": "subscription SubscriptionName { id }",
            });

            let result = Executable::operation(&execute, input);
            assert!(matches!(result, Err(ValidationError(msg)) if msg == "Invalid operation type"));
        }
    }

    #[test]
    fn execute_query_invalid_input() {
        let execute = Execute::new(MutationMode::None, None);

        let input = json!({
            "nonsense": "whatever",
        });

        let op_result = Executable::operation(&execute, input.clone());
        assert!(matches!(op_result, Err(ValidationError(msg)) if msg.contains("Invalid input")));

        let var_result = Executable::variables(&execute, input);
        assert!(matches!(var_result, Err(ValidationError(msg)) if msg.contains("Invalid input")));
    }

    #[test]
    fn execute_query_invalid_variables() {
        let execute = Execute::new(MutationMode::None, None);

        let input = json!({
            "query": "query GetUser($id: ID!) { user(id: $id) { id name } }",
            "variables": "garbage",
        });

        let result = Executable::variables(&execute, input);
        assert!(matches!(result, Err(ValidationError(msg)) if msg.contains("Invalid variables")));
    }

    #[rstest]
    #[case::query(Execute::query(None), "Execute GraphQL query")]
    #[case::mutation(Execute::mutation(None), "Execute GraphQL mutation")]
    fn split_execute_tools_have_titles(#[case] execute: Execute, #[case] title: &str) {
        let tool = execute.tool;

        let annotated = tool.annotations.and_then(|annotations| annotations.title);
        assert_eq!(
            (tool.title.as_deref(), annotated.as_deref()),
            (Some(title), Some(title))
        );
    }

    // Only `MutationMode::All` permits ad hoc mutations, so only it makes `execute` writable.
    #[rstest]
    #[case::mutations_blocked(MutationMode::None, true)]
    #[case::predefined_mutations_only(MutationMode::Explicit, true)]
    #[case::ad_hoc_mutations_allowed(MutationMode::All, false)]
    fn execute_annotations_follow_mutation_mode(
        #[case] mutation_mode: MutationMode,
        #[case] read_only: bool,
    ) {
        let annotations = Execute::new(mutation_mode, None)
            .tool
            .annotations
            .expect("execute tool must expose annotations");

        assert_eq!(
            (
                annotations.read_only_hint,
                annotations.destructive_hint,
                annotations.idempotent_hint,
                annotations.open_world_hint,
            ),
            (
                Some(read_only),
                Some(!read_only),
                Some(read_only),
                // Always open: the tool calls the configured GraphQL endpoint.
                Some(true)
            )
        );
    }

    #[rstest]
    #[case::execute(Execute::new(MutationMode::All, None), EXECUTE_TOOL_NAME)]
    #[case::execute_query(Execute::query(None), EXECUTE_QUERY_TOOL_NAME)]
    #[case::execute_mutation(Execute::mutation(None), EXECUTE_MUTATION_TOOL_NAME)]
    fn execute_tools_are_named(#[case] execute: Execute, #[case] name: &str) {
        assert_eq!(execute.tool.name, name);
    }

    // Each split tool runs exactly one operation type; `execute` runs both in `MutationMode::All`.
    #[rstest]
    #[case::query_tool_runs_query(Execute::query(None), "query Q { id }", None)]
    #[case::query_tool_rejects_mutation(
        Execute::query(None),
        "mutation M { id }",
        Some(QUERIES_ONLY)
    )]
    #[case::mutation_tool_runs_mutation(Execute::mutation(None), "mutation M { id }", None)]
    #[case::mutation_tool_rejects_query(
        Execute::mutation(None),
        "query Q { id }",
        Some(MUTATIONS_ONLY)
    )]
    #[case::mutation_tool_rejects_anonymous_query(
        Execute::mutation(None),
        "{ id }",
        Some(MUTATIONS_ONLY)
    )]
    #[case::query_tool_rejects_subscription(
        Execute::query(None),
        "subscription S { id }",
        Some(QUERIES_ONLY)
    )]
    #[case::mutation_tool_rejects_subscription(
        Execute::mutation(None),
        "subscription S { id }",
        Some(MUTATIONS_ONLY)
    )]
    fn split_execute_tools_accept_one_operation_type(
        #[case] execute: Execute,
        #[case] query: &str,
        #[case] rejection: Option<&str>,
    ) {
        let result = Executable::operation(&execute, json!({ "query": query }));

        assert_eq!(
            result.err().map(|error| error.0),
            rejection.map(String::from)
        );
    }

    #[rstest]
    #[case::execute_query(Execute::query(None), true)]
    #[case::execute_mutation(Execute::mutation(None), false)]
    fn split_execute_annotations_follow_operation_type(
        #[case] execute: Execute,
        #[case] read_only: bool,
    ) {
        let annotations = execute
            .tool
            .annotations
            .expect("execute tools must expose annotations");

        assert_eq!(
            (
                annotations.read_only_hint,
                annotations.destructive_hint,
                annotations.idempotent_hint,
                annotations.open_world_hint,
            ),
            (
                Some(read_only),
                Some(!read_only),
                Some(read_only),
                Some(true)
            )
        );
    }

    #[test]
    fn split_execute_tools_append_the_hint() {
        for execute in [
            Execute::query(Some("Use v2 fields")),
            Execute::mutation(Some("Use v2 fields")),
        ] {
            let description = execute.tool.description.expect("description");
            assert!(
                description.ends_with("\nHint: Use v2 fields"),
                "{description}"
            );
        }
    }
}
