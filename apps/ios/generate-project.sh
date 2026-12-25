#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
    printf 'Usage: %s <ios-bindings output directory>\n' "$0" >&2
    exit 2
fi

bindings="$(cd -- "$1" && pwd -P)"
project="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
generated="$project/Generated"
mkdir -p "$generated"

cp -R "$bindings/OpenNASMobile.xcframework" "$generated/"
cp "$bindings/swift/opennas_mobile.swift" "$generated/"
# The XCFramework carries the FFI header and module map; Xcode exposes them
# through the build products include path, so no second copy is needed.

sdk="$(xcrun --sdk iphoneos --show-sdk-version)"
export OPENNAS_PHOTOKIT_CONDITION=''
if (( ${sdk%%.*} >= 27 )); then
    OPENNAS_PHOTOKIT_CONDITION=OPENNAS_PHOTOKIT_SDK
fi
export OPENNAS_PHOTOKIT_BASE="${OPENNAS_PHOTOKIT_BASE:-}"
export OPENNAS_BACKGROUND_EXTENSION="${OPENNAS_BACKGROUND_EXTENSION:-NO}"
xcodegen generate --spec "$project/project.yml" --project "$project"
