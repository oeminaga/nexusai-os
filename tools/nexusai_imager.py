#!/usr/bin/env python3
"""NexusAI Imager.

Local, browser-based flashing UI inspired by Armbian Imager. It uses the
existing flash_device backend and the board catalog to provide a manufacturer
library, board selection, live logs, and destructive-write controls without any
GUI toolkit dependency.
"""

from __future__ import annotations

import argparse
import hashlib
import html
import json
import os
import pathlib
import platform
import subprocess
import sys
import threading
import time
import webbrowser
from dataclasses import asdict, dataclass
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import parse_qs, urlparse

from nexusai_board_library import (
    MANUFACTURERS,
    BoardProfile,
    board_profiles_for,
    default_profile_for_manufacturer,
    discover_available_default_images,
    get_board_profile,
)

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
FLASH_TOOL = REPO_ROOT / "tools" / "flash_device.py"
DEFAULT_FLASH_LOG = REPO_ROOT / "state" / "flash" / "flash-manifest.json"
DEFAULT_VERIFY_BYTES = 16 * 1024 * 1024
DEFAULT_PROVISION_ROOT = REPO_ROOT / "provisioning"


def _list_devices() -> list[dict[str, Any]]:
    cmd = [
        sys.executable,
        str(FLASH_TOOL),
        "--log",
        str(DEFAULT_FLASH_LOG),
        "list",
        "--json",
    ]
    out = subprocess.check_output(cmd, text=True)
    devices = json.loads(out)
    if not isinstance(devices, list):
        raise RuntimeError("flash_device list returned invalid JSON")
    return devices


def _human_size(n: int) -> str:
    units = ["B", "KiB", "MiB", "GiB", "TiB"]
    size = float(n)
    for unit in units:
        if size < 1024.0:
            return f"{size:.1f} {unit}"
        size /= 1024.0
    return f"{size:.1f} PiB"


def _safe_text(value: Any) -> str:
    return "" if value is None else str(value)


def _sha256_hex(path: pathlib.Path) -> str:
  digest = hashlib.sha256()
  with path.open("rb") as handle:
    while True:
      chunk = handle.read(1024 * 1024)
      if not chunk:
        break
      digest.update(chunk)
  return digest.hexdigest()


def _profile_display(profile: BoardProfile) -> dict[str, Any]:
    image = profile.resolved_image()
    return {
        "manufacturer": profile.manufacturer,
        "slug": profile.slug,
        "display_name": profile.display_name,
        "notes": profile.notes,
        "release_channel": profile.release_channel,
        "package_url": profile.package_url,
        "checksum_url": profile.checksum_url,
        "board_photo_url": profile.board_photo_url,
        "vendor_logo_url": profile.vendor_logo_url,
        "default_image": str(image),
        "default_image_exists": image.is_file(),
        "aliases": list(profile.aliases),
    }


@dataclass
class LogEntry:
    seq: int
    line: str


class ImagerState:
    def __init__(self) -> None:
        self.lock = threading.RLock()
        self.log_seq = 0
        self.logs: list[LogEntry] = []
        self.devices: list[dict[str, Any]] = []
        self.process: subprocess.Popen[str] | None = None
        self.status = "idle"
        self.error_message = ""
        self.result_message = ""

        self.manufacturer = MANUFACTURERS[0] if MANUFACTURERS else ""
        first_profile = default_profile_for_manufacturer(self.manufacturer)
        self.board_slug = first_profile.slug if first_profile else ""
        self.image_path = first_profile.resolved_image().as_posix() if first_profile else ""
        self.device_path = ""
        self.serial = self._default_serial(first_profile)
        self.verify_all = True
        self.verify_bytes = DEFAULT_VERIFY_BYTES
        self.confirm = False
        self.use_sudo = platform.system() == "Darwin"
        self.checksum_file = self._default_checksum_file(first_profile)
        self.checksum_sha256 = self._default_checksum_sha256(first_profile)
        self.skip_checksum = False
        self.board_defaults: dict[str, str] = {}

        self.refresh_devices()
        self._ensure_defaults_from_catalog(reset_fields=True)

    def _current_profile(self) -> BoardProfile | None:
        profile = get_board_profile(self.board_slug)
        if profile is not None:
            return profile
        profiles = board_profiles_for(self.manufacturer)
        return profiles[0] if profiles else None

    def _default_serial(self, profile: BoardProfile | None) -> str:
        if profile is None:
            return ""
        candidate = f"NEXUSAI-{profile.slug.upper()}"
        if (DEFAULT_PROVISION_ROOT / candidate).is_dir():
            return candidate
        return ""

    def _default_checksum_file(self, profile: BoardProfile | None) -> str:
        if profile is None:
            return ""
        image = profile.resolved_image()
        return str(image.with_name(image.name + ".sha256"))

    def _default_checksum_sha256(self, profile: BoardProfile | None) -> str:
        if profile is None:
            return ""
        image = profile.resolved_image()
        if not image.is_file():
            return ""
        try:
            return _sha256_hex(image)
        except OSError:
            return ""

    def _has_provisioning_bundle(self, serial: str) -> bool:
      return bool(serial.strip()) and (DEFAULT_PROVISION_ROOT / serial.strip()).is_dir()

    def _ensure_defaults_from_catalog(self, reset_fields: bool = False) -> None:
        profile = self._current_profile()
        if profile is None:
            return
        self.board_defaults = {
            "serial": self._default_serial(profile),
            "checksum_file": self._default_checksum_file(profile),
            "checksum_sha256": self._default_checksum_sha256(profile),
        }
        if not self.image_path or not pathlib.Path(self.image_path).is_file():
            default_image = profile.resolved_image()
            if default_image.is_file():
                self.image_path = str(default_image)
        if reset_fields or not self.serial.strip():
            self.serial = self.board_defaults["serial"]
        if reset_fields or not self.checksum_file.strip():
            self.checksum_file = self.board_defaults["checksum_file"]
        if reset_fields or not self.checksum_sha256.strip():
            self.checksum_sha256 = self.board_defaults["checksum_sha256"]

    def _append_log(self, line: str) -> None:
        if not line.endswith("\n"):
            line += "\n"
        with self.lock:
            self.log_seq += 1
            self.logs.append(LogEntry(self.log_seq, line))
            if len(self.logs) > 1500:
                self.logs = self.logs[-1000:]

    def refresh_devices(self) -> None:
        self.devices = _list_devices()
        if self.devices and not self.device_path:
            removable = [d for d in self.devices if d.get("removable") and not d.get("is_system")]
            candidate = removable[0] if removable else self.devices[0]
            self.device_path = _safe_text(candidate.get("path"))

    def set_catalog_selection(self, manufacturer: str | None = None, board_slug: str | None = None, reset_fields: bool = False) -> None:
        if manufacturer:
            self.manufacturer = manufacturer
        if board_slug:
            self.board_slug = board_slug
        profile = self._current_profile()
        if profile is not None:
            self.manufacturer = profile.manufacturer
            self.board_slug = profile.slug
            default_image = profile.resolved_image()
            if default_image.is_file():
                self.image_path = str(default_image)
        self._ensure_defaults_from_catalog(reset_fields=reset_fields)

    def update_from_payload(self, payload: dict[str, Any]) -> None:
        manufacturer_changed = False
        board_slug_provided = "board_slug" in payload and payload["board_slug"] is not None
        if "manufacturer" in payload and payload["manufacturer"]:
            self.manufacturer = str(payload["manufacturer"])
            manufacturer_changed = True
        if "board_slug" in payload and payload["board_slug"]:
            self.board_slug = str(payload["board_slug"])
        if "image_path" in payload and payload["image_path"] is not None:
            self.image_path = str(payload["image_path"])
        if "device_path" in payload and payload["device_path"] is not None:
            self.device_path = str(payload["device_path"])
        if "serial" in payload and payload["serial"] is not None:
            self.serial = str(payload["serial"])
        if "verify_all" in payload:
            self.verify_all = bool(payload["verify_all"])
        if "verify_bytes" in payload and payload["verify_bytes"] is not None:
            self.verify_bytes = int(payload["verify_bytes"])
        if "confirm" in payload:
            self.confirm = bool(payload["confirm"])
        if "use_sudo" in payload:
            self.use_sudo = bool(payload["use_sudo"])
        if "checksum_file" in payload and payload["checksum_file"] is not None:
            self.checksum_file = str(payload["checksum_file"])
        if "checksum_sha256" in payload and payload["checksum_sha256"] is not None:
            self.checksum_sha256 = str(payload["checksum_sha256"])
        if "skip_checksum" in payload:
            self.skip_checksum = bool(payload["skip_checksum"])
        if manufacturer_changed and not board_slug_provided:
            profiles = board_profiles_for(self.manufacturer)
            self.board_slug = profiles[0].slug if profiles else ""
        self.set_catalog_selection(self.manufacturer, self.board_slug, reset_fields=manufacturer_changed or board_slug_provided)

    def catalog(self) -> dict[str, Any]:
        manufacturers = []
        for manufacturer in MANUFACTURERS:
            boards = []
            for profile in board_profiles_for(manufacturer):
                item = _profile_display(profile)
                item["selected"] = profile.slug == self.board_slug
                boards.append(item)
            manufacturers.append({"name": manufacturer, "boards": boards})
        return {"manufacturers": manufacturers}

    def device_snapshot(self) -> list[dict[str, Any]]:
        result = []
        for device in self.devices:
            result.append(
                {
                    "path": device.get("path", ""),
                    "size_bytes": device.get("size_bytes", 0),
                    "size_label": _human_size(int(device.get("size_bytes", 0))),
                    "model": _safe_text(device.get("model")),
                    "is_system": bool(device.get("is_system")),
                    "mountpoints": device.get("mountpoints", []),
                    "removable": bool(device.get("removable")),
                }
            )
        return result

    def snapshot(self) -> dict[str, Any]:
        profile = self._current_profile()
        return {
            "state": {
                "manufacturer": self.manufacturer,
                "board_slug": self.board_slug,
                "image_path": self.image_path,
                "device_path": self.device_path,
                "serial": self.serial,
                "verify_all": self.verify_all,
                "verify_bytes": self.verify_bytes,
                "confirm": self.confirm,
                "use_sudo": self.use_sudo,
                "checksum_file": self.checksum_file,
                "checksum_sha256": self.checksum_sha256,
                "skip_checksum": self.skip_checksum,
                "status": self.status,
                "error_message": self.error_message,
                "result_message": self.result_message,
            },
              "defaults": self.board_defaults,
            "profile": _profile_display(profile) if profile else None,
            "catalog": self.catalog(),
            "devices": self.device_snapshot(),
            "logs_tail": [asdict(entry) for entry in self.logs[-300:]],
            "log_seq": self.log_seq,
        }

    def logs_since(self, seq: int) -> list[dict[str, Any]]:
        return [asdict(entry) for entry in self.logs if entry.seq > seq]

    def _build_flash_command(self) -> tuple[list[str], pathlib.Path]:
        profile = self._current_profile()
        image = pathlib.Path(self.image_path).expanduser().resolve()
        # macOS DMG artifacts are useful for host inspection, but flashing must
        # always use the raw disk image.
        if image.suffix.lower() == ".dmg":
            sibling_raw = image.parent / "disk.img"
            if sibling_raw.is_file():
                image = sibling_raw
                self.image_path = str(sibling_raw)
            else:
                raise ValueError(
                    f"Selected image is a DMG ({image.name}). Use the raw disk image: {sibling_raw}"
                )
        if (not image.is_file()) and profile is not None:
            fallback = profile.resolved_image()
            if fallback.is_file():
                image = fallback
                self.image_path = str(fallback)
        if not image.is_file():
            raise ValueError(f"Image not found: {image}")
        if not self.device_path:
            raise ValueError("Select a target device")
        if not self.confirm:
            raise ValueError("Enable overwrite confirmation before flashing")

        cmd = [
            sys.executable,
            str(FLASH_TOOL),
            "--log",
            str(DEFAULT_FLASH_LOG),
            "flash",
            "--image",
            str(image),
            "--device",
            self.device_path,
            "--confirm",
          "--eject",
        ]
        serial = self.serial.strip()
        if serial and self._has_provisioning_bundle(serial):
            cmd.extend(["--serial", serial])
        elif serial:
            self._append_log(f"[flash] no provisioning bundle for serial {serial!r}; skipping identity injection")

        if self.verify_all:
            cmd.append("--verify-all")
        else:
            cmd.extend(["--verify-bytes", str(max(0, int(self.verify_bytes)))])

        if self.checksum_file.strip():
            cmd.extend(["--checksum-file", self.checksum_file.strip()])
        if self.checksum_sha256.strip():
            cmd.extend(["--checksum-sha256", self.checksum_sha256.strip()])
        if self.skip_checksum:
            cmd.append("--skip-checksum")
        if self.use_sudo:
            cmd = ["sudo", "-E", *cmd]

        return cmd, image

    def start_flash(self) -> None:
        with self.lock:
            if self.process is not None and self.process.poll() is None:
                raise RuntimeError("A flash process is already running")
            cmd, image = self._build_flash_command()
            self._append_log("=== Flash start ===")
            self._append_log("$ " + " ".join(cmd))
            self.status = "running"
            self.error_message = ""
            self.result_message = ""
            self.process = subprocess.Popen(
                cmd,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                bufsize=1,
            )

            thread = threading.Thread(target=self._stream_flash_output, args=(self.process, image), daemon=True)
            thread.start()

    def stop_flash(self) -> None:
        with self.lock:
            if self.process is None or self.process.poll() is not None:
                return
            self.process.terminate()
            self._append_log("[imager] sent terminate signal")

    def _stream_flash_output(self, process: subprocess.Popen[str], image: pathlib.Path) -> None:
        assert process.stdout is not None
        for line in process.stdout:
            self._append_log(line.rstrip("\n"))
        rc = process.wait()
        with self.lock:
            self.process = None
        self.status = "complete" if rc == 0 else "failed"
        if rc == 0:
          self.result_message = "Flash completed successfully"
          self._append_log("=== Flash SUCCESS ===")
        else:
          self.error_message = f"flash exited with code {rc}"
          self.result_message = self.error_message
          self._append_log(f"=== Flash FAILED (exit={rc}) ===")

    @property
    def lock(self) -> threading.RLock:
        return self._lock

    @lock.setter
    def lock(self, value: threading.RLock) -> None:
        self._lock = value


PAGE_HTML = r"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>NexusAI Imager</title>
  <style>
    :root {
      --bg: #0b1220;
      --bg2: #0f1b2f;
      --panel: rgba(16, 22, 34, 0.96);
      --panel2: rgba(18, 26, 40, 0.98);
      --line: rgba(151, 177, 214, 0.12);
      --text: #e9f1ff;
      --muted: #a8b7cf;
      --accent: #6ee7b7;
      --accent2: #8ab4ff;
      --danger: #ff6b81;
      --warn: #ffd166;
      --shadow: 0 10px 26px rgba(0, 0, 0, 0.20);
      --radius: 22px;
      --title-font: "Avenir Next", "Segoe UI Variable", "Trebuchet MS", sans-serif;
      --body-font: "Avenir Next", "Segoe UI Variable", "Trebuchet MS", sans-serif;
    }
    * { box-sizing: border-box; }
    html, body { margin: 0; min-height: 100%; background:
      radial-gradient(circle at top left, rgba(110,231,183,.11), transparent 32%),
      radial-gradient(circle at top right, rgba(138,180,255,.10), transparent 34%),
      linear-gradient(180deg, var(--bg), var(--bg2));
      color: var(--text); font: 15px/1.45 var(--body-font); }
    body::before { content: ""; position: fixed; inset: 0; pointer-events: none; background-image: linear-gradient(rgba(255,255,255,.014) 1px, transparent 1px), linear-gradient(90deg, rgba(255,255,255,.012) 1px, transparent 1px); background-size: 64px 64px; mask-image: linear-gradient(180deg, rgba(0,0,0,.35), transparent 92%); opacity: .45; }
    .wrap { max-width: 1220px; margin: 0 auto; padding: 24px; position: relative; }
    .hero { display: flex; justify-content: space-between; gap: 16px; align-items: end; margin-bottom: 18px; }
    .title { font-family: var(--title-font); font-size: 40px; font-weight: 800; letter-spacing: -.03em; margin: 0 0 8px; }
    .subtitle { color: var(--muted); max-width: 900px; margin: 0; }
    .status { display: inline-flex; gap: 10px; align-items: center; padding: 10px 14px; background: rgba(255,255,255,.05); border: 1px solid var(--line); border-radius: 999px; box-shadow: var(--shadow); }
    .dot { width: 11px; height: 11px; border-radius: 50%; background: var(--accent); box-shadow: 0 0 0 5px rgba(110,231,183,.18); }
    .grid { display: grid; gap: 18px; align-items: start; }
    .grid.mode-select { grid-template-columns: 1fr; }
    .grid.mode-wizard { grid-template-columns: 1.1fr .9fr; }
    .panel { background: var(--panel); border: 1px solid var(--line); border-radius: var(--radius); box-shadow: var(--shadow); overflow: hidden; }
    .panel-h { padding: 15px 18px 11px; border-bottom: 1px solid var(--line); display: flex; justify-content: space-between; align-items: center; gap: 12px; }
    .panel-h h2 { margin: 0; font-family: var(--title-font); font-size: 17px; letter-spacing: -.02em; font-weight: 800; }
    .panel-b { padding: 16px 18px 18px; }
    .stack { display: grid; gap: 14px; }
    .row2 { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }
    .field { display: grid; gap: 7px; }
    .field label { color: var(--muted); font-size: 12px; text-transform: uppercase; letter-spacing: .08em; }
    .field input, .field select, .field textarea { width: 100%; border: 1px solid rgba(173, 192, 222, .2); background: rgba(5, 12, 22, .72); color: var(--text); border-radius: 14px; padding: 12px 13px; outline: none; }
    .field textarea { min-height: 88px; resize: vertical; }
    .field input:focus, .field select:focus, .field textarea:focus { border-color: rgba(110,231,183,.55); box-shadow: 0 0 0 4px rgba(110,231,183,.12); }
    .chips { display: flex; flex-wrap: wrap; gap: 8px; }
    .chip { border: 1px solid rgba(173,192,222,.2); background: rgba(255,255,255,.05); color: var(--text); padding: 9px 13px; border-radius: 999px; cursor: pointer; transition: .16s ease; }
    .chip.active { background: linear-gradient(135deg, rgba(110,231,183,.2), rgba(138,180,255,.16)); border-color: rgba(110,231,183,.45); }
    .chip:hover, .btn:hover { transform: translateY(-1px); }
    .cards { display: grid; grid-template-columns: repeat(auto-fill, minmax(230px, 1fr)); gap: 12px; }
    .card { position: relative; overflow: hidden; border-radius: 16px; border: 1px solid rgba(173,192,222,.16); background: rgba(255,255,255,.035); padding: 14px 104px 14px 14px; cursor: pointer; min-height: 178px; }
    .card.selected { outline: 2px solid rgba(110,231,183,.55); box-shadow: 0 0 0 3px rgba(110,231,183,.10); }
    .card .brand { color: var(--muted); font-size: 12px; text-transform: uppercase; letter-spacing: .08em; }
    .card h3 { margin: 8px 0 8px; font-size: 20px; line-height: 1.12; }
    .card .meta { color: var(--muted); font-size: 13px; }
    .badge { display: inline-flex; align-items: center; gap: 6px; padding: 6px 10px; border-radius: 999px; background: rgba(255,255,255,.06); border: 1px solid rgba(255,255,255,.08); font-size: 12px; }
    .badge.ok { color: var(--accent); }
    .badge.warn { color: var(--warn); }
    .badge.info { color: var(--accent2); }
    .card .thumb { position: absolute; inset: auto 12px 12px auto; width: 92px; height: 92px; border-radius: 18px; object-fit: cover; border: 1px solid rgba(255,255,255,.08); background: rgba(255,255,255,.05); }
    .card .thumb-fallback { position: absolute; inset: auto 12px 12px auto; width: 92px; height: 92px; border-radius: 16px; display: grid; place-items: center; font-size: 34px; color: rgba(255,255,255,.85); background: rgba(255,255,255,.07); border: 1px solid rgba(255,255,255,.08); }
    .card, .card .thumb, .card .thumb-fallback { transition: none !important; animation: none !important; }
    .details { display: grid; gap: 12px; }
    .details-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 10px; }
    .kv { padding: 12px 14px; border: 1px solid rgba(173,192,222,.16); border-radius: 16px; background: rgba(255,255,255,.04); }
    .kv .k { color: var(--muted); font-size: 12px; text-transform: uppercase; letter-spacing: .08em; margin-bottom: 4px; }
    .kv .v { word-break: break-word; }
    .gallery { display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 10px; }
    .media-card { border: 1px solid rgba(173,192,222,.14); border-radius: 16px; overflow: hidden; background: rgba(255,255,255,.03); }
    .media-card img { width: 100%; aspect-ratio: 1.35; object-fit: cover; display: block; }
    .media-card .caption { padding: 10px 12px 12px; color: var(--muted); font-size: 13px; }
    .btn-row { display: flex; flex-wrap: wrap; gap: 10px; }
    .btn { border: 1px solid rgba(173,192,222,.18); background: rgba(255,255,255,.04); color: var(--text); padding: 11px 14px; border-radius: 13px; cursor: pointer; transition: .16s ease; }
    .btn.primary { background: #d8f4e6; color: #08111a; border: 0; font-weight: 800; }
    .btn.flash { background: linear-gradient(135deg, #ffd36a, #ff9f43); color: #17130a; border: 0; font-weight: 900; box-shadow: 0 8px 20px rgba(255, 163, 67, .22); }
    .btn.danger { background: #ff8a98; color: #08111a; border: 0; font-weight: 800; }
    .btn:disabled { opacity: .45; cursor: not-allowed; transform: none; }
    .table { width: 100%; border-collapse: collapse; overflow: hidden; border-radius: 16px; }
    .table th, .table td { text-align: left; padding: 11px 12px; border-bottom: 1px solid rgba(173,192,222,.12); }
    .table th { color: var(--muted); font-size: 12px; text-transform: uppercase; letter-spacing: .08em; }
    .table tr:hover { background: rgba(255,255,255,.03); }
    .table tr.selected { background: rgba(110,231,183,.08); }
    .console { background: #070d16; border: 1px solid rgba(173,192,222,.14); border-radius: 16px; padding: 14px; min-height: 220px; max-height: 360px; overflow: auto; font: 13px/1.55 ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace; white-space: pre-wrap; user-select: text; -webkit-user-select: text; cursor: text; }
    .footer { margin-top: 18px; color: var(--muted); font-size: 13px; }
    .hidden { display: none !important; }
    .phase-banner { display: flex; justify-content: space-between; align-items: center; gap: 12px; margin-bottom: 14px; padding: 11px 13px; border-radius: 14px; border: 1px solid rgba(173,192,222,.14); background: rgba(255,255,255,.03); }
    .phase-title { font-weight: 700; letter-spacing: .02em; }
    .phase-sub { color: var(--muted); font-size: 13px; }
    .wizard { display: grid; gap: 12px; padding: 14px 16px; border-radius: 18px; background: rgba(255,255,255,.025); border: 1px solid rgba(173,192,222,.12); }
    .wizard-title { display: flex; justify-content: space-between; gap: 12px; align-items: center; }
    .wizard-title strong { font-family: var(--title-font); font-size: 18px; }
    .wizard-status { display: inline-flex; align-items: center; gap: 8px; flex-wrap: wrap; }
    .steps { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 10px; position: relative; align-items: start; }
    .steps::before { content: ""; position: absolute; left: 22px; right: 22px; top: 18px; height: 2px; background: rgba(173,192,222,.16); z-index: 0; }
    .step { position: relative; z-index: 1; padding: 0 8px 0 0; border: 0; background: transparent; display: grid; gap: 6px; min-height: 0; }
    .step::after { content: ""; position: absolute; top: 12px; left: 6px; width: 14px; height: 14px; border-radius: 50%; background: rgba(255,255,255,.12); border: 1px solid rgba(173,192,222,.24); box-shadow: 0 0 0 4px rgba(0,0,0,.10); }
    .step .n { padding-left: 28px; font-size: 11px; color: var(--muted); text-transform: uppercase; letter-spacing: .12em; margin-bottom: 0; }
    .step.active::after { background: var(--accent2); border-color: rgba(255,255,255,.3); box-shadow: 0 0 0 4px rgba(138,180,255,.12); }
    .step.current::after { background: var(--accent); border-color: rgba(255,255,255,.35); box-shadow: 0 0 0 4px rgba(110,231,183,.14); }
    .step.done::after { background: var(--accent); border-color: rgba(255,255,255,.35); }
    .step .t { padding-left: 28px; font-weight: 800; font-size: 15px; line-height: 1.15; }
    .step .s { padding-left: 28px; color: var(--muted); font-size: 12px; margin-top: -1px; }
    .step.current .t { color: var(--text); }
    .step.current .s { color: #c7d5ea; }
    .wizard-panes { display: grid; gap: 12px; }
    .wizard-pane { display: none; border: 1px solid rgba(173,192,222,.12); border-radius: 14px; padding: 12px; background: rgba(255,255,255,.02); }
    .wizard-pane.active { display: grid; gap: 12px; }
    .wizard-pane-note { color: var(--muted); font-size: 13px; }
    .wizard-nav { display: flex; justify-content: space-between; gap: 10px; }
    .grid.mode-wizard { grid-template-columns: 1fr; max-width: 980px; margin: 0 auto; }
    .grid.mode-wizard #select-stack { display: none; }
    .grid.mode-wizard #wizard-stack { display: grid; }
    .grid.mode-select #wizard-stack { display: none; }
    .grid.mode-select #select-stack { display: grid; }
    @media (max-width: 1100px) { .grid.mode-select, .grid.mode-wizard { grid-template-columns: 1fr; } .row2, .details-grid { grid-template-columns: 1fr; } .hero { flex-direction: column; align-items: start; } }
    @media (max-width: 900px) { .steps { grid-template-columns: 1fr; } .steps::before { display: none; } }
  </style>
</head>
<body>
  <div class="wrap">
    <div class="hero">
      <div>
        <h1 class="title">NexusAI Imager</h1>
        <p class="subtitle">A local, Armbian-inspired catalog and flasher for NexusAI boards. Pick a manufacturer, choose a board, verify the raw disk image, and flash with live output.</p>
      </div>
      <div class="status"><span class="dot" id="status-dot"></span><span id="status-text">idle</span></div>
    </div>

    <div class="phase-banner">
      <div>
        <div class="phase-title" id="phase-title">Phase 1 · Select Board</div>
        <div class="phase-sub" id="phase-subtitle">Choose manufacturer and board profile before opening the flash wizard.</div>
      </div>
      <span class="badge info" id="phase-badge">selection</span>
    </div>

    <div class="grid mode-select" id="main-grid">
      <div class="stack" id="select-stack">
        <section class="panel" id="panel-catalog">
          <div class="panel-h"><h2>Manufacturer Catalog</h2><span class="badge info" id="catalog-count">loading…</span></div>
          <div class="panel-b stack">
            <div class="field">
              <label>Manufacturer</label>
              <div class="chips" id="manufacturer-chips"></div>
            </div>
            <div class="field">
              <label>Boards</label>
              <div class="cards" id="board-cards"></div>
            </div>
          </div>
        </section>

        <section class="panel" id="panel-board-details">
          <div class="panel-h"><h2>Board Details</h2><span class="badge ok" id="board-status">board library</span></div>
          <div class="panel-b details">
            <div class="details-grid">
              <div class="kv"><div class="k">Manufacturer</div><div class="v" id="detail-manufacturer">-</div></div>
              <div class="kv"><div class="k">Release</div><div class="v" id="detail-release">-</div></div>
              <div class="kv"><div class="k">Package</div><div class="v" id="detail-package">-</div></div>
              <div class="kv"><div class="k">Checksum</div><div class="v" id="detail-checksum">-</div></div>
              <div class="kv"><div class="k">Photo</div><div class="v" id="detail-photo">-</div></div>
              <div class="kv"><div class="k">Vendor Logo</div><div class="v" id="detail-logo">-</div></div>
            </div>
            <div class="gallery">
              <div class="media-card"><img id="photo-preview" alt="Board photo" loading="lazy" decoding="async" /><div class="caption" id="photo-caption">Board photo preview</div></div>
              <div class="media-card"><img id="logo-preview" alt="Vendor logo" loading="lazy" decoding="async" /><div class="caption" id="logo-caption">Vendor logo preview</div></div>
            </div>
            <div class="kv"><div class="k">Notes</div><div class="v" id="detail-notes">-</div></div>
            <div class="btn-row">
              <button class="btn primary" id="btn-start-wizard">Start Flash Wizard</button>
              <button class="btn" id="btn-open-package">Open Package</button>
              <button class="btn" id="btn-copy-package">Copy Package</button>
              <button class="btn" id="btn-open-checksum">Open Checksum</button>
              <button class="btn" id="btn-copy-checksum">Copy Checksum</button>
              <button class="btn" id="btn-copy-image">Copy Image Path</button>
            </div>
          </div>
        </section>

      </div>

      <div class="stack" id="wizard-stack">
        <section class="panel">
          <div class="panel-h"><h2>Flash Controls</h2><span class="badge warn">destructive</span></div>
          <div class="panel-b stack">
            <div class="wizard">
              <div class="wizard-title">
                <strong>Flash wizard</strong>
                <div class="btn-row">
                  <div class="wizard-status">
                    <span class="badge info" id="wizard-state">idle</span>
                    <span class="badge ok hidden" id="wizard-result"></span>
                  </div>
                  <button class="btn" id="btn-change-board">Change Board</button>
                  <button class="btn danger hidden" id="btn-stop">Stop</button>
                </div>
              </div>
              <div class="steps">
                <div class="step" id="step-1" data-step="1"><div class="n">Step 1</div><div class="t">Check image</div><div class="s">Confirm the disk image path and sources.</div></div>
                <div class="step" id="step-2" data-step="2"><div class="n">Step 2</div><div class="t">Select device</div><div class="s">Use a removable target, never the system disk.</div></div>
                <div class="step" id="step-3" data-step="3"><div class="n">Step 3</div><div class="t">Confirm write</div><div class="s">Enable overwrite confirmation before flashing.</div></div>
              </div>
            </div>
            <div class="wizard-panes">
              <div class="wizard-pane" id="wizard-pane-1">
                <div class="row2">
                  <div class="field"><label>Raw image path (disk.img)</label><input id="image-path" type="text" placeholder=".state/board-images/orangepi-5b/disk.img" /></div>
                  <div class="field"><label>Serial</label><input id="serial" type="text" placeholder="DEV-0001" /></div>
                </div>
                <div class="row2">
                  <div class="field"><label>Checksum file</label><input id="checksum-file" type="text" placeholder="/path/to/image.sha256" /></div>
                  <div class="field"><label>Checksum SHA-256</label><input id="checksum-sha256" type="text" placeholder="64 hex chars" /></div>
                </div>
                <div class="field"><label>Skip checksum</label><select id="skip-checksum"><option value="false">No</option><option value="true">Yes</option></select></div>
              </div>
              <div class="wizard-pane" id="wizard-pane-2">
                <div class="row2">
                  <div class="field"><label>Device</label><select id="device-path"></select></div>
                  <div class="field"><label>Use sudo</label><select id="use-sudo"><option value="true">Yes</option><option value="false">No</option></select></div>
                </div>
                <div class="btn-row">
                  <button class="btn" id="btn-refresh-devices">Refresh Devices</button>
                </div>
              </div>
              <div class="wizard-pane" id="wizard-pane-3">
                <div class="row2">
                  <div class="field"><label>Verification</label><select id="verify-mode"><option value="all">Verify entire image</option><option value="prefix">Verify prefix bytes</option><option value="off">No verify</option></select></div>
                  <div class="field"><label>Verify bytes</label><input id="verify-bytes" type="number" min="0" step="1" value="16777216" /></div>
                </div>
                <div class="field"><label>Confirm overwrite</label><select id="confirm"><option value="false">No</option><option value="true">Yes</option></select></div>
                <div class="wizard-pane-note">Review the settings above, then use Flash from the bottom bar.</div>
              </div>
            </div>
            <div class="wizard-nav">
              <button class="btn" id="btn-prev-step">Back</button>
              <button class="btn" id="btn-next-step">Next</button>
            </div>
          </div>
        </section>

        <section class="panel hidden" id="panel-live-output">
          <div class="panel-h"><h2>Live Output</h2><div class="btn-row"><span class="badge info" id="log-count">0 lines</span><button class="btn" id="btn-copy-output">Copy Output</button></div></div>
          <div class="panel-b"><div class="console" id="console"></div></div>
        </section>

      </div>
    </div>
    <div class="footer">NexusAI Imager runs locally on <span id="platform-text"></span>. It uses the existing <code>flash_device.py</code> safety gate, checksum validation, and readback verification pipeline.</div>
  </div>

  <script>
    const state = {
      snapshot: null,
      catalog: null,
      manufacturer: null,
      board_slug: null,
      logs_since: 0,
      catalog_render_sig: null,
      devices_render_sig: null,
      wizard_step: 1,
      phase: 'select',
    };

    const $ = (id) => document.getElementById(id);

    async function api(path, opts = {}) {
      const res = await fetch(path, {
        headers: { 'Content-Type': 'application/json' },
        ...opts,
      });
      if (!res.ok) {
        const text = await res.text();
        throw new Error(text || res.statusText);
      }
      const type = res.headers.get('content-type') || '';
      if (type.includes('application/json')) return await res.json();
      return await res.text();
    }

    async function updateState(patch) {
      await api('/api/state', { method: 'POST', body: JSON.stringify(patch) });
      await refreshState();
    }

    function boardLookup() {
      const catalog = state.catalog?.manufacturers || [];
      for (const manufacturer of catalog) {
        for (const board of manufacturer.boards) {
          if (board.slug === state.board_slug) return { manufacturer: manufacturer.name, board };
        }
      }
      return { manufacturer: null, board: null };
    }

    function catalogRenderSignature() {
      const payload = {
        manufacturers: state.catalog?.manufacturers || [],
        manufacturer: state.manufacturer || null,
        board_slug: state.board_slug || null,
      };
      return JSON.stringify(payload);
    }

    function devicesRenderSignature() {
      const payload = {
        devices: state.devices || [],
        device_path: state.snapshot?.state?.device_path || null,
      };
      return JSON.stringify(payload);
    }

    function setFieldValue(id, value) {
      const el = $(id);
      if (!el) return;
      if (document.activeElement === el) return;
      const next = value == null ? '' : String(value);
      if (el.value !== next) el.value = next;
    }

    function setWizardStep(nextStep) {
      const step = Math.max(1, Math.min(3, Number(nextStep) || 1));
      state.wizard_step = step;
      for (let i = 1; i <= 3; i++) {
        const pane = $(`wizard-pane-${i}`);
        if (pane) pane.classList.toggle('active', i === step);
      }
      $('btn-prev-step').disabled = step <= 1;
      $('btn-next-step').classList.toggle('flash', step >= 3);
      $('btn-next-step').textContent = step >= 3 ? 'Flash' : 'Next';
    }

    function setPhase(nextPhase) {
      state.phase = nextPhase === 'wizard' ? 'wizard' : 'select';
      const inWizard = state.phase === 'wizard';
      $('main-grid').classList.toggle('mode-wizard', inWizard);
      $('main-grid').classList.toggle('mode-select', !inWizard);
      $('wizard-stack').classList.toggle('hidden', !inWizard);
      $('panel-catalog').classList.toggle('hidden', inWizard);
      $('panel-board-details').classList.toggle('hidden', inWizard);
      $('phase-title').textContent = inWizard ? 'Phase 2 · Flash Wizard' : 'Phase 1 · Select Board';
      $('phase-subtitle').textContent = inWizard
        ? 'Complete the guided flash steps. Use Change Board to return to selection.'
        : 'Choose manufacturer and board profile before opening the flash wizard.';
      $('phase-badge').textContent = inWizard ? 'wizard' : 'selection';
      updateLiveOutputVisibility();
    }

    function updateLiveOutputVisibility() {
      const s = state.snapshot?.state || {};
      const hasLogs = (state.snapshot?.logs_tail || []).length > 0;
      const shouldShow = state.phase === 'wizard' && (s.status === 'running' || s.status === 'failed' || hasLogs);
      $('panel-live-output').classList.toggle('hidden', !shouldShow);
    }

    function updateWizardResult(statusText, message, canExit) {
      const resultEl = $('wizard-result');
      const exitButton = $('btn-change-board');
      $('wizard-state').textContent = statusText;
      exitButton.textContent = canExit ? 'Exit Wizard' : 'Change Board';
      if (message) {
        resultEl.textContent = message;
        resultEl.classList.remove('hidden');
      } else {
        resultEl.textContent = '';
        resultEl.classList.add('hidden');
      }
    }

    function renderCatalog() {
      const nextSig = catalogRenderSignature();
      if (state.catalog_render_sig === nextSig) {
        renderDetails();
        return;
      }
      state.catalog_render_sig = nextSig;

      const catalog = state.catalog?.manufacturers || [];
      $('catalog-count').textContent = `${catalog.length} manufacturers`;
      const manufacturerChips = $('manufacturer-chips');
      manufacturerChips.innerHTML = '';
      catalog.forEach((manufacturer) => {
        const active = manufacturer.name === state.manufacturer;
        const chip = document.createElement('button');
        chip.className = 'chip' + (active ? ' active' : '');
        chip.textContent = manufacturer.name;
        chip.onclick = () => updateState({ manufacturer: manufacturer.name, board_slug: manufacturer.boards[0]?.slug || '' });
        manufacturerChips.appendChild(chip);
      });

      const boardCards = $('board-cards');
      boardCards.innerHTML = '';
      const selectedManufacturer = catalog.find((m) => m.name === state.manufacturer) || catalog[0];
      const boards = selectedManufacturer ? selectedManufacturer.boards : [];
      boards.forEach((board) => {
        const card = document.createElement('div');
        card.className = 'card' + (board.slug === state.board_slug ? ' selected' : '');
        card.onclick = () => updateState({ manufacturer: selectedManufacturer.name, board_slug: board.slug });

        const photo = board.board_photo_url;
        const photoHtml = photo ? `<img class="thumb" src="${photo}" alt="${board.display_name}" loading="lazy" decoding="async" onerror="const fallback=this.nextElementSibling; this.remove(); if (fallback) fallback.classList.remove('hidden');">` : '';
        const fallback = `<div class="thumb-fallback ${photo ? 'hidden' : ''}">${board.display_name.split(' ').map(p=>p[0]).join('').slice(0,3)}</div>`;

        card.innerHTML = `
          <div class="brand">${board.manufacturer}</div>
          <h3>${board.display_name}</h3>
          <div class="meta">${board.notes}</div>
          <div style="display:flex; gap:8px; flex-wrap:wrap; margin-top:12px;">
            <span class="badge info">${board.release_channel}</span>
            <span class="badge ${board.default_image_exists ? 'ok' : 'warn'}">${board.default_image_exists ? 'NexusAI image ready' : 'NexusAI image not installed yet'}</span>
          </div>
          ${photoHtml}${fallback}
        `;
        boardCards.appendChild(card);
      });
      renderDetails();
    }

    function renderDetails() {
      const { board } = boardLookup();
      if (!board) {
        ['manufacturer','release','package','checksum','photo','logo','notes'].forEach((key) => $(`detail-${key}`).textContent = '-');
        $('photo-preview').removeAttribute('src');
        $('logo-preview').removeAttribute('src');
        $('photo-caption').textContent = 'Board photo preview';
        $('logo-caption').textContent = 'Vendor logo preview';
        $('board-status').textContent = 'no board selected';
        return;
      }
      $('board-status').textContent = board.display_name;
      $('detail-manufacturer').textContent = board.manufacturer;
      $('detail-release').textContent = board.release_channel || '-';
      $('detail-package').textContent = board.package_url || '(local image only)';
      $('detail-checksum').textContent = board.checksum_url || '(no checksum URL configured)';
      $('detail-photo').textContent = board.board_photo_url || 'Not provided';
      const logoText = !board.vendor_logo_url
        ? 'Not provided'
        : (board.vendor_logo_url.startsWith('data:') ? 'Built-in vendor logo' : board.vendor_logo_url);
      $('detail-logo').textContent = logoText;
      $('detail-notes').textContent = board.notes || '-';
      $('photo-preview').hidden = !board.board_photo_url;
      $('logo-preview').hidden = !board.vendor_logo_url;
      $('photo-preview').src = board.board_photo_url || '';
      $('logo-preview').src = board.vendor_logo_url || '';
      $('photo-caption').textContent = board.board_photo_url ? `${board.display_name} board photo` : 'No board photo configured';
      $('logo-caption').textContent = board.vendor_logo_url ? `${board.manufacturer} vendor logo` : 'No vendor logo configured';
      $('btn-open-package').disabled = !board.package_url;
      $('btn-copy-package').disabled = !board.package_url;
      $('btn-open-checksum').disabled = !board.checksum_url;
      $('btn-copy-checksum').disabled = !board.checksum_url;
      $('image-path').value = state.snapshot?.state?.image_path || board.default_image;
      $('platform-text').textContent = navigator.platform || 'this machine';
    }

    function renderDevices() {
      const nextSig = devicesRenderSignature();
      if (state.devices_render_sig === nextSig) return;
      state.devices_render_sig = nextSig;

      const devices = state.devices || [];
      const deviceSelect = $('device-path');
      deviceSelect.innerHTML = '';
      const placeholder = document.createElement('option');
      placeholder.value = '';
      placeholder.textContent = devices.length ? 'Select a target device' : 'No devices detected';
      deviceSelect.appendChild(placeholder);
      devices.forEach((device) => {
        const option = document.createElement('option');
        option.value = device.path;
        option.textContent = `${device.path} · ${device.size_label}${device.removable ? ' · removable' : ''}`;
        deviceSelect.appendChild(option);
      });
      deviceSelect.value = state.snapshot?.state?.device_path || '';
    }

    function renderLogs() {
      const logs = state.logs_tail || [];
      const consoleEl = $('console');
      consoleEl.textContent = logs.map((entry) => entry.line).join('');
      consoleEl.scrollTop = consoleEl.scrollHeight;
      $('log-count').textContent = `${logs.length} lines`;
      updateLiveOutputVisibility();
    }

    async function copyLiveOutput() {
      const consoleEl = $('console');
      const text = consoleEl ? consoleEl.textContent || '' : '';
      if (!text.trim()) return;
      const button = $('btn-copy-output');
      const originalLabel = button ? button.textContent : '';
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          await navigator.clipboard.writeText(text);
        } else {
          const textarea = document.createElement('textarea');
          textarea.value = text;
          textarea.setAttribute('readonly', 'readonly');
          textarea.style.position = 'fixed';
          textarea.style.left = '-9999px';
          document.body.appendChild(textarea);
          textarea.select();
          document.execCommand('copy');
          document.body.removeChild(textarea);
        }
        if (button) {
          button.textContent = 'Copied';
          setTimeout(() => { button.textContent = originalLabel; }, 1200);
        }
      } catch (error) {
        console.error(error);
      }
    }

    function renderState() {
      const s = state.snapshot?.state || {};
      const statusText = s.status || 'idle';
      if ($('status-text').textContent !== statusText) {
        $('status-text').textContent = statusText;
      }
      const statusDot = s.status === 'running' ? 'var(--warn)' : (s.status === 'failed' ? 'var(--danger)' : 'var(--accent)');
      if ($('status-dot').dataset.stateColor !== statusDot) {
        $('status-dot').style.background = statusDot;
        $('status-dot').dataset.stateColor = statusDot;
      }
      $('btn-stop').classList.toggle('hidden', s.status !== 'running');

      setFieldValue('image-path', s.image_path || $('image-path').value);
      const defaults = state.snapshot?.defaults || {};
      setFieldValue('serial', s.serial || defaults.serial || '');
      setFieldValue('verify-mode', s.verify_all ? 'all' : (s.verify_bytes === 0 ? 'off' : 'prefix'));
      setFieldValue('verify-bytes', s.verify_bytes ?? 16777216);
      setFieldValue('use-sudo', String(!!s.use_sudo));
      setFieldValue('checksum-file', s.checksum_file || defaults.checksum_file || '');
      setFieldValue('checksum-sha256', s.checksum_sha256 || defaults.checksum_sha256 || '');
      setFieldValue('skip-checksum', String(!!s.skip_checksum));
      setFieldValue('confirm', String(!!s.confirm));
      state.manufacturer = s.manufacturer;
      state.board_slug = s.board_slug;
      const boardReady = !!state.manufacturer;
      const imageReady = !!s.image_path;
      const deviceReady = !!s.device_path;
      const confirmReady = !!s.confirm;
      const readiness = [imageReady, deviceReady, confirmReady];
      [1, 2, 3].forEach((num) => {
        const el = $(`step-${num}`);
        const isDone = readiness[num - 1];
        el.classList.toggle('done', isDone);
        el.classList.toggle('active', num <= state.wizard_step || isDone);
        el.classList.toggle('current', num === state.wizard_step);
      });
      setWizardStep(state.wizard_step);
      $('btn-start-wizard').disabled = !boardReady;
      if (s.status === 'running') {
        updateWizardResult('flashing', '', false);
      } else if (s.status === 'failed') {
        updateWizardResult('attention needed', s.result_message || s.error_message || 'Flash failed', true);
      } else if (s.status === 'complete') {
        updateWizardResult('complete', s.result_message || 'Flash completed successfully', true);
      } else {
        updateWizardResult('ready', '', false);
      }
      renderCatalog();
      renderDevices();
      renderLogs();
      updateLiveOutputVisibility();
      if (s.error_message) {
        $('board-status').textContent = s.error_message;
      }
    }

    async function refreshState() {
      state.snapshot = await api('/api/state');
      state.catalog = state.snapshot.catalog;
      state.devices = state.snapshot.devices;
      state.logs_tail = state.snapshot.logs_tail || [];
      state.logs_since = state.snapshot.log_seq || 0;
      renderState();
    }

    async function pollLogs() {
      const data = await api(`/api/logs?since=${state.logs_since}`);
      if (data && data.logs && data.logs.length) {
        state.snapshot.logs_tail = [...(state.snapshot.logs_tail || []), ...data.logs].slice(-300);
        state.logs_since = data.log_seq || state.logs_since;
        renderLogs();
      }
    }

    function gatherFormPatch() {
      const verifyMode = $('verify-mode').value;
      return {
        image_path: $('image-path').value,
        device_path: $('device-path').value,
        serial: $('serial').value,
        verify_all: verifyMode === 'all',
        verify_bytes: verifyMode === 'off' ? 0 : Number($('verify-bytes').value || 0),
        confirm: $('confirm').value === 'true',
        use_sudo: $('use-sudo').value === 'true',
        checksum_file: $('checksum-file').value,
        checksum_sha256: $('checksum-sha256').value,
        skip_checksum: $('skip-checksum').value === 'true',
      };
    }

    async function wireControls() {
      $('manufacturer-chips').addEventListener('change', async () => {});
      $('device-path').onchange = async () => updateState({ device_path: $('device-path').value });
      $('image-path').onchange = async () => updateState({ image_path: $('image-path').value });
      $('serial').onchange = async () => updateState({ serial: $('serial').value });
      $('verify-mode').onchange = async () => updateState({ verify_all: $('verify-mode').value === 'all', verify_bytes: $('verify-mode').value === 'off' ? 0 : Number($('verify-bytes').value || 0) });
      $('verify-bytes').onchange = async () => updateState({ verify_bytes: Number($('verify-bytes').value || 0) });
      $('use-sudo').onchange = async () => updateState({ use_sudo: $('use-sudo').value === 'true' });
      $('checksum-file').onchange = async () => updateState({ checksum_file: $('checksum-file').value });
      $('checksum-sha256').onchange = async () => updateState({ checksum_sha256: $('checksum-sha256').value });
      $('skip-checksum').onchange = async () => updateState({ skip_checksum: $('skip-checksum').value === 'true' });
      $('confirm').onchange = async () => updateState({ confirm: $('confirm').value === 'true' });
      $('btn-copy-output').onclick = copyLiveOutput;
      $('btn-refresh-devices').onclick = async () => { await api('/api/refresh-devices', { method: 'POST' }); await refreshState(); };
      $('btn-stop').onclick = async () => { await api('/api/stop', { method: 'POST' }); await refreshState(); };
      $('btn-open-package').onclick = async () => {
        const { board } = boardLookup();
        if (board?.package_url) window.open(board.package_url, '_blank', 'noopener');
      };
      $('btn-copy-package').onclick = async () => {
        const { board } = boardLookup();
        if (board?.package_url) await navigator.clipboard.writeText(board.package_url);
      };
      $('btn-open-checksum').onclick = async () => {
        const { board } = boardLookup();
        if (board?.checksum_url) window.open(board.checksum_url, '_blank', 'noopener');
      };
      $('btn-copy-checksum').onclick = async () => {
        const { board } = boardLookup();
        if (board?.checksum_url) await navigator.clipboard.writeText(board.checksum_url);
      };
      $('btn-copy-image').onclick = async () => {
        const { board } = boardLookup();
        if (board?.default_image) await navigator.clipboard.writeText(board.default_image);
      };
      $('btn-start-wizard').onclick = () => {
        const hasBoard = !!state.board_slug;
        if (!hasBoard) return;
        setPhase('wizard');
        setWizardStep(1);
      };
      $('btn-change-board').onclick = () => setPhase('select');
      document.querySelectorAll('.step[data-step]').forEach((el) => {
        el.onclick = () => setWizardStep(Number(el.dataset.step || 1));
      });
      $('btn-prev-step').onclick = () => setWizardStep(state.wizard_step - 1);
      $('btn-next-step').onclick = async () => {
        if (state.wizard_step >= 3) {
          try {
            await api('/api/flash', { method: 'POST', body: JSON.stringify(gatherFormPatch()) });
          } catch (error) {
            await refreshState();
            return;
          }
          await refreshState();
          return;
        }
        setWizardStep(state.wizard_step + 1);
      };
    }

    async function bootstrap() {
      await refreshState();
      await wireControls();
      setPhase('select');
      setWizardStep(1);
      setInterval(() => {
        refreshState().catch(console.error);
        pollLogs().catch(console.error);
      }, 1000);
    }

    bootstrap().catch((err) => {
      document.body.innerHTML = `<pre style="color:#fff; padding:24px">${String(err.stack || err)}</pre>`;
    });
  </script>
</body>
</html>
"""


class ImagerServer(ThreadingHTTPServer):
    def __init__(self, server_address: tuple[str, int], state: ImagerState) -> None:
        super().__init__(server_address, ImagerRequestHandler)
        self.state = state


class ImagerRequestHandler(BaseHTTPRequestHandler):
    server: ImagerServer

    def log_message(self, fmt: str, *args: Any) -> None:  # noqa: A003 - stdlib signature
        return

    def _send_json(self, payload: dict[str, Any], status: int = 200) -> None:
        raw = json.dumps(payload, indent=2, sort_keys=True).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(raw)

    def _send_text(self, text: str, content_type: str = "text/plain; charset=utf-8", status: int = 200) -> None:
        raw = text.encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self) -> None:  # noqa: N802 - stdlib signature
        parsed = urlparse(self.path)
        state = self.server.state
        if parsed.path == "/":
            self._send_text(PAGE_HTML, content_type="text/html; charset=utf-8")
            return
        if parsed.path == "/api/state":
            with state.lock:
                if not state.devices:
                    try:
                        state.refresh_devices()
                    except Exception as exc:  # pylint: disable=broad-exception-caught
                        state._append_log(f"[devices] refresh failed: {exc}")
                        state.error_message = str(exc)
                self._send_json(state.snapshot())
            return
        if parsed.path == "/api/catalog":
            self._send_json(state.snapshot()["catalog"])
            return
        if parsed.path == "/api/devices":
            self._send_json({"devices": state.device_snapshot()})
            return
        if parsed.path == "/api/logs":
            params = parse_qs(parsed.query)
            since = int((params.get("since") or ["0"])[0])
            self._send_json({"logs": state.logs_since(since), "log_seq": state.log_seq})
            return
        self.send_error(HTTPStatus.NOT_FOUND, "not found")

    def do_POST(self) -> None:  # noqa: N802 - stdlib signature
        parsed = urlparse(self.path)
        state = self.server.state
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length) if length else b"{}"
        payload = json.loads(body.decode("utf-8") or "{}")

        try:
            if parsed.path == "/api/state":
                with state.lock:
                    state.update_from_payload(payload)
                    self._send_json(state.snapshot())
                return
            if parsed.path == "/api/refresh-devices":
                with state.lock:
                    state.refresh_devices()
                    state._append_log("[devices] refreshed")
                    self._send_json(state.snapshot())
                return
            if parsed.path == "/api/flash":
                with state.lock:
                    state.update_from_payload(payload)
                    state.start_flash()
                    self._send_json(state.snapshot())
                return
            if parsed.path == "/api/stop":
                with state.lock:
                    state.stop_flash()
                    self._send_json(state.snapshot())
                return
        except Exception as exc:  # pylint: disable=broad-exception-caught
            with state.lock:
                state.status = "failed"
                state.error_message = str(exc)
                state._append_log(f"[imager] {exc}")
            self._send_json({"error": str(exc)}, status=500)
            return

        self.send_error(HTTPStatus.NOT_FOUND, "not found")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="NexusAI browser-based imager")
    parser.add_argument("--host", default="127.0.0.1", help="host to bind the local UI to")
    parser.add_argument("--port", type=int, default=0, help="port to bind the local UI to (0 = choose automatically)")
    parser.add_argument("--no-open", action="store_true", help="do not open the browser automatically")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    state = ImagerState()
    server = ImagerServer((args.host, args.port), state)
    host, port = server.server_address
    url = f"http://{host}:{port}/"
    print(f"NexusAI Imager listening at {url}")
    print("Press Ctrl-C to stop the server.")
    if not args.no_open:
        webbrowser.open(url)

    try:
        server.serve_forever(poll_interval=0.25)
    except KeyboardInterrupt:
        pass
    finally:
        server.shutdown()
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
