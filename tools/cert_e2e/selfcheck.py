#!/usr/bin/env python3
"""Prove the cert e2e harness WITHOUT a kernel (host Python plays the board).

  selfcheck.py [--keep]

From a clean state: stack.py down --purge -> up -> bootstrap.py, then
  * mTLS check-in from Python: 200 + NXCB bytes for
    after=0, 204 for after=<seq>, 400 for after=<seq+1>; the bundle is parsed
    and its root -> signer -> bundle Ed25519 + ML-DSA-65 chain re-verified on
    the host with OpenSSL; tenant/group/seq/recipients/identity checked;
  * every actions.py verb; the sequence advances on each server-side change;
  * hostile_server.py on the REAL board port (certsvc stopped): TLS 1.3 only,
    no client certificate -> refused, each of the three files served intact;
  * deactivate-board -> check-in 403; reactivate-board -> 200 then 204;
  * the audit CSV export carries one board_checkin row per outcome change
    (first_seen, bundle_served, refused, ...) and does NOT grow on repeated
    204 polls;
  * revoke-board -> the board is refused at the TLS handshake (rc 35/56
    with a TLS alert; a dead listener fails the check), not audited;
  * the two extra hostile files (ML-DSA-65 bundle signature, root ML-DSA-65
    signature over the signer) each break exactly one signature;
then stack.py down --purge (unless --keep).  Exit 0 only if every check held.
"""

from __future__ import annotations

import argparse
import csv
import http.client
import io
import socket
import ssl
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import nxcb
from common import HERE, E2EError, Portal, load_json, out, stack_settings

PY = sys.executable
RESULTS: list[tuple[bool, str]] = []
NOTES: list[str] = []


def check(ok: bool, what: str) -> None:
    RESULTS.append((ok, what))
    print(f"selfcheck: {'PASS' if ok else 'FAIL'} {what}", flush=True)
    if not ok:
        raise E2EError(f"check failed: {what}")


def run(script: str, *args: str, timeout: float = 900) -> str:
    result = subprocess.run([PY, str(HERE / script), *args], cwd=HERE, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
    tail = "\n".join(result.stdout.strip().splitlines()[-6:])
    print(f"  $ {script} {' '.join(args)} -> {result.returncode}\n    " + tail.replace("\n", "\n    "),
          flush=True)
    if result.returncode != 0:
        raise E2EError(f"{script} {' '.join(args)} failed")
    return result.stdout


def last_seq(output: str) -> int:
    for line in reversed(output.strip().splitlines()):
        parts = line.split()
        if parts and parts[0] == "seq":
            return int(parts[1])
        if line.strip().isdigit():
            return int(line.strip())
    raise E2EError("no `seq <n>` line in output")


def checkin(cert: Path, after: int, port: int | None = None) -> tuple[int, str, bytes]:
    """mTLS check-in -> (exit code as curl numbers it, HTTP status or '', body)."""
    rc, code, data, _ = checkin_detail(cert, after, port)
    return rc, code, data


def checkin_detail(cert: Path, after: int,
                   port: int | None = None) -> tuple[int, str, bytes, str]:
    """`checkin` plus the error text, so a TLS-level refusal can be told from
    a dead listener (cert_sync step 7, fix round 3 review m-H).

    Python's OpenSSL since 2026-12-25: the listener's certificate is ML-DSA-65,
    which macOS's own curl (LibreSSL) cannot verify.  The codes stay curl's:
    0 answered, 7 no connection, 28 timeout, 35 TLS connect error, 56 TLS
    error while reading (TLS 1.3 reports a refused client certificate there)."""
    port = port or stack_settings()["ports"]["board"]
    ctx = ssl.create_default_context(cafile=str(out("service", "board-service-ca.crt.pem")))
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(str(cert), str(out("device", "device.key.pem")))
    conn = http.client.HTTPSConnection("127.0.0.1", port, timeout=20, context=ctx)
    rc, code, data, err = 35, "", b"", ""
    try:
        conn.connect()
        rc = 56
        conn.request("GET", f"/v1/boards/self/bundle?after={after}")
        response = conn.getresponse()
        data = response.read()
        rc, code = 0, str(response.status)
    except ssl.SSLError as error:
        err = str(error)
    except TimeoutError as error:
        rc, err = 28, str(error)
    except (OSError, http.client.HTTPException) as error:
        rc, err = (7 if rc == 35 else 52), repr(error)
    finally:
        conn.close()
    if rc != 0:
        print(f"    check-in rc={rc}: {err[:200]}")
    return rc, code, data, err


def revoked_refused_in_handshake(cert: Path, timeout: float = 30) -> tuple[float, str]:
    """Seconds until the board listener refuses `cert` in the TLS handshake,
    and the error.  Until then only HTTP 403 is acceptable (the listener's
    2 s trust cache); any other answer fails.  A refusal counts only as
    rc 35 (TLS connect error) or 56 (receive failure) WITH a TLS alert in the
    error text — a dead or restarting listener (rc 7, 28, 52, a bare reset)
    raises instead (cert_sync step 7 uses this too)."""
    import re
    t0 = time.monotonic()
    while True:
        rc, code, _, err = checkin_detail(cert, 0)
        if rc != 0 and code in ("", "000"):
            if rc not in (35, 56) or not re.search(r"(?i)alert|revoked", err):
                raise E2EError(f"revoked certificate: not a TLS refusal (rc={rc}): "
                               f"{err.strip()[:300]}")
            return time.monotonic() - t0, err.strip()[:160]
        if not (rc == 0 and code == "403"):
            raise E2EError(f"revoked certificate: unexpected answer rc={rc} HTTP {code}")
        if time.monotonic() - t0 >= timeout:
            raise E2EError(f"listener still answers 403 after {timeout:.0f}s")
        time.sleep(0.5)


def root_keys() -> tuple[bytes, bytes]:
    return (out("ceremony", "root.ed25519.pub").read_bytes(),
            out("ceremony", "root.mldsa65.pub").read_bytes())


def tls12_refused(port: int) -> bool:
    ctx = ssl.create_default_context(cafile=str(out("service", "board-service-ca.crt.pem")))
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.maximum_version = ssl.TLSVersion.TLSv1_2
    ctx.load_cert_chain(str(out("device", "device.current.crt.pem")),
                        str(out("device", "device.key.pem")))
    try:
        with ctx.wrap_socket(socket.create_connection(("127.0.0.1", port), 5),
                             server_hostname="127.0.0.1"):
            return False
    except ssl.SSLError as error:
        # ML-DSA has no TLS 1.2 form, so other failures would hide a server
        # that accepts the version: only the version alert counts.
        if "PROTOCOL_VERSION" in (error.reason or ""):
            return True
        raise E2EError(f"TLS 1.2 probe failed for another reason: {error}") from error


def anonymous_refused(port: int) -> bool:
    ctx = ssl.create_default_context(cafile=str(out("service", "board-service-ca.crt.pem")))
    try:
        with ctx.wrap_socket(socket.create_connection(("127.0.0.1", port), 10),
                             server_hostname="127.0.0.1") as conn:
            # TLS 1.3: the refusal arrives after the client's own handshake is
            # done.  Send nothing, so no reset can swallow the alert.
            conn.recv(1)
            return False
    except ssl.SSLError as error:
        if "ALERT" in (error.reason or ""):
            return True
        raise E2EError(f"anonymous probe failed for another reason: {error}") from error


def hostile_round(name: str, port: int, expect: bytes) -> bytes:
    proc = subprocess.Popen([PY, str(HERE / "hostile_server.py"), "serve", "--file", name,
                             "--port", str(port), "--max-requests", "1"],
                            cwd=HERE, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    try:
        line = proc.stdout.readline()
        if "listening" not in line:
            raise E2EError(f"hostile server did not start: {line!r}")
        if name == "other-tenant":  # protocol probes once, on the first round
            check(tls12_refused(port), "hostile server refuses TLS 1.2 (TLS 1.3 only)")
            check(anonymous_refused(port), "hostile server refuses a client without a certificate")
        rc, code, body = checkin(out("device", "device.current.crt.pem"), 0, port)
        served = proc.stdout.readline().strip()
        print(f"    {served}")
        check(rc == 0 and code == "200" and body == expect,
              f"hostile server serves {name}.nxcb byte-exact over mTLS on the board port")
        check("tls=TLSv1.3" in served, f"hostile {name}: negotiated TLSv1.3")
        return body
    finally:
        proc.kill()
        proc.wait()


def checkin_outcomes(tenant: str) -> list[str]:
    """`outcome` of every board_checkin row in the tenant's audit CSV export
    (the export's chain head must say `verified`)."""
    status, _, data = Portal("admin").get(f"/portal/tenants/{tenant}/audit/export.csv")
    if status != 200:
        raise E2EError(f"audit export HTTP {status}")
    rows = list(csv.DictReader(io.StringIO(data.decode("utf-8"))))
    if not rows or rows[-1]["record_type"] != "chain_head" or rows[-1]["outcome"] != "verified":
        raise E2EError(f"audit export chain head: {rows[-1] if rows else 'none'}")
    return [r["outcome"] for r in rows
            if r["record_type"] == "entry" and r["action"] == "board_checkin"]


def selfcheck() -> None:
    # The work-directory guard first (pure, temp dirs only, no Docker).
    run("test_workdir_guard.py")
    run("stack.py", "down", "--purge")
    run("stack.py", "up")
    run("bootstrap.py")
    state = load_json("state.json")
    tenant, other = state["tenant"], state["other_tenant"]
    port = stack_settings()["ports"]["board"]
    device = out("device", "device.current.crt.pem")
    ed, ml = root_keys()

    # 1. check-in from the host, exactly as the board will
    rc, code, body = checkin(device, 0)
    check(rc == 0 and code == "200" and body[:8] in (b"NXCB0001", b"NXCB0002"), "check-in after=0 -> 200 NXCB")
    bundle = nxcb.parse(body)
    sigs = nxcb.verify(bundle, ed, ml)
    check(all(sigs.values()), f"hybrid root->signer->bundle signatures verify {sigs}")
    check(bundle.tenant == tenant and bundle.group == tenant, "bundle tenant/group = provisioned")
    check(len(bundle.recipients) == 4 and [k for k, _, _ in bundle.recipients].count("recovery") == 1,
          "bundle carries 3 workstations + 1 recovery")
    check([s for s, _ in bundle.identities] == [state["board_serial"]],
          "bundle carries the board identity under its enrolled serial")
    seq = bundle.seq
    rc, code, _ = checkin(device, seq)
    check(rc == 0 and code == "204", f"check-in after={seq} -> 204")
    rc, code, _ = checkin(device, seq + 1)
    check(rc == 0 and code == "400", f"check-in after={seq + 1} (ahead) -> 400")

    # 2. actions
    check(int(run("actions.py", "latest-seq").strip().splitlines()[-1]) == seq, "latest-seq")
    with tempfile.TemporaryDirectory() as tmp:
        last_seq(run("actions.py", "download-bundle", tmp + "/"))
        offline = Path(tmp) / f"{tenant}-{seq}.nxcb"
        check(offline.exists() and offline.read_bytes() == body,
              "download-bundle writes <tenant>-<seq>.nxcb equal to the check-in bytes")
    seq2 = last_seq(run("actions.py", "revoke-recipient", "ws1"))
    check(seq2 == seq + 1, f"revoke-recipient ws1 -> seq {seq} -> {seq2}")
    check(last_seq(run("actions.py", "wait-seq", str(seq2), "--timeout", "30")) == seq2, "wait-seq")
    rc, code, body2 = checkin(device, seq)
    b2 = nxcb.parse(body2) if code == "200" else None
    check(b2 is not None and b2.seq == seq2 and len(b2.recipients) == 3,
          "check-in after the revocation returns the new bundle without ws1")
    old_cert = out("device", "device.provisioned.crt.pem")
    seq3 = last_seq(run("actions.py", "renew-board-identity"))
    check(seq3 == seq2 + 1, f"renew-board-identity -> seq {seq3}")
    renewed = out("device", "device.current.crt.pem")
    check(renewed.read_bytes() != old_cert.read_bytes(), "renewed identity certificate differs")
    rc, code, body3 = checkin(renewed, seq2)
    check(rc == 0 and code == "200" and nxcb.parse(body3).seq == seq3,
          "check-in with the RENEWED identity -> 200 seq N+2")
    rc, code, _ = checkin(old_cert, seq3)
    NOTES.append(f"retired (pre-renewal) board certificate: rc={rc} HTTP {code or '-'}")
    check(rc == 0 and code == "403", "check-in with the retired pre-renewal certificate -> 403")

    # 3. hostile stand-in on the real board port
    run("hostile_server.py", "make-files")
    manifest = load_json("hostile/manifest.json")
    check(manifest["rollback"]["seq"] < manifest["rollback"]["latest_seq"], "rollback file is older")
    run("stack.py", "stop-service")
    served = hostile_round("other-tenant", port, out("hostile", "other-tenant.nxcb").read_bytes())
    check(nxcb.parse(served).tenant == other and all(nxcb.verify(nxcb.parse(served), ed, ml).values()),
          "other-tenant file: validly signed, tenant = the second tenant")
    served = hostile_round("rollback", port, out("hostile", "rollback.nxcb").read_bytes())
    check(nxcb.parse(served).seq < seq3 and all(nxcb.verify(nxcb.parse(served), ed, ml).values()),
          "rollback file: validly signed, older sequence")
    served = hostile_round("badsig", port, out("hostile", "badsig.nxcb").read_bytes())
    v = nxcb.verify(nxcb.parse(served), ed, ml)
    check(not v["signer_ed25519_over_bundle"] and v["signer_mldsa65_over_bundle"],
          "badsig file: exactly the Ed25519 bundle signature fails")
    # Review I4: each flipped file is the valid latest bundle except for ONE
    # signature (parse ok, main tenant, latest seq, three checks verify).
    for name, broken in (("mldsa-badsig", "signer_mldsa65_over_bundle"),
                         ("signer-badsig", "root_mldsa65_over_signer")):
        served = hostile_round(name, port, out("hostile", f"{name}.nxcb").read_bytes())
        parsed = nxcb.parse(served)
        v = nxcb.verify(parsed, ed, ml)
        check(parsed.tenant == tenant and parsed.seq == seq3
              and [k for k, good in v.items() if not good] == [broken],
              f"{name} file: valid main-tenant seq {seq3} bundle, exactly {broken} fails")
    rc, code, _ = checkin(renewed, 0)
    check(rc != 0, "server down (certsvc stopped, nothing on the port) -> check-in fails")
    run("stack.py", "service", "full")

    # 4. board deactivated / reactivated in the portal
    seq_off = last_seq(run("actions.py", "deactivate-board"))
    check(seq_off == seq3 + 1, f"deactivate-board -> seq {seq_off} (identity leaves the bundle)")
    for _ in range(2):
        rc, code, _ = checkin(renewed, seq3)
        check(rc == 0 and code == "403", "check-in of the deactivated board -> 403")
    seq_on = last_seq(run("actions.py", "reactivate-board"))
    check(seq_on == seq_off + 1, f"reactivate-board -> seq {seq_on} (identity back)")
    rc, code, body5 = checkin(renewed, seq_off)
    check(rc == 0 and code == "200" and nxcb.parse(body5).seq == seq_on,
          "check-in after reactivation -> 200 with the new bundle")
    rc, code, _ = checkin(renewed, seq_on)
    check(rc == 0 and code == "204", "check-in after reactivation -> 204 when current")

    # 5. check-in audit: one row per outcome change, none per poll
    outcomes = checkin_outcomes(tenant)
    expected = ["first_seen", "bundle_served", "bundle_served", "refused", "refused",
                "bundle_served"]
    NOTES.append(f"board_checkin audit outcomes: {outcomes}")
    check(outcomes == expected,
          "audit CSV: board_checkin rows = first_seen, served x2, refused (retired), "
          "refused (inactive), served")
    for _ in range(3):
        rc, code, _ = checkin(renewed, seq_on)
        check(rc == 0 and code == "204", "repeated up-to-date poll -> 204")
    check(checkin_outcomes(tenant) == expected,
          "audit CSV does not grow on repeated 204 polls")

    # 6. board revoked
    seq4 = last_seq(run("actions.py", "revoke-board"))
    check(seq4 == seq_on + 1, f"revoke-board -> seq {seq4}")
    # Review M5: a dead listener used to pass as "refused"; the same strict
    # rule as cert_sync step 7 now applies (403 only while the listener's
    # trust cache is warm, then curl rc 35/56 WITH a TLS alert).
    took, error = revoked_refused_in_handshake(renewed)
    NOTES.append(f"revoked board certificate: TLS refusal after {took:.1f}s: {error}")
    check(True, "revoked board is refused in the TLS handshake (rc 35/56 + alert)")
    check(checkin_outcomes(tenant) == expected,
          "handshake-level refusal of the revoked board writes no tenant audit row")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--keep", action="store_true", help="leave the stack and work dir up")
    args = parser.parse_args(argv)
    # Every stack.py child belongs to THIS run (common.run_owner, review I2).
    import os
    os.environ.setdefault("CERT_E2E_OWNER_PID", str(os.getpid()))
    started = time.time()
    ok = True
    try:
        selfcheck()
    except (E2EError, subprocess.TimeoutExpired) as error:
        print(f"selfcheck: ERROR: {error}", file=sys.stderr)
        ok = False
    finally:
        if not args.keep:
            try:
                run("stack.py", "down", "--purge")
            except E2EError:
                ok = False
    for note in NOTES:
        print(f"selfcheck: note: {note}")
    passed = sum(1 for good, _ in RESULTS if good)
    print(f"selfcheck: {'OK' if ok else 'FAILED'} — {passed}/{len(RESULTS)} checks, "
          f"{time.time() - started:.0f}s")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
