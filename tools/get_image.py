#!/usr/bin/env python3
"""Download a published NexusAI OS image as one checked file (2026-12-21).

  python3 get_image.py orangepi-5b                 without AI models
  python3 get_image.py orangepi-5b --models        with AI models
  python3 get_image.py orangepi-5-plus --models

GitHub limits a release file to 2 GiB, so the large images are published in
parts.  This fetches them into ONE file (no second copy for joining), goes on
where an interrupted download stopped, and gives the file its final name only
when its SHA-256 matches the project's image list.  Python 3.8+, no packages.
"""
import argparse
import hashlib
import json
import os
import shutil
import sys
import time
import urllib.error
import urllib.request

LIST = "https://oeminaga.github.io/nexusai-os/images.json"
RELEASES = "https://github.com/oeminaga/nexusai-os/releases/download/"
BLOCK = 1 << 20
TRIES = 5


class Failed(Exception):
    pass


def _open(url, start=0, method="GET"):
    head = {"User-Agent": "nexusai-get-image"}
    if start:
        head["Range"] = f"bytes={start}-"
    return urllib.request.urlopen(urllib.request.Request(url, headers=head, method=method), timeout=60)


def pick(entries, board, models):
    """The newest official image of that board, with or without models."""
    found = [e for e in entries if e["board"] == board and e["tier"] == "official" and bool(e["models"]) == models]
    if not found:
        raise Failed(f"no published image for {board} {'with' if models else 'without'} models")
    e = max(found, key=lambda e: e["created"])
    if not all(u.startswith(RELEASES) for u in e["urls"]):
        raise Failed("the image list names a file outside the project's releases")
    return e


def file_name(entry):
    name = entry["urls"][0].rsplit("/", 1)[1].split(".part-")[0]
    if not name.endswith(".img.xz") or os.path.basename(name) != name or "\\" in name:
        raise Failed(f"unexpected file name {name}")
    return name


def show(done, total, began, first):
    rate = (done - first) / max(time.time() - began, 0.1)
    left = int((total - done) / rate) if rate > 0 else 0
    print(f"\r  {done / 1e9:6.2f} of {total / 1e9:.2f} GB  {100 * done // total:3d}%  "
          f"{rate / 1e6:5.1f} MB/s  {left // 60:3d} min left ", end="", flush=True)


def fetch(entry, path):
    """Append what is missing to `path` until it holds the whole image."""
    total = entry["size"]
    if os.path.exists(path) and os.path.getsize(path) > total:
        os.remove(path)
    have = os.path.getsize(path) if os.path.exists(path) else 0
    free = shutil.disk_usage(os.path.dirname(os.path.abspath(path))).free
    if free < total - have:
        raise Failed(f"not enough disk space: {(total - have) / 1e9:.1f} GB needed, {free / 1e9:.1f} GB free")
    if have:
        print(f"  continuing at {have / 1e9:.2f} GB")
    began, first, base, last = time.time(), have, 0, 0.0
    for url in entry["urls"]:
        if len(entry["urls"]) == 1:
            size = total
        else:
            with _open(url, method="HEAD") as r:
                size = int(r.headers["Content-Length"])
        fails = 0
        while have < base + size:
            before = have
            try:
                with _open(url, have - base) as r, open(path, "ab") as f:
                    if have > base and r.status != 206:
                        raise Failed("the server cannot continue a download; delete the .partial file and start again")
                    while have < base + size:
                        block = r.read(min(BLOCK, base + size - have))
                        if not block:
                            break
                        f.write(block)
                        have += len(block)
                        if time.time() - last > 0.5:
                            last = time.time()
                            show(have, total, began, first)
            except (urllib.error.URLError, OSError) as e:
                have = os.path.getsize(path) if os.path.exists(path) else 0
                if isinstance(e, urllib.error.HTTPError) and e.code in (403, 404, 410):
                    raise Failed(f"{url}: {e}") from None
                reason = e
            else:
                reason = "the connection ended early"
            if have >= base + size:
                break
            fails = 1 if have > before else fails + 1
            if fails >= TRIES:
                raise Failed(f"download stopped ({reason}); run the same command again to continue")
            time.sleep(2 * fails)
        base += size
    show(have, total, began, first)
    print()
    if have != total:
        raise Failed(f"got {have} bytes, expected {total}")


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 22), b""):
            h.update(block)
    return h.hexdigest()


def main(argv=None):
    ap = argparse.ArgumentParser(description="Download a published NexusAI OS image as one checked file.")
    ap.add_argument("board", choices=["orangepi-5b", "orangepi-5-plus"])
    ap.add_argument("--models", action="store_true", help="the large image with the AI models")
    ap.add_argument("--dir", default=".", help="where to put it (default: this folder)")
    ap.add_argument("--list", default=LIST, help=argparse.SUPPRESS)
    a = ap.parse_args(argv)
    try:
        with _open(a.list) as r:
            entry = pick(json.load(r), a.board, a.models)
        name = file_name(entry)
        out = os.path.join(a.dir, name)
        if os.path.exists(out):
            print(f"{out} is already here; checking it")
            if sha256(out) != entry["sha256"]:
                raise Failed(f"{out} does not match the published checksum; delete it and run this again")
        else:
            os.makedirs(a.dir, exist_ok=True)
            print(f"{name}, version {entry['version']}, {entry['size'] / 1e9:.2f} GB")
            fetch(entry, out + ".partial")
            print("  checking the file")
            if sha256(out + ".partial") != entry["sha256"]:
                os.remove(out + ".partial")
                raise Failed("the download does not match the published checksum and was deleted; run this again")
            os.replace(out + ".partial", out)
        print(f"ok: {out}\nWrite it to the card with balenaEtcher or Raspberry Pi Imager, as it is.")
        return 0
    except KeyboardInterrupt:
        print("\nstopped; run the same command again to continue", file=sys.stderr)
    except Failed as e:
        print(f"\n{e}", file=sys.stderr)
    except (urllib.error.URLError, OSError, ValueError, KeyError) as e:
        print(f"\ncannot download: {e}", file=sys.stderr)
        if "CERTIFICATE_VERIFY_FAILED" in str(e):
            print("Python has no certificates: on macOS run 'Install Certificates.command' from its folder "
                  "in Applications", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
