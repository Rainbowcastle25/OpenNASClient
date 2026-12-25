# OpenNAS privacy policy

Effective December 24, 2026. This policy covers OpenNAS for Android, iPhone and iPad and its connection to your NAS.

The OpenNAS developer does not collect or share your data. The app has no developer account, ads, analytics, or crash reporting. It connects to the NAS you choose using HTTPS with certificate validation.

When you open a file from your NAS, the app downloads a private copy to show it. It keeps only the most recently opened file and removes it when you open another or restart the app. On Android, the file opens in another app you have installed, and that app's own policy applies to it. When you save a copy, it goes to the location you choose.

On Android, the app makes private copies of the files you select in the file picker and sends them to your linked NAS. It reads each backup back from the NAS and verifies its SHA-256 hash. The app removes its import copies after verification. Pending or failed backups may keep their copies on the device for retry. If you link the same NAS again, files that were still waiting move to the new link and upload there. The app recognizes the NAS by its certificate, and asks you first if the certificate has changed. A restored copy goes to the save location you choose.

On iPhone and iPad, photo backup is optional and works only when you connect with your own WebDAV address and allow access to Photos. The app then sends the photos and videos it can access to your NAS. Restoring saves them back to your photo library. iOS handles these uploads in the background.

On every device, backup records and hashes stay in a local database.

During pairing, the app reads the pairing link when you tap paste. It sends a device label and device login to the paired NAS. The app keeps the login in storage protected by Android Keystore or the iOS Keychain. The NAS address and certificate fingerprint stay in the app's private storage.

Cloud backups and device transfer exclude OpenNAS app data. Uninstalling removes the app's local records and private file copies. On Android it also removes the login. iOS can keep a Keychain login after uninstalling, so revoke the device on your NAS if you no longer use it. Backups stay on your NAS until you delete them. You can revoke the device from the companion's admin page at any time.

OpenNAS is not directed at children. For privacy questions, contact the developer through the OpenNAS Client issue tracker at https://github.com/Rainbowcastle25/OpenNASClient/issues.
