# Getting started

## Prerequisites

- Rust 1.100.0 with rustfmt and Clippy. Rustup reads the toolchain pin at the repository root. With mise, run Cargo commands as `mise x rust@1.100.0 -- cargo …` if the Cargo shim has no selected version.
- `cargo-deny`, installed with `cargo install --locked cargo-deny`.
- Bash, Docker with Compose v2, and OpenSSL 3 for the WebDAV integration suite.

## Local checks

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked
cargo deny check
scripts/webdav-test-env.sh test
scripts/webdav-test-env.sh down
```

`cargo test --locked` runs the default workspace members. The WebDAV integration suite lives in a separate workspace member and requires the fixture below.

Run `cargo test --locked -p opennas-core --all-features` to also exercise async streaming hashing and the manual test clock.

Validate `ServerConfig` before passing its `base_url` to `RemotePath::to_url`. Pass the original server href to `RemotePath::from_href`, which checks its path segments before URL parsing can normalize them. It returns `Ok(None)` for the base collection.

## WebDAV fixture

`scripts/webdav-test-env.sh test` starts Apache httpd over HTTPS on `127.0.0.1:8443`, waits for a verified TLS connection to return the Basic auth challenge, and runs the transport, backup and Gate B tests. It leaves the service up for inspection. Run `scripts/webdav-test-env.sh down` when finished. [Gate B test map](gate-b.md)

The fixture reads its development CA and server certificates from `target/webdav-test/tls/`. The script generates these files locally when they are missing or expired. The server certificate covers both `localhost` and `127.0.0.1`. The smoke tests use the generated CA directly. Keep it out of the system trust store.

The two DAV roots share a 64 MiB tmpfs. Starting the fixture recreates the container and clears those roots. Apache's default request body limit applies. Basic auth uses these fixed synthetic credentials:

| DAV root | Username | Password |
| --- | --- | --- |
| `/dav/test/` | `opennas-test` | `opennas-test-password` |
| `/dav/other/` | `opennas-other` | `opennas-other-password` |

To run an individual smoke test against the fixture:

```bash
scripts/webdav-test-env.sh up
eval "$(scripts/webdav-test-env.sh env)"
cargo test -p opennas-integration-tests --locked move_overwrite_f_rejects_existing_destination
scripts/webdav-test-env.sh down
```

On a CI failure, the integration job prints the server logs before teardown. Manual workflow runs also retain the failure logs as a three-day artifact.
