//! Tree shaking for GraphQL schemas

use apollo_compiler::ast::{
    Argument, Definition, DirectiveDefinition, Document, EnumTypeDefinition, Field,
    FragmentDefinition, InputObjectTypeDefinition, InterfaceTypeDefinition, ObjectTypeDefinition,
    OperationDefinition, OperationType, ScalarTypeDefinition, SchemaDefinition, Selection,
    UnionTypeDefinition,
};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::schema::InputValueDefinition;
use apollo_compiler::validation::WithErrors;
use apollo_compiler::{Name, Node, Schema};
use std::collections::{HashMap, HashSet};
use tracing::debug;

struct RootOperationNames {
    query: String,
    mutation: String,
    subscription: String,
}

impl RootOperationNames {
    fn operation_name(
        operation_type: OperationType,
        default_name: &str,
        schema: &Schema,
    ) -> String {
        schema
            .root_operation(operation_type)
            .map(|r| r.to_string())
            .unwrap_or(default_name.to_string())
    }

    fn new(schema: &Schema) -> Self {
        Self {
            query: Self::operation_name(OperationType::Query, "query", schema),
            mutation: Self::operation_name(OperationType::Mutation, "mutation", schema),
            subscription: Self::operation_name(OperationType::Subscription, "subscription", schema),
        }
    }

    fn name_for_operation_type(&self, operation_type: OperationType) -> &str {
        match operation_type {
            OperationType::Query => &self.query,
            OperationType::Mutation => &self.mutation,
            OperationType::Subscription => &self.subscription,
        }
    }
}

/// Limits the depth of the schema tree that is retained.
#[derive(Debug, Clone, Copy)]
pub enum DepthLimit {
    Unlimited,
    Limited(usize),
}

impl DepthLimit {
    /// Returns true if the depth limit has been reached.
    pub fn reached(&self) -> bool {
        match self {
            DepthLimit::Unlimited => false,
            DepthLimit::Limited(depth) => *depth == 0,
        }
    }

    /// Decrements the depth limit. This should be called when descending a level in the schema type tree.
    pub fn decrement(self) -> Self {
        match self {
            DepthLimit::Unlimited => self,
            DepthLimit::Limited(depth) => DepthLimit::Limited(depth - 1),
        }
    }
}

/// Deepest nesting of fields and fragments followed in an operation.
const MAX_SELECTION_DEPTH: usize = 200;

/// Most fragments followed in an operation. A fragment counts again each time it is
/// reached.
const MAX_FRAGMENTS_FOLLOWED: usize = 10_000;

/// An operation's selections are over a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SelectionLimitError {
    #[error(
        "fields and fragments nest more than {} levels deep",
        MAX_SELECTION_DEPTH
    )]
    TooDeep,

    #[error("fragments are followed more than {} times", MAX_FRAGMENTS_FOLLOWED)]
    TooLarge,

    #[error("fragments form a cycle")]
    FragmentCycle,
}

/// Tracks how far an operation's selections have been followed.
#[derive(Default)]
pub(crate) struct SelectionLimits {
    depth: usize,
    fragments_followed: usize,
    /// Set when the operation goes over a limit. Nothing more is followed after that.
    error: Option<SelectionLimitError>,
}

impl SelectionLimits {
    /// Descend one level. Returns false, and records why, once the operation is over a
    /// limit.
    pub(crate) fn enter(&mut self) -> bool {
        if self.error.is_some() {
            return false;
        }
        if self.depth >= MAX_SELECTION_DEPTH {
            self.error = Some(SelectionLimitError::TooDeep);
            return false;
        }
        self.depth += 1;
        true
    }

    /// Count a fragment that is about to be followed. Returns false, and records why,
    /// once the operation is over a limit.
    pub(crate) fn follow_fragment(&mut self) -> bool {
        if self.error.is_none() {
            self.fragments_followed += 1;
            if self.fragments_followed > MAX_FRAGMENTS_FOLLOWED {
                self.error = Some(SelectionLimitError::TooLarge);
            }
        }
        self.error.is_none()
    }

    pub(crate) fn leave(&mut self) {
        self.depth -= 1;
    }

    pub(crate) fn result(&self) -> Result<(), SelectionLimitError> {
        self.error.map_or(Ok(()), Err)
    }
}

/// Tree shaker for GraphQL schemas
pub struct SchemaTreeShaker<'schema> {
    schema: &'schema Schema,
    named_type_nodes: HashMap<String, TreeTypeNode>,
    directive_nodes: HashMap<String, TreeDirectiveNode<'schema>>,
    operation_types: Vec<OperationType>,
    operation_type_names: RootOperationNames,
    named_fragments: HashMap<String, Node<FragmentDefinition>>,
    arguments_descriptions: HashMap<String, Vec<String>>,
    /// Fragments being followed on the current path.
    open_fragments: HashSet<String>,
    limits: SelectionLimits,
}

struct TreeTypeNode {
    retain: bool,
    filtered_field: Option<Vec<String>>,
    /// The greatest limited depth the type was retained at with all of its fields.
    retained_depth: usize,
}

struct TreeDirectiveNode<'schema> {
    node: &'schema DirectiveDefinition,
    retain: bool,
}

impl<'schema> SchemaTreeShaker<'schema> {
    pub(crate) fn argument_descriptions(&self) -> &HashMap<String, Vec<String>> {
        &self.arguments_descriptions
    }

    pub fn new(schema: &'schema Schema) -> Self {
        let mut named_type_nodes: HashMap<String, TreeTypeNode> = HashMap::default();
        let mut directive_nodes: HashMap<String, TreeDirectiveNode> = HashMap::default();

        schema.types.iter().for_each(|(_name, extended_type)| {
            let key = extended_type.name().as_str();
            if named_type_nodes.contains_key(key) {
                tracing::error!("type {} already exists", key);
            }
            named_type_nodes.insert(
                key.to_string(),
                TreeTypeNode {
                    filtered_field: None,
                    retain: false,
                    retained_depth: 0,
                },
            );
        });

        schema
            .directive_definitions
            .iter()
            .for_each(|(name, directive_def)| {
                let key = name.as_str();
                if directive_nodes.contains_key(key) {
                    tracing::error!("directive {} already exists", key);
                }
                directive_nodes.insert(
                    key.to_string(),
                    TreeDirectiveNode {
                        node: directive_def,
                        retain: false,
                    },
                );
            });

        Self {
            schema,
            named_type_nodes,
            directive_nodes,
            operation_types: Vec::default(),
            named_fragments: HashMap::default(),
            operation_type_names: RootOperationNames::new(schema),
            arguments_descriptions: HashMap::default(),
            open_fragments: HashSet::default(),
            limits: SelectionLimits::default(),
        }
    }

    pub fn retain_operation_type(
        &mut self,
        operation_type: OperationType,
        selection_set: Option<&Vec<Selection>>,
        depth_limit: DepthLimit,
    ) {
        self.operation_types.push(operation_type);
        let operation_type_name = self
            .operation_type_names
            .name_for_operation_type(operation_type);

        if let Some(operation_type_extended_type) = self.schema.types.get(operation_type_name) {
            retain_type(
                self,
                operation_type_extended_type,
                selection_set,
                depth_limit,
            );
        } else {
            tracing::error!("root operation type {} not found in schema", operation_type);
        }
    }

    /// Retain a specific type, and recursively every type it references, up to a given depth.
    pub fn retain_type(
        &mut self,
        retain: &ExtendedType,
        selection_set: Option<&Vec<Selection>>,
        depth_limit: DepthLimit,
    ) {
        retain_type(self, retain, selection_set, depth_limit);
    }

    pub fn retain_operation(
        &mut self,
        operation: &OperationDefinition,
        document: &Document,
        depth_limit: DepthLimit,
    ) -> Result<(), SelectionLimitError> {
        self.named_fragments = document
            .definitions
            .iter()
            .filter_map(|def| match def {
                Definition::FragmentDefinition(fragment_def) => {
                    Some((fragment_def.name.to_string(), fragment_def.clone()))
                }
                _ => None,
            })
            .collect();
        self.retain_operation_type(
            operation.operation_type,
            Some(&operation.selection_set),
            depth_limit,
        );
        self.limits.result()
    }

    /// Return the set of types retained after tree shaking.
    pub fn shaken(&mut self) -> Result<Schema, Box<WithErrors<Schema>>> {
        let root_operations = self
            .operation_types
            .iter()
            .filter_map(|operation_type| {
                self.schema
                    .root_operation(*operation_type)
                    .cloned()
                    .map(|operation_name| Node::new((*operation_type, operation_name)))
            })
            .collect();

        let schema_definition =
            Definition::SchemaDefinition(apollo_compiler::Node::new(SchemaDefinition {
                root_operations,
                description: self.schema.schema_definition.description.clone(),
                directives: self.schema.schema_definition.directives.clone(),
            }));

        let directive_definitions = self
            .schema
            .directive_definitions
            .iter()
            .filter_map(|(directive_name, directive_def)| {
                self.directive_nodes
                    .get(directive_name.as_str())
                    .and_then(|n| {
                        (!directive_def.is_built_in() && n.retain)
                            .then_some(Definition::DirectiveDefinition(directive_def.clone()))
                    })
            })
            .collect();

        let type_definitions: Vec<_> = self
            .schema
            .types
            .iter()
            .filter_map(|(_type_name, extended_type)| {
                if extended_type.is_built_in() {
                    None
                } else {
                    match extended_type {
                        ExtendedType::Object(object_def) => self
                            .named_type_nodes
                            .get(object_def.name.as_str())
                            .and_then(|tree_node| {
                                if tree_node.retain {
                                    Some(Definition::ObjectTypeDefinition(Node::new(
                                        ObjectTypeDefinition {
                                            description: object_def.description.clone(),
                                            directives: object_def.directives.clone(),
                                            name: object_def.name.clone(),
                                            implements_interfaces: object_def
                                                .implements_interfaces
                                                .iter()
                                                .map(|implemented_interface| {
                                                    Name::clone(implemented_interface)
                                                })
                                                .collect(),
                                            fields: object_def
                                                .fields
                                                .clone()
                                                .into_iter()
                                                .filter_map(|(field_name, field)| {
                                                    if let Some(filtered_fields) =
                                                        &tree_node.filtered_field
                                                    {
                                                        filtered_fields
                                                            .contains(&field_name.to_string())
                                                            .then_some(field)
                                                    } else {
                                                        Some(field)
                                                    }
                                                })
                                                .collect(),
                                        },
                                    )))
                                } else if self.schema.root_operation(OperationType::Query).is_some()
                                {
                                    None
                                } else {
                                    tracing::error!("object type {} not found", object_def.name);
                                    None
                                }
                            }),
                        ExtendedType::InputObject(input_def) => self
                            .named_type_nodes
                            .get(input_def.name.as_str())
                            .and_then(|tree_node| {
                                if tree_node.retain {
                                    Some(Definition::InputObjectTypeDefinition(Node::new(
                                        InputObjectTypeDefinition {
                                            description: input_def.description.clone(),
                                            directives: input_def.directives.clone(),
                                            name: input_def.name.clone(),
                                            fields: input_def
                                                .fields
                                                .clone()
                                                .into_iter()
                                                .filter_map(|(field_name, field)| {
                                                    if let Some(filtered_fields) =
                                                        &tree_node.filtered_field
                                                    {
                                                        filtered_fields
                                                            .contains(&field_name.to_string())
                                                            .then_some(field)
                                                    } else {
                                                        Some(field)
                                                    }
                                                })
                                                .collect(),
                                        },
                                    )))
                                } else {
                                    None
                                }
                            }),
                        ExtendedType::Interface(interface_def) => self
                            .named_type_nodes
                            .get(interface_def.name.as_str())
                            .and_then(|tree_node| {
                                if tree_node.retain {
                                    Some(Definition::InterfaceTypeDefinition(Node::new(
                                        InterfaceTypeDefinition {
                                            description: interface_def.description.clone(),
                                            directives: interface_def.directives.clone(),
                                            name: interface_def.name.clone(),
                                            implements_interfaces: interface_def
                                                .implements_interfaces
                                                .iter()
                                                .map(|implemented_interface| {
                                                    Name::clone(implemented_interface)
                                                })
                                                .collect(),
                                            fields: interface_def
                                                .fields
                                                .clone()
                                                .into_iter()
                                                .filter_map(|(field_name, field)| {
                                                    if let Some(filtered_fields) =
                                                        &tree_node.filtered_field
                                                    {
                                                        filtered_fields
                                                            .contains(&field_name.to_string())
                                                            .then_some(field)
                                                    } else {
                                                        Some(field)
                                                    }
                                                })
                                                .collect(),
                                        },
                                    )))
                                } else {
                                    None
                                }
                            }),
                        ExtendedType::Union(union_def) => self
                            .named_type_nodes
                            .get(union_def.name.as_str())
                            .is_some_and(|n| n.retain)
                            .then(|| {
                                Definition::UnionTypeDefinition(Node::new(UnionTypeDefinition {
                                    description: union_def.description.clone(),
                                    directives: union_def.directives.clone(),
                                    name: union_def.name.clone(),
                                    members: union_def
                                        .members
                                        .iter()
                                        .filter_map(|member| {
                                            if let Some(member_tree_node) =
                                                self.named_type_nodes.get(member.as_str())
                                            {
                                                member_tree_node.retain.then(|| Name::clone(member))
                                            } else {
                                                tracing::error!(
                                                    "union member {} not found",
                                                    member
                                                );
                                                None
                                            }
                                        })
                                        .collect(),
                                }))
                            }),
                        ExtendedType::Enum(enum_def) => self
                            .named_type_nodes
                            .get(enum_def.name.as_str())
                            .and_then(|tree_node| {
                                if tree_node.retain {
                                    Some(Definition::EnumTypeDefinition(Node::new(
                                        EnumTypeDefinition {
                                            description: enum_def.description.clone(),
                                            directives: enum_def.directives.clone(),
                                            name: enum_def.name.clone(),
                                            values: enum_def.values.values().cloned().collect(),
                                        },
                                    )))
                                } else {
                                    None
                                }
                            }),
                        ExtendedType::Scalar(scalar_def) => self
                            .named_type_nodes
                            .get(scalar_def.name.as_str())
                            .and_then(|tree_node| {
                                if tree_node.retain {
                                    Some(Definition::ScalarTypeDefinition(Node::new(
                                        ScalarTypeDefinition {
                                            description: scalar_def.description.clone(),
                                            directives: scalar_def.directives.clone(),
                                            name: scalar_def.name.clone(),
                                        },
                                    )))
                                } else {
                                    None
                                }
                            }),
                    }
                }
            })
            .collect();

        debug!("Tree shaking resulted in {} types", type_definitions.len());

        let mut document = Document::new();
        document.definitions = [
            // // TODO: don't push if theres no data
            vec![schema_definition],
            directive_definitions,
            type_definitions,
        ]
        .concat();

        document.to_schema().map_err(Box::new)
    }
}

fn selection_set_to_fields(selection_set: &Selection) -> Vec<Node<Field>> {
    match selection_set {
        Selection::Field(field) => {
            if field.name == "__typename" {
                vec![]
            } else {
                vec![field.clone()]
            }
        }
        // Don't expand fragment spreads here - they need to be handled with their target type
        Selection::FragmentSpread(_fragment) => vec![],
        // Don't expand inline fragments here - they need to be handled with their target type
        Selection::InlineFragment(_fragment) => vec![],
    }
}

fn retain_argument_descriptions(
    tree_shaker: &mut SchemaTreeShaker,
    arg: &Node<InputValueDefinition>,
    operation_arguments: &HashMap<&str, &Name>,
) {
    let operation_argument_name = operation_arguments.get(arg.name.as_str());

    if let Some(op_arg_name) = operation_argument_name
        && let Some(description) = arg.description.as_deref()
        && !description.trim().is_empty()
    {
        let descriptions = tree_shaker
            .arguments_descriptions
            .entry(op_arg_name.to_string())
            .or_default();
        descriptions.push(description.trim().to_string())
    }
}

fn build_argument_name_to_value_map(arguments: &[Node<Argument>]) -> HashMap<&str, &Name> {
    arguments
        .iter()
        .filter_map(|a| a.value.as_variable().map(|v| (a.name.as_str(), v)))
        .collect::<HashMap<_, _>>()
}

fn retain_fragments(
    tree_shaker: &mut SchemaTreeShaker,
    selection_set: &[Selection],
    depth_limit: DepthLimit,
) {
    for selection in selection_set {
        match selection {
            Selection::FragmentSpread(fragment_spread) => {
                let fragment_name = fragment_spread.fragment_name.as_str();
                if !tree_shaker.limits.follow_fragment() {
                    return;
                }
                if !tree_shaker.open_fragments.insert(fragment_name.to_string()) {
                    tree_shaker.limits.error = Some(SelectionLimitError::FragmentCycle);
                    return;
                }

                // Clone the data we need before taking mutable borrow
                let fragment_info = tree_shaker
                    .named_fragments
                    .get(fragment_spread.fragment_name.as_str())
                    .map(|fragment_def| {
                        (
                            fragment_def.type_condition.as_str(),
                            fragment_def.selection_set.clone(),
                        )
                    });

                if let Some((type_condition, fragment_selection_set)) = fragment_info
                    && let Some(target_type) = tree_shaker.schema.types.get(type_condition)
                {
                    retain_type(
                        tree_shaker,
                        target_type,
                        Some(&fragment_selection_set),
                        depth_limit,
                    );
                }
                tree_shaker.open_fragments.remove(fragment_name);
            }
            Selection::InlineFragment(inline_fragment) => {
                if let Some(type_condition) = &inline_fragment.type_condition
                    && let Some(target_type) = tree_shaker.schema.types.get(type_condition.as_str())
                    && tree_shaker.limits.follow_fragment()
                {
                    retain_type(
                        tree_shaker,
                        target_type,
                        Some(&inline_fragment.selection_set),
                        depth_limit,
                    );
                }
            }
            // Fragments under a field are followed when the field itself is walked.
            Selection::Field(_) => {}
        }
    }
}

fn retain_type(
    tree_shaker: &mut SchemaTreeShaker,
    extended_type: &ExtendedType,
    selection_set: Option<&Vec<Selection>>,
    depth_limit: DepthLimit,
) {
    // Only an operation's selection sets count toward the depth; schema types are visited once.
    if selection_set.is_none_or(|selection_set| selection_set.is_empty()) {
        retain_type_unchecked(tree_shaker, extended_type, selection_set, depth_limit);
    } else if tree_shaker.limits.enter() {
        retain_type_unchecked(tree_shaker, extended_type, selection_set, depth_limit);
        tree_shaker.limits.leave();
    }
}

fn retain_type_unchecked(
    tree_shaker: &mut SchemaTreeShaker,
    extended_type: &ExtendedType,
    selection_set: Option<&Vec<Selection>>,
    depth_limit: DepthLimit,
) {
    // Check if we've exceeded the depth limit
    if depth_limit.reached() {
        return;
    }

    let type_name = extended_type.name().as_str();

    // Handle fragments first with their correct type context
    if let Some(selection_set) = selection_set {
        retain_fragments(tree_shaker, selection_set, depth_limit);
    }

    let selected_fields = if let Some(selection_set) = selection_set {
        let selected_fields = selection_set
            .iter()
            .flat_map(selection_set_to_fields)
            .collect::<Vec<_>>();

        Some(selected_fields)
    } else {
        None
    };

    if let Some(tree_node) = tree_shaker.named_type_nodes.get_mut(type_name) {
        // If we have already visited this node, early return to avoid infinite recursion.
        // depth_limit and selection_set both have inherent exit cases and may add more types with multiple passes, so never early return for them.
        if tree_node.retain
            && selection_set.is_none()
            && matches!(depth_limit, DepthLimit::Unlimited)
        {
            return;
        }

        // A visit for all fields at a lesser or equal depth retains nothing new.
        if selection_set.is_none()
            && let DepthLimit::Limited(depth) = depth_limit
        {
            if tree_node.retained_depth >= depth {
                return;
            }
            tree_node.retained_depth = depth;
        }

        tree_node.retain = true;
        if let Some(selected_fields) = selected_fields.as_ref() {
            let additional_fields = selected_fields
                .iter()
                .map(|f| f.name.to_string())
                .collect::<Vec<_>>();

            tree_node
                .filtered_field
                .get_or_insert_default()
                .extend(additional_fields);
        }
    }

    extended_type
        .directives()
        .iter()
        .for_each(|t| retain_directive(tree_shaker, t.name.as_str(), depth_limit));

    match extended_type {
        ExtendedType::Object(def) => {
            selected_fields
                .as_ref()
                .map(|fields| {
                    fields
                        .iter()
                        .map(|field| {
                            (
                                field.name.as_str(),
                                def.fields.get(field.name.as_str()),
                                Some(&field.directives),
                                Some(&field.selection_set),
                                build_argument_name_to_value_map(&field.arguments),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or(
                    def.fields
                        .iter()
                        .map(|(name, field_definition)| {
                            (
                                name.as_str(),
                                Some(field_definition),
                                None,
                                None,
                                HashMap::default(),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
                .into_iter()
                .for_each(
                    |(
                        field_name,
                        field_definition,
                        field_selection_directives,
                        field_selection_set,
                        field_arguments,
                    )| {
                        if let Some(field_type) = field_definition {
                            let field_type_name = field_type.ty.inner_named_type();
                            if let Some(field_type_def) =
                                tree_shaker.schema.types.get(field_type_name)
                            {
                                retain_type(
                                    tree_shaker,
                                    field_type_def,
                                    field_selection_set,
                                    depth_limit.decrement(),
                                );
                            } else {
                                tracing::error!("field type {} not found", field_type_name);
                            }

                            field_type.arguments.iter().for_each(|arg| {
                                retain_argument_descriptions(tree_shaker, arg, &field_arguments);

                                let arg_type_name = arg.ty.inner_named_type();
                                if let Some(arg_type) = tree_shaker.schema.types.get(arg_type_name)
                                {
                                    retain_type(
                                        tree_shaker,
                                        arg_type,
                                        None,
                                        depth_limit.decrement(),
                                    );
                                } else {
                                    tracing::error!(
                                        "field argument type {} not found",
                                        arg_type_name
                                    );
                                }
                            });
                        } else {
                            tracing::error!("field {} not found", field_name);
                        }

                        if let Some(field_definition_directives) =
                            field_definition.map(|f| f.directives.clone())
                        {
                            field_definition_directives.iter().for_each(|directive| {
                                retain_directive(tree_shaker, directive.name.as_str(), depth_limit);
                            })
                        }
                        if let Some(field_selection_directives) = field_selection_directives {
                            field_selection_directives.iter().for_each(|directive| {
                                if let Some(directive_definition) = tree_shaker
                                    .schema
                                    .directive_definitions
                                    .get(&directive.name)
                                {
                                    let directive_args_map =
                                        build_argument_name_to_value_map(&directive.arguments);
                                    directive_definition.arguments.iter().for_each(|arg| {
                                        retain_argument_descriptions(
                                            tree_shaker,
                                            arg,
                                            &directive_args_map,
                                        );
                                    });
                                }

                                retain_directive(tree_shaker, directive.name.as_str(), depth_limit);
                            })
                        }
                    },
                );
        }
        ExtendedType::Interface(def) => {
            selected_fields
                .as_ref()
                .map(|fields| {
                    fields
                        .iter()
                        .map(|field| {
                            (
                                field.name.as_str(),
                                def.fields.get(field.name.as_str()),
                                Some(&field.directives),
                                Some(&field.selection_set),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or(
                    def.fields
                        .iter()
                        .map(|(name, field_definition)| {
                            (name.as_str(), Some(field_definition), None, None)
                        })
                        .collect::<Vec<_>>(),
                )
                .into_iter()
                .for_each(
                    |(
                        field_name,
                        field_definition,
                        field_selection_directives,
                        field_selection_set,
                    )| {
                        if let Some(field_type) = field_definition {
                            let field_type_name = field_type.ty.inner_named_type();
                            if let Some(field_type_def) =
                                tree_shaker.schema.types.get(field_type_name)
                            {
                                retain_type(
                                    tree_shaker,
                                    field_type_def,
                                    field_selection_set,
                                    depth_limit.decrement(),
                                );
                            } else {
                                tracing::error!("field type {} not found", field_type_name);
                            }

                            field_type.arguments.iter().for_each(|arg| {
                                let arg_type_name = arg.ty.inner_named_type();
                                if let Some(arg_type) = tree_shaker.schema.types.get(arg_type_name)
                                {
                                    retain_type(
                                        tree_shaker,
                                        arg_type,
                                        None,
                                        depth_limit.decrement(),
                                    );
                                } else {
                                    tracing::error!(
                                        "field argument type {} not found",
                                        arg_type_name
                                    );
                                }
                            });
                        } else {
                            tracing::error!("field {} not found", field_name);
                        }

                        if let Some(field_definition_directives) =
                            field_definition.map(|f| f.directives.clone())
                        {
                            field_definition_directives.iter().for_each(|directive| {
                                retain_directive(tree_shaker, directive.name.as_str(), depth_limit);
                            })
                        }
                        if let Some(field_selection_directives) = field_selection_directives {
                            field_selection_directives.iter().for_each(|directive| {
                                retain_directive(tree_shaker, directive.name.as_str(), depth_limit);
                            })
                        }
                    },
                );
        }
        ExtendedType::Union(union_def) => union_def.members.iter().for_each(|member| {
            if let Some(member_type) = tree_shaker.schema.types.get(member.as_str()) {
                let member_selection_set = selection_set
                    .map(|selection_set| {
                        selection_set
                            .clone()
                            .into_iter()
                            .filter(|selection| match selection {
                                Selection::Field(_) => true,
                                // Fragments with a type were followed above.
                                Selection::FragmentSpread(_) => false,
                                Selection::InlineFragment(fragment) => {
                                    fragment.type_condition.is_none()
                                }
                            })
                            .collect::<Vec<Selection>>()
                    })
                    .and_then(|s| if s.is_empty() { None } else { Some(s) });

                // A member visited with a field that has its own selections counts toward
                // the same limit as a fragment.
                let has_nested_selections = member_selection_set.as_ref().is_some_and(|s| {
                    s.iter().any(|selection| {
                        matches!(selection, Selection::Field(field) if !field.selection_set.is_empty())
                    })
                });
                if selection_set.is_none()
                    || (member_selection_set.is_some()
                        && (!has_nested_selections || tree_shaker.limits.follow_fragment()))
                {
                    retain_type(
                        tree_shaker,
                        member_type,
                        member_selection_set.as_ref(),
                        depth_limit.decrement(),
                    );
                }
            } else {
                tracing::error!("union member {} not found", member);
            }
        }),
        ExtendedType::Enum(def) => def.values.iter().for_each(|(_name, value)| {
            value.directives.iter().for_each(|directive| {
                retain_directive(tree_shaker, directive.name.as_str(), depth_limit);
            })
        }),
        ExtendedType::Scalar(_) => {}
        ExtendedType::InputObject(input_def) => {
            input_def
                .fields
                .iter()
                .for_each(|(_name, field_definition)| {
                    let field_type_name = field_definition.ty.inner_named_type();
                    if let Some(field_type_def) = tree_shaker.schema.types.get(field_type_name) {
                        retain_type(tree_shaker, field_type_def, None, depth_limit.decrement());
                    } else {
                        tracing::error!("field type {} not found", field_type_name);
                    }
                    field_definition.directives.iter().for_each(|directive| {
                        retain_directive(tree_shaker, directive.name.as_str(), depth_limit)
                    });
                });
        }
    }
}

fn retain_directive(
    tree_shaker: &mut SchemaTreeShaker,
    directive_name: &str,
    depth_limit: DepthLimit,
) {
    if let Some(tree_directive_node) = tree_shaker.directive_nodes.get_mut(directive_name) {
        tree_directive_node.retain = true;
        tree_directive_node.node.arguments.iter().for_each(|arg| {
            let arg_type_name = arg.ty.inner_named_type();
            if let Some(arg_type) = tree_shaker.schema.types.get(arg_type_name) {
                retain_type(tree_shaker, arg_type, None, depth_limit.decrement())
            } else {
                tracing::error!("argument type {} not found", arg_type_name);
            }
        });
    }
}

#[cfg(test)]
mod test {
    use std::collections::BTreeSet;

    use apollo_compiler::collections::IndexMap;
    use apollo_compiler::schema::{ExtendedType, FieldDefinition};
    use apollo_compiler::{Name, Node, Schema, ast::OperationType, parser::Parser};
    use rstest::{fixture, rstest};

    use crate::{
        operations::operation_defs,
        schema_tree_shake::{DepthLimit, SchemaTreeShaker},
    };

    #[test]
    fn should_remove_type_mutation_mode_none() {
        let source_text = r#"
            type Query { id: String }
            type Mutation { id: String }
            type Subscription { id: String }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Unlimited);
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "type Query {\n  id: String\n}\n"
        );
    }

    #[test]
    fn should_remove_type_mutation_mode_all() {
        let source_text = r#"
            type Query { id: String }
            type Mutation { id: String }
            type Subscription { id: String }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Unlimited);
        shaker.retain_operation_type(OperationType::Mutation, None, DepthLimit::Unlimited);
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "type Query {\n  id: String\n}\n\ntype Mutation {\n  id: String\n}\n"
        );
    }

    #[test]
    fn should_remove_custom_names_mutation_mode_none() {
        let source_text = r#"
            schema {
              query: CustomQuery,
              mutation: CustomMutation,
              subscription: CustomSubscription
            }
            type CustomQuery { id: String }
            type CustomMutation { id: String }
            type CustomSubscription { id: String }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Unlimited);
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "schema {\n  query: CustomQuery\n}\n\ntype CustomQuery {\n  id: String\n}\n"
        );
    }

    #[test]
    fn should_remove_custom_names_mutation_mode_all() {
        let source_text = r#"
            schema {
              query: CustomQuery,
              mutation: CustomMutation,
              subscription: CustomSubscription
            }
            type CustomQuery { id: String }
            type CustomMutation { id: String }
            type CustomSubscription { id: String }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Unlimited);
        shaker.retain_operation_type(OperationType::Mutation, None, DepthLimit::Unlimited);
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "schema {\n  query: CustomQuery\n  mutation: CustomMutation\n}\n\ntype CustomQuery {\n  id: String\n}\n\ntype CustomMutation {\n  id: String\n}\n"
        );
    }

    #[test]
    fn should_remove_orphan_types() {
        let source_text = r#"
            type Query { id: UsedInQuery }
            type Mutation { id: UsedInMutation }
            type Subscription { id: UsedInSubscription }
            scalar UsedInQuery
            type UsedInMutation { id: String }
            enum UsedInSubscription { VALUE }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Unlimited);
        shaker.retain_operation_type(OperationType::Mutation, None, DepthLimit::Unlimited);
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "type Query {\n  id: UsedInQuery\n}\n\ntype Mutation {\n  id: UsedInMutation\n}\n\nscalar UsedInQuery\n\ntype UsedInMutation {\n  id: String\n}\n"
        );
    }

    #[test]
    fn should_work_with_selection_set() {
        let source_text = r#"
            type Query { id: UsedInQuery unused: UsedInQueryButUnusedField }
            type Mutation { id: UsedInMutation }
            type Subscription { id: UsedInSubscription }
            scalar UsedInQuery
            type UsedInQueryButUnusedField { id: String, unused: String }
            type UsedInMutation { id: String }
            enum UsedInSubscription { VALUE }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        let (operation_document, operation_def, _comments) = operation_defs(
            "query TestQuery { id }",
            false,
            Some("operation.graphql".to_string()),
        )
        .unwrap()
        .unwrap();
        shaker
            .retain_operation(&operation_def, &operation_document, DepthLimit::Unlimited)
            .unwrap();
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "type Query {\n  id: UsedInQuery\n}\n\nscalar UsedInQuery\n"
        );
    }

    #[fixture]
    fn nested_schema() -> apollo_compiler::Schema {
        Parser::new()
            .parse_ast(
                r#"
                    type Query  { level1: Level1 }
                    type Level1 { level2: Level2 }
                    type Level2 { level3: Level3 }
                    type Level3 { level4: Level4 }
                    type Level4 { id: String }
                "#,
                "schema.graphql",
            )
            .unwrap()
            .to_schema_validate()
            .unwrap()
            .into_inner()
    }

    #[rstest]
    fn should_respect_depth_limit(nested_schema: apollo_compiler::Schema) {
        let mut shaker = SchemaTreeShaker::new(&nested_schema);

        // Get the Query type to start from
        let query_type = nested_schema.types.get("Query").unwrap();

        // Test with depth limit of 1
        shaker.retain_type(query_type, None, DepthLimit::Limited(1));
        let shaken_schema = shaker.shaken().unwrap();

        // Should retain only Query, not Level1, Level2, Level3, or Level4
        assert!(shaken_schema.types.contains_key("Query"));
        assert!(!shaken_schema.types.contains_key("Level1"));
        assert!(!shaken_schema.types.contains_key("Level2"));
        assert!(!shaken_schema.types.contains_key("Level3"));
        assert!(!shaken_schema.types.contains_key("Level4"));

        // Test with depth limit of 2
        let mut shaker = SchemaTreeShaker::new(&nested_schema);
        shaker.retain_type(query_type, None, DepthLimit::Limited(2));
        let shaken_schema = shaker.shaken().unwrap();

        // Should retain Query and Level1, but not deeper levels
        assert!(shaken_schema.types.contains_key("Query"));
        assert!(shaken_schema.types.contains_key("Level1"));
        assert!(!shaken_schema.types.contains_key("Level2"));
        assert!(!shaken_schema.types.contains_key("Level3"));
        assert!(!shaken_schema.types.contains_key("Level4"));

        // Test with depth limit of 1 starting from Level2
        let mut shaker = SchemaTreeShaker::new(&nested_schema);
        let level2_type = nested_schema.types.get("Level2").unwrap();
        shaker.retain_type(level2_type, None, DepthLimit::Limited(1));
        let shaken_schema = shaker.shaken().unwrap();

        // Should retain only Level2
        assert!(!shaken_schema.types.contains_key("Level1"));
        assert!(shaken_schema.types.contains_key("Level2"));
        assert!(!shaken_schema.types.contains_key("Level3"));
        assert!(!shaken_schema.types.contains_key("Level4"));

        // Test with depth limit of 2 starting from Level2
        let mut shaker = SchemaTreeShaker::new(&nested_schema);
        shaker.retain_type(level2_type, None, DepthLimit::Limited(2));
        let shaken_schema = shaker.shaken().unwrap();

        // Should retain Level2 and Level3
        assert!(!shaken_schema.types.contains_key("Level1"));
        assert!(shaken_schema.types.contains_key("Level2"));
        assert!(shaken_schema.types.contains_key("Level3"));
        assert!(!shaken_schema.types.contains_key("Level4"));

        // Test with depth limit of 5 starting from Level2
        let mut shaker = SchemaTreeShaker::new(&nested_schema);
        shaker.retain_type(level2_type, None, DepthLimit::Limited(5));
        let shaken_schema = shaker.shaken().unwrap();

        // Should retain Level2 and deeper types
        assert!(!shaken_schema.types.contains_key("Level1"));
        assert!(shaken_schema.types.contains_key("Level2"));
        assert!(shaken_schema.types.contains_key("Level3"));
        assert!(shaken_schema.types.contains_key("Level4"));
    }

    #[rstest]
    fn should_retain_all_types_with_unlimited_depth(nested_schema: apollo_compiler::Schema) {
        let mut shaker = SchemaTreeShaker::new(&nested_schema);

        // Get the Query type to start from
        let query_type = nested_schema.types.get("Query").unwrap();

        // Test with unlimited depth
        shaker.retain_type(query_type, None, DepthLimit::Unlimited);
        let shaken_schema = shaker.shaken().unwrap();

        // Should retain all types
        assert!(shaken_schema.types.contains_key("Query"));
        assert!(shaken_schema.types.contains_key("Level1"));
        assert!(shaken_schema.types.contains_key("Level2"));
        assert!(shaken_schema.types.contains_key("Level3"));
        assert!(shaken_schema.types.contains_key("Level4"));
    }

    #[test]
    fn should_work_with_recursive_schemas() {
        let source_text = r#"
            type Query { id: TypeA }
            type TypeA { id: TypeB }
            type TypeB { id: TypeA }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Unlimited);
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "type Query {\n  id: TypeA\n}\n\ntype TypeA {\n  id: TypeB\n}\n\ntype TypeB {\n  id: TypeA\n}\n"
        );
    }

    #[test]
    fn should_work_with_recursive_and_depth() {
        let source_text = r#"
            type Query { field1: TypeA, field2: TypeB }
            type TypeA { id: TypeB }
            type TypeB { id: TypeC }
            type TypeC { id: TypeA }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Limited(3));
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "type Query {\n  field1: TypeA\n  field2: TypeB\n}\n\ntype TypeA {\n  id: TypeB\n}\n\ntype TypeB {\n  id: TypeC\n}\n\ntype TypeC {\n  id: TypeA\n}\n"
        );
    }

    #[test]
    fn should_retain_builtin_directives() {
        let source_text = r#"
            type Query {
                field1: String @deprecated(reason: "Use 'field2' instead")
                field2: String
            }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Limited(3));
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "type Query {\n  field1: String @deprecated(reason: \"Use 'field2' instead\")\n  field2: String\n}\n"
        );
    }

    #[test]
    fn should_retain_custom_directives() {
        let source_text = r#"
            type Query {
                field1: String @CustomDirective(arg: "Use 'field2' instead")
                field2: String
            }
            directive @CustomDirective(arg: CustomScalar) on FIELD_DEFINITION
            scalar CustomScalar
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Limited(3));
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "directive @CustomDirective(arg: CustomScalar) on FIELD_DEFINITION\n\ntype Query {\n  field1: String @CustomDirective(arg: \"Use 'field2' instead\")\n  field2: String\n}\n\nscalar CustomScalar\n"
        );
    }

    #[test]
    fn recursive_input() {
        let source_text = r#"
            input Filter {
                field: String
                filter: Filter
            }
            type Query {
                field(filter: Filter): String
            }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_operation_type(OperationType::Query, None, DepthLimit::Unlimited);
        assert_eq!(
            shaker.shaken().unwrap().to_string(),
            "input Filter {\n  field: String\n  filter: Filter\n}\n\ntype Query {\n  field(filter: Filter): String\n}\n"
        );
    }

    #[test]
    fn should_retain_field_argument_descriptions() {
        let source_text = r#"
            type Query {
                someQuery(""" an id """ id: ID!, """ other arg """ other: String): OutoutType
            }

            type OutoutType {
                value: String
            }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        let (operation_document, operation_def, _comments) = operation_defs(
            "query TestQuery($id1: ID, $other: String) { \
                someQuery(id: $id1, other: $other, otherArg: $other) { \
                    value
                }
            }",
            false,
            Some("operation.graphql".to_string()),
        )
        .unwrap()
        .unwrap();
        shaker
            .retain_operation(&operation_def, &operation_document, DepthLimit::Unlimited)
            .unwrap();

        let id_description = shaker.arguments_descriptions.get("id1");
        let other_description = shaker.arguments_descriptions.get("other");

        assert_eq!(shaker.arguments_descriptions.len(), 2);
        assert!(id_description.is_some());
        assert_eq!(*id_description.unwrap(), vec!["an id"]);
        assert!(other_description.is_some());
        assert_eq!(*other_description.unwrap(), vec!["other arg"]);
    }

    #[test]
    fn should_retain_field_argument_descriptions_when_multiple_are_found() {
        let source_text = r#"
            type Query {
                someQuery(""" an id """ id: ID!, """ other arg """ other: String, """ another arg """ otherArg: String): OutoutType
                someQuery2(""" another id """ id: ID!, """ arg 2 """ other: String): OutoutType
            }

            type OutoutType {
                value: String
            }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        let (operation_document, operation_def, _comments) = operation_defs(
            "query TestQuery($id: ID, $other2: String) { \
                someQuery(id: $id, other: $other2, otherArg: $other2) { \
                    value
                }
            }",
            false,
            Some("operation.graphql".to_string()),
        )
        .unwrap()
        .unwrap();
        shaker
            .retain_operation(&operation_def, &operation_document, DepthLimit::Unlimited)
            .unwrap();

        let id_description = shaker.arguments_descriptions.get("id");
        let other_description = shaker.arguments_descriptions.get("other2");

        assert_eq!(shaker.arguments_descriptions.len(), 2);
        assert!(id_description.is_some());
        assert_eq!(*id_description.unwrap(), vec!["an id"]);
        assert!(other_description.is_some());
        assert_eq!(
            *other_description.unwrap(),
            vec!["other arg", "another arg"]
        );
    }

    #[test]
    fn should_retain_builtin_directive_argument_descriptions() {
        let source_text = r#"
            type Query {
                someQuery(id: ID!, other: Boolean!): OutoutType
            }

            type OutoutType {
                id: ID!
                value: String
            }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        let (operation_document, operation_def, _comments) = operation_defs(
            "query TestQuery($id: ID, $other: Boolean!) { \
                someQuery(id: $id, other: $other) { \
                    id
                    value @skip(if: $other)
                }
            }",
            false,
            Some("operation.graphql".to_string()),
        )
        .unwrap()
        .unwrap();
        shaker
            .retain_operation(&operation_def, &operation_document, DepthLimit::Unlimited)
            .unwrap();

        let description = shaker.arguments_descriptions.get("other");

        assert!(description.is_some());
        assert_eq!(*description.unwrap(), vec!["Skipped when true."]);
    }

    #[test]
    fn should_retain_custom_directive_argument_descriptions() {
        let source_text = r#"
            type Query {
                someQuery(id: ID!, other: Boolean!): OutoutType
            }

            directive @x(""" the value """ value: String) on FIELD_DEFINITION

            type OutoutType {
                id: ID!
                value: String
            }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        let (operation_document, operation_def, _comments) = operation_defs(
            "query TestQuery($id: ID, $other: Boolean!) { \
                someQuery(id: $id, other: $other) { \
                    id
                    value @x(value: $other)
                }
            }",
            false,
            Some("operation.graphql".to_string()),
        )
        .unwrap()
        .unwrap();
        shaker
            .retain_operation(&operation_def, &operation_document, DepthLimit::Unlimited)
            .unwrap();

        let description = shaker.arguments_descriptions.get("other");

        assert!(description.is_some());
        assert_eq!(*description.unwrap(), vec!["the value"]);
    }

    #[test]
    fn should_retain_types_referenced_in_inline_fragments() {
        let source_text = r#"
            type Query {
                search: [SearchResult]
            }

            union SearchResult = User | Post

            type User {
                id: ID
                name: String
            }

            type Post {
                id: ID
                title: String
            }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        let (operation_document, operation_def, _comments) = operation_defs(
            "query Search { \
                search { \
                    ... on User { id name } \
                    ... on Post { id title } \
                }
            }",
            false,
            Some("operation.graphql".to_string()),
        )
        .unwrap()
        .unwrap();

        shaker
            .retain_operation(&operation_def, &operation_document, DepthLimit::Unlimited)
            .unwrap();

        let shaken_schema = shaker.shaken().unwrap();

        let user_type = shaken_schema.types.get("User");
        assert!(user_type.is_some());
        let post_type = shaken_schema.types.get("Post");
        assert!(post_type.is_some());
    }

    #[test]
    fn should_retain_types_referenced_in_fragment_spreads() {
        let source_text = r#"
            type Query {
                search: [SearchResult]
            }

            union SearchResult = User | Post

            type User {
                id: ID
                name: String
            }

            type Post {
                id: ID
                title: String
            }
        "#;
        let document = Parser::new()
            .parse_ast(source_text, "schema.graphql")
            .unwrap();
        let schema = document.to_schema_validate().unwrap();
        let mut shaker = SchemaTreeShaker::new(&schema);
        let (operation_document, operation_def, _comments) = operation_defs(
            "query Search { \
                search { \
                    ...UserFields \
                    ...PostFields \
                }
            } \
            fragment UserFields on User { \
                id \
                name \
            } \
            fragment PostFields on Post { \
                id \
                title \
            }",
            false,
            Some("operation.graphql".to_string()),
        )
        .unwrap()
        .unwrap();

        shaker
            .retain_operation(&operation_def, &operation_document, DepthLimit::Unlimited)
            .unwrap();

        let shaken_schema = shaker.shaken().unwrap();

        let user_type = shaken_schema.types.get("User");
        assert!(user_type.is_some());
        let post_type = shaken_schema.types.get("Post");
        assert!(post_type.is_some());
    }

    const TEST_SCHEMA: &str = include_str!("introspection/tools/testdata/schema.graphql");
    const PLATFORM_API_SCHEMA: &str =
        include_str!("../../apollo-mcp-registry/src/platform_api/platform-api.graphql");

    /// The types and directives reached from a type within a depth, found by following
    /// every edge again on every visit. A depth of `None` is no limit.
    #[derive(Default)]
    struct Reached {
        types: BTreeSet<String>,
        directives: BTreeSet<String>,
    }

    impl Reached {
        fn visit_type(&mut self, schema: &Schema, ty: &ExtendedType, depth: Option<usize>) {
            if depth == Some(0) {
                return;
            }
            let first_visit = self.types.insert(ty.name().to_string());
            if depth.is_none() && !first_visit {
                return;
            }
            let below = depth.map(|depth| depth - 1);

            for directive in ty.directives().iter() {
                self.visit_directive(schema, &directive.name, depth);
            }
            match ty {
                ExtendedType::Object(def) => self.visit_fields(schema, &def.fields, depth),
                ExtendedType::Interface(def) => self.visit_fields(schema, &def.fields, depth),
                ExtendedType::Union(def) => {
                    for member in &def.members {
                        self.visit_named(schema, member, below);
                    }
                }
                ExtendedType::Enum(def) => {
                    for directive in def.values.values().flat_map(|v| v.directives.iter()) {
                        self.visit_directive(schema, &directive.name, depth);
                    }
                }
                ExtendedType::Scalar(_) => {}
                ExtendedType::InputObject(def) => {
                    for field in def.fields.values() {
                        self.visit_named(schema, field.ty.inner_named_type(), below);
                        for directive in field.directives.iter() {
                            self.visit_directive(schema, &directive.name, depth);
                        }
                    }
                }
            }
        }

        fn visit_fields(
            &mut self,
            schema: &Schema,
            fields: &IndexMap<Name, Node<FieldDefinition>>,
            depth: Option<usize>,
        ) {
            let below = depth.map(|depth| depth - 1);
            for field in fields.values() {
                self.visit_named(schema, field.ty.inner_named_type(), below);
                for arg in &field.arguments {
                    self.visit_named(schema, arg.ty.inner_named_type(), below);
                }
                for directive in field.directives.iter() {
                    self.visit_directive(schema, &directive.name, depth);
                }
            }
        }

        fn visit_named(&mut self, schema: &Schema, name: &str, depth: Option<usize>) {
            if let Some(ty) = schema.types.get(name) {
                self.visit_type(schema, ty, depth);
            }
        }

        fn visit_directive(&mut self, schema: &Schema, name: &str, depth: Option<usize>) {
            if let Some(def) = schema.directive_definitions.get(name) {
                self.directives.insert(name.to_string());
                for arg in &def.arguments {
                    self.visit_named(
                        schema,
                        arg.ty.inner_named_type(),
                        depth.map(|depth| depth - 1),
                    );
                }
            }
        }
    }

    /// Checks that a shaker retained exactly what was reached, with every field kept.
    fn assert_retained(schema: &Schema, shaker: &mut SchemaTreeShaker, reached: &Reached) {
        let shaken = shaker.shaken().unwrap_or_else(|schema| schema.partial);

        let expected_types: BTreeSet<&str> = reached
            .types
            .iter()
            .map(String::as_str)
            .filter(|name| !schema.types[*name].is_built_in())
            .collect();
        let actual_types: BTreeSet<&str> = shaken
            .types
            .iter()
            .filter(|(_, ty)| !ty.is_built_in())
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(actual_types, expected_types);

        let expected_directives: BTreeSet<&str> = reached
            .directives
            .iter()
            .map(String::as_str)
            .filter(|name| !schema.directive_definitions[*name].is_built_in())
            .collect();
        let actual_directives: BTreeSet<&str> = shaken
            .directive_definitions
            .iter()
            .filter(|(_, directive)| !directive.is_built_in())
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(actual_directives, expected_directives);

        for name in actual_types {
            match (&shaken.types[name], &schema.types[name]) {
                (ExtendedType::Union(actual), ExtendedType::Union(original)) => {
                    let actual: Vec<&str> = actual.members.iter().map(|m| m.as_str()).collect();
                    let expected: Vec<&str> = original
                        .members
                        .iter()
                        .map(|m| m.as_str())
                        .filter(|m| reached.types.contains(*m))
                        .collect();
                    assert_eq!(actual, expected, "members of {name}");
                }
                (actual, original) => assert_eq!(
                    actual.serialize().to_string(),
                    original.serialize().to_string()
                ),
            }
        }
    }

    #[rstest]
    #[case::test_schema(
        TEST_SCHEMA,
        &["Query", "Mutation", "User", "Post", "Node", "SearchResult", "CreateUserInput", "UserRole", "__Type"]
    )]
    #[case::platform_api(
        PLATFORM_API_SCHEMA,
        &["Query", "Mutation", "Graph", "GraphVariant", "ApiKey", "CreateProposalResult", "CheckSchemaAsyncInput", "__Type"]
    )]
    fn limited_depth_retains_every_type_within_reach(
        #[case] source_text: &str,
        #[case] type_names: &[&str],
    ) {
        let schema = Schema::parse_and_validate(source_text, "schema.graphql").unwrap();

        // A depth of 0 stands for no limit.
        for type_name in type_names {
            let ty = &schema.types[*type_name];
            for depth in 0..=6 {
                let mut shaker = SchemaTreeShaker::new(&schema);
                let (limit, reference_depth) = match depth {
                    0 => (DepthLimit::Unlimited, None),
                    depth => (DepthLimit::Limited(depth), Some(depth)),
                };
                shaker.retain_type(ty, None, limit);

                let mut reached = Reached::default();
                reached.visit_type(&schema, ty, reference_depth);
                assert_retained(&schema, &mut shaker, &reached);
            }
        }

        // One shaker asked for several types at depths that rise and fall.
        let mut shaker = SchemaTreeShaker::new(&schema);
        let mut reached = Reached::default();
        for (type_name, depth) in type_names.iter().zip([2, 5, 1, 3, 4, 1, 6, 2, 3]) {
            let ty = &schema.types[*type_name];
            shaker.retain_type(ty, None, DepthLimit::Limited(depth));
            reached.visit_type(&schema, ty, Some(depth));
        }
        assert_retained(&schema, &mut shaker, &reached);
    }

    #[rstest]
    #[case::self_reference("type Query { a: A } type A { x: A }", "A", 1_000_000)]
    #[case::cycle(
        "type Query { a: A } type A { x: B, y: A } type B { x: A, y: B }",
        "A",
        1_000_000
    )]
    #[case::introspection_type(TEST_SCHEMA, "__Type", 100)]
    #[case::platform_api(PLATFORM_API_SCHEMA, "Graph", 100)]
    fn limited_depth_past_every_type_matches_unlimited(
        #[case] source_text: &str,
        #[case] type_name: &str,
        #[case] depth: usize,
    ) {
        let schema = Schema::parse_and_validate(source_text, "schema.graphql").unwrap();
        let ty = &schema.types[type_name];
        let mut shaker = SchemaTreeShaker::new(&schema);
        shaker.retain_type(ty, None, DepthLimit::Limited(depth));

        let mut reached = Reached::default();
        reached.visit_type(&schema, ty, None);
        assert_retained(&schema, &mut shaker, &reached);
    }
}
