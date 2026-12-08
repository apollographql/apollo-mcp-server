---
default: patch
---

# Publish SHA-256 checksums with each release

Each GitHub release now includes a `sha256sums.txt` asset that lists the SHA-256 checksum of every other release asset. To verify a download, run `sha256sum --check --ignore-missing sha256sums.txt` in the folder that has the downloaded files and `sha256sums.txt`.
