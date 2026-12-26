"""Shared plumbing for the cert e2e harness (tools/cert_e2e/).

Python 3 standard library + the `openssl` CLI + `docker compose` only.

Everything this harness creates lives in ONE per-run work directory
(default `.state/cert-e2e/`, git-ignored via `.state/`; override with
`CERT_E2E_DIR` — an EMPTY value counts as unset).  Every secret in it
(database password, OpenBao root token, portal passwords, TOTP secrets,
private keys) is generated per run, is a disposable development value, and is
removed with `stack.py down --purge`.

Work-directory safety (2026-11-26 harness review C1/I1/I2):
  * `stack.py up` creates the directory 0700 and writes a marker file
    (`.cert-e2e-workdir`, naming the resolved directory) into it; purge
    refuses a directory without that marker, and also refuses `/`, the home
    directory, the repository root and every ancestor of the last two, even
    when a marker is present.  Before this, `CERT_E2E_DIR=` (empty) resolved
    to the current directory and `make test-cert-sync`'s purge removed the
    whole checkout.
  * umask 077 for this process and its children: every key, seed, token and
    password file is 0600 and every directory 0700; `harden_modes()` undoes
    wider modes set explicitly elsewhere.  The certsvc container runs as the
    HOST user (compose.e2e.yml `user:`), so it needs nothing wider.
  * a lock file next to the work directory names the owning run; a second
    run neither starts nor tears down while the owner is alive.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import http.client
import json
import os
import secrets
import shutil
import ssl
import struct
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
CERTSVC_DIR = REPO / "server" / "certsvc"


def resolve_out(env: dict, repo: Path) -> Path:
    """The work directory: `CERT_E2E_DIR`, or `.state/cert-e2e` when it is
    unset OR EMPTY (an empty value used to resolve to the current directory,
    which purge then removed — review C1)."""
    value = env.get("CERT_E2E_DIR") or ""
    return Path(value if value.strip() else repo / ".state" / "cert-e2e").resolve()


OUT = resolve_out(os.environ, REPO)
# I1: nothing this harness (or openssl / mkbundle / docker run as this user)
# writes is readable by other host users.
os.umask(0o077)

PROJECT = "certsvc-e2e"

# Host ports (all published on 127.0.0.1 only).  Chosen to avoid the
# certsvc-dev project (55432/58200/58080/58443) and certsvc-test
# (25442/28202/28082, and the base default 58443 for its board port).
PORTS = {
    "postgres": int(os.environ.get("CERT_E2E_POSTGRES_PORT", "55452")),
    "openbao": int(os.environ.get("CERT_E2E_OPENBAO_PORT", "58212")),
    "http": int(os.environ.get("CERT_E2E_HTTP_PORT", "58092")),
    "board": int(os.environ.get("CERT_E2E_BOARD_PORT", "58453")),
}

# QEMU user-mode networking (slirp): the guest reaches the HOST's loopback
# through the gateway alias 10.0.2.2, so a listener bound to 127.0.0.1 is
# reachable from the guest without being exposed on any public interface.
GUEST_HOST_ALIAS = "10.0.2.2"

BOARD_SERIAL = "NXE2E-BOARD-0001"
TENANT_SLUG = "e2e-hospital"
OTHER_TENANT_SLUG = "e2e-other-hospital"

# Local recipient names -> (certificate kind, key type).
RECIPIENTS = {
    "ws1": ("workstation", "rsa3072"),
    "ws2": ("workstation", "rsa3072"),
    "ws3": ("workstation", "p256"),
    "recovery": ("recovery", "p256"),
}


class E2EError(RuntimeError):
    pass


def log(message: str) -> None:
    print(f"cert-e2e: {message}", flush=True)


# ── work directory state ───────────────────────────────────────────────────


def out(*parts: str) -> Path:
    return OUT.joinpath(*parts)


def write_private(path: Path, data: bytes | str) -> None:
    """Write a secret 0600 into a 0700 directory.  Unlink-then-create with
    O_EXCL|O_NOFOLLOW, so a symlink planted at `path` (e.g. by the service
    container in its bind mount) is replaced, never written through
    (review I1).  The certsvc container runs as the host user, so 0600 is
    enough for it to read what is mounted."""
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if isinstance(data, str):
        data = data.encode()
    if os.path.lexists(path):
        os.unlink(path)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "wb") as handle:
        handle.write(data)


def harden_modes(root: Path | None = None) -> None:
    """Every directory under the work directory 0700, every file 0600; a
    symlink anywhere in it is refused (the harness creates none).  Run before
    the service starts, because bootstrap.py widens some files to 0644."""
    root = root or OUT
    if not root.is_dir():
        return
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        here = Path(dirpath)
        os.chmod(here, 0o700)
        for name in dirnames + filenames:
            entry = here / name
            if entry.is_symlink():
                raise E2EError(f"unexpected symlink in the work directory: {entry}")
            if name in filenames:
                os.chmod(entry, 0o600)


def check_service_dir() -> None:
    """to-service/ is the one directory the container can write (only during
    `signer-public-keys`): refuse anything in it that is not a plain file, so
    a later host-side copy into it cannot follow a planted link."""
    mount = OUT / "to-service"
    if mount.is_symlink():
        raise E2EError(f"{mount} is a symlink")
    for entry in (mount.iterdir() if mount.is_dir() else ()):
        if entry.is_symlink() or not entry.is_file():
            raise E2EError(f"unexpected non-file in the service mount: {entry}")


# ── work directory: marker, purge guard, run lock (review C1, I2) ──────────

MARKER = ".cert-e2e-workdir"
MARKER_TOOL = "tools/cert_e2e/stack.py"


def workdir_refusal(path: Path, repo: Path, home: Path) -> str | None:
    """Why `path` can never be a work directory (None = it may be): the
    filesystem root, the home directory, the repository root, or an ancestor
    of either.  Pure path arithmetic — no filesystem change."""
    p = path.resolve()
    r, h = repo.resolve(), home.resolve()
    if p == Path(p.anchor):
        return "is the filesystem root"
    if p == h or p in h.parents:
        return "is the home directory or an ancestor of it"
    if p == r or p in r.parents:
        return "is the repository root or an ancestor of it"
    return None


def purge_refusal(path: Path, repo: Path, home: Path) -> str | None:
    """Why `stack.py down --purge` must NOT remove `path` (None = it may)."""
    if path.is_symlink():
        return "is a symlink"
    if not path.exists():
        return "does not exist"
    if not path.is_dir():
        return "is not a directory"
    reason = workdir_refusal(path, repo, home)
    if reason:
        return reason
    p = path.resolve()
    marker = p / MARKER
    if marker.is_symlink() or not marker.is_file():
        return f"has no {MARKER} marker (stack.py up did not create it)"
    try:
        info = json.loads(marker.read_text())
    except (OSError, ValueError):
        return f"{MARKER} is unreadable"
    if info.get("tool") != MARKER_TOOL or info.get("dir") != str(p):
        return f"{MARKER} does not name this directory"
    return None


def create_workdir(path: Path, repo: Path, home: Path) -> None:
    """Create (or re-open) the work directory 0700 with its marker.  An
    existing directory is adopted only when it already carries a valid
    marker or is empty — never a populated directory the harness did not
    create (otherwise `CERT_E2E_DIR=src` would make src purgeable)."""
    reason = workdir_refusal(path, repo, home)
    if reason:
        raise E2EError(f"work directory {path} {reason}")
    if path.is_symlink():
        raise E2EError(f"work directory {path} is a symlink")
    if path.exists():
        if not path.is_dir():
            raise E2EError(f"work directory {path} is not a directory")
        if purge_refusal(path, repo, home) is not None and any(path.iterdir()):
            p = path.resolve()
            if (p / "stack.json").exists() or (p / "state.json").exists():
                # Final-fix review A1-1 (2026-11-26): a work directory left by
                # the harness before the marker existed.  Never auto-deleted
                # (the harness only deletes what it marked); say exactly what
                # to remove.
                raise E2EError(f"work directory {p} was left by an older cert e2e harness "
                               f"(it has stack.json/state.json but no {MARKER}); stop that "
                               f"run's stack if one is up (`docker compose -p {PROJECT} down "
                               f"-v`), then remove the directory by hand: rm -rf '{p}'")
            raise E2EError(f"work directory {p} exists, is not empty and was not created "
                           f"by stack.py (no valid {MARKER}); remove it yourself "
                           f"(rm -rf '{p}') or pick another CERT_E2E_DIR")
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(path, 0o700)
    p = path.resolve()
    write_private(p / MARKER, json.dumps({"tool": MARKER_TOOL, "dir": str(p),
                                          "repo": str(repo.resolve()),
                                          "created": int(time.time())}) + "\n")


def purge_workdir(path: Path, repo: Path, home: Path) -> None:
    reason = purge_refusal(path, repo, home)
    if reason:
        raise E2EError(f"refusing to purge {path}: it {reason}")
    shutil.rmtree(path.resolve())


def lock_path(path: Path | None = None) -> Path:
    path = (path or OUT).resolve()
    return path.parent / f".{path.name}.lock"


def run_owner() -> int:
    """The run a stack.py call belongs to: CERT_E2E_OWNER_PID (the Makefile
    recipe shell, inherited by every child), else the calling shell."""
    value = os.environ.get("CERT_E2E_OWNER_PID", "").strip()
    return int(value) if value.isdigit() else os.getppid()


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def lock_holder(path: Path | None = None) -> dict | None:
    """The live run that holds the work directory, if it is not this one."""
    lock = lock_path(path)
    try:
        info = json.loads(lock.read_text())
    except (OSError, ValueError):
        return None
    pid = int(info.get("owner_pid", 0))
    if pid == run_owner() or pid <= 0 or not _alive(pid):
        return None
    return info


def in_use_error(path: Path | None, holder: dict) -> E2EError:
    lock = lock_path(path)
    return E2EError(f"{(path or OUT)} is in use by another cert e2e run (owner pid "
                    f"{holder['owner_pid']}, checkout {holder.get('repo')}); wait for it or "
                    f"stop it — not starting or tearing down under it.  If no such run exists "
                    f"(the pid was reused by an unrelated process), remove the stale lock by "
                    f"hand: rm '{lock}'")


def acquire_lock(path: Path | None = None) -> None:
    """Take the run lock ATOMICALLY (final-fix review A2-1, 2026-11-26): the
    lock file is created with O_CREAT|O_EXCL, so of two simultaneous `up`s
    exactly one wins.  It used to check, then write (unlink + create), and
    both won.  Our own lock (same owner pid) is kept; a dead owner's lock is
    taken over by renaming it aside first — only one taker's rename can
    succeed, and a taker that finds it moved a LIVE lock puts it back and
    refuses."""
    lock = lock_path(path)
    lock.parent.mkdir(parents=True, exist_ok=True)
    payload = (json.dumps({"owner_pid": run_owner(), "repo": str(REPO),
                           "dir": str((path or OUT).resolve()),
                           "created": int(time.time())}) + "\n").encode()
    for _ in range(3):
        try:
            fd = os.open(lock, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        except FileExistsError:
            try:
                info = json.loads(lock.read_text())
            except FileNotFoundError:
                continue  # released meanwhile: try the create again
            except (OSError, ValueError):
                info = {}
            pid = int(info.get("owner_pid", 0) or 0)
            if pid == run_owner():
                return  # this run already holds it
            if pid > 0 and _alive(pid):
                raise in_use_error(path, info)
            # Stale: move it aside (atomic), then re-check what we moved.
            aside = lock.with_name(f"{lock.name}.stale.{os.getpid()}")
            try:
                os.rename(lock, aside)
            except FileNotFoundError:
                continue  # another taker moved it first
            try:
                moved = json.loads(aside.read_text())
            except (OSError, ValueError):
                moved = {}
            moved_pid = int(moved.get("owner_pid", 0) or 0)
            if moved_pid > 0 and moved_pid != run_owner() and _alive(moved_pid):
                # We raced a fresh lock: give it back (link fails if yet
                # another one appeared — then refuse either way).
                try:
                    os.link(aside, lock)
                except FileExistsError:
                    pass
                os.unlink(aside)
                raise in_use_error(path, moved)
            os.unlink(aside)
            continue
        with os.fdopen(fd, "wb") as handle:
            handle.write(payload)
        return
    raise E2EError(f"could not take the run lock {lock} (it keeps changing); if no other "
                   f"cert e2e run is active, remove it by hand: rm '{lock}'")


def release_lock(path: Path | None = None) -> None:
    if lock_holder(path) is None:
        try:
            os.unlink(lock_path(path))
        except FileNotFoundError:
            pass


def load_json(name: str, default=None):
    path = out(name)
    if not path.exists():
        if default is not None:
            return default
        raise E2EError(f"{path} missing (run stack.py up and bootstrap.py first)")
    return json.loads(path.read_text())


def save_json(name: str, value) -> None:
    path = out(name)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")
    tmp.replace(path)


def stack_settings(create: bool = False) -> dict:
    path = out("stack.json")
    if path.exists():
        return json.loads(path.read_text())
    if not create:
        raise E2EError(f"{path} missing (run stack.py up first)")
    settings = {
        "postgres_password": "e2e-dev-only-" + secrets.token_hex(12),
        "openbao_token": "e2e-dev-root-" + secrets.token_hex(12),
        "ports": PORTS,
    }
    save_json("stack.json", settings)
    return settings


# ── docker compose ─────────────────────────────────────────────────────────


def compose_base() -> list[str]:
    return [
        "docker", "compose",
        "--env-file", str(CERTSVC_DIR / ".env.example"),
        "-f", str(CERTSVC_DIR / "docker-compose.yml"),
        "-f", str(HERE / "compose.e2e.yml"),
        "-p", PROJECT,
    ]


def service_env(mode: str) -> dict[str, str]:
    """Environment for compose interpolation.  `mode`: infra|portal|full."""
    s = stack_settings()
    ports = s["ports"]
    env = dict(os.environ)
    env.update({
        # Only to-service/ is mounted into the container (never the root seeds).
        "CERT_E2E_SERVICE_DIR": str(OUT / "to-service"),
        # Read-only unless a one-shot run must write (certsvc_cli), and the
        # container runs as the host user so 0600/0700 is enough (review I1).
        "CERT_E2E_SERVICE_MOUNT_MODE": "ro",
        "CERT_E2E_UID": str(os.getuid()),
        "CERT_E2E_GID": str(os.getgid()),
        "CERTSVC_POSTGRES_PASSWORD": s["postgres_password"],
        "CERTSVC_DATABASE_URL": f"postgres://certsvc:{s['postgres_password']}@postgres:5432/certsvc",
        "CERTSVC_OPENBAO_ADDR": "http://openbao:8200",
        "CERTSVC_OPENBAO_TOKEN": s["openbao_token"],
        "CERTSVC_ENV": "dev",
        "CERTSVC_BUNDLE_SIGNER": "openbao",
        "CERTSVC_POSTGRES_PORT": str(ports["postgres"]),
        "CERTSVC_OPENBAO_PORT": str(ports["openbao"]),
        "CERTSVC_HTTP_PORT": str(ports["http"]),
        "CERTSVC_BOARD_HTTPS_PORT": str(ports["board"]),
        # dev: build bundles within seconds of a change
        "CERTSVC_SCHEDULER_INTERVAL_SECONDS": "2",
        "CERTSVC_BUNDLE_SIGNER_CERT": "",
        "CERTSVC_BUNDLE_ROOT_ED25519_PUBLIC": "",
        "CERTSVC_BUNDLE_ROOT_MLDSA65_PUBLIC": "",
        "CERTSVC_BUNDLE_FILE_ED25519_SEED": "",
        "CERTSVC_BUNDLE_FILE_MLDSA65_SEED": "",
        "CERTSVC_BOARD_TLS_CERTIFICATE": "",
        "CERTSVC_BOARD_TLS_PRIVATE_KEY": "",
    })
    if mode in ("portal", "full"):
        env.update({
            "CERTSVC_BUNDLE_SIGNER_CERT": "/e2e/signer.bin",
            "CERTSVC_BUNDLE_ROOT_ED25519_PUBLIC": "/e2e/root.ed25519.pub",
            "CERTSVC_BUNDLE_ROOT_MLDSA65_PUBLIC": "/e2e/root.mldsa65.pub",
        })
    if mode == "full":
        env.update({
            "CERTSVC_BOARD_TLS_CERTIFICATE": "/e2e/board-service.crt.pem",
            "CERTSVC_BOARD_TLS_PRIVATE_KEY": "/e2e/board-service.key.pem",
        })
    return env


def compose(*args: str, mode: str = "infra", check: bool = True, capture: bool = False,
            extra_env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
    env = service_env(mode)
    if extra_env:
        env.update(extra_env)
    cmd = compose_base() + list(args)
    result = subprocess.run(cmd, env=env, cwd=REPO, text=True,
                            stdout=subprocess.PIPE if capture else None,
                            stderr=subprocess.STDOUT if capture else None)
    if check and result.returncode != 0:
        if capture and result.stdout:
            sys.stderr.write(result.stdout)
        raise E2EError(f"docker compose {' '.join(args[:3])} failed ({result.returncode})")
    return result


def certsvc_cli(*args: str, extra_env: dict[str, str] | None = None) -> str:
    """One-shot `certsvc <args>` in a throwaway container of this project."""
    run_args = ["run", "--rm", "--no-deps", "-T"]
    for key in (extra_env or {}):
        run_args += ["-e", key]  # value passed through the environment, not argv
    env = dict(extra_env or {})
    if args and args[0] == "signer-public-keys":
        # The only run that writes into the mount (the signer .pub files).
        env["CERT_E2E_SERVICE_MOUNT_MODE"] = "rw"
    result = compose(*run_args, "certsvc", *args, mode="infra", capture=True,
                     check=False, extra_env=env)
    check_service_dir()
    if result.returncode != 0:
        sys.stderr.write(result.stdout or "")
        raise E2EError(f"certsvc {args[0]} failed ({result.returncode})")
    return result.stdout or ""


def wait_http_ok(url: str, timeout: float = 90.0) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            status, _, _ = http_request("GET", url)
            if status == 200:
                return
        except OSError:
            pass
        time.sleep(1)
    raise E2EError(f"{url} not ready after {timeout:.0f}s")


def wait_tls_port(port: int, timeout: float = 60.0) -> None:
    """Wait until something completes a TCP connect + TLS ServerHello on port."""
    import socket

    deadline = time.time() + timeout
    # Verify against the per-run board-service CA: a probe must not accept
    # some other listener that happens to hold the port.
    ctx = ssl.create_default_context(cafile=str(out("service", "board-service-ca.crt.pem")))
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    while time.time() < deadline:
        try:
            raw = socket.create_connection(("127.0.0.1", port), 3)
            with ctx.wrap_socket(raw, server_hostname="127.0.0.1") as s:
                s.version()
                return
        except ssl.SSLCertVerificationError:
            raise
        except ssl.SSLError:
            return  # TLS reached; the server wants a client certificate — up
        except OSError:
            time.sleep(1)
    raise E2EError(f"board listener on 127.0.0.1:{port} not up after {timeout:.0f}s")


# ── plain HTTP (portal, no redirects followed) ─────────────────────────────


def http_request(method: str, url: str, body: bytes | None = None,
                 headers: dict[str, str] | None = None):
    parts = urllib.parse.urlsplit(url)
    conn = http.client.HTTPConnection(parts.hostname, parts.port, timeout=30)
    path = parts.path + (f"?{parts.query}" if parts.query else "")
    try:
        conn.request(method, path, body=body, headers=headers or {})
        response = conn.getresponse()
        data = response.read()
        return response.status, response.getheaders(), data
    finally:
        conn.close()


def portal_base() -> str:
    return f"http://127.0.0.1:{stack_settings()['ports']['http']}"


# ── TOTP (RFC 6238, SHA-1, 6 digits, 30 s) ─────────────────────────────────


def totp(secret_b32: str, step: int) -> str:
    key = base64.b32decode(secret_b32)
    digest = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    offset = digest[-1] & 15
    code = (struct.unpack(">I", digest[offset:offset + 4])[0] & 0x7FFFFFFF) % 1_000_000
    return f"{code:06d}"


def new_user(email: str, role: str, tenant: str | None) -> dict:
    return {
        "email": email,
        "role": role,
        "tenant": tenant,
        "password": "e2e-dev-only-" + secrets.token_urlsafe(18),
        "totp_secret": base64.b32encode(secrets.token_bytes(20)).decode(),
        "last_step": 0,
        "cookies": {},
    }


class Portal:
    """A signed-in portal session for one user record in users.json.

    Never reuses a TOTP step for the same user: the last step used is kept
    in users.json and a sign-in waits for the next 30 s step when needed.
    Session cookies are kept too, so consecutive actions reuse a session
    (idle timeout 30 min) instead of spending a new step.
    """

    def __init__(self, key: str):
        self.key = key
        users = load_json("users.json")
        if key not in users:
            raise E2EError(f"unknown portal user {key}")
        self.user = users[key]
        self.base = portal_base()
        if not self._session_valid():
            self._login()

    def _store(self) -> None:
        users = load_json("users.json")
        users[self.key] = self.user
        save_json("users.json", users)

    def _cookie_header(self) -> str:
        return "; ".join(f"{k}={v}" for k, v in self.user["cookies"].items())

    def _session_valid(self) -> bool:
        if not self.user.get("cookies"):
            return False
        status, headers, _ = http_request("GET", self.base + "/portal",
                                          headers={"Cookie": self._cookie_header()})
        location = dict(headers).get("location", dict(headers).get("Location", ""))
        return status in (302, 303, 307) and not location.startswith("/portal/login")

    def _login(self) -> None:
        now_step = int(time.time()) // 30
        if now_step <= self.user["last_step"]:
            wait = (self.user["last_step"] + 1) * 30 - time.time() + 1
            log(f"waiting {wait:.0f}s for a fresh TOTP step for {self.user['email']}")
            time.sleep(max(wait, 0))
            now_step = int(time.time()) // 30
        code = totp(self.user["totp_secret"], now_step)
        body = urllib.parse.urlencode({
            "email": self.user["email"],
            "password": self.user["password"],
            "totp": code,
        }).encode()
        status, headers, data = http_request(
            "POST", self.base + "/portal/login", body,
            {"content-type": "application/x-www-form-urlencoded"})
        self.user["last_step"] = now_step
        if status not in (302, 303):
            self._store()
            raise E2EError(f"sign-in of {self.user['email']} failed: HTTP {status}")
        cookies = {}
        for name, value in headers:
            if name.lower() == "set-cookie":
                pair = value.split(";", 1)[0]
                k, _, v = pair.partition("=")
                cookies[k.strip()] = v.strip()
        if "certsvc_session" not in cookies or "certsvc_csrf" not in cookies:
            raise E2EError(f"sign-in of {self.user['email']} returned no session cookies")
        self.user["cookies"] = cookies
        self._store()

    @property
    def csrf(self) -> str:
        return self.user["cookies"]["certsvc_csrf"]

    def request(self, method: str, path: str, body: bytes | None = None,
                content_type: str | None = None):
        headers = {"Cookie": self._cookie_header()}
        if content_type:
            headers["content-type"] = content_type
        return http_request(method, self.base + path, body, headers)

    def get(self, path: str):
        return self.request("GET", path)

    def post_form(self, path: str, fields: dict):
        fields = {"csrf_token": self.csrf, **fields}
        return self.request("POST", path, urllib.parse.urlencode(fields).encode(),
                            "application/x-www-form-urlencoded")

    def post_json(self, path: str, value: dict, expect=(200,)):
        value = {"csrf_token": self.csrf, **value}
        status, _, data = self.request("POST", path, json.dumps(value).encode(),
                                       "application/json")
        if status not in expect:
            raise E2EError(f"POST {path} -> HTTP {status}: {data[:300]!r}")
        return json.loads(data) if data else None

    def get_json(self, path: str):
        status, _, data = self.get(path)
        if status != 200:
            raise E2EError(f"GET {path} -> HTTP {status}: {data[:300]!r}")
        return json.loads(data)


# ── OpenSSL helpers ────────────────────────────────────────────────────────


def openssl(*args: str, input_bytes: bytes | None = None) -> bytes:
    result = subprocess.run(["openssl", *args], input=input_bytes,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if result.returncode != 0:
        raise E2EError(f"openssl {args[0]} failed: {result.stderr.decode(errors='replace')[:400]}")
    return result.stdout


def genkey(path: Path, key_type: str) -> None:
    """New private key, 0600 (review I1: was 0644).  openssl prints it to
    stdout and `write_private` creates the file, so `-out` never follows a
    symlink planted at `path`."""
    if key_type == "p256":
        pem = openssl("genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256")
    elif key_type == "rsa3072":
        pem = openssl("genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:3072")
    elif key_type == "mldsa65":
        pem = openssl("genpkey", "-algorithm", "ML-DSA-65")
    else:
        raise E2EError(f"unknown key type {key_type}")
    write_private(path, pem)


def make_csr(key: Path, csr: Path, cn: str) -> str:
    openssl("req", "-new", "-key", str(key), "-sha256", "-subj", f"/CN={cn}", "-out", str(csr))
    return csr.read_text()


def der_to_pem(der: bytes) -> str:
    return ssl.DER_cert_to_PEM_cert(der)


def cert_spki_der(cert_pem_or_der: bytes) -> bytes:
    """SubjectPublicKeyInfo DER of a certificate."""
    if not cert_pem_or_der.lstrip().startswith(b"-----"):
        cert_pem_or_der = der_to_pem(cert_pem_or_der).encode()
    pub_pem = openssl("x509", "-noout", "-pubkey", input_bytes=cert_pem_or_der)
    return openssl("pkey", "-pubin", "-outform", "DER", input_bytes=pub_pem)


def key_spki_der(key_path: Path) -> bytes:
    return openssl("pkey", "-in", str(key_path), "-pubout", "-outform", "DER")


def cert_text(der: bytes, *fields: str) -> str:
    return openssl("x509", "-inform", "DER", "-noout", *fields, input_bytes=der).decode()


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# ── mkbundle (root/signer ceremony) ────────────────────────────────────────


def host_target() -> str:
    out_text = subprocess.run(["rustc", "-vV"], cwd=REPO, text=True,
                              stdout=subprocess.PIPE, check=True).stdout
    for line in out_text.splitlines():
        if line.startswith("host: "):
            return line.split(": ", 1)[1].strip()
    raise E2EError("rustc -vV printed no host line")


def mkbundle_path() -> Path:
    """Build (no-op when fresh) and return the dev-only mkbundle example.

    Uses CARGO_TARGET_DIR when set, else this checkout's own target dir, else
    the MAIN checkout's (for a git worktree: next to the common .git dir), so
    a fresh worktree reuses the warm cache.  Only the shared one waits for
    other cargo processes: another session's builds have nothing to do with
    a directory of our own.
    """
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    shared = False
    if not target_dir and (REPO / "target").is_dir():
        target_dir = str(REPO / "target")
    if not target_dir:
        shared = True
        common_dir = subprocess.run(["git", "rev-parse", "--path-format=absolute",
                                     "--git-common-dir"], cwd=REPO, text=True,
                                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL).stdout.strip()
        main_target = Path(common_dir).parent / "target" if common_dir else REPO / "target"
        target_dir = str(main_target if main_target.is_dir() else REPO / "target")
    host = host_target()
    binary = Path(target_dir) / host / "debug" / "examples" / "mkbundle"
    for attempt in range(120):
        busy = shared and subprocess.run(["pgrep", "-x", "cargo"], stdout=subprocess.DEVNULL).returncode == 0
        if not busy:
            break
        if attempt == 0:
            log("another cargo process is running; waiting before building mkbundle")
        time.sleep(10)
    else:
        raise E2EError("cargo stayed busy for 20 minutes; not building mkbundle")
    env = dict(os.environ, CARGO_TARGET_DIR=target_dir)
    subprocess.run(["cargo", "build", "--locked", "--quiet", "-p", "nxcert-bundle",
                    "--features", "alloc", "--target", host, "--example", "mkbundle"],
                   cwd=REPO, env=env, check=True)
    if not binary.exists():
        raise E2EError(f"{binary} missing after build")
    return binary


def require_tools() -> None:
    for tool in ("docker", "openssl"):
        if shutil.which(tool) is None:
            raise E2EError(f"{tool} not found on PATH")
    # The host probes talk to an ML-DSA-65 server certificate.
    if ssl.OPENSSL_VERSION_INFO < (3, 5):
        raise E2EError(f"this Python uses {ssl.OPENSSL_VERSION}; OpenSSL 3.5+ is needed for ML-DSA")
