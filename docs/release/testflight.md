# TestFlight release (iPhone and iPad)

`.github/workflows/ios-release.yml` archives the app, signs it and uploads it to TestFlight. It's the same pipeline as Enzign Archive: Xcode creates the distribution certificate and App Store profile through an App Store Connect API key, so no certificate or profile is stored.

## One-time setup

1. **App ID.** In [Identifiers](https://developer.apple.com/account/resources/identifiers/list), register an App ID of type App, with the explicit bundle ID `org.opennas.client`. It needs no extra capabilities.
2. **App record.** In App Store Connect, choose **Apps → + → New App**. Platform iOS, name OpenNAS, language English (U.S.), bundle ID `org.opennas.client`, SKU `opennas-client`. The name must be unique on the App Store, so use "OpenNAS Client" if OpenNAS is taken. The name under the icon stays OpenNAS.
3. **GitHub environment.** Create `ios-beta` in this repository, limited to `main` and `v*` tags, with these secrets. They are the same values Enzign Archive uses.

| Secret | Value |
| --- | --- |
| `ASC_KEY_ID` | The API key's ID |
| `ASC_ISSUER_ID` | The issuer ID above the key list |
| `ASC_PRIVATE_KEY` | The full text of the `.p8` file |
| `APPLE_TEAM_ID` | The 10-character team ID |

The key needs the **Admin** role, because cloud-managed distribution certificates require it. Apple lets you download a `.p8` file once. If it's gone, create a new Admin key.

## Each build

Run **iOS release** from the Actions tab on `main`, or push a `v*` tag. The build number is the workflow's run number. The version is `MARKETING_VERSION` in `apps/ios/project.yml`, or the tag's version. The build appears in TestFlight after Apple processes it. Internal testers (up to 100 App Store Connect users) don't need a beta review.

The app needs iOS or iPadOS 26. The export compliance question is answered in the app (`ITSAppUsesNonExemptEncryption` is false).

Pull requests build the same archive unsigned (`release-archive` in `ios.yml`). On a Mac, run `scripts/archive-ios.sh`.

## Before external testing or the App Store

- A privacy policy URL that covers iOS, and App Privacy answers. The app sends nothing to the developer, so the draft answer is Data Not Collected.
- A companion the reviewer can reach, or a demo video. The normal companion is LAN-only.
- Screenshots for a 6.9-inch iPhone and a 13-inch iPad.
