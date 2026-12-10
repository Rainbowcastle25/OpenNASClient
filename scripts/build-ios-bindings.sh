#!/usr/bin/env bash
set -euo pipefail

if [[ "$(uname -s)" != Darwin ]]; then
    printf 'Building the iOS XCFramework requires macOS with Xcode.\n' >&2
    exit 1
fi

project_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$project_root"

mkdir -p "$project_root/target"
output_dir="$(mktemp -d "$project_root/target/ios-bindings.XXXXXXXX")"
export CARGO_TARGET_DIR="$project_root/target"
export IPHONEOS_DEPLOYMENT_TARGET=26.0

device=aarch64-apple-ios
simulator=aarch64-apple-ios-sim
for target in "$device" "$simulator"; do
    cargo build --locked --release -p opennas-mobile --lib --target "$target"
done

device_library="$CARGO_TARGET_DIR/$device/release/libopennas_mobile.a"
simulator_library="$CARGO_TARGET_DIR/$simulator/release/libopennas_mobile.a"
swift_dir="$output_dir/swift"
headers_dir="$output_dir/headers"
mkdir -p "$swift_dir" "$headers_dir"
cargo run --locked -p opennas-mobile --features bindgen-cli --bin uniffi-bindgen -- \
    generate --language swift --no-format --metadata-no-deps \
    --out-dir "$swift_dir" "$device_library"

cp "$swift_dir/opennas_mobileFFI.h" "$headers_dir/"
cp "$swift_dir/opennas_mobileFFI.modulemap" "$headers_dir/module.modulemap"
xcodebuild -create-xcframework \
    -library "$device_library" -headers "$headers_dir" \
    -library "$simulator_library" -headers "$headers_dir" \
    -output "$output_dir/OpenNASMobile.xcframework"

printf 'XCFramework and Swift sources: %s\n' "$output_dir"
if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    printf 'bindings_dir=%s\n' "$output_dir" >> "$GITHUB_OUTPUT"
fi
