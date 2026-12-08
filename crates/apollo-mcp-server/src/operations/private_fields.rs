use std::collections::{HashMap, HashSet};

use apollo_compiler::{
    Name, Node,
    ast::{Definition, Document, Field, FragmentDefinition, Selection},
    parser::Parser,
};
use serde_json::Value;

const PRIVATE_DIRECTIVE_NAME: &str = "private";

/// A tree of field paths marked as `@private`.
///
/// If `is_private` is true, this node and all its children are private.
/// The tree mirrors the response JSON structure using response keys (alias or field name).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PrivateFieldTree {
    pub(crate) is_private: bool,
    pub(crate) children: HashMap<Name, PrivateFieldTree>,
}

impl PrivateFieldTree {
    pub(crate) fn has_private_fields(&self) -> bool {
        self.is_private || !self.children.is_empty()
    }
}

/// Deepest nesting of fields and fragments followed while collecting `@private` fields.
const MAX_DEPTH: usize = 200;

/// Most selections visited while collecting `@private` fields. A fragment counts again
/// each time it is spread.
const MAX_SELECTIONS: usize = 100_000;

/// Name length at which a selection starts to count as more than one.
const LONG_NAME_BYTES: usize = 256;

/// Number of directives at which a field starts to count as more than one selection.
const MANY_DIRECTIVES: usize = 16;

/// An operation uses `@private` in a way that can't be applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PrivateFieldsError {
    #[error(
        "@private is not supported when fields and fragments nest more than {} levels deep",
        MAX_DEPTH
    )]
    TooDeep,

    #[error(
        "@private is not supported when fragments expand to more than {} selections",
        MAX_SELECTIONS
    )]
    TooLarge,

    #[error("@private is not supported when fragments form a cycle")]
    FragmentCycle,
}

/// Walk the selection set and build a tree of field paths marked `@private`.
pub(crate) fn collect_private_fields(
    selection_set: &[Selection],
    named_fragments: &HashMap<String, Node<FragmentDefinition>>,
) -> Result<PrivateFieldTree, PrivateFieldsError> {
    let mut tree = PrivateFieldTree::default();

    // Operations that don't use @private are never subject to the limits.
    let uses_private = selects_private(selection_set)
        || named_fragments
            .values()
            .any(|fragment| selects_private(&fragment.selection_set));
    if !uses_private {
        return Ok(tree);
    }

    let mut collector = Collector {
        named_fragments,
        open_fragments: HashSet::new(),
        selections: 0,
    };
    collector.collect(selection_set, &mut tree, 0)?;
    Ok(tree)
}

fn is_private(field: &Field) -> bool {
    field
        .directives
        .0
        .iter()
        .any(|d| d.name == PRIVATE_DIRECTIVE_NAME)
}

fn selects_private(selection_set: &[Selection]) -> bool {
    selection_set.iter().any(|selection| match selection {
        Selection::Field(field) => is_private(field) || selects_private(&field.selection_set),
        Selection::InlineFragment(inline) => selects_private(&inline.selection_set),
        Selection::FragmentSpread(_) => false,
    })
}

struct Collector<'a> {
    named_fragments: &'a HashMap<String, Node<FragmentDefinition>>,
    /// Fragments being expanded on the current path. Spreading one of these again is a
    /// cycle; spreading a fragment in several places is not.
    open_fragments: HashSet<Name>,
    selections: usize,
}

impl Collector<'_> {
    fn collect(
        &mut self,
        selection_set: &[Selection],
        tree: &mut PrivateFieldTree,
        depth: usize,
    ) -> Result<(), PrivateFieldsError> {
        if depth >= MAX_DEPTH {
            return Err(PrivateFieldsError::TooDeep);
        }

        for selection in selection_set {
            let (name, directives) = match selection {
                Selection::Field(field) => {
                    (field.response_name().as_str(), field.directives.0.len())
                }
                Selection::FragmentSpread(spread) => (spread.fragment_name.as_str(), 0),
                Selection::InlineFragment(_) => ("", 0),
            };
            // Very long names and directive lists count extra, so the work stays bounded
            // whatever their size.
            self.selections += 1 + name.len() / LONG_NAME_BYTES + directives / MANY_DIRECTIVES;
            if self.selections > MAX_SELECTIONS {
                return Err(PrivateFieldsError::TooLarge);
            }

            match selection {
                Selection::Field(field) => {
                    let response_key = field.response_name();

                    if is_private(field) {
                        tree.children
                            .entry(response_key.clone())
                            .or_default()
                            .is_private = true;
                    } else if !field.selection_set.is_empty() {
                        let child = tree.children.entry(response_key.clone()).or_default();
                        self.collect(&field.selection_set, child, depth + 1)?;
                        // Remove if no private fields were found, to avoid false positives
                        // from has_private_fields() seeing an empty entry.
                        if !tree
                            .children
                            .get(response_key)
                            .is_some_and(|c| c.has_private_fields())
                        {
                            tree.children.remove(response_key);
                        }
                    }
                }
                Selection::FragmentSpread(spread) => {
                    let name = &spread.fragment_name;
                    if !self.open_fragments.insert(name.clone()) {
                        return Err(PrivateFieldsError::FragmentCycle);
                    }
                    let named_fragments = self.named_fragments;
                    if let Some(fragment) = named_fragments.get(name.as_str()) {
                        self.collect(&fragment.selection_set, tree, depth + 1)?;
                    }
                    self.open_fragments.remove(name);
                }
                Selection::InlineFragment(inline) => {
                    self.collect(&inline.selection_set, tree, depth + 1)?;
                }
            }
        }
        Ok(())
    }
}

/// Clone the document and remove all `@private` directives from field selections.
pub(crate) fn strip_private_directives(document: &Document) -> Document {
    let mut doc = document.clone();
    for def in &mut doc.definitions {
        match def {
            Definition::OperationDefinition(op) => {
                let op = Node::make_mut(op);
                strip_from_selection_set(&mut op.selection_set);
            }
            Definition::FragmentDefinition(frag) => {
                let frag = Node::make_mut(frag);
                strip_from_selection_set(&mut frag.selection_set);
            }
            _ => {}
        }
    }
    doc
}

fn strip_from_selection_set(selections: &mut [Selection]) {
    for selection in selections.iter_mut() {
        match selection {
            Selection::Field(field) => {
                let field = Node::make_mut(field);
                field
                    .directives
                    .0
                    .retain(|d| d.name != PRIVATE_DIRECTIVE_NAME);
                strip_from_selection_set(&mut field.selection_set);
            }
            Selection::InlineFragment(inline) => {
                let inline = Node::make_mut(inline);
                strip_from_selection_set(&mut inline.selection_set);
            }
            Selection::FragmentSpread(_) => {}
        }
    }
}

/// Parse a raw query string for `@private` directives.
///
/// Returns `Ok(Some((stripped_query, tree)))` if private fields are found,
/// where `stripped_query` has `@private` directives removed.
/// Returns `Ok(None)` if parsing fails, the document has no operation, or there are
/// no `@private` fields.
/// Returns an error if `@private` can't be applied to the operation.
pub(crate) fn process_private_directives(
    query: &str,
) -> Result<Option<(String, PrivateFieldTree)>, PrivateFieldsError> {
    // Parse failure returns Ok(None) (no filtering). The invalid query will still be
    // forwarded and will fail at the GraphQL endpoint with a proper error.
    let Ok(document) = Parser::new().parse_ast(query, "query.graphql") else {
        return Ok(None);
    };

    let Some(operation) = document.definitions.iter().find_map(|def| match def {
        Definition::OperationDefinition(op) => Some(op),
        _ => None,
    }) else {
        return Ok(None);
    };

    let named_fragments = collect_named_fragments(&document);
    let tree = collect_private_fields(&operation.selection_set, &named_fragments)?;

    if !tree.has_private_fields() {
        return Ok(None);
    }

    let stripped_doc = strip_private_directives(&document);
    let stripped_query = stripped_doc.serialize().no_indent().to_string();

    Ok(Some((stripped_query, tree)))
}

/// Collect named fragments from a document into a lookup map.
pub(crate) fn collect_named_fragments(
    document: &Document,
) -> HashMap<String, Node<FragmentDefinition>> {
    document
        .definitions
        .iter()
        .filter_map(|def| match def {
            Definition::FragmentDefinition(frag) => Some((frag.name.to_string(), frag.clone())),
            _ => None,
        })
        .collect()
}

/// Filter private fields from a GraphQL JSON response.
///
/// Only the `data` key is filtered; `errors`, `extensions`, etc. are passed through.
pub(crate) fn filter_private_fields(response: &Value, tree: &PrivateFieldTree) -> Value {
    match response {
        Value::Object(map) => {
            let mut filtered = serde_json::Map::new();
            for (key, value) in map {
                if key == "data" {
                    filtered.insert(key.clone(), filter_object(value, tree));
                } else {
                    filtered.insert(key.clone(), value.clone());
                }
            }
            Value::Object(filtered)
        }
        other => other.clone(),
    }
}

fn filter_object(value: &Value, tree: &PrivateFieldTree) -> Value {
    match value {
        Value::Object(map) => {
            let mut filtered = serde_json::Map::new();
            for (key, val) in map {
                if let Some(child) = tree.children.get(key.as_str()) {
                    if child.is_private {
                        continue;
                    }
                    filtered.insert(key.clone(), filter_object(val, child));
                } else {
                    filtered.insert(key.clone(), val.clone());
                }
            }
            Value::Object(filtered)
        }
        Value::Array(arr) => {
            Value::Array(arr.iter().map(|item| filter_object(item, tree)).collect())
        }
        other => other.clone(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use apollo_compiler::parser::Parser;
    use rstest::rstest;

    use super::*;

    fn try_parse_and_collect(query: &str) -> Result<PrivateFieldTree, PrivateFieldsError> {
        let doc = Parser::new().parse_ast(query, "test.graphql").unwrap();
        let (operation, named_fragments) = extract_operation_and_fragments(&doc);
        collect_private_fields(&operation.selection_set, &named_fragments)
    }

    fn parse_and_collect(query: &str) -> PrivateFieldTree {
        try_parse_and_collect(query).unwrap()
    }

    fn extract_operation_and_fragments(
        doc: &Document,
    ) -> (
        &Node<apollo_compiler::ast::OperationDefinition>,
        HashMap<String, Node<FragmentDefinition>>,
    ) {
        let operation = doc
            .definitions
            .iter()
            .find_map(|def| match def {
                Definition::OperationDefinition(op) => Some(op),
                _ => None,
            })
            .unwrap();

        let fragments = doc
            .definitions
            .iter()
            .filter_map(|def| match def {
                Definition::FragmentDefinition(frag) => Some((frag.name.to_string(), frag.clone())),
                _ => None,
            })
            .collect();

        (operation, fragments)
    }

    #[test]
    fn no_private_fields() {
        let tree = parse_and_collect("query Q { fieldA fieldB fieldC }");
        assert!(!tree.has_private_fields());
    }

    #[test]
    fn flat_private_field() {
        let tree = parse_and_collect("query Q { fieldA fieldB @private fieldC }");
        assert!(tree.has_private_fields());
        assert!(tree.children.get("fieldB").unwrap().is_private);
        assert!(!tree.children.contains_key("fieldA"));
        assert!(!tree.children.contains_key("fieldC"));
    }

    #[test]
    fn nested_private_field() {
        let tree = parse_and_collect("query Q { user { name email @private } }");
        assert!(tree.has_private_fields());
        let user = tree.children.get("user").unwrap();
        assert!(!user.is_private);
        assert!(user.children.get("email").unwrap().is_private);
    }

    #[test]
    fn parent_marked_private_makes_subtree_private() {
        let tree = parse_and_collect("query Q { user @private { name email } }");
        assert!(tree.has_private_fields());
        assert!(tree.children.get("user").unwrap().is_private);
    }

    #[test]
    fn aliased_field_uses_alias_as_key() {
        let tree = parse_and_collect("query Q { myField: fieldB @private }");
        assert!(tree.has_private_fields());
        assert!(tree.children.get("myField").unwrap().is_private);
        assert!(!tree.children.contains_key("fieldB"));
    }

    #[test]
    fn fragment_spread_private_field() {
        let tree = parse_and_collect(
            "query Q { ...UserFields } fragment UserFields on Query { name email @private }",
        );
        assert!(tree.has_private_fields());
        assert!(tree.children.get("email").unwrap().is_private);
    }

    #[rstest]
    #[case::through_another_fragment(
        "query Q { ...A } fragment A on Query { ...B fieldA @private } fragment B on Query { ...A fieldB }"
    )]
    #[case::through_a_field(
        "query Q { me { ...U } } fragment U on User { ssn @private friend { ...U } }"
    )]
    fn cyclic_fragments_are_rejected(#[case] query: &str) {
        assert_eq!(
            try_parse_and_collect(query),
            Err(PrivateFieldsError::FragmentCycle)
        );
        assert_eq!(
            process_private_directives(query),
            Err(PrivateFieldsError::FragmentCycle)
        );
    }

    #[test]
    fn cyclic_fragments_without_private_fields_are_ignored() {
        let query = "query Q { ...A } fragment A on Query { ...B fieldA } fragment B on Query { ...A fieldB }";
        assert_eq!(process_private_directives(query), Ok(None));
    }

    const REUSED_FRAGMENT_QUERY: &str =
        "query Q { me { ...U } friend { ...U } } fragment U on User { name ssn @private }";

    fn is_private_at(tree: &PrivateFieldTree, path: &[&str]) -> bool {
        path.iter()
            .try_fold(tree, |node, key| node.children.get(*key))
            .is_some_and(|node| node.is_private)
    }

    /// `depth` fragments, each spreading the next one, ending in `leaf`.
    pub(crate) fn fragment_chain(depth: usize, leaf: &str) -> String {
        let mut query = String::from("query Q { ...F0 }");
        for i in 0..depth {
            query.push_str(&format!(" fragment F{i} on Query {{ ...F{} }}", i + 1));
        }
        query.push_str(&format!(" fragment F{depth} on Query {{ {leaf} }}"));
        query
    }

    /// `depth` fragments, each spreading the next one under two fields, ending in `leaf`.
    pub(crate) fn fragment_fan_out(depth: usize, leaf: &str) -> String {
        let mut query = String::from("query Q { ...F0 }");
        for i in 0..depth {
            let next = i + 1;
            query.push_str(&format!(
                " fragment F{i} on T {{ l {{ ...F{next} }} r {{ ...F{next} }} }}"
            ));
        }
        query.push_str(&format!(" fragment F{depth} on T {{ {leaf} }}"));
        query
    }

    #[test]
    fn fragment_spread_under_two_fields_marks_both() {
        let tree = parse_and_collect(REUSED_FRAGMENT_QUERY);
        assert!(is_private_at(&tree, &["me", "ssn"]));
        assert!(is_private_at(&tree, &["friend", "ssn"]));
    }

    #[test]
    fn fragment_spread_under_two_aliases_marks_both() {
        let tree = parse_and_collect(
            "query Q { a: user { ...U } b: user { ...U } } fragment U on User { name ssn @private }",
        );
        assert!(is_private_at(&tree, &["a", "ssn"]));
        assert!(is_private_at(&tree, &["b", "ssn"]));
    }

    #[test]
    fn fragment_spread_again_in_nested_field_marks_both() {
        let tree = parse_and_collect(
            "query Q { a { ...U b { ...U } } } fragment U on User { name ssn @private }",
        );
        assert!(is_private_at(&tree, &["a", "ssn"]));
        assert!(is_private_at(&tree, &["a", "b", "ssn"]));
    }

    #[test]
    fn fragment_spread_again_through_another_fragment_marks_both() {
        let tree = parse_and_collect(
            "query Q { me { ...U } ...W } fragment W on Query { friend { ...U } } fragment U on User { ssn @private }",
        );
        assert!(is_private_at(&tree, &["me", "ssn"]));
        assert!(is_private_at(&tree, &["friend", "ssn"]));
    }

    #[test]
    fn filter_removes_private_field_under_every_spread() {
        let (_, tree) = process_private_directives(REUSED_FRAGMENT_QUERY)
            .unwrap()
            .unwrap();
        let response = serde_json::json!({
            "data": {
                "me": { "name": "A", "ssn": "1" },
                "friend": { "name": "B", "ssn": "2" }
            }
        });
        assert_eq!(
            filter_private_fields(&response, &tree),
            serde_json::json!({
                "data": { "me": { "name": "A" }, "friend": { "name": "B" } }
            })
        );
    }

    /// `depth` object fields nested inside each other, ending in `leaf`.
    fn nested_fields(depth: usize, leaf: &str) -> String {
        format!(
            "query Q {{ {}{leaf}{} }}",
            "a { ".repeat(depth),
            " }".repeat(depth)
        )
    }

    #[rstest]
    #[case::fragment_chain_at_limit(fragment_chain(MAX_DEPTH - 2, "secret @private"), Ok(()))]
    #[case::fragment_chain_one_past_limit(
        fragment_chain(MAX_DEPTH - 1, "secret @private"),
        Err(PrivateFieldsError::TooDeep)
    )]
    #[case::fragment_chain_far_past_limit(
        fragment_chain(100_000, "secret @private"),
        Err(PrivateFieldsError::TooDeep)
    )]
    #[case::nested_fields_at_limit(nested_fields(MAX_DEPTH - 1, "secret @private"), Ok(()))]
    #[case::nested_fields_one_past_limit(
        nested_fields(MAX_DEPTH, "secret @private"),
        Err(PrivateFieldsError::TooDeep)
    )]
    #[case::flat_fields_at_limit(
        format!("query Q {{ s @private{} }}", " f".repeat(MAX_SELECTIONS - 1)),
        Ok(())
    )]
    #[case::flat_fields_one_past_limit(
        format!("query Q {{ s @private{} }}", " f".repeat(MAX_SELECTIONS)),
        Err(PrivateFieldsError::TooLarge)
    )]
    #[case::fan_out_under_limit(fragment_fan_out(14, "secret @private"), Ok(()))]
    #[case::fan_out_past_limit(
        fragment_fan_out(15, "secret @private"),
        Err(PrivateFieldsError::TooLarge)
    )]
    #[case::fan_out_far_past_limit(
        fragment_fan_out(40, "secret @private"),
        Err(PrivateFieldsError::TooLarge)
    )]
    fn limits_apply_to_operations_with_private_fields(
        #[case] query: String,
        #[case] expected: Result<(), PrivateFieldsError>,
    ) {
        assert_eq!(try_parse_and_collect(&query).map(|_| ()), expected);
        assert_eq!(process_private_directives(&query).map(|_| ()), expected);
    }

    #[test]
    fn collected_tree_covers_every_fan_out_path() {
        let tree = parse_and_collect(&fragment_fan_out(3, "secret @private"));
        assert!(is_private_at(&tree, &["l", "l", "l", "secret"]));
        assert!(is_private_at(&tree, &["r", "l", "r", "secret"]));
        assert!(is_private_at(&tree, &["r", "r", "r", "secret"]));
    }

    #[rstest]
    #[case::ordinary_name(format!("{} @private", "a".repeat(LONG_NAME_BYTES - 1)), Ok(()))]
    #[case::very_long_name(
        format!("{} @private", "a".repeat(1_000_000)),
        Err(PrivateFieldsError::TooLarge)
    )]
    #[case::few_directives(
        format!("a{} b @private", " @x".repeat(MANY_DIRECTIVES - 1)),
        Ok(())
    )]
    #[case::many_directives(
        format!("a{} b @private", " @x".repeat(100_000)),
        Err(PrivateFieldsError::TooLarge)
    )]
    fn oversized_selections_count_extra_toward_the_selection_limit(
        #[case] leaf: String,
        #[case] expected: Result<(), PrivateFieldsError>,
    ) {
        // 14 levels of two-way fan-out visit the leaf 16,384 times.
        let mut query = String::from("query Q { ...F0 }");
        for i in 0..14 {
            let next = i + 1;
            query.push_str(&format!(" fragment F{i} on T {{ ...F{next} ...F{next} }}"));
        }
        query.push_str(&format!(" fragment F14 on T {{ {leaf} }}"));

        assert_eq!(try_parse_and_collect(&query).map(|_| ()), expected);
    }

    #[rstest]
    #[case(
        PrivateFieldsError::TooDeep,
        "@private is not supported when fields and fragments nest more than 200 levels deep"
    )]
    #[case(
        PrivateFieldsError::TooLarge,
        "@private is not supported when fragments expand to more than 100000 selections"
    )]
    #[case(
        PrivateFieldsError::FragmentCycle,
        "@private is not supported when fragments form a cycle"
    )]
    fn error_messages(#[case] error: PrivateFieldsError, #[case] expected: &str) {
        assert_eq!(error.to_string(), expected);
    }

    #[test]
    fn limits_do_not_apply_without_private_fields() {
        for query in [
            fragment_chain(20_000, "secret"),
            fragment_fan_out(40, "secret"),
        ] {
            assert_eq!(
                try_parse_and_collect(&query),
                Ok(PrivateFieldTree::default())
            );
            assert_eq!(process_private_directives(&query), Ok(None));
        }
    }

    #[rstest]
    #[case::unparseable_query("query Q {")]
    #[case::document_without_operation("fragment F on Query { a @private }")]
    fn process_private_directives_returns_none(#[case] query: &str) {
        assert_eq!(process_private_directives(query), Ok(None));
    }

    #[test]
    fn inline_fragment_private_field() {
        let tree = parse_and_collect("query Q { ... on Query { name email @private } }");
        assert!(tree.has_private_fields());
        assert!(tree.children.get("email").unwrap().is_private);
    }

    #[test]
    fn multiple_fragments_merge_nested_private_children() {
        let tree = parse_and_collect(
            "query Q { ...F1 ...F2 } fragment F1 on Query { user { name @private } } fragment F2 on Query { user { email @private } }",
        );
        assert!(tree.has_private_fields());
        let user = tree.children.get("user").unwrap();
        assert!(user.children.get("name").unwrap().is_private);
        assert!(user.children.get("email").unwrap().is_private);
    }

    #[test]
    fn strip_removes_private_directive() {
        let doc = Parser::new()
            .parse_ast("query Q { fieldA fieldB @private fieldC }", "test.graphql")
            .unwrap();
        let stripped = strip_private_directives(&doc);
        let serialized = stripped.serialize().no_indent().to_string();
        assert!(!serialized.contains("@private"));
        assert!(serialized.contains("fieldA"));
        assert!(serialized.contains("fieldB"));
        assert!(serialized.contains("fieldC"));
    }

    #[test]
    fn strip_preserves_other_directives() {
        let doc = Parser::new()
            .parse_ast(
                "query Q($flag: Boolean) { fieldA @skip(if: $flag) fieldB @private }",
                "test.graphql",
            )
            .unwrap();
        let stripped = strip_private_directives(&doc);
        let serialized = stripped.serialize().no_indent().to_string();
        assert!(serialized.contains("@skip"));
        assert!(!serialized.contains("@private"));
    }

    #[test]
    fn strip_nested_private_directive() {
        let doc = Parser::new()
            .parse_ast("query Q { user { name email @private } }", "test.graphql")
            .unwrap();
        let stripped = strip_private_directives(&doc);
        let serialized = stripped.serialize().no_indent().to_string();
        assert!(!serialized.contains("@private"));
        assert!(serialized.contains("email"));
    }

    #[test]
    fn filter_flat_response() {
        let tree = parse_and_collect("query Q { fieldA fieldB @private fieldC }");
        let response = serde_json::json!({
            "data": { "fieldA": "a", "fieldB": "b", "fieldC": "c" }
        });
        let filtered = filter_private_fields(&response, &tree);
        let data = filtered.get("data").unwrap().as_object().unwrap();
        assert_eq!(data.get("fieldA").unwrap(), "a");
        assert!(!data.contains_key("fieldB"));
        assert_eq!(data.get("fieldC").unwrap(), "c");
    }

    #[test]
    fn filter_nested_response() {
        let tree = parse_and_collect("query Q { user { name email @private } }");
        let response = serde_json::json!({
            "data": { "user": { "name": "Alice", "email": "alice@test.com" } }
        });
        let filtered = filter_private_fields(&response, &tree);
        let user = filtered
            .get("data")
            .unwrap()
            .get("user")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(user.get("name").unwrap(), "Alice");
        assert!(!user.contains_key("email"));
    }

    #[test]
    fn filter_array_response() {
        let tree = parse_and_collect("query Q { users { name email @private } }");
        let response = serde_json::json!({
            "data": {
                "users": [
                    { "name": "Alice", "email": "a@test.com" },
                    { "name": "Bob", "email": "b@test.com" }
                ]
            }
        });
        let filtered = filter_private_fields(&response, &tree);
        let users = filtered
            .get("data")
            .unwrap()
            .get("users")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(users.len(), 2);
        assert!(!users[0].as_object().unwrap().contains_key("email"));
        assert!(!users[1].as_object().unwrap().contains_key("email"));
    }

    #[test]
    fn filter_preserves_errors() {
        let tree = parse_and_collect("query Q { fieldA fieldB @private }");
        let response = serde_json::json!({
            "data": { "fieldA": "a", "fieldB": "b" },
            "errors": [{ "message": "something went wrong" }]
        });
        let filtered = filter_private_fields(&response, &tree);
        assert!(filtered.get("errors").is_some());
    }

    #[test]
    fn filter_no_private_fields_returns_same() {
        let tree = parse_and_collect("query Q { fieldA fieldB }");
        let response = serde_json::json!({
            "data": { "fieldA": "a", "fieldB": "b" }
        });
        let filtered = filter_private_fields(&response, &tree);
        assert_eq!(filtered, response);
    }

    #[test]
    fn process_private_directives_includes_fragment_definitions() {
        let query = "query Q { ...F } fragment F on Query { name email @private }";
        let (stripped, tree) = process_private_directives(query).unwrap().unwrap();
        assert!(tree.children.get("email").unwrap().is_private);
        assert!(
            stripped.contains("fragment F"),
            "stripped query should include fragment definitions, got: {stripped}"
        );
        assert!(!stripped.contains("@private"));
    }
}
