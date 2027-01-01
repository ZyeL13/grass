#!/usr/bin/env python3
# make-pinned-hashes.py — emit the pin set the npm wrapper
# carries (audit A-M1-R/A-M2-R).
#
# The wrapper pins, per target, the release archive hash
# and both binary hashes inside it: the archive hash
# authenticates the download, the binary hashes
# authenticate the cached pair, and neither a same-origin
# SHA256SUMS nor a cache-local marker is ever the
# authority. This script is the one place those hashes
# are produced: the release workflow runs it over the
# staging pairs and dist archives, publishes the result
# as a release asset, and the maintainer copies it over
# npm/pinned-hashes.json before `npm publish` (whose
# prepublish gate then verifies completeness).
#
# Refuses anything but the exact three targets with
# regular non-symlink files, and refuses to overwrite an
# existing output.
import argparse
import hashlib
import json
import os
import re
import sys

TARGETS = ("linux-x64", "linux-arm64", "android-arm64")
COMMENT = (
    "SHA256 of each release archive and of both binaries inside it "
    "(grass, grassc), copied from the published release "
    "pinned-hashes.json after the tag workflow runs and before npm "
    "publish. The wrapper refuses to download or run a cached pair "
    "whose archive and binary hashes are not pinned here, so the "
    "same-origin SHA256SUMS is never the sole authority and a forged "
    "cache marker cannot authenticate planted binaries. npm publish "
    "is gated on a complete pin set for the current version "
    "(scripts/check-pins.js)."
)


def fail(message):
    print(f"make-pinned-hashes: {message}", file=sys.stderr)
    return 1


def sha256_of(path):
    if os.path.islink(path) or not os.path.isfile(path):
        raise ValueError(f"not a regular file: {path}")
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--version", required=True)
    parser.add_argument("--staging", required=True,
                        help="directory holding <target>/grass and <target>/grassc")
    parser.add_argument("--dist", required=True,
                        help="directory holding grass-v<version>-<target>.zip")
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    if not re.fullmatch(r"\d+\.\d+\.\d+", args.version):
        parser.error("--version must be X.Y.Z")
    if os.path.lexists(args.out):
        return fail(f"refusing to overwrite existing output: {args.out}")

    pins = {}
    seen = {}
    try:
        for target in TARGETS:
            entry = {
                "archive": sha256_of(os.path.join(
                    args.dist, f"grass-v{args.version}-{target}.zip")),
                "grass": sha256_of(os.path.join(args.staging, target, "grass")),
                "grassc": sha256_of(os.path.join(args.staging, target, "grassc")),
            }
            for field, digest in entry.items():
                if digest in seen:
                    return fail(
                        f"hash for {target}/{field} repeats {seen[digest]}")
                seen[digest] = f"{target}/{field}"
            pins[target] = entry
    except (OSError, ValueError) as error:
        return fail(str(error))

    document = {"comment": COMMENT, "pins": {args.version: pins}}
    temp = f"{args.out}.tmp-{os.getpid()}"
    try:
        with open(temp, "w", encoding="utf-8") as handle:
            json.dump(document, handle, indent=2, sort_keys=True)
            handle.write("\n")
        os.rename(temp, args.out)
    except BaseException:
        try:
            os.unlink(temp)
        except OSError:
            pass
        raise
    print(f"pinned-hashes for v{args.version}: "
          + ", ".join(f"{t} archive {pins[t]['archive'][:12]}…" for t in TARGETS))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
