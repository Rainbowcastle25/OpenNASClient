# ADR-0001: Rust core with native shells, monorepo

Status: Accepted (2026-12-06)

## Context
The client targets Linux and Windows (desktop) and iOS/iPadOS, with Android deferred. Backup correctness (the state machine, retries, verification, conflict handling) must behave the same on every platform. OS integrations (PhotoKit, Keychain, background execution) are only reliable through native APIs.

## Decision
- Keep one Cargo workspace with `crates/{core,protocol,storage,backup}`. `crates/mobile-bindings` is added in Phase 3, when it has real content.
- Desktop: Tauri 2. The Rust host links `opennas-backup` directly and runs transfers in-process.
- iOS: native SwiftUI over UniFFI bindings. The Rust engine owns state and planning. Swift owns PhotoKit, Keychain and OS background transfers, and reports outcomes back (the "external executor", see overview).
- Rust edition 2024, toolchain pinned in `rust-toolchain.toml`. `unsafe_code = "forbid"` at workspace level.

## Consequences
- Platform UIs contain no backup business logic. They call engine APIs.
- Engine APIs must be value-typed and FFI-friendly: no trait objects or callbacks that carry credentials across FFI.
- Android can reuse the same engine later through UniFFI Kotlin.
