# OpenNAS privacy policy

Effective December 11, 2026. This policy covers OpenNAS for Android and its connection to the OpenNAS companion on your NAS.

The OpenNAS developer does not collect or share your data. The app has no developer account, ads, analytics, or crash reporting. It connects to the NAS you choose using HTTPS with certificate validation.

The app makes private copies of the files you select in the Android file picker and sends them to your linked NAS. It reads each backup back from the NAS and verifies its SHA-256 hash. The app removes its import copies after verification. Pending or failed backups may keep their copies on the device for retry. A restored copy goes to the save location you choose in Android. Backup records and hashes stay in a local database.

During pairing, the app reads the pairing link from the clipboard. It sends a device label and device login to the paired NAS. The app keeps the NAS address, certificate fingerprint, and login in encrypted storage backed by Android Keystore.

Android cloud backup and device transfer exclude OpenNAS app data. Uninstalling removes the app's local records, credentials, and private file copies. Backups stay on your NAS until you delete them. You can revoke the device from the companion's admin page at any time.

OpenNAS is not directed at children. For privacy questions, contact the developer through the OpenNAS Client issue tracker at https://github.com/Rainbowcastle25/OpenNASClient/issues.
