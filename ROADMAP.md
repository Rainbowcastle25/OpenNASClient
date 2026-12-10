# Roadmap

| Phase / Gate | Scope | Status |
| --- | --- | --- |
| Phase 0 | Architecture, threat model, ADRs, AGENTS.md, iOS feasibility research | Done (desk research; device risks open) |
| **Gate A** | Workspace, lint/test/deny tooling, Docker WebDAV (HTTPS), core CI | Passed locally (hosted CI unverified) |
| Phase 1 | Core types, SQLite storage, WebDAV transport | Done |
| Phase 2 | Backup engine: queue, retry, recovery, verification, conflicts, restore, external executor | Done |
| **Gate B** | Full integration suite 100% green (see the project brief, items 1–7) | **Passed locally 2026-12-06** (hosted CI unverified) |
| Phase 3 | UniFFI Swift bindings, Tauri desktop app (Svelte 5), SwiftUI app, unsigned simulator CI | Built; hosted CI green on Linux, Windows and macOS |
| **Gate C** | End-to-end desktop + simulator validation | Partial (iOS simulator E2E not automated yet) |
| Gate D | Physical iPhone/iPad + real UGREEN NAS validation (after the user gets an Apple Developer account) | Post-finals |

## Deferred (don't scaffold)
Android, macOS app packaging, optional Rust NAS server, SMB/SFTP/custom HTTPS API, AI search/faces/doc indexing, transcoding, multi-user admin, end-to-end encryption at rest.
