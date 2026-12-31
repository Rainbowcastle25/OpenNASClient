# OpenNAS Client (provisional name)

A privacy-first, open-source client for backing up photos, videos and files to a NAS you own, over standard **WebDAV/HTTPS**. The apps can also open and save copies of files that are already on the NAS. The project has Linux, Windows, and Android apps (Tauri 2), an iOS/iPadOS app (SwiftUI), and an [OpenNAS companion](docs/development/companion.md) that serves WebDAV and handles device pairing.

- No cloud account, no telemetry, no ads, no subscription.
- Backups are **verified**: an item counts as backed up only after its bytes are read back from the NAS and their SHA-256 matches the original.
- The client never deletes your originals and never silently overwrites files on the NAS.

**Status:** pre-release. On Android 11 and newer, OpenNAS pairs with the OpenNAS companion for manual file backup and verified restore. Follow the [Android release checklist](docs/release/google-play.md), [roadmap](ROADMAP.md), and [verification log](PROGRESS.md) for release status.

## Layout
- `crates/`: shared Rust engine (`core`, `protocol`, `storage`, `backup`)
- `apps/`: Tauri workspace for desktop and Android, and the SwiftUI iOS app
- `companion/`: the OpenNAS companion container
- `tests/`: integration, security and backup-restore suites against an isolated Docker WebDAV server
- `docs/`: architecture, ADRs, security, development guides

## Development
See [AGENTS.md](AGENTS.md) for commands and conventions, and [docs/development](docs/development) for setup.

## License
Apache License 2.0 (provisional). See [LICENSE](LICENSE).
