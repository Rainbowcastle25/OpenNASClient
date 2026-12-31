# ADR-0014: Carry waiting files over to a new link

Status: Accepted (2026-12-25). Extends ADR-0011.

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
2. Same ID, different certificate: ask in a native dialog that says how many files are waiting and that the certificate differs. The buttons are **Upload here**, **Keep on device** and **Decide later** (Windows shows its own Yes, No and Cancel).
   - Only the first two are answers. They are saved with the new account, and that account isn't asked about again under this link. "Keep on device" leaves the files where they are.
   - Decide later, Back, Escape or a tap outside is not an answer. Nothing is saved or moved, no other question follows during that connection, and the next connection asks again.
3. Anything else, including manual WebDAV accounts: never move.
4. Each account's database records its companion ID and certificate (schema v8, and v9 for damage reports). The app fills them in the next time it connects. For an account from before that, the certificate saved with its login still allows case 1. Its ID is unknown, so if the certificate was replaced before the update, its files don't move.
5. The new account copies items into its own queue. The old database is only read, apart from the usual schema migration when it is opened.
   - Each copy keeps its item ID, content hash and remote path. It moves in one transaction in one database, so a crash leaves it either moved or not. The app looks again at every connection and skips what already moved.
   - An item that was verified or cancelled under any earlier link to this companion ID or certificate isn't moved again. This also holds for accounts the user hasn't confirmed or has declined. Otherwise a file deleted from the NAS on purpose would come back after a certificate replacement.
   - Such a record blocks only that item, or a request for the same file version made before the record was settled. A file the user added again later, because its backup was deleted, still moves. Within one account the order of the records decides. Between accounts it compares times from the device's own clock, so a clock that was set wrong can mislead it.
   - A version that was replaced under an earlier link, because the file changed on the device, is dealt with too. Moving it would upload the new version twice. If the user puts the old version back, adding the file again backs it up.
   - Records of one file version count as the same file in every account, however often the user added it again. If it waits in several accounts, or this link already has it, it moves at most once.
   - If several private Android copies of one file failed, only one moves. A copy that is still waiting goes before a failed one.
   - Because the remote path is kept, an upload that arrived just before the link ended is found there and only verified. Moved files therefore land in the device folder of the old link.
   - A private Android copy is removed only after its file is verified under this link, or under an earlier account that case 1 or the user's answer puts on this companion. An unconfirmed or declined account never causes a removal.
6. An account that is only named like this companion can stop a move, but never cause an upload or a deletion. So the most a server that repeats the ID can do is this: a file the user sent to that server doesn't move here by itself. It stays on the device, and adding it again backs it up here.
7. If an old database is damaged, the new link still works, and the app says once per account that files waiting there may not have moved.
   - This covers a database that opens but has records that can't be read, whatever its certificate.
   - If a database can't be opened at all, only the certificate saved with its login can tell whose it was. Without that login, or if the certificate changed too, the account may belong to another NAS, and the app says nothing.
   - A database that is only busy, or that can't be opened because storage is full, isn't damaged. The app then stops, says it couldn't check, and tries again at the next connection.
   - What a damaged account had settled can't be read either. If an older account still lists such a file as waiting, it moves again, and is only verified if it is still on the NAS.

## Consequences
- A certificate replacement costs one extra question for each earlier account, and only if it still has files waiting.
- The list of verified backups still starts empty after a new link. The files stay on the NAS.
- Unfinished temp files of the old link stay in `.opennas/tmp/<old device>/`, because only the store that made them may delete them (ADR-0009).
- iOS isn't affected. Photo backup is off for linked accounts (ADR-0013), so they have no queue.
