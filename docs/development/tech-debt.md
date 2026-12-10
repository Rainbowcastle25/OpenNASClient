# Technical debt register

| ID | Item | Why accepted | Exit criteria |
| --- | --- | --- | --- |
| TD-1 | ~~Hosted CI never run~~ Linux and Windows green on PR #1. macOS/iOS pending | | macOS job green |
| TD-2 | `BackgroundUploadURLBase` requirement unconfirmed | No public docs found; needs Xcode 27 | Verified in Xcode, ADR-0005 updated |
| TD-3 | OS-managed iOS transfers can't use our pinned-cert verifier | Platform limitation | Gate D: documented user path (trusted cert or installed CA profile) verified on a device |
| TD-4 | Same-user directory relocation during source reads or restore | The local account is outside the threat boundary. No-follow traversal, private staging, file identity checks and handle-based cleanup limit path changes. | Reassess if the same-user threat boundary changes |
| TD-5 | External job ID reuse before storage v2 | No v1 databases were released. Current claims use durable job IDs and claim generations. | Reassess if legacy stores enter a supported upgrade path |
| TD-P4-1 | Companion leaf certificate rotation breaks device pins (825-day leaf, re-pair required) | v1 scope (ADR-0011) | A rotation protocol or CA pinning lands, or devices re-pair automatically |
