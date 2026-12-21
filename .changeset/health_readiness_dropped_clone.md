---
default: patch
---

# Fix readiness never reporting unready

The readiness probe now keeps sampling after startup and between requests. Previously, dropping a health-check handle stopped the shared sampler, so the probe kept returning HTTP 200.
