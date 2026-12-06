# Technical debt register

| ID | Item | Why accepted | Exit criteria |
| --- | --- | --- | --- |
| TD-1 | Hosted CI never run (nothing pushed yet) | Pushing needs owner authorization | First push; all jobs green |
| TD-2 | `BackgroundUploadURLBase` requirement unconfirmed | No public docs found; needs Xcode 27 | Verified in Xcode, ADR-0005 updated |
| TD-3 | OS-managed iOS transfers can't use our pinned-cert verifier | Platform limitation | Gate D: documented user path (trusted cert or installed CA profile) verified on a device |
