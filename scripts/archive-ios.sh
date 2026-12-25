#!/usr/bin/env bash
# Archives the Release app for iOS devices without signing it. The release
# workflow signs during export. macOS with Xcode, XcodeGen and Rust only.
# Usage: scripts/archive-ios.sh [BUILD_NUMBER] [VERSION]
set -euo pipefail

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$root"
out="$root/target/ios-release"
versions=(CURRENT_PROJECT_VERSION="${1:-1}")
if [[ -n "${2:-}" ]]; then versions+=(MARKETING_VERSION="$2"); fi
mkdir -p "$out"

bindings="$(scripts/build-ios-bindings.sh | tee /dev/stderr | sed -n 's/^XCFramework and Swift sources: //p')"
OPENNAS_BACKGROUND_EXTENSION=NO apps/ios/generate-project.sh "$bindings"

xcodebuild archive \
    -project apps/ios/OpenNAS.xcodeproj -scheme OpenNAS-Release \
    -configuration Release -destination 'generic/platform=iOS' \
    -archivePath "$out/OpenNAS.xcarchive" -derivedDataPath "$out/derived" \
    "${versions[@]}" \
    CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY="" \
    > "$out/archive.log" 2>&1 || { grep -E 'error:|FAILED' "$out/archive.log" || tail -40 "$out/archive.log"; exit 1; }

app="$out/OpenNAS.xcarchive/Products/Applications/OpenNAS.app"
scripts/ios-privacy-check.sh "$app"
[[ ! -e "$app/Extensions" ]] || { echo "::error::the release build must not include the background-upload extension"; exit 1; }
[[ -f "$app/Assets.car" ]] || { echo "::error::the app has no icon"; exit 1; }
for key in CFBundleIdentifier CFBundleShortVersionString CFBundleVersion CFBundleIconName; do
    printf '%s: %s\n' "$key" "$(plutil -extract "$key" raw "$app/Info.plist")"
done
