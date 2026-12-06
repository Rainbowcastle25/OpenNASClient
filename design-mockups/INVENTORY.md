# Inventory

No UI or established navigation exists yet. Proposed order: Home, Files, Photos, Activity, Settings; connection setup precedes these.

- Connection: HTTPS URL, username, password; system roots, pinned SHA-256 fingerprint with explicit confirmation, or imported CA.
- Home: verified count, transfer progress, pending and failed counts, NAS capacity, recent activity; authentication and storage-full pauses.
- Files: remote folder path, names, sizes, dates, restore action.
- Photos: media thumbnails, dates and verified state.
- Activity: item name, state, progress, error and retry; quarantined copy and restore action. States: Discovered, Queued, Transferring, Interrupted, Uploaded, Verifying, Verified, Failed, Cancelled. Only Verified counts as backed up.
- Settings: connection, trust, backup sources and preferences.

Behaviors to preserve: no silent overwrite or local original deletion; verification requires readback and SHA-256 match; restore may use a quarantined copy. Navigation, layout and all names, dates and counts below are proposed synthetic examples, not existing product data. Shortcuts, selection and platform-specific behavior remain undecided.
