"""Upload immutable packages independently, then verify the complete release."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile


def gh(*args):
    return subprocess.check_output(
        ["gh", "release", *args, "--repo", os.environ["GITHUB_REPOSITORY"]],
        text=True,
        encoding="utf-8",
    ).strip()


def release(tag):
    data = json.loads(gh("view", tag, "--json", "assets,isDraft,isPrerelease"))
    if data["isDraft"]:
        raise ValueError(f"Refusing to change draft release {tag}")
    assets = {a["name"]: a for a in data["assets"]}
    return assets, data["isPrerelease"]


def digest(asset):
    value = asset.get("digest") or ""
    if asset["state"] != "uploaded" or not re.fullmatch(r"sha256:[0-9a-f]{64}", value):
        raise ValueError(f"Missing SHA256 for uploaded asset {asset['name']}")
    return value.split(":")[1]


def upload(tag, paths):
    assets, _ = release(tag)
    expected = {}
    missing = []
    for path in paths:
        with path.open("rb") as stream:
            sha = hashlib.sha256()
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                sha.update(chunk)
        expected[path.name] = sha.hexdigest()
        if path.name not in assets:
            missing.append(str(path))
        elif digest(assets[path.name]) != expected[path.name]:
            raise ValueError(f"Release already contains a different {path.name}")
    if missing:
        gh("upload", tag, *missing)
        assets, _ = release(tag)
    for name, checksum in expected.items():
        if digest(assets[name]) != checksum:
            raise ValueError(f"Uploaded digest mismatch for {name}")
        print(f"Verified {name}: {checksum}")


UNIX = ("linux-amd64.deb", "linux-arm64.deb", "macos-arm64.dmg", "macos-x86_64.dmg")
WINDOWS = ("windows-x64-setup.exe", "windows-x64-portable.zip")


def manifest(tag, assets, suffixes):
    lines = []
    for suffix in suffixes:
        name = f"CapTerm-{tag[1:]}-{suffix}"
        lines.append(f"{digest(assets[name])}  {name}\n")
    return "".join(lines).encode("ascii")


def unix_checksums(tag):
    assets, _ = release(tag)
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "SHA256SUMS-unix.txt"
        path.write_bytes(manifest(tag, assets, UNIX))
        upload(tag, [path])


def promote(tag):
    assets, prerelease = release(tag)
    for name, suffixes in (("SHA256SUMS-unix.txt", UNIX), ("SHA256SUMS.txt", WINDOWS)):
        expected = hashlib.sha256(manifest(tag, assets, suffixes)).hexdigest()
        if digest(assets[name]) != expected:
            raise ValueError(f"{name} does not match the published packages")
    if prerelease:
        gh("edit", tag, "--prerelease=false", "--latest")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["upload", "unix-checksums", "promote"])
    parser.add_argument("tag")
    parser.add_argument("files", nargs="*", type=Path)
    args = parser.parse_args()
    if not re.fullmatch(r"v\d+\.\d+\.\d+", args.tag):
        parser.error("Expected vX.Y.Z")
    if args.action == "upload":
        if not args.files:
            parser.error("Expected package paths")
        upload(args.tag, args.files)
    elif args.action == "unix-checksums":
        unix_checksums(args.tag)
    else:
        promote(args.tag)


if __name__ == "__main__":
    main()
