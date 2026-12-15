#!/usr/bin/env python3
"""certsvc dev stack for the cert e2e harness (Compose project `certsvc-e2e`).

  stack.py up            PostgreSQL + OpenBao (dev mode) up and healthy, certsvc
                         image built (`docker compose up --build`), schema
                         migrated by the one-shot `migrate` service (the
                         owner login; certsvc itself serves as
                         certsvc_serve).  certsvc
                         itself is started by bootstrap.py, because its bundle
                         service needs the ceremony output (signer certificate,
                         root public keys) and the board-service TLS identity.
                         The board listener needs no tenant issuer to start; it
                         re-reads the issuer trust per handshake.
  stack.py service MODE  (re)create the certsvc container: `portal` (portal +
                         bundle scheduler) or `full` (also the board mTLS
                         listener).  Waits for /healthz (and the TLS port).
  stack.py stop-service  stop only the certsvc container (server-down step, or
                         to free the board port for hostile_server.py).
  stack.py status        containers, ports, health.
  stack.py down [--purge]
                         remove this project's containers, volumes and network
                         (and with --purge the work directory).  Never touches
                         other Compose projects.

Ports (127.0.0.1 only): PostgreSQL 55452, OpenBao 58212, portal 58092,
board mTLS 58453 — override with CERT_E2E_*_PORT.
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

from common import (CERTSVC_DIR, OUT, PORTS, PROJECT, REPO, E2EError, acquire_lock, compose,
                    compose_base, create_workdir, harden_modes, in_use_error, lock_holder, log, out,
                    portal_base, purge_workdir, release_lock, require_tools, stack_settings,
                    wait_http_ok, wait_tls_port)


def foreign_project() -> str | None:
    """The checkout a running `certsvc-e2e` project belongs to, when it is
    NOT this one (review I2): both would use the same project name and ports,
    so one run's `down` would remove the other's stack."""
    result = subprocess.run(
        ["docker", "ps", "-a", "--filter", f"label=com.docker.compose.project={PROJECT}",
         "--format", '{{.Label "com.docker.compose.project.working_dir"}}'],
        text=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    mine = str(CERTSVC_DIR.resolve())
    # splitlines, not split (final-fix review A2-2): a checkout path with a
    # space made this checkout's own stack look foreign.
    for line in result.stdout.splitlines():
        if line and Path(line).resolve() != Path(mine):
            return line
    return None


def guard() -> None:
    """Refuse to act under another live run or another checkout's stack."""
    holder = lock_holder()
    if holder:
        raise in_use_error(None, holder)
    other = foreign_project()
    if other:
        raise E2EError(f"a {PROJECT} Compose project from another checkout is running "
                       f"({other}); stop it there (`stack.py down`) before using this one")


def up() -> None:
    require_tools()
    guard()
    acquire_lock()
    create_workdir(OUT, REPO, Path.home())
    # The container runs as the host user (compose.e2e.yml), so the mount
    # stays 0700 (it was 0777 for uid 65532 — review I1).
    (OUT / "to-service").mkdir(mode=0o700, exist_ok=True)
    settings = stack_settings(create=True)
    if settings["ports"] != PORTS:
        raise E2EError(f"{out('stack.json')} has ports {settings['ports']}; "
                       "run `stack.py down --purge` before changing CERT_E2E_*_PORT")
    log(f"building certsvc image and starting postgres + openbao (project certsvc-e2e, ports {PORTS})")
    compose("build", "certsvc", "migrate")
    compose("up", "-d", "--wait", "postgres", "openbao")
    # 2026-11-27 (certsvc role split, gate "serving login"): the certsvc
    # container serves as certsvc_serve, which cannot create the schema, and
    # every certsvc run here uses --no-deps, so Compose never starts the
    # one-shot `migrate` service on its own.  Run it (and through its
    # dependency the idempotent `serve-role` one-shot) once, as the owner.
    compose("run", "--rm", "-T", "migrate")
    log("infrastructure up, schema migrated; next: bootstrap.py")


def service(mode: str) -> None:
    if mode not in ("portal", "full"):
        raise E2EError("service mode is portal or full")
    guard()
    # bootstrap.py sets some files 0644 explicitly; nothing needs that.
    harden_modes()
    compose("up", "-d", "--no-deps", "--force-recreate", "certsvc", mode=mode)
    try:
        wait_http_ok(portal_base() + "/healthz")
        if mode == "full":
            wait_tls_port(stack_settings()["ports"]["board"])
    except E2EError:
        compose("logs", "--tail", "60", "certsvc", check=False)
        raise
    log(f"certsvc up in {mode} mode")


def stop_service() -> None:
    guard()
    compose("stop", "certsvc", check=False)
    compose("rm", "-f", "certsvc", check=False)
    log("certsvc stopped (postgres/openbao keep running)")


def status() -> int:
    if not out("stack.json").exists():
        print("cert-e2e: no stack state (stack.py up not run)")
        return 1
    compose("ps", "-a", check=False)
    ports = stack_settings()["ports"]
    try:
        wait_http_ok(portal_base() + "/healthz", timeout=2)
        print(f"portal   http://127.0.0.1:{ports['http']}  healthy")
    except E2EError:
        print(f"portal   http://127.0.0.1:{ports['http']}  DOWN")
    try:
        wait_tls_port(ports["board"], timeout=2)
        print(f"board    https://127.0.0.1:{ports['board']} (guest: 10.0.2.2) TLS up")
    except (E2EError, OSError) as error:
        print(f"board    https://127.0.0.1:{ports['board']}  DOWN ({error})")
    return 0


def down(purge: bool) -> None:
    guard()
    if out("stack.json").exists():
        compose("down", "-v", "--remove-orphans", check=False)
    else:
        # No settings: still remove anything left under this project name.
        subprocess.run(compose_base() + ["down", "-v", "--remove-orphans"],
                       env={**os.environ, "CERT_E2E_SERVICE_DIR": str(OUT / "to-service"),
                            "CERT_E2E_UID": str(os.getuid()), "CERT_E2E_GID": str(os.getgid())},
                       check=False)
    if purge and (OUT.exists() or OUT.is_symlink()):
        # Refuses anything stack.py up did not create, and /, $HOME, the
        # checkout and their ancestors whatever the marker says (review C1).
        purge_workdir(OUT, REPO, Path.home())
        log(f"removed {OUT}")
    release_lock()
    log("certsvc-e2e containers, volumes and network removed")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("up")
    sp = sub.add_parser("service")
    sp.add_argument("mode", choices=["portal", "full"])
    sub.add_parser("stop-service")
    sub.add_parser("status")
    dp = sub.add_parser("down")
    dp.add_argument("--purge", action="store_true", help="also delete the work directory")
    args = parser.parse_args(argv)
    try:
        if args.cmd == "up":
            up()
        elif args.cmd == "service":
            service(args.mode)
        elif args.cmd == "stop-service":
            stop_service()
        elif args.cmd == "status":
            return status()
        elif args.cmd == "down":
            down(args.purge)
    except E2EError as error:
        print(f"cert-e2e: ERROR: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
