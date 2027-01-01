#!/usr/bin/env python3
# package-release.py — build one deterministic Grass release archive.
#
# The archive contains exactly the matched pair the npm wrapper
# installs: grass (Go CLI) and grassc (Rust compiler core), both
# executable, no directory prefix. The wrapper rejects any other
# entry set, so this script and npm/lib/run.js are one contract.
import argparse
import hashlib
import os
import re
import sys
import zipfile

TARGETS = {"linux-x64", "linux-arm64", "android-arm64"}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--version", required=True)
    parser.add_argument("--target", required=True, choices=sorted(TARGETS))
    parser.add_argument("--grass", required=True)
    parser.add_argument("--grassc", required=True)
    parser.add_argument("--out-dir", required=True)
    args = parser.parse_args()

    if not re.fullmatch(r"\d+\.\d+\.\d+", args.version):
        parser.error("--version must be X.Y.Z")
    for label, path in (("grass", args.grass), ("grassc", args.grassc)):
        if not os.path.isfile(path) or not os.access(path, os.X_OK):
            print(f"package-release: {label} is not an executable file: {path}",
                  file=sys.stderr)
            return 1

    os.makedirs(args.out_dir, exist_ok=True)
    asset = f"grass-v{args.version}-{args.target}.zip"
    out = os.path.join(args.out_dir, asset)
    with zipfile.ZipFile(out, "w", compression=zipfile.ZIP_DEFLATED,
                         compresslevel=9) as archive:
        for name, path in (("grass", args.grass), ("grassc", args.grassc)):
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.create_system = 3
            info.external_attr = 0o100755 << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            with open(path, "rb") as handle:
                archive.writestr(info, handle.read())

    digest = hashlib.sha256()
    with open(out, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    print(f"{digest.hexdigest()}  {asset}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
