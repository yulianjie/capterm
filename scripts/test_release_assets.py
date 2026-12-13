"""Offline tests for independent release uploads. Run with python scripts/test_release_assets.py."""

import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import release_assets as release


TAG = "v1.2.3"


class ReleaseAssetsTest(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.directory = Path(work.name)
        self.assets = {}
        self.prerelease = True
        self.uploads = []
        cli = patch.object(release, "gh", self.github)
        cli.start()
        self.addCleanup(cli.stop)

    def github(self, command, tag, *args):
        self.assertEqual(tag, TAG)
        if command == "view":
            return json.dumps({
                "assets": list(self.assets.values()),
                "isDraft": False,
                "isPrerelease": self.prerelease,
            })
        if command == "edit":
            self.assertTrue(self.prerelease)
            self.assertEqual(args, ("--prerelease=false", "--latest"))
            self.prerelease = False
            return
        self.assertEqual(command, "upload")
        for arg in args:
            path = Path(arg)
            self.assertNotIn(path.name, self.assets)
            self.uploads.append(path.name)
            self.assets[path.name] = {
                "name": path.name,
                "state": "uploaded",
                "digest": "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest(),
            }

    def package(self, suffix):
        path = self.directory / f"CapTerm-1.2.3-{suffix}"
        path.write_bytes(suffix.encode("ascii"))
        return path

    def test_packages_are_available_before_other_runners_finish(self):
        windows = [self.package(s) for s in release.WINDOWS]
        sums = self.directory / "SHA256SUMS.txt"
        sums.write_bytes(b"".join(
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n".encode("ascii")
            for p in windows
        ))
        release.upload(TAG, windows + [sums])
        self.assertEqual(len(self.assets), 3)
        self.assertTrue(self.prerelease)
        for suffix in reversed(release.UNIX):
            package = self.package(suffix)
            release.upload(TAG, [package])
            self.assertIn(package.name, self.assets)
        release.unix_checksums(TAG)
        self.assertEqual(len(self.assets), 8)
        self.assertTrue(self.prerelease)
        release.promote(TAG)
        self.assertFalse(self.prerelease)
        # A retry leaves an existing stable release and its files alone.
        release.upload(TAG, windows + [sums])
        release.unix_checksums(TAG)
        release.promote(TAG)
        self.assertEqual(len(self.uploads), 8)

    def test_retry_does_not_overwrite_an_existing_package(self):
        package = self.package(release.UNIX[0])
        release.upload(TAG, [package])
        package.write_bytes(b"different build")
        with self.assertRaisesRegex(ValueError, "different"):
            release.upload(TAG, [package])
        self.assertEqual(self.uploads, [package.name])
        self.assertTrue(self.prerelease)

    def test_incomplete_asset_cannot_supply_a_checksum(self):
        for suffix in release.UNIX:
            release.upload(TAG, [self.package(suffix)])
        asset = self.assets[self.uploads[0]]
        asset["state"] = "starter"
        with self.assertRaisesRegex(ValueError, "Missing SHA256"):
            release.unix_checksums(TAG)
        asset["state"] = "uploaded"
        asset["digest"] = None
        with self.assertRaisesRegex(ValueError, "Missing SHA256"):
            release.unix_checksums(TAG)
        self.assertNotIn("SHA256SUMS-unix.txt", self.assets)

    def test_incomplete_or_tampered_release_is_not_promoted(self):
        for suffix in release.UNIX:
            release.upload(TAG, [self.package(suffix)])
        release.unix_checksums(TAG)
        with self.assertRaises(KeyError):
            release.promote(TAG)
        for suffix in release.WINDOWS:
            release.upload(TAG, [self.package(suffix)])
        sums = self.directory / "SHA256SUMS.txt"
        sums.write_bytes(b"stale checksums")
        release.upload(TAG, [sums])
        with self.assertRaisesRegex(ValueError, "SHA256SUMS.txt"):
            release.promote(TAG)
        self.assertTrue(self.prerelease)


if __name__ == "__main__":
    unittest.main()
