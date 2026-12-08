---
default: patch
---

# Add titles to the built-in tools

The built-in tools (`execute`, `execute_query`, `execute_mutation`, `introspect`, `search`, `validate`, and `explorer`) now have a human-readable title, such as "Search GraphQL schema". MCP clients show it in place of the tool name, and app directories that require a title on every tool accept these tools. The title is set in both the tool's `title` and `annotations.title`, so older clients show it too.
