import tempfile
import unittest
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

import play_verify as play


class PlayChecks(unittest.TestCase):
    def setUp(self):
        self.manifest = ET.fromstring("""
            <manifest xmlns:android="http://schemas.android.com/apk/res/android"
                package="org.opennas.client" android:versionCode="1001" android:versionName="0.1.0">
                <uses-sdk android:minSdkVersion="30" android:targetSdkVersion="36"/>
                <application android:allowBackup="false" android:usesCleartextTraffic="false"/>
            </manifest>
        """)

    def test_release_manifest(self):
        play.check_manifest(self.manifest, 1001, "0.1.0")

    def test_wrong_application(self):
        self.manifest.set("package", "org.example.other")
        with self.assertRaisesRegex(ValueError, "package"):
            play.check_manifest(self.manifest, 1001, "0.1.0")

    def test_ignored_ci_override(self):
        with self.assertRaisesRegex(ValueError, "versionCode"):
            play.check_manifest(self.manifest, 1002, "0.1.0")

    def test_unsafe_manifest(self):
        for flag in ("allowBackup", "usesCleartextTraffic", "debuggable"):
            with self.subTest(flag=flag):
                self.manifest.find("application").set(play.ANDROID + flag, "true")
                with self.assertRaises(ValueError):
                    play.check_manifest(self.manifest, 1001, "0.1.0")
                self.manifest.find("application").set(play.ANDROID + flag, "false")

    def test_missing_or_incompatible_packaging(self):
        native = {"enabled": True, "alignment": "PAGE_ALIGNMENT_16K"}
        config = {"optimizations": {"uncompressNativeLibraries": native}}
        play.check_packaging(config)
        native["alignment"] = "PAGE_ALIGNMENT_4K"
        for settings in ({}, {"optimizations": {}}, config):
            with self.subTest(settings=settings):
                with self.assertRaisesRegex(ValueError, "16 KB native library packaging"):
                    play.check_packaging(settings)

    def test_every_load_segment(self):
        good = "  LOAD  0x000000 0x000000 0x000000 0x1234 0x1234 R E 0x4000"
        play.check_alignment("sample.so", good)
        for headers in ("", good + "\n" + good.replace("0x4000", "0x1000")):
            with self.assertRaisesRegex(ValueError, "alignment"):
                play.check_alignment("sample.so", headers)

    def test_missing_arm64(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle = Path(tmp) / "partial.aab"
            with zipfile.ZipFile(bundle, "w") as archive:
                for abi in ("armeabi-v7a", "x86", "x86_64"):
                    archive.writestr(f"base/lib/{abi}/libopennas_desktop_lib.so", b"")
            with self.assertRaisesRegex(ValueError, "arm64-v8a"):
                play.check_libraries(bundle)


if __name__ == "__main__":
    unittest.main()
