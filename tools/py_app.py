#!/usr/bin/env python3
"""
Digest and signature of a NexusAI OS Python app (2026-12-24, UCF SBX-001).

An app is a folder `<name>/` with `main.py`.  What is signed is the SHA-256 of

    nxapp-py-1
    <name>
    <relative path> <size> <sha256 hex>     one line per .py and .mpy file,
                                            sorted by path bytes

exactly as `src/kernel/app_code.rs` builds it on the device; the folder is
refused for the same reasons (no main.py, more than 64 code files, more than
2 MiB of code, a path the device will not take).  Data files are not covered.
Symlinks are refused: what is signed must be what is copied to the device.

The manifest is the NSMF blob of `sign_sandbox_manifest.py`, hybrid only, and
belongs on the device at /opt/nxapps/<name>.py.nsmf.

Usage
-----
    python3 tools/py_app.py digest <folder>
    python3 tools/py_app.py sign <folder> --key ed25519.pem --pq-key mldsa.pem \
        --script-id 40 --version 1 --caps fs-read,audit-write --out <name>.py.nsmf

Dependencies: pip install cryptography; OpenSSL >= 3.5 for ML-DSA-65.
"""
from __future__ import annotations

import argparse
import hashlib
import os
import re
import stat
import sys
from pathlib import Path

import app_profile
import sign_sandbox_manifest
from cryptography.exceptions import UnsupportedAlgorithm
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import load_pem_private_key

# The limits of src/kernel/app_code.rs and the app-name rule of
# src/kernel/wasi_shim.rs (`valid_app_name`).
MAX_FILES = 64
MAX_BYTES = 2 * 1024 * 1024
MAX_PATH = 255
# What the device can store (src/kernel/fs.rs: MAX_NAME_LEN per component,
# MAX_PATH_LEN for the whole path with its leading slash) and the ids an app
# may have (src/kernel/app_ids.rs).
FS_NAME_MAX = 32
FS_PATH_MAX = 192
APP_IDS = range(32, 64)
# Names an `import` in a signed app never looks for in the app's folder
# (2026-12-24, `mp_import_stat` in micropython_port/nexusai_mp.c): modules of
# the MicroPython library built in, and the VMODS table and native modules of
# the port.  Kept equal to that file by tests/python/test_py_app.py; names
# with a leading "_" are the port's own and left out.
STOCK_MODULES = frozenset(
    "array binascii builtins collections gc io json math micropython random re struct sys".split()
)
OS_MODULES = STOCK_MODULES | frozenset(
    ("agent_os asyncio audio audit barcode base64 bluetooth botocore camera cloud cv2 "
     "demo_gui_customization demo_medical_protocols demo_native_rag demo_video_interactive dicom "
     "display doc elevenlabs fhir gl grpc gui gui_demo gui_illustration gui_video_player hashlib hl7 "
     "ieee11073 kubernetes langchain lxml machine medchan medimage mllp nexusdoc nn numpy nxgraph "
     "onnx os pandas pdf pip records requests results scipy server shapely skimage sklearn smart_auth "
     "socket sso text_echo text_save time tokenizers ui utime voice webhook wlan").split()
)
NAME = re.compile(r"[a-z0-9_-]{1,24}")


def _good_path(rel: str) -> bool:
    """Printable ASCII, no space or backslash; a walk yields no '.' or '..'."""
    return len(rel) <= MAX_PATH and all("!" <= c <= "~" and c != "\\" for c in rel)


def _code_files(root: str, prefix: str = "") -> list[tuple[str, str, int]]:
    """(relative path, file path, size) of every code file, symlinks refused."""
    found: list[tuple[str, str, int]] = []
    with os.scandir(root) as entries:
        for e in entries:
            rel = prefix + e.name
            st = e.stat(follow_symlinks=False)
            if stat.S_ISLNK(st.st_mode):
                raise SystemExit(f"py_app: {ascii(rel)} is a symlink; copy the file into the app")
            if stat.S_ISDIR(st.st_mode):
                found += _code_files(e.path, rel + "/")
            elif rel.endswith((".py", ".mpy")) or rel == app_profile.FILE:
                if not stat.S_ISREG(st.st_mode):
                    raise SystemExit(f"py_app: {ascii(rel)} is not a regular file")
                if not _good_path(rel):
                    raise SystemExit(
                        f"py_app: bad path {ascii(rel)}: at most {MAX_PATH} bytes of printable ASCII,"
                        " no space or backslash"
                    )
                found.append((rel, e.path, st.st_size))
    return found


def text(folder: str) -> bytes:
    """The signed text of the app in `folder`, or SystemExit with the reason."""
    # abspath also drops a trailing slash, which would hide a symlinked folder.
    root = os.path.abspath(folder)
    name = os.path.basename(root)
    if os.path.islink(root):
        raise SystemExit(f"py_app: {ascii(folder)} is a symlink; give the app folder itself")
    if not NAME.fullmatch(name):
        raise SystemExit(f"py_app: bad app name {ascii(name)}: the folder name must be 1..24 of a-z 0-9 _ -")
    files = _code_files(root)
    if len(files) > MAX_FILES:
        raise SystemExit(f"py_app: {len(files)} code files, an app holds at most {MAX_FILES}")
    if sum(size for _, _, size in files) > MAX_BYTES:
        raise SystemExit("py_app: the code is larger than 2 MiB")
    if not any(rel == "main.py" for rel, _, _ in files):
        raise SystemExit("py_app: no main.py in the app folder")
    try:
        app_profile.check_folder(Path(root))
    except app_profile.Bad as e:
        raise SystemExit(f"py_app: {app_profile.FILE}: {e}") from None
    lines = ["nxapp-py-1", name]
    # The paths are ASCII, so str order is byte order, as on the device.
    for rel, path, _ in sorted(files):
        data = Path(path).read_bytes()
        lines.append(f"{rel} {len(data)} {hashlib.sha256(data).hexdigest()}")
    return ("\n".join(lines) + "\n").encode("ascii")


def cmd_digest(a: argparse.Namespace) -> int:
    print(hashlib.sha256(text(a.folder)).hexdigest())
    return 0


def _check_storable(signed: bytes) -> None:
    """Refuse before signing what the device's file system would refuse."""
    _, name, *lines = signed.decode("ascii").splitlines()
    for line in lines:
        rel = line.split(" ", 1)[0]
        if any(len(c) > FS_NAME_MAX for c in rel.split("/")):
            raise SystemExit(f"py_app: {rel}: the device takes names of at most {FS_NAME_MAX} bytes")
        if len(f"/sandbox/{name}/{rel}") > FS_PATH_MAX:
            raise SystemExit(f"py_app: {rel}: /sandbox/{name}/... would be longer than {FS_PATH_MAX} bytes")


def _hidden_by_os(signed: bytes) -> list[tuple[str, str]]:
    """(code file, OS module that is imported in its place)."""
    found = []
    for line in signed.decode("ascii").splitlines()[2:]:
        rel = line.split(" ", 1)[0]
        if rel == app_profile.FILE:
            continue
        # Folders too: a package `json/` is hidden like a `json.py`.
        for part in rel.rsplit(".", 1)[0].split("/"):
            if part in OS_MODULES:
                found.append((rel, part))
                break
    return found


def cmd_sign(a: argparse.Namespace) -> int:
    if a.script_id not in APP_IDS:
        raise SystemExit(f"py_app: --script-id {a.script_id}: an app's id is 32..63")
    signed = text(a.folder)
    _check_storable(signed)
    bits = sign_sandbox_manifest.caps_bits(a.caps)
    key = Path(a.key).read_bytes()
    try:
        sk = load_pem_private_key(key, password=None)
    except (ValueError, TypeError, UnsupportedAlgorithm):
        # TypeError: the key is protected by a password.
        raise SystemExit("py_app: --key is no readable private key (PEM, without a password)") from None
    if not isinstance(sk, Ed25519PrivateKey):
        raise SystemExit("py_app: --key is not an Ed25519 private key")
    blob = sign_sandbox_manifest.build(sk, a.script_id, a.version, bits, signed, Path(a.pq_key))
    Path(a.out).write_bytes(blob)
    print(f"sign: {a.out} script_id={a.script_id} version={a.version} caps=0x{bits:x}"
          f" digest={hashlib.sha256(signed).hexdigest()}")
    # The manifest's rights replace the common set, so these two surprise.
    for right, effect in (("fs-read", "it cannot import its own helper files"),
                          ("audit-write", "it prints nothing")):
        if not bits & (1 << sign_sandbox_manifest.CAPS[right]):
            print(f"py_app: warning: without {right} the app runs but {effect}", file=sys.stderr)
    for rel, name in _hidden_by_os(signed):
        print(f"py_app: warning: {rel}: `{name}` is the name of an OS module; in a signed app an import"
              " takes the OS module, not the app's file - give yours another name", file=sys.stderr)
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description="Digest and sign a NexusAI OS Python app.")
    sub = ap.add_subparsers(dest="cmd", required=True)
    d = sub.add_parser("digest")
    d.add_argument("folder")
    s = sub.add_parser("sign")
    s.add_argument("folder")
    s.add_argument("--key", required=True, help="Ed25519 private key (PEM)")
    s.add_argument("--pq-key", required=True, help="ML-DSA-65 private key (PEM)")
    s.add_argument("--script-id", type=int, required=True)
    s.add_argument("--version", type=int, required=True)
    s.add_argument("--caps", required=True, help="comma list: " + ",".join(sign_sandbox_manifest.CAPS))
    s.add_argument("--out", required=True)
    a = ap.parse_args(argv)
    try:
        return {"digest": cmd_digest, "sign": cmd_sign}[a.cmd](a)
    except OSError as e:
        raise SystemExit(f"py_app: {e}")


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
