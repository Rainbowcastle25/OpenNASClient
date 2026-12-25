#!/usr/bin/env bash
# Fails when the built iPhone app uses an API that Apple wants a reason for but
# its privacy manifest doesn't declare. App Store Connect looks for the same
# symbols in the uploaded app, libraries included. macOS only.
# Usage: scripts/ios-privacy-check.sh path/to/OpenNAS.app (shared with Enzign Archive)
# https://developer.apple.com/documentation/bundleresources/privacy_manifest_files/describing_use_of_required_reason_api
set -euo pipefail
app="${1:?usage: scripts/ios-privacy-check.sh APP}"
manifest="$app/PrivacyInfo.xcprivacy"
[ -f "$manifest" ] || { echo "::error::$app has no PrivacyInfo.xcprivacy"; exit 1; }
undefined="$(nm -u "$app/OpenNAS")"
[ -n "$undefined" ] || { echo "::error::nm found no symbols in $app/OpenNAS"; exit 1; }
text="$(strings -a "$app/OpenNAS")"
symbols="$undefined
$(grep -E '^(systemUptime|creationDate|modificationDate|activeInputModes)$' <<<"$text" || true)"

missing=0
check() {
  local category="NSPrivacyAccessedAPICategory$1" found
  found="$(grep -E "$2" <<<"$symbols" | sort -u | tr '\n' ' ' || true)"
  echo "$1: ${found:-not used}"
  [ -n "$found" ] || return 0
  grep -q "<string>$category</string>" <(plutil -convert xml1 -o - "$manifest") && return 0
  echo "::error::PrivacyInfo.xcprivacy must declare $category"
  missing=1
}
check FileTimestamp '^_?(f?stat|lstat|fstatat|f?getattrlist|getattrlistat|getattrlistbulk)(\$INODE64)?$|NSFile(Creation|Modification)Date|NSURL(Creation|ContentModification)DateKey|^(creationDate|modificationDate)$'
check SystemBootTime '^_?mach_absolute_time$|^systemUptime$'
check DiskSpace '^_?(f?statfs|f?statvfs)(\$INODE64)?$|NSURLVolume(Available|Total)Capacity|NSFileSystem(FreeSize|Size)'
check ActiveKeyboards '^activeInputModes$'
check UserDefaults '_OBJC_CLASS_\$_NSUserDefaults'
exit "$missing"
