---
default: minor
---

# Improve the relevance of `search` results

The `search` tool returned 5 paths, and a type could take up to 3 of them. So a few common types could fill every slot and hide the type the model was looking for. Now the tool ranks results like this:

1. If a field of a root type such as `Query` or `Mutation` has the same name as a search term (case is ignored), the path through that field ranks first. For example, the term `moderatePost` puts `Mutation -> moderatePost -> ModeratePostPayload` at the top.
2. Types that match more search terms rank above types that match fewer. A root type such as `Query` on its own ranks last, because it leads to no specific type.
3. Among types that match the same number of terms, each type gets one path before any type gets a second one.

The tool now rejects a call with more than 50 search terms.

Two new options set the size of the results:

```yaml
introspection:
  search:
    enabled: true
    max_results: 5 # paths to matching types in each result
    max_paths_per_type: 3 # paths to each matching type
```
