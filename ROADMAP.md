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
| Phase 4 | NAS companion container (pairing + own WebDAV, ADR-0011) and desktop paste-link pairing | Built (P4-1 to P4-4), Sol High approved review fixes |
| **Gate P** | Pairing end-to-end suite 100% green in hosted CI (no ignored tests); existing suites still green | **Passed 2026-12-10** on PR #7 (13/13 local and hosted). Review fixes added a regression, with 14/14 passing twice locally. Hosted CI for the fixes is pending. |
| Gate D | Physical iPhone/iPad + real UGREEN NAS validation, with both plain UGOS WebDAV and the companion | Ready to start once test builds are out. The owner's Apple account is active |
| Phase 5 | Android build of the Tauri app (ADR-0012): Keystore secrets, paste-link pairing, manual picker backup and restore, Play internal testing | Release candidate in [PR #8](https://github.com/Rainbowcastle25/OpenNASClient/pull/8). Play upload, physical device validation and reviewer access tracked in the [release checklist](docs/release/google-play.md). |
| Phase 6 | Open and save NAS files on every app, iPhone paste-link pairing, TestFlight pipeline (ADR-0013) | Built in [PR #13](https://github.com/Rainbowcastle25/OpenNASClient/pull/13). Store setup and device tests are the owner's ([Play](docs/release/google-play.md), [TestFlight](docs/release/testflight.md)). |

## Next phases (after Gate P)
iPhone QR pairing, a system-trust answer for iPhone background uploads to the companion, built-in remote access (needs its own ADR), an in-app manual-connect form replacing `--save-credentials`, GHCR publishing with signatures, a UGOS App Center listing, and a signed desktop auto-updater.

## Deferred (don't scaffold)
Native Android (Kotlin) app and Android background photo backup, macOS app packaging, SMB/SFTP, a custom file API (the companion serves standard WebDAV only), AI search/faces/doc indexing, transcoding, multi-user admin, end-to-end encryption at rest.
