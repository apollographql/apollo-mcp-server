//! Library for indexing and searching GraphQL schemas.
//!
//! To build the index, the types in the schema are traversed depth-first, starting with a set of
//! supplied root types (Query, Mutation, Subscription). Each type encountered in the traversal is
//! indexed by:
//!
//! * The type name
//! * The type description
//! * The field names
//!
//! Searching for a set of terms returns the top root paths to types matching the search terms.
//! A root path is a path from a root type (Query, Mutation, or Subscription) to the type. This
//! provides not only information about the type itself, but also how to construct a query to
//! retrieve that type.
//!
//! Shorter paths are preferred by a customizable boost factor. If parent types in the path also
//! match the search terms, a customizable portion of their scores are added to the path score.
//! The total number of matching types considered can be customized, as can the maximum number of
//! paths to each type (types may be reachable by more than one path - the shortest paths to root
//! take precedence over longer paths).
//!
//! Types that match more of the search terms rank above types that match fewer, whatever their
//! scores, and the best path to each type ranks above the second best path to any type. A root
//! field named exactly like a search term, such as `moderatePost`, pins the path through it:
//! `Mutation -> moderatePost -> ModeratePostPayload` ranks first, and the type it returns counts
//! as matching that term. Root types rank last, since their bare paths lead to no specific type.

use crate::path::PathNode;
use apollo_compiler::ast::{NamedType, OperationType as AstOperationType};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use apollo_compiler::{Name, Schema};
use enumset::{EnumSet, EnumSetType};
use error::{IndexingError, SearchError};
use heck::ToSnakeCase;
use itertools::Itertools;
use path::Scored;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::time::Instant;
use tantivy::collector::{DocSetCollector, TopDocs};
use tantivy::query::{BooleanQuery, Query, TermQuery};
use tantivy::schema::{Field, IndexRecordOption, TextFieldIndexing, TextOptions, Value};
use tantivy::tokenizer::{Language, LowerCaser, SimpleTokenizer, Stemmer, TextAnalyzer};
use tantivy::{
    DocAddress, Index, TantivyDocument, Term,
    schema::{STORED, Schema as TantivySchema},
};
use tracing::{Level, debug, error, info, warn};
use traverse::SchemaExt;

pub mod error;
mod path;
mod traverse;

pub const TYPE_NAME_FIELD: &str = "type_name";
pub const DESCRIPTION_FIELD: &str = "description";
pub const FIELDS_FIELD: &str = "fields";
pub const RAW_TYPE_NAME_FIELD: &str = "raw_type_name";
pub const REFERENCING_TYPES_FIELD: &str = "referencing_types";
pub const ROOT_FIELDS_FIELD: &str = "root_fields";

/// The number of matching types each search considers, most relevant first, unless
/// [`Options::max_type_matches`] asks for more
const MAX_CANDIDATES: usize = 100;

/// Types of operations to be included in the schema index. Unlike the AST types, these types can
/// be included in an [`EnumSet`].
#[derive(EnumSetType, Debug)]
pub enum OperationType {
    Query,
    Mutation,
    Subscription,
}

impl From<AstOperationType> for OperationType {
    fn from(value: AstOperationType) -> Self {
        match value {
            AstOperationType::Query => OperationType::Query,
            AstOperationType::Mutation => OperationType::Mutation,
            AstOperationType::Subscription => OperationType::Subscription,
        }
    }
}

impl From<OperationType> for AstOperationType {
    fn from(value: OperationType) -> Self {
        match value {
            OperationType::Query => AstOperationType::Query,
            OperationType::Mutation => AstOperationType::Mutation,
            OperationType::Subscription => AstOperationType::Subscription,
        }
    }
}

pub struct Options {
    /// The maximum number of matching schema types to include in the results
    pub max_type_matches: usize,

    /// The maximum number of paths to root to include for each matching schema type
    pub max_paths_per_type: usize,

    /// The boost factor applied to shorter paths to root (0.0 for no boost, 1.0 for 100% boost)
    pub short_path_boost_factor: f32,

    /// The percentage of the score of each parent type added to the overall score of the path
    /// to root 0.0 for 0%, 1.0 for 100%)
    pub parent_match_boost_factor: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_type_matches: 10,
            max_paths_per_type: 3,
            short_path_boost_factor: 0.5,
            parent_match_boost_factor: 0.2,
        }
    }
}

/// Splits camelCase and PascalCase identifiers in the given text into space-separated words.
///
/// Each word-like segment (contiguous alphanumeric characters) is converted from camelCase to
/// snake_case using `heck`, then underscores are replaced with spaces. Non-alphanumeric
/// characters are preserved as-is so that Tantivy's `SimpleTokenizer` can still split on them.
///
/// Examples:
/// - `"CreatePostInput"` → `"create post input"`
/// - `"fieldName: TypeName"` → `"field name: type name"`
fn expand_identifiers(text: &str) -> String {
    let mut result = String::with_capacity(text.len() * 2);
    let mut word_start = None;

    for (i, ch) in text.char_indices() {
        if ch.is_alphanumeric() || ch == '_' {
            if word_start.is_none() {
                word_start = Some(i);
            }
        } else {
            if let Some(start) = word_start {
                push_expanded_word(&mut result, &text[start..i]);
                word_start = None;
            }
            result.push(ch);
        }
    }

    if let Some(start) = word_start {
        push_expanded_word(&mut result, &text[start..]);
    }

    result
}

/// Converts a single camelCase word to space-separated lowercase words and appends to `out`.
/// Consecutive underscores are collapsed to a single space, matching Rover's
/// `.filter(|w| !w.is_empty())` behavior.
fn push_expanded_word(out: &mut String, word: &str) {
    let mut prev_underscore = false;
    for ch in word.to_snake_case().chars() {
        if ch == '_' {
            if !prev_underscore {
                out.push(' ');
            }
            prev_underscore = true;
        } else {
            out.push(ch);
            prev_underscore = false;
        }
    }
}

#[derive(Clone)]
pub struct SchemaIndex {
    inner: Index,
    text_analyzer: TextAnalyzer,
    raw_type_name_field: Field,
    type_name_field: Field,
    description_field: Field,
    fields_field: Field,
    referencing_types_field: Field,
    root_fields_field: Field,
    root_type_names: HashSet<String>,
}

impl SchemaIndex {
    #[tracing::instrument(skip_all, name = "schema_index")]
    pub fn new(
        schema: &Valid<Schema>,
        root_types: EnumSet<OperationType>,
        index_memory_bytes: usize,
    ) -> Result<Self, IndexingError> {
        let start_time = Instant::now();

        // Register a custom analyzer with English stemming and lowercasing
        // TODO: support other languages
        let text_analyzer = TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(LowerCaser)
            .filter(Stemmer::new(Language::English))
            .build();

        // Create the schema builder and add fields with the custom analyzer
        let mut index_schema = TantivySchema::builder();
        let type_name_field = index_schema.add_text_field(
            TYPE_NAME_FIELD,
            TextOptions::default()
                .set_indexing_options(TextFieldIndexing::default().set_tokenizer("en_stem"))
                .set_stored(),
        );
        let description_field = index_schema.add_text_field(
            DESCRIPTION_FIELD,
            TextOptions::default()
                .set_indexing_options(TextFieldIndexing::default().set_tokenizer("en_stem"))
                .set_stored(),
        );
        let fields_field = index_schema.add_text_field(
            FIELDS_FIELD,
            TextOptions::default()
                .set_indexing_options(TextFieldIndexing::default().set_tokenizer("en_stem"))
                .set_stored(),
        );

        // The raw type name is indexed as the exact name (no stemming or lowercasing)
        let raw_type_name_field = index_schema.add_text_field(
            RAW_TYPE_NAME_FIELD,
            TextOptions::default()
                .set_indexing_options(TextFieldIndexing::default().set_tokenizer("raw"))
                .set_stored(),
        );
        let referencing_types_field = index_schema.add_text_field(REFERENCING_TYPES_FIELD, STORED);

        // The names of the root fields returning the type, lowercased, each indexed as one token
        let root_fields_field = index_schema.add_text_field(
            ROOT_FIELDS_FIELD,
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("raw")
                    .set_index_option(IndexRecordOption::Basic),
            ),
        );

        // Create the index
        let index_schema = index_schema.build();
        let index = Index::create_in_ram(index_schema);
        index
            .tokenizers()
            .register("en_stem", text_analyzer.clone());

        // Map every type in the schema to the types referencing it
        let mut index_writer = index.writer(index_memory_bytes)?;
        let mut type_references: HashMap<String, Vec<String>> = HashMap::default();
        for (extended_type, path) in schema.traverse(root_types) {
            let entry = type_references
                .entry(extended_type.name().to_string())
                .or_default();
            if let Some((ref_type, field_name, field_args)) = path.referencing_type() {
                if let Some(field_name) = field_name {
                    entry.push(format!(
                        "{}#{}{}",
                        ref_type,
                        field_name.as_str(),
                        if field_args.is_empty() {
                            "".to_string()
                        } else {
                            format!("#{}", field_args.iter().join(","))
                        }
                    ));
                } else {
                    entry.push(ref_type.to_string())
                }
            }
        }

        // Map each type to the names of the root fields returning it, lowercased
        let root_type_names: HashSet<String> = root_types
            .iter()
            .filter_map(|root_type| schema.root_operation(root_type.into()))
            .map(ToString::to_string)
            .collect();
        let mut root_fields: HashMap<&str, HashSet<String>> = HashMap::default();
        for root_type in root_type_names
            .iter()
            .filter_map(|name| schema.get_object(name))
        {
            for (field_name, field) in &root_type.fields {
                root_fields
                    .entry(field.ty.inner_named_type().as_str())
                    .or_default()
                    .insert(field_name.to_lowercase());
            }
        }

        if tracing::enabled!(Level::DEBUG) {
            for (type_name, references) in &type_references {
                debug!("Type '{}' is referenced by: {:?}", type_name, references);
            }
        }

        // Build an index of each type
        for (type_name, references) in &type_references {
            let type_name = NamedType::new_unchecked(type_name.as_str());
            let extended_type = if let Some(extended_type) = schema.types.get(&type_name) {
                extended_type
            } else {
                // This can never really happen since we got the type name from the schema above
                continue;
            };
            if extended_type.is_built_in() {
                continue;
            }

            // Create a document for each type
            let mut doc = TantivyDocument::default();
            doc.add_text(type_name_field, expand_identifiers(extended_type.name()));
            doc.add_text(raw_type_name_field, extended_type.name());
            doc.add_text(
                description_field,
                extended_type
                    .description()
                    .map(|d| expand_identifiers(d))
                    .unwrap_or_default(),
            );

            for ref_type in references {
                doc.add_text(referencing_types_field, ref_type);
            }
            for field_name in root_fields
                .get(extended_type.name().as_str())
                .into_iter()
                .flatten()
            {
                doc.add_text(root_fields_field, field_name);
            }
            let fields = match extended_type {
                ExtendedType::Object(obj) => obj
                    .fields
                    .iter()
                    .map(|(name, field)| format!("{}: {}", name, field.ty.inner_named_type()))
                    .collect::<Vec<_>>()
                    .join(", "),
                ExtendedType::Interface(interface) => interface
                    .fields
                    .iter()
                    .map(|(name, field)| format!("{}: {}", name, field.ty.inner_named_type()))
                    .collect::<Vec<_>>()
                    .join(", "),
                ExtendedType::InputObject(input) => input
                    .fields
                    .iter()
                    .map(|(name, field)| format!("{}: {}", name, field.ty.inner_named_type()))
                    .collect::<Vec<_>>()
                    .join(", "),
                ExtendedType::Enum(enum_type) => format!(
                    "{}: {}",
                    enum_type.name,
                    enum_type
                        .values
                        .iter()
                        .map(|(name, _)| name.to_string())
                        .collect::<Vec<_>>()
                        .join(" | ")
                ),
                _ => String::new(),
            };
            doc.add_text(fields_field, expand_identifiers(&fields));
            let field_descriptions = match extended_type {
                ExtendedType::Enum(enum_type) => enum_type
                    .values
                    .iter()
                    .flat_map(|(_, value)| value.description.as_ref())
                    .map(|node| node.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                ExtendedType::Object(obj) => obj
                    .fields
                    .iter()
                    .flat_map(|(_, field)| field.description.as_ref())
                    .map(|node| node.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                ExtendedType::Interface(interface) => interface
                    .fields
                    .iter()
                    .flat_map(|(_, field)| field.description.as_ref())
                    .map(|node| node.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                ExtendedType::InputObject(input) => input
                    .fields
                    .iter()
                    .flat_map(|(_, field)| field.description.as_ref())
                    .map(|node| node.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            doc.add_text(description_field, expand_identifiers(&field_descriptions));
            index_writer.add_document(doc)?;
        }
        index_writer.commit()?;

        let elapsed = start_time.elapsed();
        info!("Indexed {} types in {:.2?}", type_references.len(), elapsed);

        Ok(Self {
            inner: index,
            text_analyzer,
            raw_type_name_field,
            type_name_field,
            description_field,
            fields_field,
            referencing_types_field,
            root_fields_field,
            root_type_names,
        })
    }

    /// Search the schema for a set of terms.
    ///
    /// Paths are returned best first. The path through a root field named like a term comes
    /// first. The rest are ordered by the number of terms their type matches, then so that each
    /// type's best path comes before any type's second best path, then by score. Root types come
    /// last.
    pub fn search<I>(
        &self,
        terms: I,
        options: Options,
    ) -> Result<Vec<Scored<PathNode>>, SearchError>
    where
        I: IntoIterator<Item = String>,
    {
        let mut term_groups = TermGroups::new();
        for term in terms {
            term_groups
                .entry(self.tokens(&term))
                .or_default()
                .insert(term.to_lowercase());
        }
        let root_field_names: HashSet<&str> =
            term_groups.values().flatten().map(String::as_str).collect();
        let searcher = self.inner.reader()?.searcher();

        let query = self.query(&term_groups);
        debug!("Index query: {:?}", query);

        // Score every GraphQL schema type matching the search terms, so that ranking by relevance
        // also sees the types with low scores
        let match_limit = usize::try_from(searcher.num_docs()).map_or(MAX_CANDIDATES, |n| n.max(1));
        let scored_docs =
            searcher.search(&query, &TopDocs::with_limit(match_limit).order_by_score())?;

        // The root types, the types returned by a root field named like a term, and the number of
        // terms each type matches
        let root_docs = searcher.search(&self.root_type_query(), &DocSetCollector)?;
        let pinned_docs = searcher.search(
            &self.root_field_query(term_groups.values().flatten()),
            &DocSetCollector,
        )?;
        let mut coverage: HashMap<DocAddress, usize> = HashMap::new();
        for (tokens, names) in &term_groups {
            let term_query = self.term_query(tokens, names);
            for doc_address in searcher.search(&term_query, &DocSetCollector)? {
                *coverage.entry(doc_address).or_default() += 1;
            }
        }

        // The sort is stable, so types that tie keep their score order
        let candidates = scored_docs
            .into_iter()
            .map(|(score, doc_address)| {
                let relevance = Relevance {
                    pinned: pinned_docs.contains(&doc_address),
                    specific: !root_docs.contains(&doc_address),
                    coverage: coverage.get(&doc_address).copied().unwrap_or_default(),
                };
                (relevance, score, doc_address)
            })
            .sorted_by_key(|(relevance, _, _)| Reverse(*relevance))
            .take(options.max_type_matches.max(MAX_CANDIDATES));

        let mut matches: Vec<TypeMatch> = Vec::new();
        for (relevance, score, doc_address) in candidates {
            let doc: TantivyDocument = searcher.doc(doc_address)?;
            if let Some(type_name) = doc
                .get_first(self.raw_type_name_field)
                .and_then(|v| v.as_str())
            {
                debug!(
                    "Explanation for {type_name}: {:?}",
                    query.explain(&searcher, doc_address)?
                );
                matches.push(TypeMatch {
                    name: type_name.to_string(),
                    relevance,
                    score,
                });
            } else {
                // This should never happen, since every document we add has this field defined
                error!("Doc address {doc_address:?} missing raw type name field");
            }
        }
        let scores: HashMap<&str, f32> = matches
            .iter()
            .map(|type_match| (type_match.name.as_str(), type_match.score))
            .collect();

        // For the top M types, compute the top N root paths to that type
        let mut root_paths: Vec<(usize, Relevance, Scored<PathNode>)> = Default::default();
        for (match_index, type_match) in matches.iter().take(options.max_type_matches).enumerate() {
            let mut root_path_score = type_match.score;

            // Build up root paths by looking up referencing types
            let mut visited = HashSet::new();
            let mut pinned_queue = VecDeque::new();
            let mut queue = VecDeque::new();
            let mut root_path_count = 0usize;

            // Start with the current type as a Path, which no root field pins yet
            queue.push_back(PathNode::new(NamedType::new_unchecked(&type_match.name)));

            // Pinned paths go first, so the limit on paths per type can't drop them
            while let Some((current_path, pinned)) = pinned_queue
                .pop_front()
                .map(|path| (path, true))
                .or_else(|| queue.pop_front().map(|path| (path, false)))
            {
                if root_path_count >= options.max_paths_per_type {
                    break;
                }
                let current_type = current_path.node_type.to_string();
                visited.insert(current_type.clone());

                // Create a query to find the document for the current type
                let term = Term::from_field_text(self.raw_type_name_field, current_type.as_str());
                let type_query = TermQuery::new(term, IndexRecordOption::Basic);
                let type_search =
                    searcher.search(&type_query, &TopDocs::with_limit(1).order_by_score())?;
                let current_type_doc: Option<TantivyDocument> = type_search
                    .first()
                    .and_then(|(_, type_doc_address)| searcher.doc(*type_doc_address).ok());
                let referencing_types: Vec<String> = if let Some(type_doc) = current_type_doc {
                    type_doc
                        .get_all(self.referencing_types_field)
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                } else {
                    // This should never happen since the type was found in the schema traversal
                    warn!(type_name = current_type, "Type not found");
                    Vec::new()
                };

                // The score of each type in the root path contributes to the total score of the path
                if let Some(score) = scores.get(current_type.as_str()) {
                    root_path_score += options.parent_match_boost_factor * *score;
                }

                if referencing_types.is_empty() {
                    // This is a root type (no referencing types)
                    root_paths.push((
                        match_index,
                        Relevance {
                            pinned,
                            ..type_match.relevance
                        },
                        Scored::new(current_path, root_path_score),
                    ));
                    root_path_count += 1;
                } else {
                    // Continue traversing up to a root type. Only a field leading straight to the
                    // matching type can pin the paths through it.
                    let leads_to_match = current_path.len() == 1;
                    for reference in referencing_types
                        .iter()
                        .filter(|reference| !visited.contains(*reference))
                    {
                        let (type_name, field_name, field_args) = parse_reference(reference);
                        let pinned = pinned
                            || leads_to_match
                                && self.root_type_names.contains(type_name)
                                && field_name.as_ref().is_some_and(|field_name| {
                                    root_field_names.contains(field_name.to_lowercase().as_str())
                                });
                        let parent = current_path.clone().add_parent(
                            field_name,
                            field_args,
                            NamedType::new_unchecked(type_name),
                        );
                        if pinned {
                            pinned_queue.push_back(parent);
                        } else {
                            queue.push_back(parent);
                        }
                    }
                }
            }
        }

        let (owners, paths): (Vec<_>, Vec<_>) = root_paths
            .into_iter()
            .map(|(match_index, relevance, path)| ((match_index, relevance), path))
            .unzip();
        let paths = self.boost_shorter_paths(paths, options.short_path_boost_factor);
        Ok(rank_paths(owners.into_iter().zip(paths)))
    }

    /// Apply a boost factor to shorter paths
    fn boost_shorter_paths(
        &self,
        scored_paths: Vec<Scored<PathNode>>,
        boost_factor: f32,
    ) -> Vec<Scored<PathNode>> {
        if scored_paths.is_empty() || boost_factor == 0f32 {
            return scored_paths;
        }

        // Calculate the range of path lengths
        let path_lengths: Vec<usize> = scored_paths
            .iter()
            .map(|scored| scored.inner.len())
            .collect();
        let min_length = *path_lengths.iter().min().unwrap_or(&1);
        let max_length = *path_lengths.iter().max().unwrap_or(&1);

        // Only apply boost if there's a range in path lengths
        if max_length <= min_length {
            return scored_paths;
        }

        let length_range = (max_length - min_length) as f32;

        // Apply normalized boost to each path
        scored_paths
            .into_iter()
            .map(|scored_path| {
                let path_length = scored_path.inner.len();
                let normalized_length = (path_length - min_length) as f32 / length_range;
                // Boost shorter paths: 1.0 for shortest, 0.0 for longest
                let length_boost = 1.0 - normalized_length;
                let boosted_score = scored_path.score() * (1.0 + boost_factor * length_boost);
                Scored::new(scored_path.inner, boosted_score)
            })
            .collect()
    }

    /// Create a query matching the root operation types.
    fn root_type_query(&self) -> BooleanQuery {
        BooleanQuery::union(
            self.root_type_names
                .iter()
                .map(|name| {
                    let term = Term::from_field_text(self.raw_type_name_field, name);
                    Box::new(TermQuery::new(term, IndexRecordOption::Basic)) as Box<dyn Query>
                })
                .collect(),
        )
    }

    /// Create the query used to search for a given set of terms.
    fn query(&self, term_groups: &TermGroups) -> BooleanQuery {
        let mut clauses: Vec<Box<dyn Query>> = term_groups
            .keys()
            .flatten()
            .flat_map(|token| self.token_queries(token))
            .collect();
        clauses.push(Box::new(
            self.root_field_query(term_groups.values().flatten()),
        ));
        BooleanQuery::union(clauses)
    }

    /// Create a query matching the types that match a term: those with every token of the term,
    /// and those returned by a root field with one of its names.
    fn term_query(&self, tokens: &[String], names: &BTreeSet<String>) -> BooleanQuery {
        let mut clauses: Vec<Box<dyn Query>> = vec![Box::new(self.root_field_query(names))];
        if !tokens.is_empty() {
            clauses.push(Box::new(BooleanQuery::intersection(
                tokens
                    .iter()
                    .map(|token| {
                        Box::new(BooleanQuery::union(self.token_queries(token))) as Box<dyn Query>
                    })
                    .collect(),
            )));
        }
        BooleanQuery::union(clauses)
    }

    /// Create a query matching the types returned by a root field with one of the lowercased
    /// names.
    fn root_field_query<'a>(&self, names: impl IntoIterator<Item = &'a String>) -> BooleanQuery {
        BooleanQuery::union(
            names
                .into_iter()
                .map(|name| {
                    let term = Term::from_field_text(self.root_fields_field, name);
                    Box::new(TermQuery::new(term, IndexRecordOption::Basic)) as Box<dyn Query>
                })
                .collect(),
        )
    }

    /// Create a query for a token in each of the text fields.
    fn token_queries(&self, token: &str) -> Vec<Box<dyn Query>> {
        [
            self.type_name_field,
            self.description_field,
            self.fields_field,
        ]
        .into_iter()
        .map(|field| {
            let term = Term::from_field_text(field, token);
            Box::new(TermQuery::new(term, IndexRecordOption::Basic)) as Box<dyn Query>
        })
        .collect()
    }

    /// Split a term into the tokens the index holds.
    fn tokens(&self, term: &str) -> Vec<String> {
        let mut text_analyzer = self.text_analyzer.clone();
        let expanded = expand_identifiers(term);
        let mut tokens = Vec::new();
        text_analyzer
            .token_stream(&expanded)
            .process(&mut |token| tokens.push(token.text.clone()));
        tokens
    }
}

/// The search terms as lowercased text, grouped by their tokens. Terms with the same tokens are
/// one term, so a repeated term or another form of it counts once. Each still names its own root
/// field.
type TermGroups = BTreeMap<Vec<String>, BTreeSet<String>>;

/// A schema type matching the search terms
struct TypeMatch {
    name: String,
    relevance: Relevance,
    score: f32,
}

/// How relevant a matching type or a path to it is, apart from its score. Pinned ones rank
/// first, then those matching more terms, and unpinned root types last.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Relevance {
    /// Whether a root field named like one of the terms returns the type. For a path, whether
    /// the path goes through that field.
    pinned: bool,

    /// Whether the type isn't a root operation type. A root type lists every root field, so it
    /// matches most terms, but its bare path leads to no specific type.
    specific: bool,

    /// The number of terms the type matches
    coverage: usize,
}

/// Splits a reference the index stores (`Type`, `Type#field` or `Type#field#Arg,Arg`) into the
/// referencing type, its field and the types of the field's arguments.
fn parse_reference(reference: &str) -> (&str, Option<Name>, Vec<Name>) {
    let mut parts = reference.splitn(3, '#');
    let type_name = parts.next().unwrap_or(reference);
    let field_name = parts.next().map(Name::new_unchecked);
    let field_args = parts
        .next()
        .into_iter()
        .flat_map(|args| args.split(','))
        .map(|arg| Name::new_unchecked(arg.trim()))
        .collect();
    (type_name, field_name, field_args)
}

/// Orders paths best first, as [`SchemaIndex::search`] describes. Each path comes with the index
/// of the type it leads to and its relevance.
fn rank_paths(
    paths: impl IntoIterator<Item = ((usize, Relevance), Scored<PathNode>)>,
) -> Vec<Scored<PathNode>> {
    // Number each type's paths from its best (0) to its worst, pinned paths being the best
    let mut path_counts: HashMap<usize, usize> = HashMap::new();
    paths
        .into_iter()
        .sorted_by(|((_, a), a_path), ((_, b), b_path)| {
            b.pinned.cmp(&a.pinned).then_with(|| b_path.cmp(a_path))
        })
        .map(|((type_index, relevance), path)| {
            let count = path_counts.entry(type_index).or_default();
            let rank = *count;
            *count += 1;
            ((relevance, Reverse(rank)), path)
        })
        .sorted_by(|(a_key, a_path), (b_key, b_path)| {
            b_key.cmp(a_key).then_with(|| b_path.cmp(a_path))
        })
        .map(|(_, path)| path)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use insta::assert_snapshot;
    use rstest::{fixture, rstest};

    const TEST_SCHEMA: &str = include_str!("testdata/schema.graphql");

    #[fixture]
    fn schema() -> Valid<Schema> {
        Schema::parse(TEST_SCHEMA, "schema.graphql")
            .expect("Failed to parse test schema")
            .validate()
            .expect("Failed to validate test schema")
    }

    #[rstest]
    fn search(schema: Valid<Schema>) {
        let search = SchemaIndex::new(
            &schema,
            OperationType::Query | OperationType::Mutation,
            15_000_000,
        )
        .unwrap();

        let results = search
            .search(vec!["dimensions".to_string()], Options::default())
            .unwrap();

        assert_snapshot!(
            results
                .iter()
                .take(10)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    #[rstest]
    fn search_interface_implementer_fields(schema: Valid<Schema>) {
        let search = SchemaIndex::new(
            &schema,
            OperationType::Query | OperationType::Mutation,
            15_000_000,
        )
        .unwrap();

        let results = search
            .search(vec!["username".to_string()], Options::default())
            .unwrap();

        assert!(
            !results.is_empty(),
            "Should find results for 'username' field"
        );

        let paths: Vec<String> = results.iter().map(ToString::to_string).collect();
        let found_user = paths.iter().any(|p| p.contains("User"));

        assert!(
            found_user,
            "Should find User type when searching for username field (User implements Node).\nFound paths:\n{}",
            paths.join("\n")
        );

        let results = search
            .search(vec!["analytics".to_string()], Options::default())
            .unwrap();

        assert!(
            !results.is_empty(),
            "Should find results for 'analytics' field"
        );

        let paths: Vec<String> = results.iter().map(ToString::to_string).collect();
        let found_post = paths.iter().any(|p| p.contains("Post"));

        assert!(
            found_post,
            "Should find Post type when searching for 'analytics' field (which only exists on Post, not on Node/Content interfaces).\nFound paths:\n{}",
            paths.join("\n")
        );
    }

    #[rstest]
    fn search_camel_case_splitting(schema: Valid<Schema>) {
        let search = SchemaIndex::new(
            &schema,
            OperationType::Query | OperationType::Mutation,
            15_000_000,
        )
        .unwrap();

        // Searching "post" should match camelCase identifiers like PostAnalytics and UpdatePostInput
        // via word-boundary splitting (e.g. PostAnalytics -> "post analytics")
        let results = search
            .search(vec!["post".to_string()], Options::default())
            .unwrap();

        let paths: Vec<String> = results.iter().map(ToString::to_string).collect();
        let has_post_analytics = paths.iter().any(|p| p.contains("PostAnalytics"));
        let has_update_post_input = paths.iter().any(|p| p.contains("UpdatePostInput"));

        assert!(
            has_post_analytics,
            "Should find PostAnalytics when searching for 'post' (camelCase split).\nFound paths:\n{}",
            paths.join("\n")
        );
        assert!(
            has_update_post_input,
            "Should find UpdatePostInput when searching for 'post' (camelCase split).\nFound paths:\n{}",
            paths.join("\n")
        );
    }

    #[rstest]
    fn search_camel_case_query_term(schema: Valid<Schema>) {
        let search = SchemaIndex::new(
            &schema,
            OperationType::Query | OperationType::Mutation,
            15_000_000,
        )
        .unwrap();

        // Searching "CreatePost" should also work via camelCase splitting of the query term
        let results = search
            .search(vec!["CreatePost".to_string()], Options::default())
            .unwrap();

        let paths: Vec<String> = results.iter().map(ToString::to_string).collect();
        let has_post = paths.iter().any(|p| p.contains("Post"));

        assert!(
            has_post,
            "Should find Post-related types when searching for 'CreatePost' (query term camelCase split).\nFound paths:\n{}",
            paths.join("\n")
        );
    }

    #[rstest]
    fn search_camel_case_in_description(schema: Valid<Schema>) {
        let search = SchemaIndex::new(
            &schema,
            OperationType::Query | OperationType::Mutation,
            15_000_000,
        )
        .unwrap();

        // Tag's description contains "createPost", so searching "post" should match via
        // camelCase splitting of the description at index time.
        let results = search
            .search(vec!["post".to_string()], Options::default())
            .unwrap();

        let paths: Vec<String> = results.iter().map(ToString::to_string).collect();
        assert!(
            paths.iter().any(|p| p.contains("Tag")),
            "Should find Tag when searching for 'post' (camelCase in description).\nFound paths:\n{}",
            paths.join("\n")
        );
    }

    #[fixture]
    fn moderation_index() -> SchemaIndex {
        let schema = Schema::parse_and_validate(
            include_str!("testdata/moderation.graphql"),
            "moderation.graphql",
        )
        .unwrap();
        SchemaIndex::new(
            &schema,
            OperationType::Query | OperationType::Mutation,
            15_000_000,
        )
        .unwrap()
    }

    fn top_paths(index: &SchemaIndex, terms: &[&str], count: usize) -> Vec<String> {
        index
            .search(terms.iter().map(ToString::to_string), Options::default())
            .unwrap()
            .iter()
            .take(count)
            .map(|path| path.inner.to_string())
            .collect()
    }

    #[rstest]
    fn search_ranks_each_type_before_second_paths(moderation_index: SchemaIndex) {
        // Post and PostModerationStatus have three paths each and the highest scores, but they
        // don't push the moderatePost mutation out of the top five
        assert_snapshot!(
            top_paths(&moderation_index, &["post", "moderation"], 5).join("\n"),
            @"
        Query -> post(ID) -> Post
        Query -> moderationStatuses -> PostModerationStatus
        Mutation -> moderatePost(ModeratePostInput) -> ModeratePostPayload
        Query -> viewer -> Viewer
        Query -> moderationQueue -> Post -> moderationStatus -> PostModerationStatus
        "
        );
    }

    #[rstest]
    #[case::exact("moderatePost")]
    #[case::other_case("MODERATEPOST")]
    fn search_pins_types_returned_by_a_field_named_like_a_term(
        moderation_index: SchemaIndex,
        #[case] term: &str,
    ) {
        assert_eq!(
            top_paths(&moderation_index, &[term, "status"], 1),
            ["Mutation -> moderatePost(ModeratePostInput) -> ModeratePostPayload"]
        );
    }

    #[rstest]
    fn search_ranks_types_matching_every_term_first(moderation_index: SchemaIndex) {
        // Moderator matches "moderate" but not "post", so it ranks after Viewer, which matches
        // both terms with a lower score
        let paths = top_paths(&moderation_index, &["moderate", "post"], usize::MAX);
        let last_viewer = paths.iter().rposition(|path| path.ends_with("-> Viewer"));
        let first_moderator = paths.iter().position(|path| path.ends_with("-> Moderator"));
        assert!(
            last_viewer < first_moderator,
            "Expected the Viewer paths before the Moderator paths.\nFound paths:\n{}",
            paths.join("\n")
        );
    }

    #[rstest]
    fn search_ranks_bare_root_paths_last(moderation_index: SchemaIndex) {
        // Query and Mutation list fields named after both terms, but their bare paths lead to no
        // specific type
        let paths = top_paths(&moderation_index, &["post", "moderation"], usize::MAX);
        let first_root = paths
            .iter()
            .position(|path| !path.contains("->"))
            .unwrap_or(paths.len());
        assert!(
            paths[first_root..].iter().all(|path| !path.contains("->")),
            "Expected only bare root paths after the first one.\nFound paths:\n{}",
            paths.join("\n")
        );
    }

    fn index_for(sdl: &str) -> SchemaIndex {
        let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
        SchemaIndex::new(
            &schema,
            OperationType::Query | OperationType::Mutation,
            15_000_000,
        )
        .unwrap()
    }

    #[test]
    fn search_ranks_bare_root_paths_after_second_paths() {
        // Neither type matches the whole term, so both match no terms
        let index =
            index_for("type Query { first: Alpha second: Alpha } type Alpha { alpha: String }");
        let paths = top_paths(&index, &["alphaBeta"], usize::MAX);
        assert_eq!(paths.last().map(String::as_str), Some("Query"));
    }

    #[test]
    fn search_ranks_types_matching_every_term_even_with_the_lowest_score() {
        // Hundreds of short descriptions match one term each and score higher than the one long
        // description matching both
        let mut sdl = String::from("type Query { both: Both");
        for i in 0..MAX_CANDIDATES {
            sdl.push_str(&format!(" a{i}: A{i} b{i}: B{i}"));
        }
        sdl.push_str(" }\n");
        for i in 0..MAX_CANDIDATES {
            sdl.push_str(&format!(
                "\"\"\"alpha\"\"\" type A{i} {{ id: ID }}\n\"\"\"beta\"\"\" type B{i} {{ id: ID }}\n"
            ));
        }
        sdl.push_str(&format!(
            "\"\"\"alpha beta {}\"\"\" type Both {{ id: ID }}\n",
            "filler ".repeat(1000)
        ));
        let index = index_for(&sdl);
        assert_eq!(
            top_paths(&index, &["alpha", "beta"], 1),
            ["Query -> both -> Both"]
        );
    }

    #[rstest]
    #[case::more_fields_than_paths_per_type(
        "type Query { findPerson(id: ID!): User me: User featured: User friend: User }
        type User { id: ID }",
        "findPerson",
        "Query -> findPerson(ID) -> User"
    )]
    #[case::named_field_declared_last(
        "type Query { other: Payload moderatePost: Payload } type Payload { ok: Boolean }",
        "moderatePost",
        "Query -> moderatePost -> Payload"
    )]
    #[case::named_field_declared_first(
        "type Query { moderatePost: Payload other: Payload } type Payload { ok: Boolean }",
        "moderatePost",
        "Query -> moderatePost -> Payload"
    )]
    #[case::returning_a_root_type(
        "type Query { other: Mutation peer: Other } type Mutation { foo: Alpha }
        type Alpha { id: ID } type Other { id: ID }",
        "other",
        "Query -> other -> Mutation"
    )]
    #[case::through_a_root_type_another_root_field_returns(
        "type Query { other: Mutation first: Payload second: Payload third: Payload }
        type Mutation { target: Payload } type Payload { id: ID }",
        "target",
        "Query -> other -> Mutation -> target -> Payload"
    )]
    fn search_ranks_the_path_through_a_root_field_named_like_a_term_first(
        #[case] sdl: &str,
        #[case] term: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(top_paths(&index_for(sdl), &[term], 1), [expected]);
    }

    #[test]
    fn search_does_not_pin_types_returned_by_other_fields_named_like_a_term() {
        // AstronautStatus is returned by a field named `status`, but matches only that term
        let index = index_for(
            "type Query { launches: [Launch] astronauts: [Astronaut] }
            type Launch { status: LaunchStatus }
            type Astronaut { status: AstronautStatus }
            enum LaunchStatus { GO }
            enum AstronautStatus { ACTIVE }",
        );
        assert_snapshot!(
            top_paths(&index, &["launch", "status"], usize::MAX).join("\n"),
            @"
        Query -> launches -> Launch -> status -> LaunchStatus
        Query -> launches -> Launch
        Query -> astronauts -> Astronaut -> status -> AstronautStatus
        Query -> astronauts -> Astronaut
        Query
        "
        );
    }

    #[test]
    fn search_counts_root_fields_named_like_a_term_as_matches() {
        // One matches `gamma` in its own field as well, but Both is returned for two terms
        let index = index_for(
            "type Query { alpha: Both beta: Both gamma: One }
            type Both { id: ID } type One { gamma: String }",
        );
        let paths = top_paths(&index, &["alpha", "beta", "gamma"], 1);
        assert!(
            paths.iter().all(|path| path.ends_with("-> Both")),
            "Expected a path to Both first.\nFound paths:\n{}",
            paths.join("\n")
        );
    }

    #[rstest]
    #[case::same_text(["alpha", "alpha", "beta"])]
    #[case::different_case(["alpha", "ALPHA", "beta"])]
    #[case::different_form(["alpha", "alphas", "beta"])]
    #[case::surrounding_whitespace(["alpha", " alpha", "beta"])]
    fn search_counts_a_repeated_term_once(#[case] terms: [&str; 3]) {
        // Beta has the higher score, so Alpha comes first only if `alpha` counts twice
        let index = index_for(&format!(
            "type Query {{ first: Alpha second: Beta }}
            \"\"\"alpha {}\"\"\" type Alpha {{ id: ID }}
            \"\"\"beta\"\"\" type Beta {{ id: ID }}",
            "filler ".repeat(100)
        ));
        assert_eq!(top_paths(&index, &terms, 1), ["Query -> second -> Beta"]);
    }

    #[test]
    fn search_counts_terms_with_different_tokens_separately() {
        // `fooBar` splits into `foo` and `bar`, so it isn't `foobar` repeated. Beta has the
        // higher score, so Alpha comes first only if both count.
        let index = index_for(&format!(
            "type Query {{ first: Alpha second: Beta }}
            \"\"\"foo bar foobar {}\"\"\" type Alpha {{ id: ID }}
            \"\"\"beta\"\"\" type Beta {{ id: ID }}",
            "filler ".repeat(100)
        ));
        assert_eq!(
            top_paths(&index, &["fooBar", "foobar", "beta"], 1),
            ["Query -> first -> Alpha"]
        );
    }

    #[test]
    fn search_pins_a_root_field_named_like_a_term_with_the_tokens_of_another() {
        // `posts` has the same token as `post`, but only `posts` names the root field
        let index = index_for(
            "type Query { posts: Payload other: Other } type Payload { id: ID }
            \"\"\"post\"\"\" type Other { id: ID }",
        );
        assert_eq!(
            top_paths(&index, &["post", "posts"], 1),
            ["Query -> posts -> Payload"]
        );
    }

    #[test]
    fn search_considers_as_many_types_as_max_type_matches() {
        let count = MAX_CANDIDATES + 50;
        let fields: String = (0..count).map(|i| format!(" a{i}: A{i}")).collect();
        let types: String = (0..count)
            .map(|i| format!("\"\"\"alpha\"\"\" type A{i} {{ id: ID }}\n"))
            .collect();
        let index = index_for(&format!("type Query {{{fields} }}\n{types}"));
        let options = Options {
            max_type_matches: count,
            ..Options::default()
        };
        let paths = index.search(["alpha".to_string()], options).unwrap();
        assert_eq!(paths.len(), count);
    }

    #[rstest]
    #[case::pascal_case("CreatePostInput", "create post input")]
    #[case::camel_case("createPost", "create post")]
    #[case::camel_case_multi("getUserById", "get user by id")]
    #[case::pascal_compound("PostConnection", "post connection")]
    #[case::uppercase_run("HTMLParser", "html parser")]
    #[case::single_word("post", "post")]
    #[case::acronym("ID", "id")]
    #[case::snake_case_input("get_user_by_id", "get user by id")]
    #[case::with_colon_separator("fieldName: TypeName", "field name: type name")]
    #[case::with_comma_separator("firstName, lastName", "first name, last name")]
    fn expand_identifiers_splits_at_word_boundaries(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(expand_identifiers(input), expected);
    }
}
