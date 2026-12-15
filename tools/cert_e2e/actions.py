#!/usr/bin/env python3
"""Server-side verbs the QEMU cert-sync scenario drives (after bootstrap.py).

  actions.py revoke-recipient <ws1|ws2|ws3>   revoke one workstation certificate
                                               (admin request + approver approval);
                                               waits for the bundle without it
  actions.py renew-board-identity             renew the board identity certificate
                                               (same key, new serial); waits for the
                                               bundle carrying it, writes
                                               device/device.renewed-<n>.crt.pem
  actions.py revoke-board                     revoke the board identity certificate
                                               (key scope: also its retired
                                               predecessor; the key is banned)
  actions.py deactivate-board                 deactivate the board (admin only, no
                                               approval); waits for the bundle without
                                               its identity; check-in then gets 403
  actions.py reactivate-board                 reactivate it; waits for the bundle
                                               carrying its identity again
  actions.py download-bundle <out>            the portal's offline download; <out> a
                                               file, or a directory -> <tenant>-<seq>.nxcb
  actions.py board-cert-checked-in             READ-ONLY database query: did the
                                               CURRENT board certificate (the renewed
                                               one after renew-board-identity)
                                               authenticate a check-in?  Prints
                                               `checked-in <serial> yes|no`
  actions.py latest-seq                        print the latest bundle sequence
  actions.py wait-seq <n> [--timeout S]        wait until latest seq >= n

Each mutating verb prints `seq <n>` (the bundle that reflects the change) as
its last line.  Every change goes through the real portal API; nothing is
written to the database directly (`board-cert-checked-in` only reads it).
"""

from __future__ import annotations

import argparse
import sys
import time
import uuid
from pathlib import Path

import flows
import nxcb
from common import E2EError, compose, log, out


def revoke(admin, approver, tenant: str, certificate_id: str, reason: str, scope: str) -> dict:
    # certsvc refuses a revocation without a scope while the key is live on
    # another certificate (third review N1): name it every time.
    return flows.submit_and_approve(
        admin, approver, tenant, f"certificates/{certificate_id}/revoke",
        {"reason": reason, "scope": scope})


def latest(admin, tenant: str) -> nxcb.Bundle:
    raw = flows.latest_bundle(admin, tenant)
    if raw is None:
        raise E2EError("no bundle exists yet")
    flows.save_bundle(raw, tenant)
    return nxcb.parse(raw)


def cmd_revoke_recipient(name: str, force: bool) -> int:
    state = flows.load_state()
    cert = state["certs"].get(name)
    if cert is None:
        raise E2EError(f"unknown recipient {name}; known: {', '.join(state['certs'])}")
    if cert["kind"] == "recovery" and not force:
        raise E2EError("revoking the only recovery certificate stops every bundle build "
                       "(MissingRecovery); pass --force if that is the point")
    if cert["status"] != "issued":
        raise E2EError(f"{name} is already {cert['status']}")
    admin, approver, tenant = flows.tenant_admin(state)
    before = latest(admin, tenant).seq
    revoke(admin, approver, tenant, cert["certificate_id"], "cert-e2e: workstation retired",
           "certificate")
    cert["status"] = "revoked"
    flows.store_state(state)
    serial = bytes.fromhex(cert["serial"].rjust(len(cert["serial"]) + len(cert["serial"]) % 2, "0"))
    bundle = flows.wait_bundle(
        admin, tenant,
        lambda b: b.seq > before and cert["wire_name"] not in {n for _, n, _ in b.recipients}
        and serial in b.revoked,
        f"a bundle without {name}")
    log(f"{name} revoked; bundle seq {bundle.seq} drops it and lists its serial as revoked")
    print(f"seq {bundle.seq}")
    return 0


def cmd_renew_board_identity() -> int:
    state = flows.load_state()
    board = state["board_cert"]
    if board["status"] != "issued":
        raise E2EError(f"board identity is {board['status']}; nothing to renew")
    admin, approver, tenant = flows.tenant_admin(state)
    before = latest(admin, tenant)
    old_der = flows.identity_from_bundle(before, state["board_serial"])
    done = flows.submit_and_approve(admin, approver, tenant,
                                    f"certificates/{board['certificate_id']}/renew", {})
    history = state.setdefault("board_cert_history", [])
    history.append({**board, "status": "retired"})
    state["board_cert"] = {"certificate_id": done["certificate_id"], "serial": done["serial"],
                           "status": "issued"}
    flows.store_state(state)
    bundle = flows.wait_bundle(
        admin, tenant,
        lambda b: b.seq > before.seq
        and flows.identity_from_bundle(b, state["board_serial"]) not in (None, old_der),
        "a bundle carrying the renewed board identity")
    path = flows.adopt_identity(admin, tenant, bundle, state, f"renewed-{len(history)}")
    log(f"board identity renewed: serial {done['serial']} (was {board['serial']}); "
        f"{path.name}; bundle seq {bundle.seq}")
    print(f"seq {bundle.seq}")
    return 0


def cmd_revoke_board() -> int:
    state = flows.load_state()
    board = state["board_cert"]
    if board["status"] != "issued":
        raise E2EError(f"board identity is already {board['status']}")
    admin, approver, tenant = flows.tenant_admin(state)
    before = latest(admin, tenant).seq
    # Decommissioned: key scope revokes the board certificate AND its retired
    # predecessor from the renewal step (same key) and bans the key, so the
    # board ends refused for good.
    revoke(admin, approver, tenant, board["certificate_id"], "cert-e2e: board decommissioned",
           "key")
    board["status"] = "revoked"
    flows.store_state(state)
    bundle = flows.wait_bundle(
        admin, tenant,
        lambda b: b.seq > before and flows.identity_from_bundle(b, state["board_serial"]) is None,
        "a bundle without the board identity")
    log(f"board identity {board['serial']} revoked; bundle seq {bundle.seq}")
    print(f"seq {bundle.seq}")
    return 0


def cmd_set_board_active(active: bool) -> int:
    state = flows.load_state()
    admin, _, tenant = flows.tenant_admin(state)
    if state.get("board_active", True) == active:
        raise E2EError(f"board is already {'active' if active else 'inactive'}")
    before = latest(admin, tenant).seq
    verb = "reactivate" if active else "deactivate"
    result = admin.post_json(f"/portal/api/tenants/{tenant}/boards/{state['board_id']}/{verb}", {})
    if result.get("is_active") is not active:
        raise E2EError(f"{verb}: unexpected response {result}")
    state["board_active"] = active
    flows.store_state(state)
    issued = state["board_cert"]["status"] == "issued"

    def reflected(b: nxcb.Bundle) -> bool:
        carried = flows.identity_from_bundle(b, state["board_serial"]) is not None
        return b.seq > before and carried == (active and issued)

    bundle = flows.wait_bundle(admin, tenant, reflected,
                               f"a bundle reflecting the {verb}d board")
    log(f"board {state['board_id']} {verb}d; bundle seq {bundle.seq}")
    print(f"seq {bundle.seq}")
    return 0


def cmd_download_bundle(target: str) -> int:
    state = flows.load_state()
    admin, _, tenant = flows.tenant_admin(state)
    raw = flows.latest_bundle(admin, tenant)
    if raw is None:
        raise E2EError("no bundle exists yet")
    bundle = nxcb.parse(raw)
    path = Path(target)
    if target.endswith("/") or path.is_dir():
        path = flows.save_bundle(raw, tenant, path)
    else:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(raw)
        flows.save_bundle(raw, tenant)
    log(f"downloaded {path} ({nxcb.summary(bundle)})")
    print(f"seq {bundle.seq}")
    return 0


def cmd_board_cert_checked_in() -> int:
    """Task 4 review I-2: the renewal hand-off keeps the RETIRED predecessor
    usable until the successor first authenticates, so a 204 alone cannot
    tell which certificate the board presented.  certsvc stamps
    `certificates.first_checkin_at` only when THAT certificate authenticates
    a board check-in (migration 0008), so the column is the discriminator."""
    state = flows.load_state()
    board = state["board_cert"]
    cert_id = str(uuid.UUID(board["certificate_id"]))  # validated: no SQL text from state
    result = compose("exec", "-T", "postgres", "psql", "-U", "certsvc", "-d", "certsvc", "-tAc",
                     f"SELECT first_checkin_at IS NOT NULL FROM certificates WHERE id = '{cert_id}'",
                     capture=True, check=False)
    answer = (result.stdout or "").strip().splitlines()
    if result.returncode != 0 or not answer or answer[-1] not in ("t", "f"):
        raise E2EError(f"first_checkin_at query failed: {(result.stdout or '')[-400:]}")
    print(f"checked-in {board['serial']} {'yes' if answer[-1] == 't' else 'no'}")
    return 0


def cmd_latest_seq() -> int:
    state = flows.load_state()
    admin, _, tenant = flows.tenant_admin(state)
    print(latest(admin, tenant).seq)
    return 0


def cmd_wait_seq(n: int, timeout: float) -> int:
    state = flows.load_state()
    admin, _, tenant = flows.tenant_admin(state)
    deadline = time.time() + timeout
    while True:
        seq = latest(admin, tenant).seq
        if seq >= n:
            print(seq)
            return 0
        if time.time() >= deadline:
            print(f"cert-e2e: latest seq {seq} < {n} after {timeout:.0f}s", file=sys.stderr)
            return 1
        time.sleep(2)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("revoke-recipient")
    p.add_argument("name")
    p.add_argument("--force", action="store_true")
    sub.add_parser("renew-board-identity")
    sub.add_parser("revoke-board")
    sub.add_parser("deactivate-board")
    sub.add_parser("reactivate-board")
    p = sub.add_parser("download-bundle")
    p.add_argument("out")
    sub.add_parser("board-cert-checked-in")
    sub.add_parser("latest-seq")
    p = sub.add_parser("wait-seq")
    p.add_argument("n", type=int)
    p.add_argument("--timeout", type=float, default=120.0)
    args = parser.parse_args(argv)
    if not out("state.json").exists():
        print("cert-e2e: ERROR: not bootstrapped (run bootstrap.py)", file=sys.stderr)
        return 1
    try:
        if args.cmd == "revoke-recipient":
            return cmd_revoke_recipient(args.name, args.force)
        if args.cmd == "renew-board-identity":
            return cmd_renew_board_identity()
        if args.cmd == "revoke-board":
            return cmd_revoke_board()
        if args.cmd == "deactivate-board":
            return cmd_set_board_active(False)
        if args.cmd == "reactivate-board":
            return cmd_set_board_active(True)
        if args.cmd == "download-bundle":
            return cmd_download_bundle(args.out)
        if args.cmd == "board-cert-checked-in":
            return cmd_board_cert_checked_in()
        if args.cmd == "latest-seq":
            return cmd_latest_seq()
        if args.cmd == "wait-seq":
            return cmd_wait_seq(args.n, args.timeout)
    except E2EError as error:
        print(f"cert-e2e: ERROR: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
