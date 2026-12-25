# Decisions

1. **Open:** Use Blueprint dark/light throughout, including the gallery? A single visual language keeps trust, backup and media states consistent; the gallery gives the media more room. Warm remains available in the mockup theme switcher for comparison.
2. **Open:** Should the dashboard show separate authentication and storage-full pause screens, with a direct fix action, as proposed? The activity view keeps the precise state visible for every item.

## Pairing (opennas-pairing-v1.html, 2026-12-10)
3. **Accepted 2026-12-10:** NAS admin page: one column with the Blueprint dark styling and no rail (the companion is a single-purpose page). The fingerprint row sits on top. The device count `# n` comes with one accent action, Link device. The link page shows the full link with Copy as the accent, a 5-minute countdown and a Waiting row. When a device pairs, it appears with a structure-colored left edge.
4. **Accepted 2026-12-10:** Desktop Add NAS: paste field, then a summary card (name, host, fingerprint prefix, version check), then Link. The native OS confirm dialog appears after Link (not shown). Errors use an alert icon with the failing value and a fix action (expired link → paste new link; certificate mismatch shows both prefixes).
5. **Accepted 2026-12-10:** Where Add NAS lives in the desktop: as its own first-run screen, and from Settings → Connection. Plain UGOS WebDAV keeps a secondary "Other WebDAV" row.
