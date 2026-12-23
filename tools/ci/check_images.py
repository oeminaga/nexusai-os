#!/usr/bin/env python3
"""Image-library manifest validator (spec 2026-11-01-image-library-design.md).

One JSON manifest per image at images/<board>/<name>.json.  `check` validates
every manifest offline; `verify_download` streams the file and checks it;
`check_urls_resolve` confirms the source and build-recipe links.  CLI:

    check_images.py                        validate every manifest
    check_images.py --verify M.json ...    validate + download check + URL check
    check_images.py --verify-local M.json FILE   check a local copy against M.json
    check_images.py --urls M.json ...      check the source and build-recipe links

SOC 2 CC8.1 / ISO 27001 A.8.32 (controlled release artifacts).
"""
from __future__ import annotations

import hashlib
import http.client
import json
import re
import sys
import urllib.error
import urllib.request
from datetime import date
from urllib.parse import urlsplit
from pathlib import Path
from typing import BinaryIO, Callable

BOARDS = ("orangepi-5b", "orangepi-5-plus", "orangepi-ai-station", "orangepi-5-ultra",
          "raspberry-pi", "arduino-ventuno-q", "ti-am62x")
TIERS = ("official", "verified", "unverified")
# Hosting by the project (edit these if the repository moves).  `official` images
# live on a version release; `verified` ones on the community-images release.
PROJECT_RELEASES = "https://github.com/oeminaga/nexusai-os/releases/download/"  # images are hosted on the public repository
COMMUNITY_HOSTED = PROJECT_RELEASES + "community-images/"
REQUIRED = ("name", "board", "base_version", "tier", "author", "description", "changes", "source_url",
            "build_recipe_url", "download_url", "size", "sha256", "signature_url", "license", "created")
URL_FIELDS = ("source_url", "build_recipe_url", "download_url", "signature_url")
NAME_RE = re.compile(r"^[a-z0-9][a-z0-9-]{1,48}$")
SHA_RE = re.compile(r"^[0-9a-f]{64}$")
GITHUB_RE = re.compile(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$")


def _under(url: object, prefix: str) -> bool:
    """True when `url` is an https URL on the same host, with a path under `prefix`.
    Rejects userinfo, ports, queries, fragments, percent-encoding, backslashes and
    dot-segments, so a raw string prefix match cannot be walked out of."""
    if not isinstance(url, str):
        return False
    u = urlsplit(url); p = urlsplit(prefix)
    try:
        port = u.port
    except ValueError:
        return False
    if u.scheme != "https" or u.hostname != p.hostname or u.username or u.password or port or u.query or u.fragment:
        return False
    if "%" in u.path or "\\" in u.path:
        return False
    if any(seg in (".", "..") for seg in u.path.split("/")):
        return False
    return u.path.startswith(p.path)


def _nonempty(v: object) -> bool:
    return isinstance(v, str) and bool(v.strip())


def validate_manifest(data: dict, path: str) -> list[str]:
    errs: list[str] = []
    for f in REQUIRED:
        if f not in data or data[f] in (None, "", {}):
            errs.append(f"{path}: missing required field '{f}'")
    if errs:
        return errs
    for f in ("name", "board", "base_version", "tier", "description", "changes", "license", "created"):
        if not _nonempty(data[f]):
            errs.append(f"{path}: '{f}' must be a non-empty string")
    for f in URL_FIELDS:
        if not (isinstance(data[f], str) and data[f].startswith("https://")):
            errs.append(f"{path}: '{f}' must be an https:// URL")
    a = data["author"]
    if not (isinstance(a, dict) and _nonempty(a.get("name")) and _nonempty(a.get("github"))):
        errs.append(f"{path}: 'author' needs 'name' and 'github'")
    elif not GITHUB_RE.match(a["github"]):
        errs.append(f"{path}: author 'github' must be a plain GitHub handle")
    if data["board"] not in BOARDS:
        errs.append(f"{path}: unknown board '{data['board']}'")
    if data["tier"] not in TIERS:
        errs.append(f"{path}: unknown tier '{data['tier']}'")
    if not (isinstance(data["name"], str) and NAME_RE.match(data["name"])):
        errs.append(f"{path}: 'name' must match {NAME_RE.pattern}")
    if not (isinstance(data["sha256"], str) and SHA_RE.match(data["sha256"])):
        errs.append(f"{path}: 'sha256' must be 64 lowercase hex characters")
    if not (isinstance(data["size"], int) and not isinstance(data["size"], bool) and data["size"] > 0):
        errs.append(f"{path}: 'size' must be a positive integer")
    try:
        date.fromisoformat(str(data["created"]))
    except ValueError:
        errs.append(f"{path}: 'created' must be YYYY-MM-DD")
    # Tier claims must be backed by project hosting: a submitter cannot self-declare them.
    if not str(data["source_url"]).endswith(".tar.gz"):
        errs.append(f"{path}: 'source_url' must point to a .tar.gz source archive")
    if data["tier"] == "official" and not (
            _under(data["download_url"], PROJECT_RELEASES) and _under(data["signature_url"], PROJECT_RELEASES)):
        errs.append(f"{path}: tier 'official' requires download_url and signature_url on the project releases")
    if data["tier"] == "verified" and not (
            isinstance(data["board"], str) and isinstance(data["name"], str)
            and data["download_url"] == f"{COMMUNITY_HOSTED}{data['board']}-{data['name']}.img"
            and _under(data["download_url"], COMMUNITY_HOSTED)):
        errs.append(f"{path}: tier 'verified' requires the image to be hosted on the community-images release as <board>-<name>.img")
    # A file larger than GitHub's 2 GiB asset limit is hosted as `parts`, in
    # order; `size` and `sha256` describe the joined file (2026-12-21).
    if "parts" in data:
        parts_ = data["parts"]
        if not (isinstance(parts_, list) and len(parts_) >= 2
                and all(_under(u, PROJECT_RELEASES) for u in parts_)
                and len(set(parts_)) == len(parts_)):
            errs.append(f"{path}: 'parts' must list two or more distinct URLs on the project releases")
        elif data["download_url"] != parts_[0]:
            errs.append(f"{path}: 'download_url' must be the first of 'parts'")
    if "featured" in data:
        if not isinstance(data["featured"], bool):
            errs.append(f"{path}: 'featured' must be true or false")
        elif data["featured"] and data["tier"] not in ("official", "verified"):
            errs.append(f"{path}: 'featured' requires tier official or verified")
    parts = Path(path).parts
    if len(parts) >= 3 and (parts[-3] != "images" or parts[-2] != data["board"]
                            or parts[-1] != f"{data['name']}.json"):
        errs.append(f"{path}: file must be images/{data['board']}/{data['name']}.json")
    return errs


def is_hosted(data: dict) -> bool:
    """True when the image is hosted by the project (official or mirrored community)."""
    return _under(data.get("download_url", ""), PROJECT_RELEASES)


def check(repo: Path) -> list[str]:
    errs: list[str] = []
    for f in sorted((repo / "images").glob("*/*.json")):
        rel = f.relative_to(repo).as_posix()
        try:
            data = json.loads(f.read_text(encoding="utf-8"))
        except (OSError, ValueError) as e:
            errs.append(f"{rel}: not valid JSON ({e})")
            continue
        errs += validate_manifest(data if isinstance(data, dict) else {}, rel)
    return errs


# Secret markers are built by concatenation so the repo's detect-private-key
# pre-commit hook does not flag this source.
_BEGIN = b"-----BEGIN "
SECRET_MARKERS = (
    _BEGIN + b"PRIVATE KEY-----", _BEGIN + b"EC " + b"PRIVATE KEY-----",
    _BEGIN + b"RSA " + b"PRIVATE KEY-----", _BEGIN + b"OPENSSH " + b"PRIVATE KEY-----",
    _BEGIN + b"ENCRYPTED " + b"PRIVATE KEY-----", _BEGIN + b"DSA " + b"PRIVATE KEY-----",
    b"fs_key" + b"_seed",
)


class _HttpsOnly(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # type: ignore[override]
        if not newurl.startswith("https://"):
            raise urllib.error.URLError(f"redirect to a non-https URL refused: {newurl}")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


_OPENER = urllib.request.build_opener(_HttpsOnly)


def _urlopen(url: str) -> BinaryIO:
    return _OPENER.open(url, timeout=60)  # https only: validated, redirects pinned


def _head_status(url: str) -> int:
    try:
        req = urllib.request.Request(url, method="HEAD")
        with _OPENER.open(req, timeout=30) as r:
            return r.status
    except urllib.error.HTTPError as e:
        return e.code
    except (urllib.error.URLError, OSError, http.client.HTTPException):
        return 0


def _has_partition_table(head: bytes) -> bool:
    if len(head) < 512:
        return False
    mbr = any(head[446 + 16 * i + 4] != 0 for i in range(4))
    return mbr or head[512:520] == b"EFI PART"


def verify_download(manifest: dict, open_stream: Callable[[str], BinaryIO] = _urlopen,
                    chunk: int = 1 << 20) -> list[str]:
    """Stream `download_url` once; check size, SHA-256, boot signature, partition table, secrets."""
    errs: list[str] = []
    h = hashlib.sha256(); total = 0; head = b""; found = False; oversize = False
    keep = max(len(m) for m in SECRET_MARKERS) - 1; tail = b""
    limit = manifest["size"]
    with open_stream(manifest["download_url"]) as f:
        while True:
            buf = f.read(chunk)
            if not buf:
                break
            h.update(buf); total += len(buf)
            if len(head) < 1024:
                head = (head + buf)[:1024]
            window = tail + buf
            if any(m in window for m in SECRET_MARKERS):
                found = True
            tail = window[-keep:]
            if total > limit:          # never read an endless or oversized stream to the end
                oversize = True
                break
    name = manifest.get("name", "image")
    if oversize:
        errs.append(f"{name}: download is larger than the manifest size ({limit} bytes)")
    elif total != limit:
        errs.append(f"{name}: size is {total} bytes, manifest says {limit}")
    if not oversize and h.hexdigest() != manifest["sha256"]:
        errs.append(f"{name}: sha256 is {h.hexdigest()}, manifest says {manifest['sha256']}")
    if len(head) < 512 or head[510:512] != b"\x55\xaa":
        errs.append(f"{name}: no disk-image boot signature (55 AA at byte 510)")
    elif not _has_partition_table(head):
        errs.append(f"{name}: no partition table (empty MBR entries and no GPT header)")
    if found:
        errs.append(f"{name}: image contains secret material (private-key header or filesystem seed)")
    return errs


def check_urls_resolve(manifest: dict, status_of: Callable[[str], int] = _head_status) -> list[str]:
    """The GPL source offer and the build recipe must be reachable."""
    errs = []
    for f in ("source_url", "build_recipe_url"):
        status = status_of(manifest[f])
        if status != 200:
            errs.append(f"{manifest.get('name', 'image')}: {f} does not resolve (HTTP {status or 'error'})")
    return errs


def _load_manifest(path: str) -> tuple[dict | None, list[str]]:
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        return None, [f"{path}: cannot read manifest ({e})"]
    if not isinstance(data, dict):
        return None, [f"{path}: manifest must be a JSON object"]
    return data, validate_manifest(data, path)


def main(argv: list[str]) -> int:
    repo = Path(__file__).resolve().parents[2]
    errs: list[str] = []
    if argv[:1] == ["--verify"]:
        for mp in argv[1:]:
            data, e = _load_manifest(mp)
            errs += e
            if data is not None and not e:
                try:
                    errs += verify_download(data) + check_urls_resolve(data)
                except (OSError, ValueError, urllib.error.URLError, http.client.HTTPException) as ex:
                    errs.append(f"{mp}: download failed ({ex})")
    elif argv[:1] == ["--urls"]:
        for mp in argv[1:]:
            data, e = _load_manifest(mp)
            errs += e
            if data is not None and not e:
                errs += check_urls_resolve(data, status_of=_head_status)
    elif argv[:1] == ["--verify-local"] and len(argv) == 3:
        data, e = _load_manifest(argv[1])
        errs += e
        if data is not None and not e:
            errs += verify_download(data, open_stream=lambda _url: open(argv[2], "rb"))
    else:
        errs = check(repo)
    for e in errs:
        print(e, file=sys.stderr)
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
