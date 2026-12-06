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
