# ADR-0003: TLS trust model for self-hosted NAS

Status: Accepted (2026-12-06)

## Context
Home NAS devices often serve self-signed certificates or certificates for hostnames that don't match a LAN IP. Disabling validation is forbidden.

## Decision
- HTTP client: `reqwest` with `rustls` (no OpenSSL dependency, the same TLS stack on every platform). Roots come from the OS store via `rustls-platform-verifier`.
- **Pinned certificate mode:** if the OS rejects the chain, the UI shows the leaf certificate's SHA-256 fingerprint, subject and validity. The user may explicitly pin it. With a pin, a custom `ServerCertVerifier` accepts **only** a leaf whose SHA-256 fingerprint equals the pin (still checking validity dates and TLS signatures through rustls' handshake signature verification). Hostname mismatch is tolerated only in pinned mode, because the pin is stronger than the name.
- **Custom CA mode:** a user can import a PEM CA (for users running their own CA). This is also what the test suite uses, with a CA generated per run.
- `http://` is rejected. No code path sets `danger_accept_invalid_certs`, and CI greps for it.

## Consequences
- Certificate rotation on the NAS breaks a pin. The user sees an explicit "certificate changed" error and must re-confirm. This is intentional.
- Pinning requires a custom verifier. That is security-sensitive code (review at Sol High, up to 3 rounds).
