# ADR-0011: NAS companion container and device pairing

Status: Accepted (2026-12-10, owner-approved)

## Context
Linking a NAS today needs `opennas-desktop --save-credentials <url> --pin <sha256>` and an openssl command to find the certificate fingerprint. The owner considers this unacceptable for normal users. The target experience is: install an app on the NAS (Docker now, a vendor App Center later), open its web page, and link a device by pasting a link (desktop) or scanning a QR code (phone, later).

UGOS's built-in WebDAV only authenticates NAS user accounts. It can't issue scoped, per-device or revocable credentials, so a pairing-only sidecar would have to hand every device the same NAS password. The ROADMAP previously deferred any NAS-side server, and AGENTS.md forbade exposing network services.

## Decision
1. **Ship `opennas-companion`**, a single Docker image that runs on the NAS:
   - **Apache httpd 2.4 + `mod_dav`** serves `/dav/` over HTTPS from a mounted data volume. It's the same server our integration suite already proves against the engine (ADR-0007). We don't write a WebDAV server.
   - A **Rust service** (`crates/companion`, depends only on `opennas-core`) runs as PID 1, supervises httpd, and serves the admin UI and pairing API on `127.0.0.1` inside the container. httpd reverse-proxies `/admin/` and `/pair/` to it.
   - httpd is the only listener on the published port. It's HTTPS-only, with no HTTP listener and no redirect listener.
2. **Device credentials are per device and revocable.** Each paired device authenticates to `/dav/` with Basic auth as `device-<uuid>` and a 256-bit secret. **The client generates the secret** and sends it once in the claim. The companion stores only a SHA-crypt hash in an htpasswd file that httpd re-reads per request, so revocation takes effect on the next request. No secret is ever returned by the companion. This keeps ADR-0010's rule that credentials only flow into Rust.
3. **Pairing link.** The admin page issues `opennas://pair/v1#<base64url(JSON)>` with `{v, url, fp, tok, cid, name}`:
   - `url`: the HTTPS companion origin.
   - `fp`: the SHA-256 of its TLS leaf certificate.
   - `tok`: a 128-bit, single-use pairing token with a 5-minute TTL.
   - `cid`: the companion instance UUID.
   - `name`: the display name.

   The payload lives in the fragment, so it isn't sent to servers or logged if a browser opens it. The desktop accepts the link by paste. QR codes (phone) reuse the same string later.
4. **Claim.** The client connects with `TrustConfig::PinnedLeafSha256(fp)`, checks `GET /pair/v1/info` (cid and version compatibility), then sends `POST /pair/v1/claim {tok, device_name, platform, secret}`. The companion compares the token hash in constant time, enforces TTL and single use, rate-limits, and records the device.
5. **Trust (amends ADR-0003).** A leaf pin delivered inside a pairing link that the user copied from the companion's authenticated admin page counts as user confirmation of the pin. Pinned-mode rules from ADR-0003 apply unchanged afterwards. The companion generates its own self-signed leaf (ECDSA P-256, 825-day validity) on first start and keeps it in the state volume.
6. **Admin access.**
   - For 15 minutes after the first start, the first visitor sets an admin password, stored as an argon2id hash. After that, setup is locked, and a reset needs a fresh state volume.
   - Sessions use `Secure; HttpOnly; SameSite=Strict` cookies, with CSRF tokens on state-changing POSTs.
   - Login and claim are rate-limited.
   - `/admin/` and `/pair/` accept only loopback, RFC 1918, ULA and link-local client addresses. This is best effort behind Docker NAT.
7. **Link endpoint.** The container can't see the host's LAN address. The link's `url` comes from the `Host` of the admin's own authenticated request, validated as a host[:port] with no path, unless `OPENNAS_PUBLIC_URL` overrides it.
8. **Updates (v1).** `/pair/v1/info` reports `version` and `min_client_version`, and clients report theirs, so each side can say "update the NAS app" or "update this app". The container never gets the Docker socket. Updating uses the NAS's Docker UI or `docker compose pull`. A signed desktop auto-updater is a later phase. Nothing checks the internet for updates in v1.
9. **Scope of v1.** The companion image (built locally and in CI, not yet published) plus desktop paste-link pairing. Later phases: iPhone QR pairing, a manual-connect GUI replacing `--save-credentials`, GHCR publishing with signatures, a vendor App Center listing, and the desktop auto-updater.

## Consequences
- The project now has one network service. AGENTS.md is amended: client apps still never expose services, and the companion is LAN-only, HTTPS-only and threat-modelled (T16–T21).
- Users never type or share their NAS account password with OpenNAS when they use the companion. Plain UGOS WebDAV stays supported through the existing manual path.
- A paired device can read and write the whole companion share, not only its own device folder. Cross-device restore needs this. The honest engine still never overwrites or deletes non-owned objects. A stolen device secret is contained by revocation and by the share boundary (it isn't a NAS account).
- **Certificate rotation** breaks the pin. In v1 the leaf is valid for 825 days and rotation requires re-pairing (tech debt TD-P4-1). A later phase may pin a companion CA instead, which an iOS configuration profile also needs for background uploads (ADR-0005 risk).
- iOS background transfers can't honour a pin (ADR-0005). The iPhone phase must solve system trust (for example a companion CA profile) and validate it at Gate D.
- New security-sensitive code: the pairing API, admin auth and htpasswd writer. Review at Sol High, up to 3 rounds.
