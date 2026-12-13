"""Check the built OpenNAS bundle before handing it to Google Play."""

import argparse
import hashlib
import json
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

ANDROID = "{http://schemas.android.com/apk/res/android}"
APP_ID = "org.opennas.client"
ABIS = {"arm64-v8a", "armeabi-v7a", "x86", "x86_64"}


def check_manifest(manifest, version_code, version_name):
    expected = {
        "package": APP_ID,
        ANDROID + "versionCode": str(version_code),
        ANDROID + "versionName": version_name,
    }
    for field, value in expected.items():
        if manifest.get(field) != value:
            raise ValueError(f"Expected {field} {value}, got {manifest.get(field)}")
    sdk = manifest.find("uses-sdk")
    if (
        sdk is None
        or sdk.get(ANDROID + "minSdkVersion") != "30"
        or sdk.get(ANDROID + "targetSdkVersion") != "36"
    ):
        raise ValueError("Expected minSdk 30 and targetSdk 36 (ADR-0012)")
    app = manifest.find("application")
    if app is None or app.get(ANDROID + "debuggable", "false") != "false":
        raise ValueError("Expected a release application")
    for flag in ("allowBackup", "usesCleartextTraffic"):
        if app.get(ANDROID + flag) != "false":
            raise ValueError(f"Expected {flag} to be disabled")


def check_packaging(settings):
    native = settings.get("optimizations", {}).get("uncompressNativeLibraries", {})
    if not native.get("enabled") or native.get("alignment") != "PAGE_ALIGNMENT_16K":
        raise ValueError("Expected 16 KB native library packaging")


def check_alignment(name, headers):
    loads = [
        line.split() for line in headers.splitlines() if line.lstrip().startswith("LOAD ")
    ]
    if not loads or any(int(row[-1], 16) < 16384 for row in loads):
        raise ValueError(f"{name} needs 16 KB ELF load segment alignment")


def check_libraries(bundle):
    with zipfile.ZipFile(bundle) as archive, tempfile.TemporaryDirectory() as tmp:
        names = set(archive.namelist())
        for abi in sorted(ABIS):
            name = f"base/lib/{abi}/libopennas_desktop_lib.so"
            if name not in names:
                raise ValueError(f"Missing {name}")
        # Use a fixed destination, never an archive-supplied path.
        library = Path(tmp) / "lib.so"
        for name in sorted(names):
            if not name.endswith(".so") or "/lib/" not in name:
                continue
            if name.split("/")[-2] in {"arm64-v8a", "x86_64"}:
                with archive.open(name) as source, library.open("wb") as dest:
                    shutil.copyfileobj(source, dest)
                headers = subprocess.check_output(["readelf", "-lW", library], text=True)
                check_alignment(name, headers)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path)
    parser.add_argument("--bundletool", type=Path, required=True)
    parser.add_argument("--version-code", type=int, required=True)
    args = parser.parse_args()
    config = Path(__file__).resolve().parents[1] / "apps/desktop/src-tauri/tauri.conf.json"
    version = json.loads(config.read_text())["version"]

    def bundletool(*command):
        return subprocess.check_output(
            ["java", "-jar", args.bundletool, *command, f"--bundle={args.bundle}"], text=True
        )

    bundletool("validate")
    check_manifest(ET.fromstring(bundletool("dump", "manifest")), args.version_code, version)
    settings = json.loads(bundletool("dump", "config"))
    check_packaging(settings)
    check_libraries(args.bundle)
    with args.bundle.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    print(f"{APP_ID} {version} ({args.version_code}), four ABIs, 16 KB alignment verified")
    print(f"Bundle SHA-256 {digest}")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        sys.exit(str(error))
