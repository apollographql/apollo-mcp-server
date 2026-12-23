---
default: minor
---

# Use rustls for outgoing HTTPS and stop bundling OpenSSL

The server now makes every outgoing HTTPS request with rustls. Before, it used OpenSSL on Linux, with a copy of OpenSSL 3.5.5 compiled into the binary, and the system TLS library on macOS and Windows. The binary no longer contains OpenSSL, so container scanners no longer report OpenSSL advisories such as CVE-2026-75803 for it.

The server still checks certificates against the trust store of the operating system. On Linux it reads the system CA bundle, or the paths in `SSL_CERT_FILE` and `SSL_CERT_DIR` when they are set.

Three things behave differently:

- rustls connects only with TLS 1.2 or 1.3.
- rustls is stricter than OpenSSL about malformed certificates, so a private CA or server certificate that OpenSSL accepted can now fail. If a connection that worked before fails after you upgrade, look at the certificate first.
- `transport.auth.tls.ca_cert` now trusts every certificate in the file. Before, the server trusted only the first one on Linux, and refused to start on macOS when the file had more than one.
