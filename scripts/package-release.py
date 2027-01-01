#!/usr/bin/env python3
# package-release.py — build one deterministic Grass release archive.
#
# The archive contains exactly the matched pair the npm wrapper
# installs: grass (Go CLI) and grassc (Rust compiler core), both
# executable, no directory prefix. The wrapper rejects any other
# entry set, so this script and npm/lib/run.js are one contract.
#
# Any-executable is not enough (audit B5): each input must be a
# regular non-symlink ELF64 little-endian executable for the
# target architecture, grass must carry the Go build-info magic,
# grassc must name the target's dynamic loader in PT_INTERP, the
# two must be distinct files, and both must contain the exact
# version string being packaged. A shell script, a binary for
# the wrong target, or a stale pair from another version is
# refused instead of zipped and checksummed as a release.
import argparse
import hashlib
import os
import re
import struct
import sys
import zipfile

# target -> (ELF e_machine, grassc PT_INTERP)
TARGETS = {
    "linux-x64": (62, "/lib64/ld-linux-x86-64.so.2"),
    "linux-arm64": (183, "/lib/ld-linux-aarch64.so.1"),
    "android-arm64": (183, "/system/bin/linker64"),
}
MAX_BINARY_BYTES = 128 * 1024 * 1024
GO_BUILDINFO_MAGIC = b"\xff Go buildinf:"


def fail(message):
    print(f"package-release: {message}", file=sys.stderr)
    return 1


def read_input(label, path):
    stat = os.lstat(path)
    if os.path.islink(path) or not os.path.isfile(path):
        raise ValueError(f"{label} is not a regular file: {path}")
    if not os.access(path, os.X_OK):
        raise ValueError(f"{label} is not executable: {path}")
    if stat.st_size == 0 or stat.st_size > MAX_BINARY_BYTES:
        raise ValueError(f"{label} size out of bounds: {path}")
    with open(path, "rb") as handle:
        return handle.read(), (stat.st_dev, stat.st_ino)


def check_elf(label, data, machine):
    if len(data) < 64 or data[:4] != b"\x7fELF":
        raise ValueError(f"{label} is not an ELF executable")
    if data[4] != 2 or data[5] != 1:
        raise ValueError(f"{label} is not ELF64 little-endian")
    e_type, e_machine = struct.unpack_from("<HH", data, 16)
    if e_type not in (2, 3):  # ET_EXEC or ET_DYN
        raise ValueError(f"{label} is not an executable ELF (type {e_type})")
    if e_machine != machine:
        raise ValueError(
            f"{label} ELF machine {e_machine} does not match target machine {machine}"
        )


def interp_of(data):
    e_phoff = struct.unpack_from("<Q", data, 32)[0]
    e_phentsize, e_phnum = struct.unpack_from("<HH", data, 54)
    for index in range(e_phnum):
        offset = e_phoff + index * e_phentsize
        if offset + 56 > len(data):
            break
        p_type = struct.unpack_from("<I", data, offset)[0]
        if p_type != 3:  # PT_INTERP
            continue
        p_offset, _p_vaddr, _p_paddr, p_filesz = struct.unpack_from(
            "<QQQQ", data, offset + 8
        )
        raw = data[p_offset : p_offset + p_filesz]
        return raw.split(b"\0")[0].decode("utf-8", "replace")
    return None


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
    machine, want_interp = TARGETS[args.target]
    try:
        grass, grass_id = read_input("grass", args.grass)
        grassc, grassc_id = read_input("grassc", args.grassc)
        if grass_id == grassc_id or grass == grassc:
            raise ValueError("grass and grassc are the same file")
        check_elf("grass", grass, machine)
        check_elf("grassc", grassc, machine)
        if GO_BUILDINFO_MAGIC not in grass:
            raise ValueError("grass carries no Go build-info (not the Go CLI)")
        interp = interp_of(grassc)
        if interp != want_interp:
            raise ValueError(
                f"grassc interpreter {interp!r} does not match {want_interp!r}"
            )
        version = args.version.encode()
        for label, data in (("grass", grass), ("grassc", grassc)):
            if version not in data:
                raise ValueError(f"{label} does not contain version {args.version}")
    except (OSError, ValueError) as error:
        return fail(str(error))

    os.makedirs(args.out_dir, exist_ok=True)
    asset = f"grass-v{args.version}-{args.target}.zip"
    out = os.path.join(args.out_dir, asset)
    if os.path.lexists(out):
        return fail(f"refusing to overwrite existing asset: {out}")
    temp = f"{out}.tmp-{os.getpid()}"
    try:
        with zipfile.ZipFile(temp, "w", compression=zipfile.ZIP_DEFLATED,
                             compresslevel=9) as archive:
            for name, data in (("grass", grass), ("grassc", grassc)):
                info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
                info.create_system = 3
                info.external_attr = 0o100755 << 16
                info.compress_type = zipfile.ZIP_DEFLATED
                archive.writestr(info, data)
        os.rename(temp, out)
    except BaseException:
        try:
            os.unlink(temp)
        except OSError:
            pass
        raise

    digest = hashlib.sha256()
    with open(out, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    print(f"{digest.hexdigest()}  {asset}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
