---
default: patch
---

# Fix readiness never reporting unready

The readiness probe now keeps sampling after startup and between requests. Previously, dropping a health-check handle stopped the shared sampler, so the probe kept returning HTTP 200.

Only server errors from tool execution count towards readiness. Client errors, such as calls to unknown tools and Rhai hook errors thrown with `INVALID_REQUEST`, don't.
