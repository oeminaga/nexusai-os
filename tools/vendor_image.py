#!/usr/bin/env python3
"""Vendor images (2026-12-21): one vendor.yaml -> one branded board image.

  tools/vendor_image.py new   <folder>             start from the example
  tools/vendor_image.py check <vendor.yaml>        refuse mistakes, build nothing
  tools/vendor_image.py build <vendor.yaml>        build dist/vendor/<image>.img
  tools/vendor_image.py plan  <vendor.yaml>        print what build would run

The file may change the brand (name, logo), the vendor's own apps and the
startup app, the models and the network.  It gains no other authority: an
unknown key is refused, and the build runs the project's own image recipes with
the options `make flash` already has.  Tracked files are never edited.  Every
image is built with DEVICE_SEED=1, so no two cards share a file-system key.
Guide: docs/deployment/VENDOR_IMAGES.md.  Control: SOC 2 CC8.1 (the build
record names the commit and the hash of the vendor file).
"""
from __future__ import annotations

import argparse
import hashlib
import ipaddress
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import app_profile
import yaml

ROOT = Path(__file__).resolve().parents[1]
EXAMPLE = ROOT / "examples/vendor-image"
APP_NAME = re.compile(r"[a-z0-9-]{1,24}\Z")
PACK_PATH = re.compile(r"[A-Za-z0-9._/+-]+\Z")  # reaches make recipes unquoted

# board -> (target without models, target with models, image without, image with)
BOARDS = {
    "orangepi-5b": ("image-orangepi-5b", "image-orangepi-5b-full", "nexusai-5b.img", "nexusai-5b-full.img"),
    "orangepi-5-plus": ("image-orangepi-5-plus-fit", "image-orangepi-5-plus-full",
                        "nexusai-5plus-fit.img", "nexusai-5plus-full.img"),
}
# model -> (default pack in .state, make variable that names the pack)
MODELS = {
    "chat": ("qwen25.nxllm", "LLM_REAL_FLAT_PACK"),
    "planner": ("qwen25_05b.nxllm", "PLANNER_PACK"),
    "coder": ("qwen25coder15.nxllm", "CODER_SLOT_PACK"),
    "speech": ("whisper-tiny-en.nxstt", "STT_IMAGE_PACK"),
    "olmoe-2bit": ("olmoe-q2s.nxllm", "MOE_SLOT_PACK"),
    "olmoe-3bit": ("olmoe-q3s.nxllm", "MOE2_SLOT_PACK"),
    "olmoe-4bit": ("olmoe.nxllm", "MOE3_SLOT_PACK"),
    "qwen3-4b": ("qwen3-4b.nxllm", "QWEN3_SLOT_PACK"),
    "bitnet-2b": ("bitnet-2b-t2.nxllm", "BITNET_SLOT_PACK"),
}
TOP = {"vendor", "version", "board", "brand", "apps", "startup_app", "startup_keep", "models", "network"}
BRAND = {"name", "company", "model", "logo"}
NETWORK = {"address", "gateway", "dns", "wifi"}


class Refused(Exception):
    """All mistakes found in a vendor file, one per line."""


class _Loader(yaml.SafeLoader):
    """SafeLoader that refuses a key given twice (YAML keeps the last)."""


def _mapping(loader, node):
    keys = [loader.construct_object(k) for k, _ in node.value]
    for k in keys:
        if keys.count(k) > 1:
            raise yaml.YAMLError(f"key '{k}' is given twice")
    return yaml.SafeLoader.construct_mapping(loader, node, deep=True)


_Loader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, _mapping)


def _text(errs, where, value, limit, required=True):
    if value is None and not required:
        return ""
    # Printable ASCII: the boot font and every banner can show it.
    if not isinstance(value, str) or not value.strip() or len(value) > limit \
            or not all(" " <= c <= "~" for c in value) or any(c in value for c in '"\\'):
        errs.append(f"{where}: plain text of 1 to {limit} characters (no quotes or backslashes)")
        return ""
    return value.strip()


def _keys(errs, where, value, allowed):
    if value is None:
        return {}
    if not isinstance(value, dict):
        errs.append(f"{where}: must be a block of 'key: value' lines")
        return {}
    for k in value:
        if k not in allowed:
            errs.append(f"{where}: unknown setting '{k}' (known: {', '.join(sorted(allowed))})")
    return value


def _inside(errs, where: str, base: Path, value) -> Path:
    """A path from the vendor file, held inside the vendor's own folder.

    The project may build from a folder somebody sent in: an absolute path,
    `..` or a link would put a file of the build machine into the image.
    """
    p = (base / str(value)).resolve()
    if not p.is_relative_to(base):
        errs.append(f"{where}: {value} must be inside the vendor folder")
        return base / ".refused"  # never opened: nothing outside is read
    return p


def load(path: Path, root: Path = ROOT) -> dict:
    """Parse and check a vendor file; raises Refused with every mistake."""
    errs: list[str] = []
    base = path.resolve().parent
    try:
        raw = path.read_bytes()
        data = yaml.load(raw, Loader=_Loader)
    except (OSError, UnicodeDecodeError, yaml.YAMLError) as e:
        raise Refused(f"{path}: {e}") from None
    if not isinstance(data, dict):
        raise Refused(f"{path}: not a vendor file")
    _keys(errs, "file", data, TOP)

    slug = data.get("vendor")
    if not isinstance(slug, str) or not APP_NAME.match(slug):
        errs.append("vendor: lower-case letters, digits and '-', up to 24 characters")
    version = str(data.get("version", ""))
    if not re.match(r"[0-9A-Za-z.-]{1,24}\Z", version) or ".." in version:
        errs.append("version: your image version, e.g. \"1.0.0\"")
    board = data.get("board")
    if board not in BOARDS:
        errs.append(f"board: one of {', '.join(BOARDS)}")

    b = _keys(errs, "brand", data.get("brand"), BRAND)
    brand = {"name": _text(errs, "brand.name", b.get("name"), 24),
             "company": _text(errs, "brand.company", b.get("company"), 48),
             "model": _text(errs, "brand.model", b.get("model"), 24, required=False)}
    logo = None
    if b.get("logo"):
        logo = _inside(errs, "brand.logo", base, b["logo"])
        try:
            from PIL import Image
            with Image.open(logo) as im:
                im.load()
                if im.width != im.height or im.width < 128:
                    errs.append(f"brand.logo: must be square and at least 128x128 (it is {im.width}x{im.height})")
        except ImportError:
            errs.append("brand.logo: needs Pillow (pip install pillow)")
        except Exception as e:  # any unreadable picture is the same mistake
            errs.append(f"brand.logo: cannot read {b['logo']}: {e}")

    examples = {p.parent.name for p in (root / "examples/nxtools").glob("*/main.py")}
    apps, apps_dir, profiles = [], None, {}
    if data.get("apps"):
        apps_dir = _inside(errs, "apps", base, data["apps"])
        if not apps_dir.is_dir():
            errs.append(f"apps: no folder {data['apps']}")
        else:
            for d in sorted(p for p in apps_dir.iterdir() if p.is_dir() and not p.name.startswith((".", "__"))):
                if d.is_symlink() or any(f.is_symlink() for f in d.iterdir()):
                    errs.append(f"apps: {d.name}: links are not allowed, put the files themselves there")
                elif not APP_NAME.match(d.name):
                    errs.append(f"apps: folder '{d.name}' needs a name of a-z, 0-9 and '-', up to 24 characters")
                elif not (d / "main.py").is_file():
                    errs.append(f"apps: {d.name} has no main.py")
                elif d.name in examples:
                    errs.append(f"apps: '{d.name}' is the name of an example app; choose another")
                else:
                    try:
                        compile((d / "main.py").read_bytes(), f"{d.name}/main.py", "exec", dont_inherit=True)
                    except (SyntaxError, ValueError) as e:
                        errs.append(f"apps: {d.name}/main.py: {e}")
                    try:
                        profile = app_profile.check_folder(d)
                        if profile:
                            profiles[d.name] = profile
                        for f in app_profile.code_files(d):
                            if len(f) > 32 or (d / f).stat().st_size > 256 * 1024:
                                errs.append(f"apps: {d.name}/{f}: at most 32 characters and 256 KiB")
                            try:
                                compile((d / f).read_bytes(), f"{d.name}/{f}", "exec", dont_inherit=True)
                            except (SyntaxError, ValueError) as e:
                                errs.append(f"apps: {d.name}/{f}: {e}")
                    except app_profile.Bad as e:
                        errs.append(f"apps: {d.name}/{app_profile.FILE}: {e}")
                    apps.append(d.name)
    startup = data.get("startup_app")
    if startup is not None and startup not in set(apps) | examples:
        errs.append(f"startup_app: '{startup}' is neither one of your apps nor an example app")
    keep = data.get("startup_keep", False)
    if not isinstance(keep, bool):
        errs.append("startup_keep: true or false")
    elif keep and startup is None:
        errs.append("startup_keep: needs a startup_app")

    models = {}
    wanted = data.get("models")
    if isinstance(wanted, list):
        if not all(isinstance(m, str) for m in wanted):
            errs.append("models: list names, or write 'name: path' lines")
            wanted = {}
        wanted = dict.fromkeys(wanted, "default")
    for name, pack in _keys(errs, "models", wanted, MODELS).items():
        if name not in MODELS:
            continue
        default = pack in (None, "default", True)
        if pack is False:
            continue
        file = root / ".state" / MODELS[name][0] if default else _inside(errs, f"models.{name}", base, pack)
        if name == "speech" and default:  # same choice as the Makefile
            med = root / ".state/whisper-base-en-medical.nxstt"
            file = med if med.is_file() else file
        if not file.is_file():
            errs.append(f"models.{name}: no pack at {file}")
        elif not PACK_PATH.match(str(file)):
            errs.append(f"models.{name}: the path {file} may hold only letters, digits and . _ / + -")
        models[name] = str(file)
    if models and "chat" not in models:
        errs.append("models: 'chat' is needed as soon as any model is included")
    if ("olmoe-3bit" in models or "olmoe-4bit" in models) and "olmoe-2bit" not in models:
        errs.append("models: olmoe-3bit and olmoe-4bit need olmoe-2bit as well")
    if "olmoe-4bit" in models and "olmoe-3bit" not in models:
        errs.append("models: olmoe-4bit needs olmoe-3bit as well")
    for m in ("qwen3-4b", "bitnet-2b"):
        if m in models and board != "orangepi-5-plus":
            errs.append(f"models: {m} is for the orangepi-5-plus only")

    n = _keys(errs, "network", data.get("network"), NETWORK)
    static, wifi = "", None
    if n.get("address"):
        try:
            net = ipaddress.IPv4Interface(str(n["address"]))
            if "/" not in str(n["address"]):
                raise ValueError("write it with its prefix, e.g. 192.168.50.2/24")
            static = str(net)
            for key, word in (("gateway", "gw"), ("dns", "dns")):
                if n.get(key):
                    static += f" {word} {ipaddress.IPv4Address(str(n[key]))}"
        except ValueError as e:
            errs.append(f"network: {e}")
    elif n.get("gateway") or n.get("dns"):
        errs.append("network: gateway and dns need an address (leave all three out for DHCP)")
    if n.get("wifi"):
        w = _keys(errs, "network.wifi", n["wifi"], {"ssid", "password_file"})
        if board != "orangepi-5-plus":
            errs.append("network.wifi: only the orangepi-5-plus has Wi-Fi support")
        ssid = w.get("ssid")
        if not isinstance(ssid, str) or not 1 <= len(ssid.encode()) <= 32:
            errs.append("network.wifi.ssid: 1 to 32 bytes")
        pw = _inside(errs, "network.wifi.password_file", base, w["password_file"]) if w.get("password_file") else None
        if pw is not None and not pw.is_file():
            errs.append(f"network.wifi.password_file: no file {w['password_file']}")
        wifi = {"ssid": ssid, "password_file": str(pw) if pw else ""}
    if errs:
        raise Refused("\n".join(f"{path.name}: {e}" for e in errs))
    return {"slug": slug, "version": version, "board": board, "brand": brand,
            "logo": str(logo) if logo else None, "apps_dir": str(apps_dir) if apps else None,
            "apps": apps, "profiles": profiles, "startup": startup, "keep": keep, "models": models, "static": static, "wifi": wifi,
            "sha256": hashlib.sha256(raw).hexdigest()}


def branding(spec: dict, logo_bmp: str, root: Path = ROOT) -> str:
    """The project's branding.yaml with the vendor's identity in it."""
    d = yaml.safe_load((root / "branding.yaml").read_text(encoding="utf-8"))
    name, company, slug = spec["brand"]["name"], spec["brand"]["company"], spec["slug"]
    d.update(device_name=name, display_name=name, boot_wordmark=name, boot_company=company,
             boot_logo=["", f"  {name}", ""], boot_logo_bmp=logo_bmp, log_prefix=slug,
             shell_prompt=f"root@{slug} ~ %", ssh_banner=f"Welcome to {name}",
             http_server_id=f"{slug}/{spec['version']}", manufacturer=company,
             model=spec["brand"]["model"] or slug, device_id=slug,
             # One image serves many devices: it must not name one of them.
             serial_number="unset",
             firmware_version=f"{slug}-{spec['version']}+nexusai-{{cargo_version}}")
    return yaml.safe_dump(d, sort_keys=False, allow_unicode=True)


def plan(spec: dict, work: Path) -> tuple[list[str], dict[str, str], str]:
    """(make arguments, environment, name of the image make writes)."""
    small, full, small_img, full_img = BOARDS[spec["board"]]
    models = spec["models"]
    args = [full if models else small, "DEVICE_SEED=1", "LAB_NO_MFA=0"]
    if models:
        args.append("TTS_IMAGE=0")
        args += [f"{MODELS[m][1]}={p}" for m, p in models.items()]
        args += [f"MOE_PLANNER={int('planner' in models)}", f"STT_IMAGE={int('speech' in models)}"]
        args += [f"{MODELS[m][1]}=" for m in ("coder", "olmoe-3bit", "olmoe-4bit", "qwen3-4b", "bitnet-2b") if m not in models]
        if "olmoe-2bit" not in models:
            args.append("MOE_SLOTS=0")
    elif spec["board"] == "orangepi-5b":
        # The kernel-only 5B recipe has no app runner of its own.
        args.append("DEV_FEATURE=wasm-apps,example-apps")
    env = {"NEXUSAI_BRANDING_FILE": str(work / "branding.yaml"),
           "NEXUSAI_VENDOR_APPS_DIR": str(work / "apps") if spec["apps"] else "",
           "NEXUSAI_STARTUP_APP": spec["startup"] or "",
           "NEXUSAI_STARTUP_KEEP": "1" if spec["keep"] else "", "NET_STATIC": spec["static"],
           "NEXUSAI_WIFI_SSID": "", "NEXUSAI_WIFI_PASSWORD": "", "NEXUSAI_WIFI_PASSWORD_FILE": ""}
    if spec["wifi"]:
        env["NEXUSAI_WIFI_SSID"] = spec["wifi"]["ssid"]
        env["NEXUSAI_WIFI_PASSWORD_FILE"] = spec["wifi"]["password_file"]
    return args, env, full_img if models else small_img


def prepare(spec: dict, work: Path) -> None:
    work.mkdir(parents=True, exist_ok=True)
    # The build sees a copy of the checked apps: only the files it embeds,
    # and never through a link (`load` refused those).
    shutil.rmtree(work / "apps", ignore_errors=True)
    for name in spec["apps"]:
        (work / "apps" / name).mkdir(parents=True)
        code = app_profile.code_files(Path(spec["apps_dir"]) / name)
        for f in (Path(spec["apps_dir"]) / name).iterdir():
            if f.is_symlink():
                raise Refused(f"apps: {name}/{f.name} is a link")
            if f.is_file() and (f.name in ("main.py", "detect.args", app_profile.FILE, *code) or f.suffix == ".nxg"):
                shutil.copyfile(f, work / "apps" / name / f.name, follow_symlinks=False)
    bmp = "assets/boot_logo.bmp"
    if spec["logo"]:
        from PIL import Image
        with Image.open(spec["logo"]) as im:
            im = im.convert("RGBA").resize((128, 128), Image.LANCZOS)
        out = Image.new("RGB", (128, 128), "black")  # the splash background
        out.paste(im, mask=im.getchannel("A"))
        bmp = str(work / "logo.bmp")
        out.save(bmp)
    (work / "branding.yaml").write_text(branding(spec, bmp), encoding="utf-8")


def summary(spec: dict) -> str:
    return "\n".join([
        f"  name      {spec['brand']['name']} ({spec['brand']['company']}), version {spec['version']}",
        f"  board     {spec['board']}",
        f"  logo      {spec['logo'] or 'the project logo'}",
        f"  apps      {', '.join(spec['apps']) or 'none of your own'}; starts: {spec['startup'] or 'nothing'}"
        + (", again whenever it ends" if spec["keep"] else ""),
        *(f"  profile   {p}" for p in spec["profiles"].values()),
        f"  models    {', '.join(spec['models']) or 'none'}",
        f"  network   {spec['static'] or 'DHCP'}" + (f", Wi-Fi '{spec['wifi']['ssid']}'" if spec["wifi"] else "")])


def _git(*a: str) -> str:
    return subprocess.run(["git", *a], cwd=ROOT, capture_output=True, text=True, check=False).stdout.strip()


def build(path: Path) -> Path:
    spec = load(path)
    print(summary(spec), flush=True)
    work = ROOT / ".state/vendor" / spec["slug"]
    prepare(spec, work)
    args, env, img = plan(spec, work)
    subprocess.run(["make", "--no-print-directory", *args, f"PYTHON={sys.executable}"], cwd=ROOT,
                   env={**os.environ, **env}, check=True)
    out = ROOT / "dist/vendor"
    out.mkdir(parents=True, exist_ok=True)
    dst = out / f"{spec['slug']}-{spec['board']}-{spec['version']}.img"
    shutil.move(ROOT / ".state/rk3588-boot" / img, dst)
    h = hashlib.sha256()
    with dst.open("rb") as f:
        while chunk := f.read(1 << 22):
            h.update(chunk)
    dst.with_suffix(".img.sha256").write_text(f"{h.hexdigest()}  {dst.name}\n")
    record = {"image": dst.name, "sha256": h.hexdigest(), "vendor_file_sha256": spec["sha256"],
              "commit": _git("rev-parse", "HEAD"), "modified_source": bool(_git("status", "--porcelain", "-uno")),
              "models": {m: Path(p).name for m, p in spec["models"].items()}, "apps": spec["apps"], "app_profiles": spec["profiles"],
              "contains_wifi_password": bool(spec["wifi"] and spec["wifi"]["password_file"])}
    dst.with_suffix(".json").write_text(json.dumps(record, indent=2) + "\n")
    print(f"vendor image: {dst}\n  sha256 {h.hexdigest()}\n  write it with: sudo dd if={dst} of=/dev/<card> bs=4M")
    if record["contains_wifi_password"]:
        print("  WARNING: the image holds the Wi-Fi password in clear - do not publish it")
    return dst


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description="Build a branded NexusAI OS image from a vendor.yaml")
    ap.add_argument("command", choices=["new", "check", "plan", "build"])
    ap.add_argument("path", type=Path)
    a = ap.parse_args(argv)
    try:
        if a.command == "new":
            if a.path.exists():
                raise Refused(f"{a.path} already exists")
            shutil.copytree(EXAMPLE, a.path)
            print(f"created {a.path} - edit {a.path}/vendor.yaml, then: make vendor-check VENDOR={a.path}/vendor.yaml")
        elif a.command == "build":
            build(a.path)
        else:
            spec = load(a.path)
            print(f"{a.path}: ok\n{summary(spec)}")
            if a.command == "plan":
                args, env, _ = plan(spec, ROOT / ".state/vendor" / spec["slug"])
                print("  runs      make " + " ".join(args))
                print("\n".join(f"  {k}={v}" for k, v in env.items() if v))
    except Refused as e:
        print(e, file=sys.stderr)
        return 1
    except subprocess.CalledProcessError as e:
        print(f"vendor image: the build failed ({e.returncode}); nothing was written to dist/vendor", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
