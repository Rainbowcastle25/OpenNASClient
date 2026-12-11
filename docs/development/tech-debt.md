# Technical debt register

| ID | Item | Why accepted | Exit criteria |
| --- | --- | --- | --- |
| TD-1 | ~~Hosted CI never run~~ Linux and Windows green on PR #1. macOS/iOS pending | | macOS job green |
| TD-2 | `BackgroundUploadURLBase` requirement unconfirmed | No public docs found; needs Xcode 27 | Verified in Xcode, ADR-0005 updated |
| TD-3 | OS-managed iOS transfers can't use our pinned-cert verifier | Platform limitation | Gate D: documented user path (trusted cert or installed CA profile) verified on a device |
| TD-4 | Same-user directory relocation during source reads or restore | The local account is outside the threat boundary. No-follow traversal, private staging, file identity checks and handle-based cleanup limit path changes. | Reassess if the same-user threat boundary changes |
| TD-5 | External job ID reuse before storage v2 | No v1 databases were released. Current claims use durable job IDs and claim generations. | Reassess if legacy stores enter a supported upgrade path |
| TD-P4-1 | Companion leaf certificate rotation breaks device pins (825-day leaf, re-pair required) | v1 scope (ADR-0011) | A rotation protocol or CA pinning lands, or devices re-pair automatically |
| TD-6 | Android targetSdk 36, not 37 | Target 37 needs a runtime `ACCESS_LOCAL_NETWORK` request for LAN NAS access (Android 17). 36 meets Play's current requirement. | Request the permission natively before pairing/connecting, then target 37 before Play requires it |
| TD-7 | Android pairing claim reports platform `linux` | The ADR-0011 wire enum has no Android value; adding one is a coordinated core + companion change | Add `android` to the pairing contract with version compatibility, companion shows it |
| TD-8 | Android imports copy picked files into app storage until verified | Engine sources are paths; content URIs need a native source reader | Native MediaStore/SAF source reader (future ADR) |
