---
default: patch
---

# Match app resource reads on the whole URI, not only its path

`resources/read` chose an app by the path of the requested URI alone. A request for `ui://other/records` returned the widget that the server lists as `ui://widget/records#<hash>`. The server now compares the scheme, host, path and query, and returns "resource not found" for any other URI. The fragment is still ignored, so a client can send a stale hash or none.
