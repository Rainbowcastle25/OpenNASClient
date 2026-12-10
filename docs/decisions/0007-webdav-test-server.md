# ADR-0007: Isolated WebDAV test server: Apache httpd mod_dav

Status: Accepted (2026-12-06)

## Decision
`compose.yaml` runs `httpd:2.4` (pinned by digest) with `mod_dav`, `mod_dav_fs`, `mod_ssl` and `mod_auth_basic`:
- Bound to `127.0.0.1:8443` only. HTTPS only, using a CA and server cert generated per run by `scripts/webdav-test-env.sh` into `target/webdav-test/` (gitignored, never committed).
- Basic auth with synthetic users `opennas-test` and `opennas-other` (each with its own DAV root), with fixed, documented, non-secret test passwords. Real credentials are never used.
- DAV root on a size-limited `tmpfs` (64 MiB) so storage exhaustion (507) can be tested deterministically.
- Apache mod_dav is the reference WebDAV implementation. It writes PUTs to a temp file and renames, and it supports `Overwrite: F` and `If-None-Match`.

## Consequences
- UGREEN's own WebDAV server may differ. Gate D includes a compatibility checklist run against the real NAS by the user.
- A fault-injection proxy (in-process Rust test helper, not a container) simulates interruptions and corruption deterministically.
