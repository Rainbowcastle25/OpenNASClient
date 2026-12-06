# OpenNAS Client (provisional name)

A privacy-first, open-source client for backing up photos, videos and files to a NAS you own, over standard **WebDAV/HTTPS**. Initial targets are Linux and Windows (Tauri 2) and iOS/iPadOS (SwiftUI). The first test device is a UGREEN NAS. The client doesn't use vendor software, so it also works with Synology, QNAP, TrueNAS or any standards-compliant WebDAV server.

- No cloud account, no telemetry, no ads, no subscription.
- Backups are **verified**: an item counts as backed up only after its bytes are read back from the NAS and their SHA-256 matches the original.
- The client never deletes your originals and never silently overwrites files on the NAS.

**Status:** early development (Phase 0 / Gate A). Not usable yet. See [ROADMAP.md](ROADMAP.md) and [PROGRESS.md](PROGRESS.md).

## Layout
- `crates/`: shared Rust engine (`core`, `protocol`, `storage`, `backup`)
- `apps/`: desktop (Tauri) and iOS apps (after Gate B)
- `tests/`: integration, security and backup-restore suites against an isolated Docker WebDAV server
- `docs/`: architecture, ADRs, security, development guides

## Development
See [AGENTS.md](AGENTS.md) for commands and conventions, and [docs/development](docs/development) for setup.

## License
Apache License 2.0 (provisional). See [LICENSE](LICENSE).
