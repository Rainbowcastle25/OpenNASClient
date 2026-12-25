# Apply plan: pairing screens (approved 2026-12-10)

Source: `opennas-pairing-v1.html`. Rain approved it with "that works build it".

- **NAS admin page (P4-2):** server-rendered HTML in `crates/companion` with one `/admin/app.css`. Copy the Blueprint dark tokens and component CSS from this mockup: `.ib`, `.action`, `.row`, `.notice`, `.fields`, `.linkbox`, `.fp`, `.count`. Embed the icon sprite inline as SVG `<symbol>`s. Screens: setup (with the setup-window countdown), setup closed, login, empty, device list, link page (copy, countdown, waiting), new-device highlight, revoke confirm. No external fonts: the companion is offline and its CSP is `self` only, so fall back to the system stacks in the tokens.
- **Desktop Add NAS (P4-3):** a Svelte view reusing the existing `workspace.css` tokens. Screens: paste, summary card, linked, expired, certificate mismatch, update NAS app. The native confirm dialog follows Link. It's reachable as the first-run screen and from Settings → Connection, with a secondary "Other WebDAV" row.
- **Behaviour preserved:** the existing connect flow, the native certificate-change dialog, and `--save-credentials` as the fallback.
- **Checks:** `npm run check`, the Tauri debug build, companion unit tests, and the Gate P suite.
