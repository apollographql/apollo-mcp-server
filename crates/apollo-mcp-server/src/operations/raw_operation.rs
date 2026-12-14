use std::collections::HashMap;

use apollo_compiler::{ast, validation::Valid};
use apollo_mcp_registry::platform_api::operation_collections::{
    collection_poller::OperationData, error::CollectionError,
};
use serde_json::Value;
use tracing::warn;

use crate::{custom_scalar_map::CustomScalarMap, errors::OperationError};

use super::{AnnotationOverrides, MutationMode, ParamHeaders, operation::Operation};

#[derive(Debug, Clone, serde::Serialize)]
pub struct RawOperation {
    pub(crate) source_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) variables: Option<HashMap<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) source_path: Option<String>,
}

impl RawOperation {
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn into_operation(
        self,
        schema: &Valid<apollo_compiler::Schema>,
        custom_scalars: Option<&CustomScalarMap>,
        mutation_mode: MutationMode,
        disable_type_description: bool,
        disable_schema_description: bool,
        enable_output_schema: bool,
        annotation_overrides: &HashMap<String, AnnotationOverrides>,
        description_overrides: &HashMap<String, String>,
        param_headers: &HashMap<String, ParamHeaders>,
    ) -> Result<Option<Operation>, OperationError> {
        Operation::from_raw(
            self,
            schema,
            custom_scalars,
            mutation_mode,
            disable_type_description,
            disable_schema_description,
            enable_output_schema,
            annotation_overrides,
            description_overrides,
            param_headers,
        )
    }
}

impl From<(String, Option<String>)> for RawOperation {
    fn from((source_text, source_path): (String, Option<String>)) -> Self {
        Self {
            source_text,
            variables: None,
            source_path,
        }
    }
}

impl TryFrom<&OperationData> for RawOperation {
    type Error = CollectionError;

    fn try_from(operation_data: &OperationData) -> Result<Self, Self::Error> {
        let variables = if let Some(variables) = operation_data.variables.as_ref() {
            if variables.trim().is_empty() {
                Some(HashMap::new())
            } else {
                Some(
                    serde_json::from_str::<HashMap<String, Value>>(variables)
                        .map_err(|_| CollectionError::InvalidVariables(variables.clone()))?,
                )
            }
        } else {
            None
        };

        warn_about_saved_headers(operation_data);

        Ok(Self {
            source_text: operation_data.source_text.clone(),
            variables,
            source_path: None,
        })
    }
}

/// Headers saved with an operation in a GraphOS collection are never sent. Warns with the
/// header names only, so saved values stay out of the logs.
fn warn_about_saved_headers(operation_data: &OperationData) {
    let Some(headers) = operation_data.headers.as_ref().filter(|h| !h.is_empty()) else {
        return;
    };
    let names = headers
        .iter()
        .map(|(name, _)| format!("{name:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let operation = operation_name(&operation_data.source_text)
        .unwrap_or_else(|| format!("in collection entry {}", operation_data.id));
    warn!("Ignoring headers saved with operation {operation}: {names}");
}

fn operation_name(source_text: &str) -> Option<String> {
    let document = ast::Document::parse(source_text, "operation.graphql").ok()?;
    document
        .definitions
        .iter()
        .find_map(|definition| match definition {
            ast::Definition::OperationDefinition(operation) => {
                operation.name.as_ref().map(|name| name.to_string())
            }
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operation_data(source_text: &str, variables: Option<&str>) -> OperationData {
        OperationData {
            id: String::new(),
            last_updated_at: String::new(),
            source_text: source_text.to_string(),
            variables: variables.map(|v| v.to_string()),
            headers: None,
        }
    }

    #[test]
    fn try_from_fails_with_malformed_variables_json() {
        let data = operation_data(
            "query GetUser($id: ID!) { user(id: $id) { name } }",
            Some(r#"{id: "123"}"#), // unquoted key
        );
        let result = RawOperation::try_from(&data);
        assert!(
            matches!(result, Err(CollectionError::InvalidVariables(_))),
            "expected InvalidVariables error for malformed JSON, got {result:?}"
        );
    }

    #[test]
    fn one_bad_operation_does_not_poison_batch() {
        let operations = [
            operation_data(
                "query GetUser($id: ID!) { user(id: $id) { name } }",
                Some(r#"{"id": "123"}"#),
            ),
            operation_data("query ListUsers { users { name } }", None),
            operation_data(
                "query SearchUsers($term: String!) { search(term: $term) { name } }",
                Some(r#"not valid json"#),
            ),
        ];

        let recovered: Vec<RawOperation> = operations
            .iter()
            .filter_map(|op| RawOperation::try_from(op).ok())
            .collect();

        assert_eq!(recovered.len(), 2);
    }
}
