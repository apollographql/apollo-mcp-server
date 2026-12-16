use std::num::NonZeroUsize;

use apollo_mcp_server::server::SearchLimits;
use schemars::JsonSchema;
use serde::Deserialize;

/// Introspection configuration
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Introspection {
    /// Execution configuration for introspection
    pub execute: ExecuteConfig,

    /// Introspect configuration for allowing clients to run introspection
    pub introspect: IntrospectConfig,

    /// Search tool configuration
    pub search: SearchConfig,

    /// Validate configuration for checking operations before execution
    pub validate: ValidateConfig,
}

/// Execution-specific introspection configuration
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ExecuteConfig {
    /// Enable introspection for execution
    pub enabled: bool,
    /// Expose `execute_query` and `execute_mutation` in place of `execute`, so clients can tell
    /// reads from writes. `execute_mutation` is listed only when `mutation_mode` is `all`.
    pub split: bool,
    /// Optional custom hint appended to the execute tool descriptions
    pub hint: Option<String>,
}

/// Introspect-specific introspection configuration
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct IntrospectConfig {
    /// Enable introspection requests
    pub enabled: bool,

    /// Minify introspection results
    pub minify: bool,
    /// Optional custom hint appended to the introspect tool description
    pub hint: Option<String>,
}

/// Search tool configuration
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SearchConfig {
    /// Enable search tool
    pub enabled: bool,

    /// The amount of memory used for indexing (in bytes)
    pub index_memory_bytes: usize,

    /// The depth of subtype information to include from matching types
    /// (1 is just the matching type, 2 is the matching type plus the types it references, etc.
    /// Defaults to 1.)
    pub leaf_depth: usize,

    /// The maximum number of paths to matching types in the search results. Each matching type
    /// gets one path before any type gets a second one. Defaults to 5.
    pub max_results: NonZeroUsize,

    /// The maximum number of paths to each matching type in the search results. Defaults to 3.
    pub max_paths_per_type: NonZeroUsize,

    /// Minify search results
    pub minify: bool,
    /// Optional custom hint appended to the search tool description
    pub hint: Option<String>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        let limits = SearchLimits::default();
        Self {
            enabled: false,
            index_memory_bytes: 50_000_000,
            leaf_depth: 1,
            max_results: limits.max_results,
            max_paths_per_type: limits.max_paths_per_type,
            minify: false,
            hint: None,
        }
    }
}

/// Validation tool configuration
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ValidateConfig {
    /// Enable validation tool
    pub enabled: bool,
    /// Optional custom hint appended to the validate tool description
    pub hint: Option<String>,
}

impl Introspection {
    /// Check if any introspection tools are enabled
    pub fn any_enabled(&self) -> bool {
        self.execute.enabled | self.introspect.enabled | self.search.enabled | self.validate.enabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[test]
    fn search_limits_parse_from_yaml() {
        let search: SearchConfig = yaml_serde::from_str(
            r#"
            max_results: 10
            max_paths_per_type: 1
            "#,
        )
        .unwrap();

        assert_eq!(search.max_results.get(), 10);
        assert_eq!(search.max_paths_per_type.get(), 1);
    }

    #[test]
    fn search_limits_default_to_the_tool_defaults() {
        let search: SearchConfig = yaml_serde::from_str("enabled: true").unwrap();
        let defaults = SearchLimits::default();

        assert_eq!(search.max_results, defaults.max_results);
        assert_eq!(search.max_paths_per_type, defaults.max_paths_per_type);
    }

    #[rstest]
    #[case::max_results("max_results: 0")]
    #[case::max_paths_per_type("max_paths_per_type: 0")]
    fn search_limits_reject_zero(#[case] yaml: &str) {
        assert!(yaml_serde::from_str::<SearchConfig>(yaml).is_err());
    }
}
