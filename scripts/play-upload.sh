#!/usr/bin/env bash
# Uploads a signed Android App Bundle to Google Play's internal testing track
# through the Play Developer API (v3), using a service-account key.
#
# Usage: play-upload.sh PACKAGE_NAME BUNDLE.aab
#
# Environment:
#   PLAY_SERVICE_ACCOUNT_JSON_FILE  path to the service-account key (JSON)
#   PLAY_RELEASE_NAME               optional release name shown in Play Console
#
# The track is fixed to `internal` on purpose: this script can never release to
# closed, open or production testing. Promote a tested build in Play Console.
# The app's first release must already exist in Play Console (Google requires
# the first upload to be made by hand).
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 PACKAGE_NAME BUNDLE.aab" >&2; exit 2; }
package=$1
bundle=$2
key_file=${PLAY_SERVICE_ACCOUNT_JSON_FILE:?set PLAY_SERVICE_ACCOUNT_JSON_FILE}
[[ $package =~ ^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$ ]] || { echo "not a package name: $package" >&2; exit 2; }
[ -f "$bundle" ] || { echo "bundle not found: $bundle" >&2; exit 2; }

token_url=https://oauth2.googleapis.com/token
api=https://androidpublisher.googleapis.com/androidpublisher/v3/applications/$package
upload_api=https://androidpublisher.googleapis.com/upload/androidpublisher/v3/applications/$package

work=$(mktemp -d)
edit_id=
committed=
cleanup() {
  if [ -n "$edit_id" ] && [ -z "$committed" ]; then
    # Abandon the half-made edit so it doesn't block the next run.
    curl -sS -o /dev/null -X DELETE -H @"$work/auth" "$api/edits/$edit_id" || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

b64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }

# curl that prints Google's error body to stderr instead of losing it in a pipe.
fetch() {
  local out
  if ! out=$(curl -sS --fail-with-body "$@"); then
    printf '%s\n' "$out" >&2
    return 1
  fi
  printf '%s' "$out"
}

# Exchange a signed JWT for a short-lived access token (OAuth 2.0 service
# account flow). The private key only ever sits in a 0600 temp file.
(umask 077; jq -er .private_key "$key_file" > "$work/key.pem")
client_email=$(jq -er .client_email "$key_file")
now=$(date +%s)
header=$(printf '%s' '{"alg":"RS256","typ":"JWT"}' | b64url)
claims=$(jq -nc --arg iss "$client_email" --arg aud "$token_url" --argjson iat "$now" \
  '{iss: $iss, scope: "https://www.googleapis.com/auth/androidpublisher", aud: $aud, iat: $iat, exp: ($iat + 600)}' | b64url)
signature=$(printf '%s.%s' "$header" "$claims" | openssl dgst -sha256 -sign "$work/key.pem" -binary | b64url)
rm -f "$work/key.pem"
token=$(fetch --retry 3 "$token_url" \
  --data-urlencode grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer \
  --data-urlencode "assertion=$header.$claims.$signature" | jq -er .access_token)
[ -z "${GITHUB_ACTIONS:-}" ] || echo "::add-mask::$token"
(umask 077; printf 'Authorization: Bearer %s\n' "$token" > "$work/auth")

call() { fetch -H @"$work/auth" "$@"; }

edit_id=$(call -X POST "$api/edits" | jq -er .id)
version_code=$(call -X POST -H 'Content-Type: application/octet-stream' --data-binary @"$bundle" \
  "$upload_api/edits/$edit_id/bundles?uploadType=media" | jq -er .versionCode)
release=$(jq -nc --arg code "$version_code" --arg name "${PLAY_RELEASE_NAME:-}" \
  '{track: "internal", releases: [{versionCodes: [$code], status: "completed"} + (if $name == "" then {} else {name: $name} end)]}')
call -X PUT -H 'Content-Type: application/json' --data "$release" "$api/edits/$edit_id/tracks/internal" > /dev/null
call -X POST "$api/edits/$edit_id:commit" > /dev/null
committed=1
echo "Released versionCode $version_code of $package to internal testing."
