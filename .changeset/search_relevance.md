---
default: minor
---

# Improve the relevance of `search` results

The `search` tool returned 5 paths, and a type could take up to 3 of them. So a few common types could fill every slot and hide the type the model was looking for. Now the tool ranks results like this:

- Each matching type gets one path before any type gets a second one.
- Types that match every search term rank above types that match only some of them.
- If a field has the same name as a search term (case is ignored), the type that field returns ranks first. For example, the term `moderatePost` puts `ModeratePostPayload` at the top.

Two new options set the size of the results:

```yaml
introspection:
  search:
    enabled: true
    max_results: 5 # paths to matching types in each result
    max_paths_per_type: 3 # paths to each matching type
```
