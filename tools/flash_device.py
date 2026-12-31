#!/usr/bin/env python3
"""
NexusAI OS device flasher — Etcher-style disk-image writer for
Orange Pi and Raspberry Pi targets, with per-device identity injection.

Wraps the platform's raw-block tooling (`diskutil` + `dd` on macOS,
`lsblk` + `dd` on Linux) behind a single Python entry point that adds
the safety + auditability the bare commands lack:

  * **Refuses to flash system / boot disks**.  An accidental
    `dd if=… of=/dev/sda` on a developer laptop is the most expensive
    mistake in this tool's design space; we go out of our way to make
    it impossible.
  * **Per-device identity injection** at flash time.  Pulls the
    matching bundle from `provisioning/<serial>/` (produced by
    `tools/provision_device.py`) and copies the cert/key/SSH/seed
    onto the boot partition AFTER `dd` completes.  The operator does
    one command per device; the binding stays per-device.
  * **Post-write verification** via SHA-256 readback of the first
    `--verify-bytes` (default 16 MiB) — catches half-finished writes,
    cable bounces, USB reseating issues.
  * **Audit trail** in `state/flash/flash-manifest.json` recording
    serial, image hash, target device path, identity-bundle hash,
    timestamp, operator (USER env var).

Three subcommands cover the full operator workflow:

    flash_device.py list                  # what can I flash to?
    flash_device.py flash …               # do the flash
    flash_device.py inject …              # mount + drop identity files

Typical workflows:

    # 1. Build the image once.
    make image-raspberry-pi

    # 2. List candidate block devices (refuses system disks).
    python3 tools/flash_device.py list

    # 3. Provision a serial.
    make provision SERIAL=DEV-0001 HOSTNAME=dev0001.example.com \
        CA_CERT=manufacturing/ca.crt CA_KEY=manufacturing/ca.key

    # 4. Flash the image AND inject the per-device identity.
    python3 tools/flash_device.py flash \
        --image .state/board-images/raspberry-pi/disk.img \
        --device /dev/disk4 \
        --serial DEV-0001 \
        --confirm

    # 5. Repeat (4) per serial; the identity bundle ensures every
    #    flashed card is unique.

Exit codes:
    0  success
    1  flash failed (write, verify, or post-flash injection)
    2  invalid invocation / safety refusal
"""

from __future__ import annotations

import argparse
import datetime as _dt
import getpass
import gzip
import hashlib
import json
import lzma
import os
import pathlib
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, asdict
from typing import Optional

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_FLASH_LOG = REPO_ROOT / "state" / "flash" / "flash-manifest.json"
DEFAULT_PROVISION_ROOT = REPO_ROOT / "provisioning"

# Block-size for `dd`.  4 MiB hits the sweet spot for SD cards on USB —
# bigger than that and the kernel buffer-fills before the card flushes;
# smaller and we make too many syscalls.  No good empirical data says
# operators want this configurable.
DEFAULT_BLOCK_SIZE = 4 * 1024 * 1024
DEFAULT_VERIFY_BYTES = 16 * 1024 * 1024  # 16 MiB

# Anything larger than this is almost certainly an HDD and almost
# certainly NOT what the operator wanted to flash.  We refuse with a
# clear message.
SUSPICIOUS_LARGE_DEVICE_BYTES = 1024 * 1024 * 1024 * 1024  # 1 TiB

# Common partition mountpoints we MUST refuse to overwrite — these
# would be flashing the developer's own laptop.
PROTECTED_MOUNTPOINTS = (
    "/", "/boot", "/home", "/usr", "/var", "/etc", "/sbin", "/bin",
    "/private", "/System", "/Applications", "/Users",
)


# ─── data classes ────────────────────────────────────────────────────────────


@dataclass
class BlockDevice:
    """Operating-system-agnostic block-device snapshot."""
    path: str            # e.g. /dev/disk4 (macOS) or /dev/sdb (Linux)
    size_bytes: int
    model: str           # vendor / product string, best-effort
    is_system: bool      # True if the OS is running from this device
    mountpoints: list[str]
    removable: bool
    raw_metadata: dict   # platform-specific dump (for `--verbose` debugging)


@dataclass
class FlashRecord:
    """Post-flash audit row.  Persisted to `flash-manifest.json` so we
    have a permanent record of what was written where, and which
    per-device identity (if any) was bound to that card."""
    serial: Optional[str]
    image_path: str
    image_sha256: str
    device_path: str
    device_size_bytes: int
    bytes_written: int
    verify_sha256: Optional[str]
    verify_match: Optional[bool]
    identity_bundle_path: Optional[str]
    identity_bundle_sha256: Optional[str]
    operator: str
    started_at_utc: str
    completed_at_utc: str
    success: bool
    detail: str


# ─── infrastructure helpers ──────────────────────────────────────────────────


def _which_or_die(prog: str) -> str:
    p = shutil.which(prog)
    if not p:
        sys.exit(f"flash_device: required tool '{prog}' not found in PATH")
    return p


def _run(cmd: list[str], *, check: bool = True,
         input_data: Optional[bytes] = None,
         timeout: Optional[int] = None) -> subprocess.CompletedProcess:
    return subprocess.run(
        cmd, check=check, capture_output=True, input=input_data,
        timeout=timeout,
    )


def _human_size(b: int) -> str:
    for unit in ("B", "KiB", "MiB", "GiB", "TiB"):
        if abs(b) < 1024.0:
            return f"{b:.1f} {unit}"
        b /= 1024.0
    return f"{b:.1f} PiB"


def _is_macos() -> bool:
    return platform.system() == "Darwin"


def _is_linux() -> bool:
    return platform.system() == "Linux"


def _raw_device_path(path: str) -> str:
    """Return the fast raw device path on platforms that expose one."""
    if _is_macos() and path.startswith("/dev/disk"):
        return path.replace("/dev/disk", "/dev/rdisk", 1)
    return path


def _extract_sha256(text: str) -> Optional[str]:
    match = re.search(r"\b([0-9a-fA-F]{64})\b", text)
    return match.group(1).lower() if match else None


def _resolve_checksum(image: pathlib.Path, args: argparse.Namespace) -> tuple[Optional[str], Optional[str]]:
    """Resolve expected image SHA-256 from explicit value or sidecar file.

    Returns `(expected_sha256, source_description)`.
    """
    if args.checksum_sha256:
        expected = args.checksum_sha256.strip().lower()
        if not re.fullmatch(r"[0-9a-f]{64}", expected):
            raise FlashRefused("--checksum-sha256 must be exactly 64 hex characters")
        return expected, "--checksum-sha256"

    checksum_file: Optional[pathlib.Path] = None
    if args.checksum_file:
        checksum_file = pathlib.Path(args.checksum_file).expanduser().resolve()
        if not checksum_file.is_file():
            raise FlashRefused(f"checksum file not found: {checksum_file}")
    elif not args.skip_checksum:
        candidates = [
            pathlib.Path(str(image) + ".sha256"),
            pathlib.Path(str(image) + ".sha"),
            image.with_suffix(image.suffix + ".sha256"),
            image.with_suffix(image.suffix + ".sha"),
            image.with_suffix(".sha256"),
            image.with_suffix(".sha"),
        ]
        for c in candidates:
            if c.is_file():
                checksum_file = c
                break

    if checksum_file is None:
        return None, None

    text = checksum_file.read_text(errors="replace")
    expected = _extract_sha256(text)
    if not expected:
        raise FlashRefused(f"no SHA-256 value found in checksum file: {checksum_file}")
    return expected, str(checksum_file)


def validate_image_checksum(image: pathlib.Path, args: argparse.Namespace) -> tuple[bool, Optional[str]]:
    expected, source = _resolve_checksum(image, args)
    if expected is None:
        print("[flash] checksum validation: skipped (no checksum provided/found)")
        return True, None

    print(f"[flash] checksum validation: computing SHA-256 for {image.name}…")
    actual = _file_sha256(image)
    if actual != expected:
        raise FlashRefused(
            f"checksum mismatch for {image}: expected {expected}, got {actual}"
        )
    print(f"[flash] checksum validation: ok ({source})")
    return True, expected


def _decompress_image_to_temp(source: pathlib.Path) -> tuple[pathlib.Path, pathlib.Path]:
    """Decompress supported image formats to a temp .img file.

    Returns `(decompressed_path, temp_dir)`.
    """
    suffix = source.suffix.lower()
    tmp_dir = pathlib.Path(tempfile.mkdtemp(prefix="nexusai-flash-img-"))
    out = tmp_dir / source.with_suffix("").name
    if out.suffix.lower() != ".img":
        out = tmp_dir / (source.stem + ".img")

    if suffix == ".xz":
        with lzma.open(source, "rb") as r, out.open("wb") as w:
            shutil.copyfileobj(r, w)
    elif suffix == ".gz":
        with gzip.open(source, "rb") as r, out.open("wb") as w:
            shutil.copyfileobj(r, w)
    elif suffix == ".zst":
        zstd = shutil.which("zstd")
        if not zstd:
            raise FlashRefused(".zst images require 'zstd' in PATH")
        res = subprocess.run([zstd, "-d", "-f", "-c", str(source)], stdout=out.open("wb"))
        if res.returncode != 0:
            raise FlashRefused(f"zstd decompression failed with exit code {res.returncode}")
    else:
        raise FlashRefused(f"unsupported compressed image format: {source.suffix}")

    return out, tmp_dir


def prepare_image_for_flash(image: pathlib.Path) -> tuple[pathlib.Path, Optional[pathlib.Path]]:
    """Return a flash-ready raw image path.

    If the source is compressed, this creates a temporary decompressed image and
    returns `(decompressed_path, temp_dir_to_cleanup)`.
    """
    suffix = image.suffix.lower()
    if suffix in {".xz", ".gz", ".zst"}:
        print(f"[flash] decompressing {image.name}…")
        decompressed, tmp_dir = _decompress_image_to_temp(image)
        print(f"[flash] decompressed image → {decompressed}")
        return decompressed, tmp_dir
    return image, None


# ─── platform-specific block-device discovery ────────────────────────────────


def _list_devices_macos() -> list[BlockDevice]:
    """Enumerate physical disks via `diskutil list -plist`.  We use the
    plist form because the human-readable form mixes whitespace styles
    across macOS releases and is brittle to parse.
    """
    diskutil = _which_or_die("diskutil")
    out = _run([diskutil, "list", "-plist", "physical"]).stdout
    import plistlib
    parsed = plistlib.loads(out)
    devices: list[BlockDevice] = []
    for entry in parsed.get("AllDisksAndPartitions", []):
        path = "/dev/" + entry.get("DeviceIdentifier", "?")
        info = _run([diskutil, "info", "-plist", path]).stdout
        info_parsed = plistlib.loads(info)
        size_b = int(info_parsed.get("TotalSize", 0))
        # Identify system disks via "RAID" / "Internal" / matching
        # the boot device.  Internal physical disks are presumed
        # system disks unless proven otherwise.
        is_internal = bool(info_parsed.get("Internal", False))
        # Find the mountpoint(s) of every partition.
        mountpoints: list[str] = []
        for part in entry.get("Partitions", []):
            mp = part.get("MountPoint", "")
            if mp:
                mountpoints.append(mp)
        is_system = is_internal or any(mp in PROTECTED_MOUNTPOINTS for mp in mountpoints)
        # macOS removable detection uses the `RemovableMedia` /
        # `Removable` keys, both unreliable.  Fall back to "external"
        # = removable.
        removable = not is_internal
        devices.append(BlockDevice(
            path=path,
            size_bytes=size_b,
            model=info_parsed.get("MediaName", "") or info_parsed.get("DeviceModel", ""),
            is_system=is_system,
            mountpoints=mountpoints,
            removable=removable,
            raw_metadata={"diskutil_info": info_parsed},
        ))
    return devices


def _list_devices_linux() -> list[BlockDevice]:
    """Enumerate block devices via `lsblk -J`."""
    lsblk = _which_or_die("lsblk")
    out = _run([
        lsblk, "-J", "-b",
        "-o", "NAME,SIZE,MODEL,RM,RO,MOUNTPOINT,TYPE,TRAN,VENDOR",
    ]).stdout
    parsed = json.loads(out)
    devices: list[BlockDevice] = []
    for d in parsed.get("blockdevices", []):
        if d.get("type") != "disk":
            continue
        name = d.get("name", "")
        path = f"/dev/{name}"
        size = int(d.get("size", 0))
        # Walk children for mountpoints.
        mounts: list[str] = []
        if d.get("mountpoint"):
            mounts.append(d["mountpoint"])
        for child in d.get("children", []):
            mp = child.get("mountpoint")
            if mp:
                mounts.append(mp)
        is_system = any(mp in PROTECTED_MOUNTPOINTS for mp in mounts)
        removable = bool(d.get("rm"))
        devices.append(BlockDevice(
            path=path,
            size_bytes=size,
            model=(d.get("vendor") or "").strip() + " " + (d.get("model") or "").strip(),
            is_system=is_system,
            mountpoints=mounts,
            removable=removable,
            raw_metadata=d,
        ))
    return devices


def list_block_devices() -> list[BlockDevice]:
    if _is_macos():
        return _list_devices_macos()
    if _is_linux():
        return _list_devices_linux()
    sys.exit("flash_device: only macOS and Linux are supported.")


# ─── safety gate ─────────────────────────────────────────────────────────────


class FlashRefused(Exception):
    """Operator-facing safety refusal.  Caller catches and exits 2."""


# Text build.rs puts into a kernel built with the LAB example trust-bundle
# root (`make cert-example`, CERT_EXAMPLE=1) and into no other.  Kernels are
# stored uncompressed in every image this tool writes.
CERT_LAB_ROOT_MARKER = b"NXCERT-LAB-EXAMPLE-ROOT"


def image_has_lab_cert_root(image: pathlib.Path) -> bool:
    """True when `image` holds a kernel built with the lab example root."""
    tail = b""
    with open(image, "rb") as f:
        while True:
            chunk = f.read(4 * 1024 * 1024)
            if not chunk:
                return False
            if CERT_LAB_ROOT_MARKER in tail + chunk:
                return True
            tail = chunk[-(len(CERT_LAB_ROOT_MARKER) - 1):]


def refuse_lab_cert_root_with_serial(image: pathlib.Path, serial: Optional[str]) -> None:
    """A device that gets an identity must not trust the lab example root:
    its private key lies on a build machine (2026-12-31)."""
    if serial and image_has_lab_cert_root(image):
        raise FlashRefused(
            f"{image} was built with the LAB example trust-bundle root "
            "(CERT_EXAMPLE=1); it gets no device identity (--serial). "
            "Rebuild with CERT_EXAMPLE=0 or the real NEXUSAI_CERT_* settings."
        )


def safety_check(device: BlockDevice, *, allow_large: bool) -> None:
    """Refuse to flash to anything that looks like a system disk.

    Conservative by default — better to refuse a flashable card and
    make the operator override than write garbage to a developer
    laptop's root disk.  The override is `--i-know-what-im-doing`,
    which is intentionally clunky.
    """
    if device.is_system:
        raise FlashRefused(
            f"{device.path} is a system disk (mounts: {device.mountpoints}); "
            "refusing to flash."
        )
    for mp in device.mountpoints:
        if mp in PROTECTED_MOUNTPOINTS:
            raise FlashRefused(
                f"{device.path} has a partition mounted at {mp!r} "
                "(protected mount-point)."
            )
    if device.size_bytes >= SUSPICIOUS_LARGE_DEVICE_BYTES and not allow_large:
        raise FlashRefused(
            f"{device.path} is {_human_size(device.size_bytes)} — "
            "too large to be an SD card / eMMC.  Pass --allow-large if "
            "you really mean to flash this."
        )
    if device.size_bytes < 64 * 1024 * 1024:
        raise FlashRefused(
            f"{device.path} is only {_human_size(device.size_bytes)} — "
            "too small for any NexusAI OS image."
        )


def is_sd_like(device: BlockDevice) -> bool:
    """True when `device` looks like a card, so it may be auto-selected.

    BlockDevice.removable is not enough on macOS, where it just means "not
    internal" and so covers an external backup SSD.  A USB reader reports
    RemovableMedia and a built-in one reports the Secure Digital protocol.
    Built-in SD hosts on Linux commonly report rm=0, hence the mmcblk test.
    A reader that misreports is still flashable by naming it with --device.
    """
    info = device.raw_metadata.get("diskutil_info")
    if info is not None:
        return (bool(info.get("RemovableMedia") or info.get("Removable"))
                or info.get("BusProtocol") == "Secure Digital")
    return device.removable or device.path.startswith("/dev/mmcblk")


def usable_sd_cards(devices: list[BlockDevice], *,
                    allow_large: bool) -> list[BlockDevice]:
    """Card-like devices the safety gate would accept (an empty reader reports
    size 0 and is refused as too small, so it does not count as a card)."""
    usable = []
    for device in devices:
        if not is_sd_like(device):
            continue
        try:
            safety_check(device, allow_large=allow_large)
        except FlashRefused:
            continue
        usable.append(device)
    return usable


# ─── unmount helpers ─────────────────────────────────────────────────────────


def unmount_target(device: BlockDevice) -> None:
    """`dd` won't write to a device that has any partitions mounted.
    macOS: `diskutil unmountDisk` (atomic for the whole device).
    Linux: walk children, `umount` each.  We never `umount -l` (lazy)
    because lazy unmount lets writes complete to a stale fs and is a
    documented data-loss class.
    """
    if not device.mountpoints:
        return
    if _is_macos():
        diskutil = _which_or_die("diskutil")
        try:
            _run([diskutil, "unmountDisk", device.path])
        except subprocess.CalledProcessError as e:
            raise FlashRefused(
                f"failed to unmount {device.path}: {e.stderr.decode(errors='replace').strip()}"
            )
    else:  # Linux
        umount = _which_or_die("umount")
        for mp in device.mountpoints:
            try:
                _run([umount, mp])
            except subprocess.CalledProcessError as e:
                raise FlashRefused(
                    f"failed to umount {mp}: {e.stderr.decode(errors='replace').strip()}"
                )


def remount_target(device: BlockDevice) -> Optional[str]:
    """After `dd`, the OS should automount the boot partition again
    (the partition table just got rewritten so the kernel re-probes).
    Best-effort: poll for a mountpoint; return it when found, or None.
    Caller uses this to copy the per-device identity bundle on top.
    """
    deadline = time.time() + 30
    if _is_macos():
        diskutil = _which_or_die("diskutil")
        # Force a re-probe so automount triggers.
        try:
            _run([diskutil, "list", device.path])
        except subprocess.CalledProcessError:
            pass
        while time.time() < deadline:
            try:
                out = _run([diskutil, "info", "-plist", device.path]).stdout
                import plistlib
                info = plistlib.loads(out)
                # Walk partitions for any mounted one.
                for part in info.get("AllPhysicalDrives", []):
                    pass
            except Exception:
                pass
            # Fastest path: just re-list and pick the first mountpoint.
            for d in _list_devices_macos():
                if d.path == device.path and d.mountpoints:
                    return d.mountpoints[0]
            time.sleep(1)
        return None
    else:
        # Linux: run partprobe + look for a mount.
        partprobe = shutil.which("partprobe")
        if partprobe:
            _run([partprobe, device.path], check=False)
        while time.time() < deadline:
            for d in _list_devices_linux():
                if d.path == device.path and d.mountpoints:
                    return d.mountpoints[0]
            time.sleep(1)
        return None


def eject_target(device: BlockDevice) -> None:
    """Best-effort media eject after a successful flash.

    On macOS this issues `diskutil eject <device>` so Finder stops opening the
    boot volume after write completion.  On Linux we try `udisksctl power-off`
    when available and otherwise no-op.
    """
    if _is_macos():
        diskutil = _which_or_die("diskutil")
        try:
            _run([diskutil, "eject", device.path])
            print(f"[flash] ejected {device.path}")
        except subprocess.CalledProcessError as e:
            print(
                f"[flash] WARNING: failed to eject {device.path}: "
                f"{e.stderr.decode(errors='replace').strip()}",
                file=sys.stderr,
            )
        return

    # Linux: optional best-effort power-off for removable media.
    if _is_linux():
        udisksctl = shutil.which("udisksctl")
        if not udisksctl:
            return
        try:
            _run([udisksctl, "power-off", "-b", device.path])
            print(f"[flash] powered off {device.path}")
        except subprocess.CalledProcessError as e:
            print(
                f"[flash] WARNING: failed to power off {device.path}: "
                f"{e.stderr.decode(errors='replace').strip()}",
                file=sys.stderr,
            )


# ─── identity injection ──────────────────────────────────────────────────────


def _bundle_dir(serial: str) -> pathlib.Path:
    if not re.fullmatch(r"[A-Za-z0-9_-]+", serial):
        raise FlashRefused(f"serial {serial!r} fails [A-Za-z0-9_-]+ check")
    p = DEFAULT_PROVISION_ROOT / serial
    if not p.is_dir():
        raise FlashRefused(
            f"no provisioning bundle for serial {serial!r} at {p}; "
            "run `make provision SERIAL=… HOSTNAME=… CA_CERT=… CA_KEY=…` first."
        )
    return p


def inject_identity(serial: str, mount_point: pathlib.Path) -> str:
    """Copy the per-device identity bundle to the target's boot
    partition.  Layout under the boot mount:

        nexusai/identity/tls_cert.pem
        nexusai/identity/tls_key.pem
        nexusai/identity/ssh_host_ed25519
        nexusai/identity/fs_key_seed.bin
        nexusai/identity/manifest.json

    The kernel reads `nexusai/identity/manifest.json` at first boot,
    moves the contents into the encrypted FS, and removes the boot-
    partition copy (so the secrets don't sit in plain on the FAT).
    """
    bundle = _bundle_dir(serial)
    target = mount_point / "nexusai" / "identity"
    target.mkdir(parents=True, exist_ok=True)
    expected = (
        "tls_cert.pem", "tls_key.pem",
        "ssh_host_ed25519", "ssh_host_ed25519.pub",
        "fs_key_seed.bin", "manifest.json",
    )
    sha = hashlib.sha256()
    for name in expected:
        src = bundle / name
        if not src.exists():
            raise FlashRefused(
                f"bundle {bundle} missing {name}; rerun provisioning."
            )
        data = src.read_bytes()
        sha.update(name.encode() + b"\0" + data + b"\0")
        (target / name).write_bytes(data)
    # Optional CA cert if present.
    ca = bundle / "ca_cert.pem"
    if ca.exists():
        data = ca.read_bytes()
        sha.update(b"ca_cert.pem\0" + data + b"\0")
        (target / "ca_cert.pem").write_bytes(data)
    return sha.hexdigest()


# ─── flash + verify ──────────────────────────────────────────────────────────


def _file_sha256(path: pathlib.Path, *, max_bytes: Optional[int] = None) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        if max_bytes is None:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        else:
            remaining = max_bytes
            while remaining > 0:
                chunk = f.read(min(1 << 20, remaining))
                if not chunk:
                    break
                h.update(chunk)
                remaining -= len(chunk)
    return h.hexdigest()


def _block_sha256(path: str, *, max_bytes: int) -> str:
    """Hash the first `max_bytes` of a block device by reading raw."""
    h = hashlib.sha256()
    remaining = max_bytes
    with open(path, "rb") as f:
        while remaining > 0:
            chunk = f.read(min(1 << 20, remaining))
            if not chunk:
                break
            h.update(chunk)
            remaining -= len(chunk)
    return h.hexdigest()


def write_image(image: pathlib.Path, device: BlockDevice,
                *, block_size: int) -> int:
    """`dd if=image of=device bs=<block_size>` — refuses to recover
    from a partial write; the caller's verification step catches that
    case explicitly.
    """
    dd = _which_or_die("dd")
    # macOS: writing to /dev/diskN is buffered; use /dev/rdiskN for
    # raw + ~10× speed.  We mirror Etcher's behaviour here.
    target = _raw_device_path(device.path)
    wipe_stale_head_metadata(device)
    cmd = [
        dd,
        f"if={image}",
        f"of={target}",
        f"bs={block_size}",
        "status=progress",
    ]
    print(f"[flash] dd → {target} (block={_human_size(block_size)})")
    # We can't capture-and-stream `status=progress` cleanly, so let
    # dd's stderr go to the operator's terminal directly.
    res = subprocess.run(cmd)
    if res.returncode != 0:
        raise FlashRefused(f"dd failed with exit code {res.returncode}")
    wipe_stale_tail_metadata(device)
    # Sync so the write is on the medium before we read it back.
    sync = shutil.which("sync")
    if sync:
        _run([sync], check=False)
    # Return the image size (what we wrote).
    return image.stat().st_size


# degraded-review I-3 (2026-11-27): a provisioned-hmac kernel no longer
# formats a non-blank EFS2 region it cannot open (a volume under another
# build host's seed, a re-provisioned image): it boots DEGRADED and writes
# nothing.  The first cut of this fix zeroed the EFS2 superblock reservation
# (8 sectors) after EVERY full image flash - which also destroyed a volume
# the SAME key opens: a routine reflash of a provisioned image used to keep
# its users, recordings and audit chain, and silently lost them.  Owner rule
# (2026-11-27 final review): never destroy something the user depends on to
# fix our own bug.  So the volume is KEPT by default; `--wipe-fs-volume`
# zeroes it, after a confirmation that names what is lost (`--yes` skips the
# prompt; with no terminal and no `--yes` the flash is refused before any
# write).  A kept volume from another key boots degraded and says how to
# resolve it (`format fs CONFIRM` at the local console) - one line after the
# flash says so too.  The region base is taken from the image itself: the 5B
# LLM images carry the KV-region reservation marker
# (tools/reserve_kv_region.py), whose region ends exactly at the EFS2 base.
# No marker -> `--wipe-fs-volume` is refused before writing (never a guessed
# LBA: a MoE card keeps model packs above 4 GiB).
KV_MARKER = b"NXKVRSV1"
KV_REGION_SECTORS = 786_432  # tools/reserve_kv_region.py REGION_SECTORS
EFS2_SB_SECTORS = 8


def efs2_base_from_image(image: pathlib.Path) -> Optional[int]:
    """EFS2 region base LBA implied by the image's KV-region marker, or None."""
    sectors = image.stat().st_size // 512
    with open(image, "rb") as fh:
        for marker_lba in (sectors - 1, sectors - KV_REGION_SECTORS):
            if marker_lba < 0:
                continue
            fh.seek(marker_lba * 512)
            if fh.read(len(KV_MARKER)) == KV_MARKER:
                return marker_lba + KV_REGION_SECTORS
    return None


def wipe_stale_fs_superblock(image: pathlib.Path, device: BlockDevice) -> Optional[int]:
    """Zero the EFS2 superblock reservation on `device` (see above)."""
    base = efs2_base_from_image(image)
    if base is None or (base + EFS2_SB_SECTORS) * 512 > device.size_bytes:
        return None
    dd = _which_or_die("dd")
    target = _raw_device_path(device.path)
    cmd = [dd, "if=/dev/zero", f"of={target}", "bs=512", f"seek={base}",
           f"count={EFS2_SB_SECTORS}", "conv=notrunc"]
    print(f"[flash] wiping the EFS2 data volume at LBA {base} (--wipe-fs-volume: fresh volume on first boot)")
    res = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    if res.returncode != 0:
        raise FlashRefused(f"EFS2 superblock wipe failed with exit code {res.returncode}: {res.stderr.strip()}")
    return base


FS_WIPE_LOSES = ("recordings, device users, the audit chain, FS ACLs, "
                 "certificate state and every other file on the card's data volume")
FS_KEPT_NOTE = ("[flash] data volume kept: if this card last held a volume from "
                "another build host's FS key, the device boots DEGRADED (nothing "
                "saved) - resolve with `format fs CONFIRM` at the local console, "
                "or reflash with --wipe-fs-volume")


def confirm_fs_wipe(image: pathlib.Path, device: BlockDevice, args: argparse.Namespace,
                    stdin=None) -> int:
    """`--wipe-fs-volume` gate, run BEFORE anything is written: the EFS2
    base must come from the image, and the operator must confirm the loss
    (typed `WIPE`) unless `--yes` was given.  Returns the base LBA or
    raises FlashRefused."""
    base = efs2_base_from_image(image)
    if base is None:
        raise FlashRefused("--wipe-fs-volume: this image carries no KV-region marker, so the "
                           "EFS2 base cannot be derived from it (never a guessed LBA); nothing "
                           "was written - wipe on the device with `format fs CONFIRM` instead")
    if (base + EFS2_SB_SECTORS) * 512 > device.size_bytes:
        raise FlashRefused(f"--wipe-fs-volume: EFS2 base LBA {base} lies past the end of {device.path}")
    if getattr(args, "yes", False):
        return base
    stdin = stdin if stdin is not None else sys.stdin
    print(f"\nflash_device: --wipe-fs-volume DESTROYS the data volume on {device.path} "
          f"(EFS2 at LBA {base}):")
    print(f"  {FS_WIPE_LOSES}.")
    print("  A reflash without --wipe-fs-volume keeps them.")
    if not (hasattr(stdin, "isatty") and stdin.isatty()):
        raise FlashRefused("--wipe-fs-volume needs a typed confirmation on a terminal, or --yes; "
                           "nothing was written")
    print("Type WIPE to destroy the data volume: ", end="", flush=True)
    answer = stdin.readline().strip()
    if answer != "WIPE":
        raise FlashRefused("data-volume wipe not confirmed; nothing was written")
    return base


def wipe_stale_head_metadata(device: BlockDevice) -> None:
    """Zero the first 4 MiB before writing (partition table hygiene)."""
    dd = _which_or_die("dd")
    target = _raw_device_path(device.path)
    wipe_bytes = 4 * 1024 * 1024
    sector_size = 512
    count = wipe_bytes // sector_size
    cmd = [
        dd,
        "if=/dev/zero",
        f"of={target}",
        f"bs={sector_size}",
        f"count={count}",
        "conv=notrunc",
    ]
    print(f"[flash] clearing stale head metadata on {target} ({_human_size(wipe_bytes)})")
    res = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    if res.returncode != 0:
        raise FlashRefused(f"head metadata wipe failed with exit code {res.returncode}: {res.stderr.strip()}")


def wipe_stale_tail_metadata(device: BlockDevice) -> None:
    """Clear stale backup GPT/partition metadata beyond a small raw image.

    The Rockchip images are intentionally compact.  Reusing an SD card that
    previously held a GPT image can leave the backup GPT at the physical end of
    the card, and some firmware/bootflow scanners notice that stale table before
    the fresh MBR/FAT image.  Clearing the last 4 MiB is enough to remove GPT
    backup headers/tables without spending time zeroing the whole device.
    """
    if device.size_bytes <= 8 * 1024 * 1024:
        return
    dd = _which_or_die("dd")
    target = _raw_device_path(device.path)
    wipe_bytes = min(4 * 1024 * 1024, device.size_bytes)
    sector_size = 512
    count = wipe_bytes // sector_size
    seek = (device.size_bytes // sector_size) - count
    if seek <= 0 or count <= 0:
        return
    cmd = [
        dd,
        "if=/dev/zero",
        f"of={target}",
        f"bs={sector_size}",
        f"seek={seek}",
        f"count={count}",
        "conv=notrunc",
    ]
    print(f"[flash] clearing stale tail metadata on {target} ({_human_size(wipe_bytes)})")
    res = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    if res.returncode != 0:
        raise FlashRefused(f"tail metadata wipe failed with exit code {res.returncode}: {res.stderr.strip()}")


def verify_write(image: pathlib.Path, device: BlockDevice,
                 *, verify_bytes: int) -> tuple[bool, str]:
    """Read the first `verify_bytes` of the device, compare its SHA-256
    against the same prefix of the image.  Catches the most common
    failure modes (cable bounces, USB resets, partial writes).
    """
    img_hash = _file_sha256(image, max_bytes=verify_bytes)
    verify_bytes = min(verify_bytes, image.stat().st_size)
    target = _raw_device_path(device.path)
    dev_hash = _block_sha256(target, max_bytes=verify_bytes)
    return img_hash == dev_hash, dev_hash


def _requested_verify_bytes(image: pathlib.Path, args: argparse.Namespace) -> int:
    if getattr(args, "no_verify", False):
        return 0
    if getattr(args, "verify_bytes", None) is not None:
        return max(0, int(args.verify_bytes))
    if getattr(args, "verify_all", False):
        return image.stat().st_size
    # Armbian-imager-like default: full-image readback verification.
    return image.stat().st_size


def append_flash_record(record: FlashRecord, log_path: pathlib.Path) -> None:
    log_path.parent.mkdir(parents=True, exist_ok=True)
    if log_path.exists():
        try:
            existing = json.loads(log_path.read_text())
            if not isinstance(existing, list):
                existing = []
        except json.JSONDecodeError:
            existing = []
    else:
        existing = []
    existing.append(asdict(record))
    log_path.write_text(json.dumps(existing, indent=2, sort_keys=True) + "\n")


# ─── command handlers ────────────────────────────────────────────────────────


def cmd_list(args: argparse.Namespace) -> int:
    """Print a candidate-device table.  System disks are listed but
    flagged so the operator sees they're protected."""
    devices = list_block_devices()
    if args.json:
        print(json.dumps([asdict(d) for d in devices], indent=2, sort_keys=True))
        return 0
    if not devices:
        print("(no block devices found)")
        return 0
    fmt = "{path:<14} {size:>10} {flags:<10} {model:<30} {mounts}"
    print(fmt.format(path="DEVICE", size="SIZE", flags="FLAGS",
                     model="MODEL", mounts="MOUNTS"))
    print(fmt.format(path="-" * 14, size="-" * 10, flags="-" * 10,
                     model="-" * 30, mounts="-" * 30))
    for d in devices:
        flags = []
        if d.is_system:
            flags.append("SYSTEM")
        if d.removable:
            flags.append("removable")
        print(fmt.format(
            path=d.path,
            size=_human_size(d.size_bytes),
            flags=",".join(flags) or "-",
            model=(d.model or "")[:30],
            mounts=",".join(d.mountpoints) or "-",
        ))
    print()
    print("Usable for flashing: devices with FLAGS != SYSTEM and a removable label.")
    return 0


def cmd_check(args: argparse.Namespace) -> int:
    """Non-destructive preflight for scripts/flash.sh.

    With --device: exit 0 if `flash` would accept that disk, else 2.  Without:
    list the usable SD cards, exit 0 even if there are none.  Either way stdout
    is one `path<TAB>size<TAB>model` line per disk.
    """
    devices = list_block_devices()
    if args.device is None:
        selected = usable_sd_cards(devices, allow_large=args.allow_large)
    else:
        selected = [d for d in devices if d.path == args.device]
        if not selected:
            print(f"flash_device: device {args.device!r} not found.", file=sys.stderr)
            return 2
        if selected[0].size_bytes == 0:
            print(f"flash_device: {args.device} reports no media; is a card "
                  "inserted in the reader?", file=sys.stderr)
            return 2
        try:
            safety_check(selected[0], allow_large=args.allow_large)
        except FlashRefused as e:
            print(f"flash_device: REFUSED — {e}", file=sys.stderr)
            return 2
    for d in selected:
        print(f"{d.path}\t{_human_size(d.size_bytes)}\t{d.model}")
    return 0


def cmd_flash(args: argparse.Namespace) -> int:
    """Full flash flow: lookup → safety check → unmount → dd → sync →
    verify → remount → inject identity → audit-log."""
    source_image = pathlib.Path(args.image).resolve()
    if not source_image.is_file():
        sys.exit(f"flash_device: image not found: {source_image}")
    device_path = args.device
    devices = list_block_devices()
    matching = [d for d in devices if d.path == device_path]
    if not matching:
        sys.exit(f"flash_device: device {device_path!r} not found.  "
                 "Run `flash_device.py list` to see candidates.")
    device = matching[0]
    try:
        safety_check(device, allow_large=args.allow_large)
    except FlashRefused as e:
        print(f"flash_device: REFUSED — {e}", file=sys.stderr)
        return 2
    if not args.confirm:
        print("\nflash_device: confirm before flashing")
        print(f"  Image:  {source_image}  ({_human_size(source_image.stat().st_size)})")
        print(f"  Target: {device.path}  ({_human_size(device.size_bytes)})")
        print(f"          model={device.model!r} mounts={device.mountpoints}")
        if args.serial:
            print(f"  Serial: {args.serial}  (identity bundle will be injected)")
        print()
        if getattr(args, "wipe_fs_volume", False):
            print(f"  --wipe-fs-volume: ALSO destroys the data volume ({FS_WIPE_LOSES}).")
        else:
            print("  The data volume past the image (recordings, users, audit chain) is kept.")
        print("This will OVERWRITE the entire device.  Re-run with --confirm.")
        return 2

    started = _dt.datetime.now(_dt.timezone.utc).isoformat()
    try:
        validate_image_checksum(source_image, args)
    except FlashRefused as e:
        print(f"flash_device: checksum failed — {e}", file=sys.stderr)
        return 2

    temp_dir: Optional[pathlib.Path] = None
    try:
        image, temp_dir = prepare_image_for_flash(source_image)
    except FlashRefused as e:
        print(f"flash_device: image prep failed — {e}", file=sys.stderr)
        return 2

    wipe_base: Optional[int] = None
    if getattr(args, "wipe_fs_volume", False):
        try:
            wipe_base = confirm_fs_wipe(image, device, args)
        except FlashRefused as e:
            print(f"flash_device: REFUSED — {e}", file=sys.stderr)
            if temp_dir is not None:
                shutil.rmtree(temp_dir, ignore_errors=True)
            return 2

    image_hash = _file_sha256(image)
    print(f"[flash] image SHA-256: {image_hash}")
    try:
        refuse_lab_cert_root_with_serial(image, args.serial)
    except FlashRefused as e:
        print(f"[flash] REFUSED: {e}", file=sys.stderr)
        return 2

    # Resolve the per-device identity bundle BEFORE we touch the
    # block device — fail fast if the bundle is missing.
    bundle_path = None
    bundle_hash = None
    if args.serial:
        bundle_path_candidate = _bundle_dir(args.serial)
        bundle_path = str(bundle_path_candidate)

    try:
        try:
            unmount_target(device)
        except FlashRefused as e:
            print(f"flash_device: REFUSED — {e}", file=sys.stderr)
            return 2
        try:
            bytes_written = write_image(image, device, block_size=args.block_size)
            if wipe_base is not None:
                wipe_stale_fs_superblock(image, device)
        except FlashRefused as e:
            print(f"flash_device: flash failed — {e}", file=sys.stderr)
            _record_failure(image, image_hash, device, 0, None, None, bundle_path, None,
                            started, f"write-failed: {e}", args)
            return 1
        print(f"[flash] wrote {_human_size(bytes_written)} to {device.path}")
        if wipe_base is None:
            print(FS_KEPT_NOTE)

        verify_ok = None
        verify_hash = None
        verify_bytes = _requested_verify_bytes(image, args)
        if verify_bytes > 0:
            verify_label = "entire image" if verify_bytes == image.stat().st_size else f"first {_human_size(verify_bytes)}"
            print(f"[flash] verifying {verify_label}…")
            verify_ok, verify_hash = verify_write(image, device,
                                                  verify_bytes=verify_bytes)
            if verify_ok:
                print("[flash] verify ok")
            else:
                print(f"[flash] VERIFY FAILED — img+dev hashes differ "
                      f"(dev_prefix_sha256={verify_hash})", file=sys.stderr)
                _record_failure(image, image_hash, device, bytes_written,
                                verify_hash, False, bundle_path, None,
                                started, "verify-mismatch", args)
                return 1

        # Remount + identity inject only if asked.
        if args.serial:
            print("[flash] waiting for boot partition to remount…")
            mp = remount_target(device)
            if mp is None:
                print("[flash] WARNING: boot partition did not remount — "
                      "identity bundle NOT injected.  Mount manually and "
                      "run `flash_device.py inject` to complete.",
                      file=sys.stderr)
                bundle_hash = None
            else:
                try:
                    bundle_hash = inject_identity(args.serial, pathlib.Path(mp))
                    print(f"[flash] identity bundle injected at {mp}/nexusai/identity")
                except FlashRefused as e:
                    print(f"flash_device: identity-inject failed — {e}",
                          file=sys.stderr)
                    _record_failure(image, image_hash, device, bytes_written,
                                    verify_hash, verify_ok, bundle_path, None,
                                    started, f"inject-failed: {e}", args)
                    return 1

                if args.eject:
                    eject_target(device)

        completed = _dt.datetime.now(_dt.timezone.utc).isoformat()
        record = FlashRecord(
            serial=args.serial,
            image_path=str(image),
            image_sha256=image_hash,
            device_path=device.path,
            device_size_bytes=device.size_bytes,
            bytes_written=bytes_written,
            verify_sha256=verify_hash,
            verify_match=verify_ok,
            identity_bundle_path=bundle_path,
            identity_bundle_sha256=bundle_hash,
            operator=os.environ.get("USER") or getpass.getuser(),
            started_at_utc=started,
            completed_at_utc=completed,
            success=True,
            detail="ok",
        )
        append_flash_record(record, args.log)
        print(f"[flash] done.  manifest entry → {args.log}")
        return 0
    finally:
        if temp_dir is not None:
            shutil.rmtree(temp_dir, ignore_errors=True)


def _record_failure(image, image_hash, device, bytes_written,
                    verify_hash, verify_ok, bundle_path, bundle_hash,
                    started, detail, args) -> None:
    completed = _dt.datetime.now(_dt.timezone.utc).isoformat()
    rec = FlashRecord(
        serial=args.serial,
        image_path=str(image),
        image_sha256=image_hash,
        device_path=device.path,
        device_size_bytes=device.size_bytes,
        bytes_written=bytes_written,
        verify_sha256=verify_hash,
        verify_match=verify_ok,
        identity_bundle_path=bundle_path,
        identity_bundle_sha256=bundle_hash,
        operator=os.environ.get("USER") or getpass.getuser(),
        started_at_utc=started,
        completed_at_utc=completed,
        success=False,
        detail=detail,
    )
    append_flash_record(rec, args.log)


def cmd_inject(args: argparse.Namespace) -> int:
    """Inject identity into an already-mounted boot volume.  Useful
    when the post-flash automount fails (e.g. on Linux without
    udisks2) and the operator mounts manually."""
    mount_point = pathlib.Path(args.mount_point)
    if not mount_point.is_dir():
        sys.exit(f"flash_device: mount point not found: {mount_point}")
    try:
        sha = inject_identity(args.serial, mount_point)
    except FlashRefused as e:
        print(f"flash_device: REFUSED — {e}", file=sys.stderr)
        return 2
    print(f"[inject] {args.serial} → {mount_point}/nexusai/identity (bundle sha={sha})")
    return 0


# ─── argparse ────────────────────────────────────────────────────────────────


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="flash_device.py",
        description="NexusAI OS device flasher (Orange Pi + Raspberry Pi).",
    )
    p.add_argument("--log", type=pathlib.Path, default=DEFAULT_FLASH_LOG,
                   help=f"flash audit log (default {DEFAULT_FLASH_LOG})")
    sub = p.add_subparsers(dest="cmd", required=True)

    sp_list = sub.add_parser("list", help="show candidate block devices")
    sp_list.add_argument("--json", action="store_true",
                         help="emit JSON instead of a table")
    sp_list.set_defaults(func=cmd_list)

    sp_check = sub.add_parser("check",
                              help="list usable SD cards, or test one --device, without writing")
    sp_check.add_argument("--device",
                          help="block-device path to test (exit 2 if `flash` would refuse it)")
    sp_check.add_argument("--allow-large", action="store_true",
                          help="suppress the 'device > 1 TiB' refusal")
    sp_check.set_defaults(func=cmd_check)

    sp_flash = sub.add_parser("flash",
                              help="write an image to a block device + inject identity")
    sp_flash.add_argument("--image", required=True,
                          help="path to the .img produced by `make image-...`")
    sp_flash.add_argument("--device", required=True,
                          help="block-device path (e.g. /dev/disk4)")
    sp_flash.add_argument("--serial",
                          help="provisioned serial; injects per-device identity from "
                          f"{DEFAULT_PROVISION_ROOT}/<serial>/")
    sp_flash.add_argument("--confirm", action="store_true",
                          help="acknowledge the destructive nature; required to flash")
    sp_flash.add_argument("--block-size", type=int, default=DEFAULT_BLOCK_SIZE,
                          help=f"dd block size (default {DEFAULT_BLOCK_SIZE})")
    sp_flash.add_argument("--verify-bytes", type=int,
                          help="bytes to read back + verify (overrides default full-image verify; 0 disables)")
    sp_flash.add_argument("--verify-all", action="store_true",
                          help="read back and verify the entire image after writing (default behavior)")
    sp_flash.add_argument("--no-verify", action="store_true",
                          help="skip post-write readback verification")
    sp_flash.add_argument("--wipe-fs-volume", action="store_true",
                          help="DESTROY the card's EFS2 data volume (recordings, users, audit chain) after "
                          "writing the image; asks for a typed confirmation. Default: the volume is kept")
    sp_flash.add_argument("--yes", action="store_true",
                          help="skip the --wipe-fs-volume confirmation prompt (non-interactive callers)")
    sp_flash.add_argument("--checksum-file",
                          help="path to file containing expected SHA-256 for source image")
    sp_flash.add_argument("--checksum-sha256",
                          help="expected SHA-256 for source image")
    sp_flash.add_argument("--skip-checksum", action="store_true",
                          help="skip checksum validation even when a sidecar checksum file exists")
    sp_flash.add_argument("--allow-large", action="store_true",
                          help="suppress the 'device > 1 TiB' refusal")
    sp_flash.add_argument("--eject", action="store_true",
                          help="eject the target device after a successful flash")
    sp_flash.set_defaults(func=cmd_flash)

    sp_inject = sub.add_parser("inject",
                               help="copy identity bundle onto an already-mounted boot volume")
    sp_inject.add_argument("--serial", required=True)
    sp_inject.add_argument("--mount-point", required=True,
                           help="boot partition's mount point (e.g. /Volumes/BOOT)")
    sp_inject.set_defaults(func=cmd_inject)
    return p


def main(argv: Optional[list[str]] = None) -> int:
    args = build_parser().parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
