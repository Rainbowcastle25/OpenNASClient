# Roadmap

| Phase / Gate | Scope | Status |
| --- | --- | --- |
| Phase 0 | Architecture, threat model, ADRs, AGENTS.md, iOS feasibility research | Done (desk research; device risks open) |
| **Gate A** | Workspace, lint/test/deny tooling, Docker WebDAV (HTTPS), core CI | Passed locally (hosted CI unverified) |
| Phase 1 | Core types, SQLite storage, WebDAV transport | In progress (P1-1) |
| Phase 2 | Backup engine: queue, retry, recovery, verification, conflicts, restore, external executor | Not started |
| **Gate B** | Full integration suite 100% green (see the project brief, items 1–7) | Not started |
| Phase 3 | UniFFI Swift bindings, Tauri desktop app (Svelte 5), SwiftUI app, unsigned simulator CI | Blocked on Gate B |
| **Gate C** | End-to-end desktop + simulator validation | |
| Gate D | Physical iPhone/iPad + real UGREEN NAS validation (after the user gets an Apple Developer account) | Post-finals |

## Deferred (don't scaffold)
Android, macOS app packaging, optional Rust NAS server, SMB/SFTP/custom HTTPS API, AI search/faces/doc indexing, transcoding, multi-user admin, end-to-end encryption at rest.
