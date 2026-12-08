use crate::errors::McpError;
use crate::introspection::minify::MinifyExt as _;
use crate::schema_from_type;
use crate::schema_tree_shake::{DepthLimit, SchemaTreeShaker};
use apollo_compiler::Schema;
use apollo_compiler::ast::OperationType;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use rmcp::model::{CallToolResult, ContentBlock, Tool};
use rmcp::schemars::JsonSchema;
use rmcp::serde_json::Value;
use rmcp::{schemars, serde_json};
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::RwLock;

use super::description::append_description_hint;

/// The name of the tool to get GraphQL schema type information
pub const INTROSPECT_TOOL_NAME: &str = "introspect";

/// The greatest depth a client can ask for.
const MAX_DEPTH: usize = 100;

/// A tool to get detailed information about specific types from the GraphQL schema.
#[derive(Clone)]
pub struct Introspect {
    schema: Arc<RwLock<Valid<Schema>>>,
    allow_mutations: bool,
    minify: bool,
    pub tool: Tool,
}

/// Input for the introspect tool.
#[derive(JsonSchema, Deserialize, Debug)]
pub struct Input {
    /// The name of the type to get information about.
    type_name: String,
    /// How far to recurse the type hierarchy, up to 100. Use 0 for the maximum. Defaults to 1.
    #[serde(default = "default_depth")]
    depth: usize,
}

impl Introspect {
    pub fn new(
        schema: Arc<RwLock<Valid<Schema>>>,
        root_query_type: Option<String>,
        root_mutation_type: Option<String>,
        minify: bool,
        description_hint: Option<&str>,
    ) -> Self {
        let default_description = tool_description(
            root_query_type.as_deref(),
            root_mutation_type.as_deref(),
            minify,
        );
        let description =
            append_description_hint(&default_description, description_hint).into_owned();
        Self {
            schema,
            allow_mutations: root_mutation_type.is_some(),
            minify,
            tool: super::titled(
                Tool::new(INTROSPECT_TOOL_NAME, description, schema_from_type!(Input))
                    .annotate(super::schema_lookup_annotations()),
                "Introspect GraphQL schema",
            ),
        }
    }

    #[tracing::instrument(skip(self))]
    pub async fn execute(&self, input: Input) -> Result<CallToolResult, McpError> {
        if input.depth > MAX_DEPTH {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Depth must be {MAX_DEPTH} or less. Use 0 for the maximum."
            ))]));
        }
        let schema = self.schema.read().await;
        let type_name = input.type_name.as_str();
        let mut tree_shaker = SchemaTreeShaker::new(&schema);
        match schema.types.get(type_name) {
            Some(extended_type) => tree_shaker.retain_type(
                extended_type,
                None,
                DepthLimit::Limited(if input.depth > 0 {
                    input.depth
                } else {
                    MAX_DEPTH
                }),
            ),
            None => {
                let hint = schema
                    .types
                    .keys()
                    .find(|name| name.eq_ignore_ascii_case(type_name))
                    .map(|name| format!(". Did you mean `{name}`?"))
                    .unwrap_or_default();
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "Type `{type_name}` not found in the schema{hint}"
                ))]));
            }
        }
        let shaken = tree_shaker.shaken().unwrap_or_else(|schema| schema.partial);

        Ok(CallToolResult::success(
            shaken
                .types
                .iter()
                .filter(|(_name, extended_type)| {
                    !extended_type.is_built_in()
                        && schema
                            .root_operation(OperationType::Mutation)
                            .is_none_or(|root_name| {
                                // Allow introspection of the mutation type itself even when mutations are disabled
                                extended_type.name() != root_name
                                    || type_name == root_name.as_str()
                                    || self.allow_mutations
                            })
                        && schema
                            .root_operation(OperationType::Subscription)
                            .is_none_or(|root_name| extended_type.name() != root_name)
                })
                .map(|(_, extended_type)| extended_type)
                .map(|extended_type| self.serialize(extended_type))
                .map(ContentBlock::text)
                .collect(),
        ))
    }

    fn serialize(&self, extended_type: &ExtendedType) -> String {
        if self.minify {
            extended_type.minify()
        } else {
            extended_type.serialize().to_string()
        }
    }
}

fn tool_description(
    root_query_type: Option<&str>,
    root_mutation_type: Option<&str>,
    minify: bool,
) -> String {
    if minify {
        "Get GraphQL type information - T=type,I=input,E=enum,U=union,F=interface;s=String,i=Int,f=Float,b=Boolean,d=ID;@D=deprecated;!=required,[]=list,<>=implements;".to_string()
    } else {
        format!(
            "Get information about a given GraphQL type defined in the schema. Instructions: Use this tool to explore the schema by providing specific type names. Start with the root query ({}) or mutation ({}) types to discover available fields. If the search tool is also available, use this tool first to get the fields, then use the search tool with relevant field return types and argument input types (ignore default GraphQL scalars) as search terms.",
            root_query_type.unwrap_or("Query"),
            root_mutation_type.unwrap_or("Mutation")
        )
    }
}

/// The default depth to recurse the type hierarchy.
fn default_depth() -> usize {
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use apollo_compiler::Schema;
    use apollo_compiler::validation::Valid;
    use rstest::{fixture, rstest};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    const TEST_SCHEMA: &str = include_str!("testdata/schema.graphql");

    #[fixture]
    fn schema() -> Arc<RwLock<Valid<Schema>>> {
        Arc::new(RwLock::new(
            Schema::parse(TEST_SCHEMA, "schema.graphql")
                .expect("Failed to parse test schema")
                .validate()
                .expect("Failed to validate test schema"),
        ))
    }

    #[rstest]
    #[tokio::test]
    async fn introspect_tool_description_is_not_minified(schema: Arc<RwLock<Valid<Schema>>>) {
        let introspect = Introspect::new(schema, None, None, false, None);

        let description = introspect.tool.description.unwrap();

        assert!(
            description
                .contains("Get information about a given GraphQL type defined in the schema")
        );
        assert!(description.contains("Instructions: Use this tool to explore the schema"));
        // Should not contain minification legend
        assert!(!description.contains("T=type,I=input"));
        // Should mention conditional search tool usage
        assert!(description.contains("If the search tool is also available"));
    }

    #[rstest]
    #[tokio::test]
    async fn introspect_tool_description_is_minified_with_an_appropriate_legend(
        schema: Arc<RwLock<Valid<Schema>>>,
    ) {
        let introspect = Introspect::new(schema, None, None, true, None);

        let description = introspect.tool.description.unwrap();

        // Should contain minification legend
        assert!(description.contains("T=type,I=input,E=enum,U=union,F=interface"));
        assert!(description.contains("s=String,i=Int,f=Float,b=Boolean,d=ID"));
    }

    #[rstest]
    #[tokio::test]
    async fn introspect_query_depth_1_returns_fields(schema: Arc<RwLock<Valid<Schema>>>) {
        let introspect = Introspect::new(
            schema,
            Some("Query".to_string()),
            Some("Mutation".to_string()),
            false,
            None,
        );

        let result = introspect
            .execute(Input {
                type_name: "Query".to_string(),
                depth: 1,
            })
            .await
            .expect("Introspect execution failed");

        let content = result
            .content
            .iter()
            .filter_map(|c| {
                use rmcp::model::ContentBlock;
                match c {
                    ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                }
            })
            .collect::<Vec<String>>()
            .join("\n");

        // Query with depth 1 should return the Query type with its fields
        assert!(!result.content.is_empty());
        assert!(content.contains("type Query"));
    }

    #[rstest]
    #[tokio::test]
    async fn introspect_mutation_depth_1_returns_fields(schema: Arc<RwLock<Valid<Schema>>>) {
        let introspect = Introspect::new(
            schema,
            Some("Query".to_string()),
            Some("Mutation".to_string()),
            false,
            None,
        );

        let result = introspect
            .execute(Input {
                type_name: "Mutation".to_string(),
                depth: 1,
            })
            .await
            .expect("Introspect execution failed");

        let content = result
            .content
            .iter()
            .filter_map(|c| {
                use rmcp::model::ContentBlock;
                match c {
                    ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                }
            })
            .collect::<Vec<String>>()
            .join("\n");

        // Mutation with depth 1 should return the Mutation type with its fields, just like Query
        assert!(
            !result.content.is_empty(),
            "Mutation introspection should return content"
        );
        assert!(
            content.contains("type Mutation"),
            "Should contain Mutation type definition"
        );
    }

    #[rstest]
    #[tokio::test]
    async fn introspect_mutation_depth_1_with_mutations_disabled(
        schema: Arc<RwLock<Valid<Schema>>>,
    ) {
        // This test verifies the fix: when mutations are not allowed, mutation introspection should still work
        let introspect = Introspect::new(schema, Some("Query".to_string()), None, false, None);

        let result = introspect
            .execute(Input {
                type_name: "Mutation".to_string(),
                depth: 1,
            })
            .await
            .expect("Introspect execution failed");

        let content = result
            .content
            .iter()
            .filter_map(|c| {
                use rmcp::model::ContentBlock;
                match c {
                    ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                }
            })
            .collect::<Vec<String>>()
            .join("\n");

        // After the fix: mutation introspection should work even when mutations are disabled
        assert!(
            !result.content.is_empty(),
            "Mutation introspection should return content even when mutations are disabled"
        );
        assert!(
            content.contains("type Mutation"),
            "Should contain Mutation type definition"
        );
    }

    #[rstest]
    #[case::unknown("NoSuchType", "Type `NoSuchType` not found in the schema")]
    #[case::wrong_case(
        "mutation",
        "Type `mutation` not found in the schema. Did you mean `Mutation`?"
    )]
    #[tokio::test]
    async fn introspect_unknown_type_returns_error(
        schema: Arc<RwLock<Valid<Schema>>>,
        #[case] type_name: &str,
        #[case] message: &str,
    ) {
        let introspect = Introspect::new(
            schema,
            Some("Query".to_string()),
            Some("Mutation".to_string()),
            false,
            None,
        );

        let result = introspect
            .execute(Input {
                type_name: type_name.to_string(),
                depth: 1,
            })
            .await
            .expect("Introspect execution failed");

        assert_eq!(
            result,
            CallToolResult::error(vec![ContentBlock::text(message)])
        );
    }

    const PLATFORM_API_SCHEMA: &str =
        include_str!("../../../../apollo-mcp-registry/src/platform_api/platform-api.graphql");
    const SPACE_DEVS_SCHEMA: &str =
        include_str!("../../../../../examples/TheSpaceDevs/api.graphql");

    #[rstest]
    #[case::test_schema(TEST_SCHEMA)]
    #[case::platform_api(PLATFORM_API_SCHEMA)]
    #[case::space_devs(SPACE_DEVS_SCHEMA)]
    #[tokio::test]
    async fn introspect_depth_0_returns_every_reachable_type(#[case] source_text: &str) {
        let schema = Schema::parse_and_validate(source_text, "schema.graphql").unwrap();
        let subscription = schema.root_operation(OperationType::Subscription).cloned();
        let introspect = Introspect::new(
            Arc::new(RwLock::new(schema.clone())),
            Some("Query".to_string()),
            Some("Mutation".to_string()),
            false,
            None,
        );

        for (type_name, extended_type) in &schema.types {
            if extended_type.is_scalar() || extended_type.is_enum() {
                continue;
            }
            let mut tree_shaker = SchemaTreeShaker::new(&schema);
            tree_shaker.retain_type(extended_type, None, DepthLimit::Unlimited);
            let expected = tree_shaker
                .shaken()
                .unwrap_or_else(|schema| schema.partial)
                .types
                .values()
                .filter(|ty| !ty.is_built_in() && Some(ty.name()) != subscription.as_ref())
                .map(|ty| ContentBlock::text(ty.serialize().to_string()))
                .collect::<Vec<_>>();

            let result = introspect
                .execute(Input {
                    type_name: type_name.to_string(),
                    depth: 0,
                })
                .await
                .expect("Introspect execution failed");

            assert_eq!(result.content, expected, "from {type_name}");
        }
    }

    /// A schema of types that each refer to the next one.
    fn chain_schema(types: usize) -> String {
        let mut sdl = String::from("type Query { t: T0 }\n");
        for i in 0..types {
            sdl.push_str(&format!("type T{i} {{ x: T{} }}\n", i + 1));
        }
        sdl.push_str(&format!("scalar T{types}\n"));
        sdl
    }

    /// A schema of types whose fields refer to arbitrary other types.
    fn random_schema(types: usize, fields: usize) -> String {
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        let mut sdl = String::from("type Query { t: T0 }\n");
        for i in 0..types {
            sdl.push_str(&format!("type T{i} {{"));
            for f in 0..fields {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let target = (state >> 33) as usize % types;
                sdl.push_str(&format!(" f{f}: T{target}"));
            }
            sdl.push_str(" }\n");
        }
        sdl
    }

    /// Runs the tool on a thread with the stack size of a server worker thread.
    fn introspect_on_worker_stack(sdl: String, type_name: &str, depth: usize) -> CallToolResult {
        let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
        let introspect = Introspect::new(
            Arc::new(RwLock::new(schema)),
            Some("Query".to_string()),
            None,
            false,
            None,
        );
        let input = Input {
            type_name: type_name.to_string(),
            depth,
        };
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap()
                    .block_on(introspect.execute(input))
                    .unwrap()
            })
            .unwrap()
            .join()
            .unwrap()
    }

    #[rstest]
    #[case::chain_depth_0(chain_schema(3000), 0, 100)]
    #[case::chain_depth_100(chain_schema(3000), 100, 100)]
    #[case::random_depth_0(random_schema(4000, 10), 0, 4000)]
    #[case::random_depth_100(random_schema(4000, 10), 100, 4000)]
    fn introspect_large_schema_stops_at_the_greatest_depth(
        #[case] sdl: String,
        #[case] depth: usize,
        #[case] types: usize,
    ) {
        let result = introspect_on_worker_stack(sdl, "T0", depth);

        assert_ne!(result.is_error, Some(true));
        assert_eq!(result.content.len(), types);
    }

    #[rstest]
    #[case::at_limit(100, None)]
    #[case::over_limit(101, Some("Depth must be 100 or less. Use 0 for the maximum."))]
    #[tokio::test]
    async fn introspect_limits_depth(
        schema: Arc<RwLock<Valid<Schema>>>,
        #[case] depth: usize,
        #[case] error: Option<&str>,
    ) {
        let introspect = Introspect::new(
            schema,
            Some("Query".to_string()),
            Some("Mutation".to_string()),
            false,
            None,
        );

        let result = introspect
            .execute(Input {
                type_name: "Query".to_string(),
                depth,
            })
            .await
            .expect("Introspect execution failed");

        match error {
            Some(message) => assert_eq!(
                result,
                CallToolResult::error(vec![ContentBlock::text(message)])
            ),
            None => {
                assert_ne!(result.is_error, Some(true));
                assert!(!result.content.is_empty());
            }
        }
    }
}
