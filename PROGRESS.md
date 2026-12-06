# Progress log

Record **actual** command output summaries. Never record expected results as actual.

## Environment and verification status
| Item | Status |
| --- | --- |
| Local Linux build/tests | see latest entry |
| Hosted GitHub Actions CI | **Unverified**. Nothing pushed (pushing needs owner authorization) |
| iOS simulator | Not started (Phase 3) |
| Physical device / real NAS | Not started (Gate D) |

## 2026-12-06: Phase 0 (Opus)
- Inspected the repo: it had only an initial README. Public GitHub repo, so standard hosted runners are free.
- Wrote the architecture overview, backup state machine, threat model v0, ADRs 0001–0008, AGENTS.md, README, SECURITY.md, APPLE_SETUP.md, ROADMAP, TASKS (GA-1) and the tech-debt register.
- iOS feasibility (ADR-0005): the PhotoKit background upload (`PHAssetResourceUploadJob`, iOS 26.1+, new extension protocol in iOS 27) accepts an arbitrary runtime `URLRequest`, and Nextcloud already uses it for WebDAV PUT. Bytes can't be transformed. The jobs must be acknowledged. The `BackgroundUploadURLBase` key was **not found** in public sources (open question). Self-signed TLS pinning won't apply to OS-managed transfers (major Gate D risk).
- Gate A delegated to GPT Sol (GA-1).

## 2026-12-06: GA-1 implementation (Sol)

Local verification used Rust 1.100.0 through mise and Docker Compose 5.8.1.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed without warnings. |
| `cargo test --locked` | 6 unit tests passed, including all 81 state pairs. 0 failed, 0 ignored. 0 doctests. |
| `cargo deny check` | Advisories, bans, licenses and sources passed with development dependencies included. Warnings for duplicate `base64` and `windows-sys` versions and unused `BSD-2-Clause` and `Zlib` allowances. |
| `scripts/webdav-test-env.sh test` | 8 passed, 0 failed, 0 ignored. Apache httpd 2.4.71 reported healthy on `127.0.0.1:8443`. |
| `scripts/webdav-test-env.sh down` | Passed. The WebDAV container and network were removed. |
| `actionlint` (1.7.8) | Passed. |
| `bash -n scripts/webdav-test-env.sh` and `docker compose config -q` | Passed. |
| `git status --short` after the implementation commits | Only the unrelated untracked `docs/architecture/engine-contracts.md` was present. |

Apache returned HTTP 412 for `MOVE` with `Overwrite: F` and for `PUT` with `If-None-Match: *` when the target already existed. GET verified the original destination bytes after both requests and the original source bytes after MOVE. The second user could access its own DAV root and Apache returned 401 for `opennas-test` on that root. OpenSSL verified the server certificate for both `localhost` and `127.0.0.1`.

CI prints Apache logs on every integration failure. In keeping with ADR-0008, only manual runs upload them as a three-day artifact. Hosted Linux and Windows jobs and Gate A sign-off are pending.

## 2026-12-06: Gate A sign-off (Opus review)
- Reviewed GA-1 commits dd064c5..d012f58. All four action SHAs match their tags through the GitHub API. No TLS bypass and no ignored tests.
- Re-ran independently: clippy `-D warnings` was clean. `cargo test --locked`: 6 passed. `scripts/webdav-test-env.sh test`: 8 passed, 0 ignored.
- **Gate A: PASSED locally.** Hosted CI is still unverified (TD-1).
- P1-1 (core domain types) delegated to Sol.
