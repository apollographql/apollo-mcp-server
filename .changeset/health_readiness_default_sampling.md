---
default: patch
---

# Default the readiness sampling interval when only `unready` is set

The readiness sampler now uses 5 seconds when you omit `health_check.readiness.interval.sampling`. If you set it to `0s`, the health check logs a warning and uses the same default.
