# Security policy

## Reporting a vulnerability
Please report vulnerabilities privately through GitHub's "Report a vulnerability" (Security Advisories) on this repository, not through public issues. Include reproduction steps and affected versions. This is a volunteer project, so expect an acknowledgement within 14 days.

## Scope
The Rust engine, desktop app, iOS app and extension, and CI workflows in this repository. The NAS itself and its WebDAV server are out of scope, but reports of client behaviour that a malicious server could exploit are in scope.

## Design commitments
- TLS validation is never disabled. Self-signed NAS certificates are supported only by explicit fingerprint pinning or an imported CA.
- Credentials stay in the OS credential store and never appear in logs, databases or crash reports.
- The client never deletes local originals and never overwrites remote files it did not create.
- There is no telemetry.

See [docs/security/threat-model.md](docs/security/threat-model.md).
