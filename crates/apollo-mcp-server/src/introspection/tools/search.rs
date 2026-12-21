//! MCP tool to search a GraphQL schema.

use crate::errors::McpError;
use crate::introspection::minify::MinifyExt as _;
use crate::schema_from_type;
use crate::schema_tree_shake::{DepthLimit, SchemaTreeShaker};
use apollo_compiler::ast::{Field, OperationType as AstOperationType, Selection};
use apollo_compiler::validation::Valid;
use apollo_compiler::{Name, Node, Schema};
use apollo_schema_index::{OperationType, Options, SchemaIndex};
use rmcp::model::{CallToolResult, ContentBlock, ErrorCode, Tool};
use rmcp::schemars::JsonSchema;
use rmcp::serde_json::Value;
use rmcp::{schemars, serde_json};
use serde::Deserialize;
use std::fmt::Debug;
use std::num::NonZeroUsize;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::debug;

use super::description::append_description_hint;

/// The name of the tool to search a GraphQL schema.
pub const SEARCH_TOOL_NAME: &str = "search";

/// The most search terms one call can provide. Each term adds work to the search, which holds
/// the read locks on the schema and the index.
const MAX_TERMS: usize = 50;

/// How many results the search tool returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchLimits {
    /// The maximum number of paths to matching types in the results
    pub max_results: NonZeroUsize,

    /// The maximum number of paths to each matching type
    pub max_paths_per_type: NonZeroUsize,
}

impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            max_results: NonZeroUsize::new(5).unwrap_or(NonZeroUsize::MIN),
            max_paths_per_type: NonZeroUsize::new(3).unwrap_or(NonZeroUsize::MIN),
        }
    }
}

/// A tool to search a GraphQL schema.
#[derive(Clone)]
pub struct Search {
    schema: Arc<RwLock<Valid<Schema>>>,
    index: Arc<RwLock<SchemaIndex>>,
    allow_mutations: bool,
    leaf_depth: usize,
    index_memory_bytes: usize,
    minify: bool,
    limits: SearchLimits,
    pub tool: Tool,
}

/// Input for the search tool.
#[derive(JsonSchema, Deserialize, Debug)]
pub struct Input {
    /// The search terms
    terms: Vec<String>,
}

/// An error while indexing the GraphQL schema.
#[derive(Debug, thiserror::Error)]
pub enum IndexingError {
    #[error("Unable to index schema: {0}")]
    IndexingError(#[from] apollo_schema_index::error::IndexingError),

    #[error("Unable to lock schema: {0}")]
    TryLockError(#[from] tokio::sync::TryLockError),
}

impl Search {
    pub fn new(
        schema: Arc<RwLock<Valid<Schema>>>,
        allow_mutations: bool,
        leaf_depth: usize,
        index_memory_bytes: usize,
        minify: bool,
        description_hint: Option<&str>,
        limits: SearchLimits,
    ) -> Result<Self, IndexingError> {
        let locked = &schema.try_read()?;
        let default_description = format!(
            "Search a GraphQL schema for types matching the provided search terms. Returns complete type definitions including all related types needed to construct GraphQL operations. Instructions: If the introspect tool is also available, you can discover type names by using the introspect tool starting from the root Query or Mutation types. Avoid reusing previously searched terms for more efficient exploration.{}",
            if minify {
                " - T=type,I=input,E=enum,U=union,F=interface;s=String,i=Int,f=Float,b=Boolean,d=ID;@D=deprecated;!=required,[]=list,<>=implements"
            } else {
                ""
            }
        );
        let description =
            append_description_hint(&default_description, description_hint).into_owned();
        Ok(Self {
            schema: schema.clone(),
            index: Arc::new(RwLock::new(build_index(
                locked,
                allow_mutations,
                index_memory_bytes,
            )?)),
            allow_mutations,
            leaf_depth,
            index_memory_bytes,
            minify,
            limits,
            tool: super::titled(
                Tool::new(SEARCH_TOOL_NAME, description, schema_from_type!(Input))
                    .annotate(super::schema_lookup_annotations()),
                "Search GraphQL schema",
            ),
        })
    }

    /// Builds a search index for a new schema without touching the one in use, so the caller can
    /// run this slow step before taking any lock and swap the result in with `replace_index`.
    pub fn build_index(&self, schema: &Valid<Schema>) -> Result<SchemaIndex, IndexingError> {
        build_index(schema, self.allow_mutations, self.index_memory_bytes)
    }

    /// Replaces the search index, so searches stop returning removed types and find added ones.
    /// The index is shared, so every clone of this tool observes the replacement.
    pub async fn replace_index(&self, index: SchemaIndex) {
        *self.index.write().await = index;
    }

    #[tracing::instrument(skip(self))]
    pub async fn execute(&self, input: Input) -> Result<CallToolResult, McpError> {
        if input.terms.is_empty() {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "Provide at least one search term",
            )]));
        }
        if input.terms.len() > MAX_TERMS {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Provide at most {MAX_TERMS} search terms"
            ))]));
        }

        // Taken before the index, so a schema update cannot swap the index between the two reads
        let schema = self.schema.read().await;
        let mut root_paths = self
            .index
            .read()
            .await
            .search(input.terms.clone(), self.index_options())
            .map_err(|e| {
                McpError::new(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to search index: {e}"),
                    None,
                )
            })?;

        root_paths.truncate(self.limits.max_results.get());
        debug!(
            "Root paths for search terms: {}\n{}",
            input.terms.join(", "),
            root_paths
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<String>>()
                .join("\n"),
        );

        let mut tree_shaker = SchemaTreeShaker::new(&schema);
        for root_path in root_paths {
            let path_len = root_path.inner.len();
            for (i, path_node) in root_path.inner.into_iter().enumerate() {
                if let Some(extended_type) = schema.types.get(path_node.node_type.as_str()) {
                    let (selection_set, depth) = if i == path_len - 1 {
                        (None, DepthLimit::Limited(self.leaf_depth))
                    } else {
                        (
                            path_node.field_name.as_ref().map(|field_name| {
                                vec![Selection::Field(Node::from(Field {
                                    alias: Default::default(),
                                    name: Name::new_unchecked(field_name),
                                    arguments: Default::default(),
                                    selection_set: Default::default(),
                                    directives: Default::default(),
                                }))]
                            }),
                            DepthLimit::Limited(1),
                        )
                    };
                    tree_shaker.retain_type(extended_type, selection_set.as_ref(), depth)
                }
                for field_arg in path_node.field_args {
                    if let Some(extended_type) = schema.types.get(field_arg.as_str()) {
                        // Retain input types with unlimited depth because all input must be given
                        tree_shaker.retain_type(extended_type, None, DepthLimit::Unlimited);
                    }
                }
            }
        }

        let shaken = tree_shaker.shaken().unwrap_or_else(|schema| schema.partial);

        let content: Vec<ContentBlock> = shaken
            .types
            .iter()
            .filter(|(_name, extended_type)| {
                !extended_type.is_built_in()
                    && schema
                        .root_operation(AstOperationType::Mutation)
                        .is_none_or(|root_name| {
                            extended_type.name() != root_name || self.allow_mutations
                        })
            })
            .map(|(_, extended_type)| {
                if self.minify {
                    extended_type.minify()
                } else {
                    extended_type.serialize().to_string()
                }
            })
            .map(ContentBlock::text)
            .collect();

        if content.is_empty() {
            let terms = input
                .terms
                .iter()
                .map(|term| format!("`{term}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "No types matched {terms}. Try different search terms."
            ))]));
        }

        Ok(CallToolResult::success(content))
    }

    /// The index options for the configured limits. The index considers at least as many
    /// matching types as there are results, so each result can lead to a different type.
    fn index_options(&self) -> Options {
        let defaults = Options::default();
        Options {
            max_type_matches: defaults.max_type_matches.max(self.limits.max_results.get()),
            max_paths_per_type: self.limits.max_paths_per_type.get(),
            ..defaults
        }
    }
}

fn build_index(
    schema: &Valid<Schema>,
    allow_mutations: bool,
    index_memory_bytes: usize,
) -> Result<SchemaIndex, IndexingError> {
    let root_types = if allow_mutations {
        OperationType::Query | OperationType::Mutation
    } else {
        OperationType::Query.into()
    };
    Ok(SchemaIndex::new(schema, root_types, index_memory_bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use insta::assert_snapshot;
    use rmcp::model::ContentBlock;
    use rstest::{fixture, rstest};

    const TEST_SCHEMA: &str = include_str!("testdata/schema.graphql");

    fn content_to_snapshot(result: CallToolResult) -> String {
        result
            .content
            .into_iter()
            .filter_map(|c| match c {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            })
            .collect::<Vec<String>>()
            .join("\n")
    }

    #[fixture]
    fn schema() -> Valid<Schema> {
        Schema::parse(TEST_SCHEMA, "schema.graphql")
            .expect("Failed to parse test schema")
            .validate()
            .expect("Failed to validate test schema")
    }

    #[rstest]
    #[tokio::test]
    async fn search_tool(schema: Valid<Schema>) {
        let schema = Arc::new(RwLock::new(schema));
        let search = Search::new(
            schema.clone(),
            false,
            1,
            15_000_000,
            false,
            None,
            SearchLimits::default(),
        )
        .expect("Failed to create search tool");

        let result = search
            .execute(Input {
                terms: vec!["User".to_string()],
            })
            .await
            .expect("Search execution failed");

        assert!(!result.is_error.unwrap_or(false));
        insta::assert_snapshot!(content_to_snapshot(result));
    }

    fn search_with_limits(schema: Valid<Schema>, limits: SearchLimits) -> Search {
        Search::new(
            Arc::new(RwLock::new(schema)),
            false,
            1,
            15_000_000,
            false,
            None,
            limits,
        )
        .expect("Failed to create search tool")
    }

    #[rstest]
    fn index_options_raise_max_type_matches_to_max_results(schema: Valid<Schema>) {
        let limits = SearchLimits {
            max_results: NonZeroUsize::new(20).unwrap(),
            ..SearchLimits::default()
        };
        let search = search_with_limits(schema, limits);

        assert_eq!(search.index_options().max_type_matches, 20);
    }

    #[rstest]
    fn index_options_use_max_paths_per_type(schema: Valid<Schema>) {
        let limits = SearchLimits {
            max_paths_per_type: NonZeroUsize::new(7).unwrap(),
            ..SearchLimits::default()
        };
        let search = search_with_limits(schema, limits);

        assert_eq!(search.index_options().max_paths_per_type, 7);
    }

    #[rstest]
    #[tokio::test]
    async fn search_returns_at_most_max_results_paths(schema: Valid<Schema>) {
        let limits = SearchLimits {
            max_results: NonZeroUsize::MIN,
            ..SearchLimits::default()
        };
        let search = search_with_limits(schema, limits);

        let result = search
            .execute(Input {
                terms: vec!["User".to_string()],
            })
            .await
            .expect("Search execution failed");

        // The one path is `Query -> user -> User`, so the result holds just those two types
        assert_snapshot!(content_to_snapshot(result), @r"
        type User implements Node {
          id: ID!
          createdAt: DateTime!
          updatedAt: DateTime!
          username: String!
          email: String!
          role: UserRole!
          profile: UserProfile
          posts: [Post!]!
          comments: [Comment!]!
          notifications: [Notification!]!
          preferences: UserPreferences!
        }

        type Query {
          user(id: ID!): User
        }
        ");
    }

    const OLD_SCHEMA: &str = "type Query { oldField: Old } type Old { id: ID }";
    const NEW_SCHEMA: &str = "type Query { newField: New } type New { id: ID }";

    async fn search_after_reindex(term: &str) -> String {
        let parse = |sdl| Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
        let schema = Arc::new(RwLock::new(parse(OLD_SCHEMA)));
        let search = Search::new(
            schema.clone(),
            false,
            1,
            15_000_000,
            false,
            None,
            SearchLimits::default(),
        )
        .expect("Failed to create search tool");

        let updated = parse(NEW_SCHEMA);
        let index = search
            .build_index(&updated)
            .expect("Failed to build the index");
        search.replace_index(index).await;
        *schema.write().await = updated;

        let result = search
            .execute(Input {
                terms: vec![term.to_string()],
            })
            .await
            .expect("Search execution failed");
        content_to_snapshot(result)
    }

    #[tokio::test]
    async fn reindex_should_find_added_types() {
        assert!(search_after_reindex("New").await.contains("type New"));
    }

    #[tokio::test]
    async fn reindex_should_drop_removed_types() {
        assert!(!search_after_reindex("Old").await.contains("type Old"));
    }

    #[tokio::test]
    async fn build_index_should_keep_the_current_index_until_replaced() {
        let parse = |sdl| Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
        let schema = Arc::new(RwLock::new(parse(OLD_SCHEMA)));
        let search = Search::new(
            schema,
            false,
            1,
            15_000_000,
            false,
            None,
            SearchLimits::default(),
        )
        .expect("Failed to create search tool");

        search
            .build_index(&parse(NEW_SCHEMA))
            .expect("Failed to build the index");

        let result = search
            .execute(Input {
                terms: vec!["Old".to_string()],
            })
            .await
            .expect("Search execution failed");
        assert!(content_to_snapshot(result).contains("type Old"));
    }

    #[rstest]
    #[tokio::test]
    async fn referencing_types_are_collected(schema: Valid<Schema>) {
        let schema = Arc::new(RwLock::new(schema));
        let search = Search::new(
            schema.clone(),
            true,
            1,
            15_000_000,
            false,
            None,
            SearchLimits::default(),
        )
        .expect("Failed to create search tool");

        // Search for a type that should have references
        let result = search
            .execute(Input {
                terms: vec!["User".to_string()],
            })
            .await
            .expect("Search execution failed");

        assert!(!result.is_error.unwrap_or(false));
        assert!(
            content_to_snapshot(result).contains("createUser"),
            "Expected to find the createUser mutation in search results"
        );
    }

    #[rstest]
    #[case::single_term(&["zzzqqq"], "No types matched `zzzqqq`. Try different search terms.")]
    #[case::multiple_terms(
        &["zzzqqq", "xxyyzz"],
        "No types matched `zzzqqq`, `xxyyzz`. Try different search terms."
    )]
    #[tokio::test]
    async fn search_with_no_match_returns_message(
        schema: Valid<Schema>,
        #[case] terms: &[&str],
        #[case] message: &str,
    ) {
        let search = Search::new(
            Arc::new(RwLock::new(schema)),
            false,
            1,
            15_000_000,
            false,
            None,
            SearchLimits::default(),
        )
        .expect("Failed to create search tool");

        let result = search
            .execute(Input {
                terms: terms.iter().map(ToString::to_string).collect(),
            })
            .await
            .expect("Search execution failed");

        assert_eq!(
            result,
            CallToolResult::success(vec![ContentBlock::text(message)])
        );
    }

    #[rstest]
    #[tokio::test]
    async fn search_with_empty_terms_returns_error(schema: Valid<Schema>) {
        let search = Search::new(
            Arc::new(RwLock::new(schema)),
            false,
            1,
            15_000_000,
            false,
            None,
            SearchLimits::default(),
        )
        .expect("Failed to create search tool");

        let result = search
            .execute(Input { terms: vec![] })
            .await
            .expect("Search execution failed");

        assert_eq!(
            result,
            CallToolResult::error(vec![ContentBlock::text("Provide at least one search term")])
        );
    }

    #[rstest]
    #[tokio::test]
    async fn search_with_too_many_terms_returns_error(schema: Valid<Schema>) {
        let search = search_with_limits(schema, SearchLimits::default());

        let result = search
            .execute(Input {
                terms: vec!["user".to_string(); MAX_TERMS + 1],
            })
            .await
            .expect("Search execution failed");

        assert_eq!(
            result,
            CallToolResult::error(vec![ContentBlock::text("Provide at most 50 search terms")])
        );
    }

    #[rstest]
    #[tokio::test]
    async fn search_tool_description_is_not_minified(schema: Valid<Schema>) {
        let schema = Arc::new(RwLock::new(schema));
        let search = Search::new(
            schema.clone(),
            false,
            1,
            15_000_000,
            false,
            None,
            SearchLimits::default(),
        )
        .expect("Failed to create search tool");

        let description = search.tool.description.unwrap();

        assert!(
            description
                .contains("Search a GraphQL schema for types matching the provided search terms")
        );
        assert!(description.contains("Instructions: If the introspect tool is also available"));
        assert!(description.contains("Avoid reusing previously searched terms"));
        // Should not contain minification legend
        assert!(!description.contains("T=type,I=input"));
    }

    #[rstest]
    #[tokio::test]
    async fn tool_description_minified(schema: Valid<Schema>) {
        let schema = Arc::new(RwLock::new(schema));
        let search = Search::new(
            schema.clone(),
            false,
            1,
            15_000_000,
            true,
            None,
            SearchLimits::default(),
        )
        .expect("Failed to create search tool");

        let description = search.tool.description.unwrap();

        // Should contain minification legend
        assert!(description.contains("T=type,I=input,E=enum,U=union,F=interface"));
        assert!(description.contains("s=String,i=Int,f=Float,b=Boolean,d=ID"));
    }
}
