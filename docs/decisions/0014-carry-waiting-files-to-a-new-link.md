# ADR-0014: Carry waiting files over to a new link

Status: Proposed (2026-12-25). Extends ADR-0011. Needs review before it is accepted.

## Context
Every link to a companion creates a new device username, and each username has its own local database. Revoking a device, or replacing the companion's certificate, forces a new link (ADR-0011). Files that were still waiting under the old link then never uploaded, and on Android their private copies stayed in app storage.

Waiting files must move to the new account when it is the same companion. They must never go to a different NAS. So the question is what proves "the same companion".

## What each piece of evidence is worth
- **Same certificate.** The new link is pinned to the certificate that the old account was pinned to, and the TLS handshake proves the server holds its private key. That key never leaves the companion's state volume. This is proof, unless both companion IDs are known and differ (someone copied a `tls` directory between two companions).
- **Same companion ID, different certificate.** This is what an honest certificate replacement looks like. It isn't proof. `/pair/v1/info` gives the ID to anyone on the network, so another server can repeat it. An attacker would still need the user to paste and confirm a forged link (T22), but waiting files were chosen for the old NAS, so they get their own question.
- **Same address or name.** Worth nothing. Addresses are reassigned.
- **Asking the server to accept the old login.** Rejected. It would send a working secret to a server we can't identify yet, and a revoked login can't be checked at all.

## Decision
1. Same certificate: move the waiting files without asking.
2. Same ID, different certificate: ask once in a native dialog that says how many files are waiting and that the certificate changed. "No" leaves them where they are. The answer is saved with the new account.
3. Anything else, including manual WebDAV accounts: never move.
4. Each account's database records its companion ID and certificate (schema v8). The app fills them in the next time it connects. For an account from before that, the certificate saved with its login still allows case 1. Its ID is unknown, so if the certificate was replaced before the update, its files don't move.
5. The new account copies items into its own queue. The old database is only read, apart from the usual schema migration when it is opened.
   - Each copy keeps its item ID, content hash and remote path. It moves in one transaction in one database, so a crash leaves it either moved or not. The app looks again at every connection and skips what already moved.
   - An item that was verified or cancelled under any later link isn't moved again.
   - Because the remote path is kept, an upload that arrived just before the link ended is found there and only verified. Moved files therefore land in the device folder of the old link.
   - A private Android copy is removed only after its file is verified, as before.
6. If an old database is damaged, the new link still works. The app says once that files waiting there can't be moved.

## Consequences
- A certificate replacement costs one extra question, and only when files are waiting.
- The list of verified backups still starts empty after a new link. The files stay on the NAS.
- Unfinished temp files of the old link stay in `.opennas/tmp/<old device>/`, because only the store that made them may delete them (ADR-0009).
- iOS isn't affected. Photo backup is off for linked accounts (ADR-0013), so they have no queue.
