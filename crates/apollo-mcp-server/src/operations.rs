//! Operations
//!
//! This module includes transformation utilities that convert GraphQL operations
//! into MCP tools.

mod annotation_overrides;
mod executable_descriptions;
mod execution;
mod mutation_mode;
mod operation;
mod operation_source;
mod param_headers;
pub(crate) mod private_fields;
mod raw_operation;
mod schema_walker;

pub use annotation_overrides::AnnotationOverrides;
pub(crate) use execution::{execute_operation, find_and_execute_operation};
pub use mutation_mode::MutationMode;
#[cfg(test)]
pub(crate) use operation::operation_defs;
pub(crate) use operation::{Operation, client_operation_defs, operation_name};
pub use operation_source::OperationSource;
#[cfg(test)]
pub(crate) use param_headers::app_tool_collisions;
pub use param_headers::{ParamHeaders, UnmirrorableReason, UnmirrorableVariable};
pub(crate) use param_headers::{warn_app_tool_collisions, warn_unmatched_operations};
pub use private_fields::PrivateFieldsError;
pub(crate) use raw_operation::RawOperation;
