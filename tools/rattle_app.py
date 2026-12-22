#!/usr/bin/env python3
"""Build a Rattle program as a sandboxed NexusAI OS app (EXPERIMENTAL).

  rattle_app.py fetch                      download + check the pinned tools
  rattle_app.py build <app dir> --out F    <app dir>/src/main.rt -> Wasm app

Rattle is Anthropic's research-preview language; its own compiler targets only
x86-64 Linux. The app goes through the community backend `rattle-wasm` and the
adapter in tools/rattle/, which turns that backend's imports into the WASI
calls `app run` implements. No proof is checked, and none would cover the
module. Design: docs/superpowers/specs/2026-12-21-rattle-apps-design.md.

The third-party programs are unofficial binaries, so they only ever run in a
container without network, capabilities or a writable root.
"""
from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.request

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ADAPTER = os.path.join(REPO, "tools", "rattle")
CACHE = os.environ.get("NEXUSAI_RATTLE_CACHE") or os.path.join(REPO, ".cache", "rattle")
IMAGE = "ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09"

RATTLE = "rattle-x86_64-linux"
BACKEND = "rattle-wasm-v0.1.0-x86_64-linux"
BINARYEN = "binaryen-version_132"
# (file, url, sha256, members to unpack)
DOWNLOADS = [
    (f"{RATTLE}.tar.zst",
     f"https://github.com/mikamika06/rattleup/releases/download/rattle-3237c1496/{RATTLE}.tar.zst",
     "71fce15c5c67b74e81a5236d9e5d1a3018adb6ad7244cd82bafa6cd810b3d78f",
     [f"{RATTLE}/bin/rattle", f"{RATTLE}/lib/*", f"{RATTLE}/LICENSE", f"{RATTLE}/NOTICE",
      f"{RATTLE}/toolchain/root/bazel-out/k8-fastbuild/bin/library/*/*.rt[ic]"]),
    (f"{BACKEND}.tar.gz",
     f"https://github.com/mikamika06/rattle-wasm/releases/download/v0.1.0/{BACKEND}.tar.gz",
     "f850ab252b619847315a3323addbf1b80893e7372665dde3297132023f85b10e",
     [f"{BACKEND}/bin/rattle-wasm", f"{BACKEND}/lib/*", f"{BACKEND}/LICENSE", f"{BACKEND}/NOTICE"]),
    (f"{BINARYEN}-x86_64-linux.tar.gz",
     f"https://github.com/WebAssembly/binaryen/releases/download/version_132/{BINARYEN}-x86_64-linux.tar.gz",
     "195ddc94f9bc89f45abdabb0b9eea86023d727ba90eac8b35b80f2544fc30572",
     [f"{BINARYEN}/bin/wasm-merge", f"{BINARYEN}/bin/wasm-metadce", f"{BINARYEN}/bin/wasm-opt",
      f"{BINARYEN}/lib/*"]),
]

LIBRARY = ["core", "os", "access", "global", "alloc", "heap", "std"]
WASI = "wasi_snapshot_preview1"
NAME_RE = re.compile(r"[a-z0-9_-]{1,24}")
# What the kernel's wasmi build accepts; anything newer fails at load time.
FEATURES = ("--enable-bulk-memory --enable-sign-ext --enable-nontrapping-float-to-int "
            "--enable-mutable-globals --enable-multivalue --enable-reference-types")


class BuildError(Exception):
    pass


# --- WebAssembly import section -------------------------------------------

def _leb(data: bytes, at: int) -> tuple[int, int]:
    value = shift = 0
    while True:
        byte = data[at]
        at += 1
        value |= (byte & 0x7F) << shift
        if not byte & 0x80:
            return value, at
        shift += 7


def imports(module: bytes) -> list[tuple[str, str]]:
    """(module, name) of every import of a Wasm 1.0 binary."""
    if module[:8] != b"\0asm\x01\0\0\0":
        raise BuildError("not a WebAssembly module")
    found = []
    try:
        at = 8
        while at < len(module):
            section, at = module[at], at + 1
            size, at = _leb(module, at)
            if section != 2:
                at += size
                continue
            count, at = _leb(module, at)
            for _ in range(count):
                pair = []
                for _ in range(2):
                    n, at = _leb(module, at)
                    pair.append(module[at:at + n].decode("utf-8"))
                    at += n
                kind, at = module[at], at + 1
                if kind == 0:
                    _, at = _leb(module, at)
                elif kind in (1, 2):
                    at += kind == 1  # element type
                    flags, at = _leb(module, at)
                    for _ in range(1 + (flags & 1)):
                        _, at = _leb(module, at)
                elif kind == 3:
                    at += 2
                else:
                    raise BuildError(f"unknown import kind {kind}")
                found.append((pair[0], pair[1]))
            break
    except (IndexError, UnicodeDecodeError) as err:
        raise BuildError("damaged WebAssembly module") from err
    return found


def adapter_exports(name: str) -> set[str]:
    with open(os.path.join(ADAPTER, f"{name}.wat"), encoding="utf-8") as fh:
        return set(re.findall(r'\(export "([^"]+)"', fh.read()))


def kernel_imports() -> set[str]:
    """The IMPLEMENTED list of src/kernel/wasm_app.rs."""
    with open(os.path.join(REPO, "src", "kernel", "wasm_app.rs"), encoding="utf-8") as fh:
        body = re.search(r"const IMPLEMENTED[^=]*=\s*&?\[(.*?)\];", fh.read(), re.S)
    if not body:
        raise BuildError("IMPLEMENTED list not found in wasm_app.rs")
    return set(re.findall(r'"([a-z_]+)"', body.group(1)))


def check_app_imports(found: list[tuple[str, str]]) -> None:
    have = {"sys": adapter_exports("sys"), "rattle": adapter_exports("rattle")}
    missing = sorted(f"{m}.{n}" for m, n in found if n not in have.get(m, set()))
    if missing:
        raise BuildError("the program needs what the sandbox adapter does not provide: "
                         + ", ".join(missing) + " (see docs/development/rattle-apps.md, Limits)")


def check_final_imports(found: list[tuple[str, str]]) -> None:
    allowed = kernel_imports()
    bad = sorted(f"{m}.{n}" for m, n in found if m != WASI or n not in allowed)
    if bad:
        raise BuildError("finished module imports what the kernel does not implement: " + ", ".join(bad))


# --- pinned tools ----------------------------------------------------------

def _sha256(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        while chunk := fh.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def _stamp() -> str:
    return hashlib.sha256(repr(DOWNLOADS).encode()).hexdigest()


def tools_ready() -> bool:
    try:
        with open(os.path.join(CACHE, "tools", "STAMP"), encoding="ascii") as fh:
            return fh.read() == _stamp()
    except OSError:
        return False


def fetch() -> None:
    if tools_ready():
        return
    dl = os.path.join(CACHE, "dl")
    os.makedirs(dl, exist_ok=True)
    for name, url, want, _ in DOWNLOADS:
        path = os.path.join(dl, name)
        if os.path.exists(path) and _sha256(path) == want:
            continue
        print(f"rattle: downloading {name}", flush=True)
        part = path + ".part"
        with urllib.request.urlopen(url, timeout=60) as src, open(part, "wb") as dst:
            shutil.copyfileobj(src, dst, 1 << 20)
        got = _sha256(part)
        if got != want:
            os.remove(part)
            raise BuildError(f"{name}: sha256 {got}, expected {want}")
        os.replace(part, path)
    fresh = tempfile.mkdtemp(prefix="tools-", dir=CACHE)
    try:
        for name, _, _, members in DOWNLOADS:
            _unpack(os.path.join(dl, name), fresh, members)
        with open(os.path.join(fresh, "STAMP"), "w", encoding="ascii") as fh:
            fh.write(_stamp())
        os.chmod(fresh, 0o755)
        final = os.path.join(CACHE, "tools")
        shutil.rmtree(final, ignore_errors=True)
        os.rename(fresh, final)
    finally:
        shutil.rmtree(fresh, ignore_errors=True)


def _unpack(archive: str, into: str, members: list[str]) -> None:
    # GNU tar needs --wildcards for patterns; bsdtar (macOS) always globs.
    gnu = b"GNU tar" in subprocess.run(["tar", "--version"], capture_output=True).stdout
    argv = ["tar", "-x", "-C", into, *(["--wildcards"] if gnu else [])]
    if not archive.endswith(".zst"):
        subprocess.run([*argv, "-z", "-f", archive, *members], check=True)
        return
    if not shutil.which("zstd"):
        raise BuildError("zstd is needed to unpack the compiler (brew install zstd / apt install zstd)")
    with subprocess.Popen(["zstd", "-dc", archive], stdout=subprocess.PIPE) as z:
        subprocess.run([*argv, "-f", "-", *members], stdin=z.stdout, check=True)
        z.stdout.close()
        z.wait()


# --- build -----------------------------------------------------------------

def container_argv(source: str, work: str, script: str) -> list[str]:
    def mount(path: str, at: str, ro: bool = True) -> list[str]:
        return ["--mount", f"type=bind,src={path},dst={at}" + (",readonly" if ro else "")]
    return ["docker", "run", "--rm", "--platform", "linux/amd64", "--network", "none",
            "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--read-only",
            "--tmpfs", "/tmp", "--pids-limit", "256", "--user", f"{os.getuid()}:{os.getgid()}",
            *mount(os.path.join(CACHE, "tools"), "/tools"), *mount(ADAPTER, "/adapter"),
            *mount(source, "/app"), *mount(work, "/work", ro=False),
            IMAGE, "timeout", "600", "bash", "-euc", script]


def _contained(source: str, work: str, script: str) -> str:
    try:
        r = subprocess.run(container_argv(source, work, script), capture_output=True, text=True)
    except FileNotFoundError as err:
        raise BuildError("docker is needed: the Rattle compiler is an x86-64 Linux program") from err
    if r.returncode:
        raise BuildError((r.stderr + r.stdout).strip()[-4000:] or f"container ended with {r.returncode}")
    return r.stdout + r.stderr


def compile_script(crate: str) -> str:
    options = " ".join(f"--interface $L/{c}.rti --codegen-interface $L/{c}.rtc" for c in LIBRARY)
    library = " ".join(f"/tools/{BACKEND}/lib/{c}.rtm" for c in LIBRARY)
    return (f"L=/tools/{RATTLE}/lib\n"
            f"/tools/{RATTLE}/bin/rattle mir --library-crates core,os,access,heap,global,alloc,std "
            f"--crate-name {crate} --output /work/app.rtm {options} /app/src/main.rt\n"
            f"/tools/{BACKEND}/bin/rattle-wasm --crate-name {crate} --output /work/app.wasm "
            f"{library} /work/app.rtm\n")


def link_script(start: str) -> str:
    b = f"/tools/{BINARYEN}/bin"
    return (f"{b}/wasm-merge /adapter/{start}.wat start /work/app.wasm app /adapter/sys.wat sys "
            f"/adapter/rattle.wat rattle -o /work/merged.wasm --rename-export-conflicts {FEATURES}\n"
            "echo '[{\"name\":\"s\",\"export\":\"_start\",\"root\":true},"
            "{\"name\":\"m\",\"export\":\"memory\",\"root\":true}]' > /work/roots.json\n"
            f"{b}/wasm-metadce /work/merged.wasm -f /work/roots.json -o /work/small.wasm {FEATURES} >/dev/null\n"
            f"{b}/wasm-opt -Oz --strip-debug {FEATURES} /work/small.wasm -o /work/out.wasm\n")


def build(app: str, out: str) -> None:
    app = os.path.realpath(app)
    name = os.path.basename(app)
    if not NAME_RE.fullmatch(name):
        raise BuildError(f"app name {name!r}: 1 to 24 characters from [a-z0-9_-]")
    if not os.path.isfile(os.path.join(app, "src", "main.rt")):
        raise BuildError(f"{app}/src/main.rt not found")
    if "," in app:
        raise BuildError("the app's path may not contain a comma")
    fetch()
    crate = re.sub(r"[^a-z0-9_]", "_", name)
    crate = crate if crate[0].isalpha() else "app_" + crate
    with tempfile.TemporaryDirectory(prefix="work-", dir=CACHE) as work:
        report = _contained(app, work, compile_script(crate))
        with open(os.path.join(work, "app.wasm"), "rb") as fh:
            module = fh.read()
        check_app_imports(imports(module))
        traps = re.search(r"statements compiled to traps: (\d+)", report)
        if traps is None or traps.group(1) != "0":
            print(f"rattle: WARNING: the backend could not compile everything; reaching it ends the app "
                  f"with status 133\n{report.strip()}", file=sys.stderr)
        # The backend exports `rattle_inputs` only when the program reads
        # std::env; the export name is in the binary as plain bytes.
        start = "start_args" if b"\x0drattle_inputs\x03" in module else "start"
        _contained(app, work, link_script(start))
        with open(os.path.join(work, "out.wasm"), "rb") as fh:
            final = fh.read()
        check_final_imports(imports(final))
        os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
        with open(out, "wb") as fh:
            fh.write(final)
    print(f"rattle-build: {out} ({len(final)} bytes, sha256 {hashlib.sha256(final).hexdigest()[:16]}) "
          "- experimental, no proof checked")


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="verb", required=True)
    sub.add_parser("fetch")
    b = sub.add_parser("build")
    b.add_argument("app")
    b.add_argument("--out", required=True)
    args = ap.parse_args(argv)
    try:
        fetch() if args.verb == "fetch" else build(args.app, args.out)
    except (BuildError, OSError, subprocess.CalledProcessError) as err:
        print(f"rattle: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
