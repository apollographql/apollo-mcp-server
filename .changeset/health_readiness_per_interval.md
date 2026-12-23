---
default: patch
---

# Count readiness rejections per sampling interval

Readiness rejections are now counted per sampling interval instead of accumulating across intervals, so the server reports unready only when more than `readiness.allowed` rejections arrive within one `readiness.interval.sampling`. Rejections that arrive while the server is unready are still discarded, so they don't start another unready period.
