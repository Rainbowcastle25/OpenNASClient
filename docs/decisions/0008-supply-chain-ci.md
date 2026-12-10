# ADR-0008: Supply chain and CI policy

Status: Accepted (2026-12-06)

## Decision
- Commit `Cargo.lock`. Use `cargo-deny` (advisories from RustSec, a license allowlist compatible with Apache-2.0, bans on duplicate major versions as warnings, crates.io as the only source) instead of separate `cargo-audit` and license tools.
- GitHub Actions: public repo, standard GitHub-hosted runners only (`ubuntu-24.04`, `windows-2025`, `macos-15` for iOS later). `permissions: contents: read` at workflow level. Third-party actions pinned to full commit SHAs with a version comment. `concurrency` group per workflow+ref with `cancel-in-progress: true`. Path filters on every workflow. Explicit `timeout-minutes` on every job. No `pull_request_target`.
- Windows and macOS jobs never become required checks.
- Artifacts upload only on `workflow_dispatch` or tags, with `retention-days: 1` for dev binaries and `3` for diagnostics.
- Dependabot runs monthly for `cargo`, `github-actions` and (later) `npm`.

## Dependency policy
New dependencies need a one-line justification in the PR. Prefer RustSec-clean, widely used crates: tokio, reqwest (rustls), rusqlite, sha2, serde, thiserror, tracing, quick-xml, uuid, time, url, percent-encoding, unicode-normalization, tokio-util. No crates with `unsafe`-heavy custom crypto.
