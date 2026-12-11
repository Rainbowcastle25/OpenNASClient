# OpenNAS privacy policy

Effective 2026-12-10. This policy covers the OpenNAS client apps (Android, Linux, Windows, iOS/iPadOS) and the `opennas-companion` NAS container.

## Summary
OpenNAS collects no data. There are no accounts with us, no analytics, no advertising, no crash reporting and no servers run by the developer. Your files go only to the NAS you link, over HTTPS.

## What the app handles, and where it goes
- **Files you choose to back up or restore.** The app reads only the files you pick in the system file picker. It uploads them to the NAS you linked and nowhere else. To check a backup, it downloads the uploaded copy from your NAS and compares SHA-256 hashes.
- **NAS address and device login.** When you link a NAS, the app stores the NAS address, its certificate fingerprint and a device login in your device's secure credential store (Android Keystore, Apple Keychain, or the Windows/Linux credential store). They never leave your device except when the app signs in to your NAS.
- **Backup records.** A local database on your device records which files were backed up and their hashes, so the app can resume and verify backups.
- **Clipboard.** When you tap **Paste link** to link a NAS, the app reads the clipboard once to get the pairing link. It doesn't read the clipboard at any other time.
- **Device name.** During linking, the app sends a device name to your NAS so you can recognize the device in the companion's device list.

## Sharing
OpenNAS doesn't share any data with the developer or third parties. Data is sent only to the NAS address you provide, which you own and control.

## Storage, backups and deletion
App data stays on your device. On Android, it's excluded from cloud backup and device transfer. Uninstalling the app removes its local data and stored credentials. Files on your NAS stay there until you delete them, and you can revoke a device from the companion's admin page at any time.

## Security
All connections use HTTPS with certificate validation or a certificate pin you confirmed. Plain HTTP isn't supported.

## Children
OpenNAS isn't directed at children and doesn't knowingly collect data from anyone.

## Changes and contact
Changes to this policy are published in this file in the project repository, <https://github.com/Rainbowcastle25/OpenNASClient>. For questions, open an issue in that repository.
