"""test-cert-bundle: verified offline trust bundles and reboot persistence.

The Make target generates a throwaway hybrid root/signer pair and five bundles,
builds the kernel against that root and tenant/group, and stages only the
bundles on this persistent virtio disk. Boot 1 accepts seq 1 then seq 2 and
refuses rollback, another group and a bad ML-DSA bundle signature. Boot 2 uses
the same disk and must restore seq 2 without another `cert load`.

Zero-trust client policy (2026-12-01, `zt_bundle_fixtures.py`): the kernel is
a medical-device build with a baked TLS identity, the FHIR listener (8443) is
forwarded to a host port and real Ed25519 mTLS clients A/B/C/D talk to it.
Boot 1 continues: seq 3 (v2) grants A -> GET 200, ungranted B -> 401;
`zt add` refused with the exact bundle line; with A holding an open keep-alive
session seq 4 revokes A by fingerprint -> the live session is closed by the
listener sweep (`session-revoked` row) and a new A handshake gets 401; seq 5
grants B, C and D but revokes C by serial (C's cert is a bundle CA) -> B 200,
C 401, D 200; `zt rev-add <B>` -> B 401; `zt unrestrict` without sign-in
refused; v1 seq 6 -> `version-downgrade`.  Boot 2 restores seq 5 and the
local restriction (A, B and C still 401; D still 200 — the positive restore
proof).  Final review I1: boot 2 then loads v2 seq 7 with NO clients and NO
revoked fp; the board has enforced a client policy before, so it is an empty
allowlist (D 401), never a hand-back to the legacy pins.

What a refusal looks like on the wire: a denied client certificate does NOT
abort the TLS handshake (tls.rs leaves `client_cert_verified` false and the
handshake completes); the FHIR route gate answers 401.  The scenario
therefore asserts 401 vs 200, not a handshake alert.
"""
import json
import os
import re
import socket
import ssl
import threading
import time

from harness import QemuConsole, free_tcp_port, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def _load(con, name, expected):
    out = con.run(f"cert load /var/certtest/{name}.nxcb", timeout=180)
    assert re.search(rf"(?m)^cert: {re.escape(expected)}\s*$", out), (
        f"{name}: expected {expected!r}: {out[-800:]}"
    )


def _boot1(con):
    con.assert_transcript(r"(?m)^cert: no bundle\s*$", "fresh disk did not start without a bundle")
    _load(con, "good1", "loaded bundle seq 1 (2 recipients)")
    _load(con, "good2", "loaded bundle seq 2 (2 recipients)")
    _load(con, "rollback", "refused (rollback)")
    _load(con, "othergroup", "refused (wrong-group)")
    _load(con, "badsig", "refused (bundle-sig)")

    out = con.run("cert status", timeout=60)
    assert re.search(r"(?m)^cert: bundle seq 2, tenant [0-9a-f]{8}, group [0-9a-f]{8}\s*$", out), out[-800:]
    for name, kind in (("workstation-1", "workstation"), ("recovery-1", "recovery")):
        assert re.search(
            rf"(?m)^cert: recipient {name} {kind} sha256:[0-9a-f]{{16}}\s*$", out
        ), f"cert status omitted {name}: {out[-800:]}"

    out = con.run("log show event 200", timeout=120)
    accepted = len(re.findall(r"target=cert_bundle outcome=success\b", out))
    refused = len(re.findall(r"target=cert_bundle outcome=denied\b", out))
    assert accepted >= 2 and refused >= 3, (
        f"cert_bundle audit rows missing (accepted={accepted}, refused={refused}): {out[-2000:]}"
    )
    con.assert_not_transcript(r"watchdog (reset|expired|bite)", "certificate test tripped the watchdog")


# ── zero-trust client policy (mTLS FHIR from the host) ─────────────────────


def _ctx(tls_dir, who):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    ctx.load_cert_chain(os.path.join(tls_dir, f"client-{who}.crt"),
                        os.path.join(tls_dir, f"client-{who}.key"))
    return ctx


def _read_response(tls):
    buf = b""
    while True:
        end = buf.find(b"\r\n\r\n")
        if end != -1:
            length = 0
            for line in buf[:end].decode("latin-1").split("\r\n")[1:]:
                if line.lower().startswith("content-length:"):
                    length = int(line.split(":", 1)[1])
            if len(buf) - end - 4 >= length:
                return buf
        chunk = tls.recv(4096)
        if not chunk:
            return buf
        buf += chunk


def _request(keep_alive):
    conn = "keep-alive" if keep_alive else "close"
    return (f"GET /fhir/DeviceDefinition HTTP/1.1\r\nHost: nexusai-device\r\n"
            f"Accept: application/fhir+json\r\nConnection: {conn}\r\n\r\n").encode()


def _fhir_status(port, tls_dir, who, timeout=30.0):
    """Status code of one mTLS GET as client `who` (one fresh handshake)."""
    raw = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    with _ctx(tls_dir, who).wrap_socket(raw) as tls:
        tls.sendall(_request(False))
        resp = _read_response(tls)
    m = re.match(rb"HTTP/1\.[01] (\d{3})", resp)
    assert m, f"client {who}: no HTTP status line: {resp[:120]!r}"
    return int(m.group(1))


def _wait_listener(port, tls_dir, who, deadline_s=240):
    """The guest's DHCP + listener init run after the prompt: retry."""
    end = time.monotonic() + deadline_s
    last = None
    while time.monotonic() < end:
        try:
            return _fhir_status(port, tls_dir, who, timeout=15)
        except (OSError, ssl.SSLError, AssertionError) as exc:
            last = exc
            time.sleep(3)
    raise AssertionError(f"FHIR listener never answered client {who}: {last!r}")


def _expect(port, tls_dir, who, code, step):
    got = _fhir_status(port, tls_dir, who)
    assert got == code, f"{step}: client {who} expected HTTP {code}, got {got}"
    print(f"cert-bundle: zt {step}: client {who} -> HTTP {got}")


class _LiveSession(threading.Thread):
    """Client A on ONE TLS session, a keep-alive GET every second (the
    listener idles a session out after ~500 quiet polls).  Records the
    status of every answer and when the server closed the session."""

    def __init__(self, port, tls_dir):
        super().__init__(daemon=True)
        raw = socket.create_connection(("127.0.0.1", port), timeout=20)
        self.tls = _ctx(tls_dir, "a").wrap_socket(raw)
        self.statuses = []
        self.closed = threading.Event()
        self.stop = threading.Event()
        self.reason = ""

    def run(self):
        try:
            while not self.stop.is_set():
                self.tls.sendall(_request(True))
                resp = _read_response(self.tls)
                m = re.match(rb"HTTP/1\.[01] (\d{3})", resp)
                if not m:
                    self.reason = f"eof after {len(resp)} bytes"
                    break
                self.statuses.append(int(m.group(1)))
                time.sleep(1.0)
        except (OSError, ssl.SSLError) as exc:
            self.reason = repr(exc)
        self.closed.set()


def _zt_boot1(con, port, tls_dir, fps):
    a, b, c, d = fps["a"], fps["b"], fps["c"], fps["d"]
    # Legacy (v1) bundles are loaded: no bundle client policy yet.
    status = _wait_listener(port, tls_dir, "a")
    print(f"cert-bundle: zt listener up (client a, no client policy, legacy pins empty) -> HTTP {status}")

    _load(con, "zt3", "loaded bundle seq 3 (2 recipients)")
    _expect(port, tls_dir, "a", 200, "seq 3 grant")
    _expect(port, tls_dir, "b", 401, "seq 3 ungranted")
    out = con.run(f"zt add {b}", timeout=60)
    assert re.search(
        r"(?m)^zt: refused \u2014 client policy is managed by the trust bundle \(seq 3\)\s*$", out
    ), f"zt add not refused under bundle policy: {out[-600:]}"
    out = con.run("zt status", timeout=60)
    assert re.search(r"(?m)^zt bundle clients=1 revoked_fp=0 seq 3 grace=valid\s*$", out), out[-800:]
    # Final review M2: the legacy counts are labelled, never read as the verdict.
    assert re.search(r"(?m)^zt legacy \(inactive\) pins count=\d+\s*$", out), out[-800:]
    assert not re.search(r"(?m)^zt pins count=", out), f"unlabelled legacy line: {out[-800:]}"

    live = _LiveSession(port, tls_dir)
    live.start()
    t0 = time.monotonic()
    while len(live.statuses) < 2 and not live.closed.is_set() and time.monotonic() - t0 < 60:
        time.sleep(0.2)
    assert live.statuses[:2] == [200, 200] and not live.closed.is_set(), (
        f"keep-alive session for A did not serve two requests: {live.statuses} {live.reason}")
    _load(con, "zt4", "loaded bundle seq 4 (2 recipients)")
    assert live.closed.wait(60), f"live A session survived revocation: {live.statuses}"
    live.stop.set()
    print(f"cert-bundle: zt seq 4 revoke_closes_live_session: A session closed "
          f"({live.reason}) after statuses {live.statuses}")
    _expect(port, tls_dir, "a", 401, "seq 4 fp-revoked")
    _expect(port, tls_dir, "b", 200, "seq 4 grant")
    out = con.run("log show event 400", timeout=120)
    assert re.search(r"action=session-revoked target=mtls-identity outcome=denied "
                     r"reason=session-terminated-revoked-cert", out), (
        f"no session-revoked row for the swept A session: {out[-1500:]}")

    _load(con, "zt5", "loaded bundle seq 5 (2 recipients)")
    _expect(port, tls_dir, "b", 200, "seq 5 grant")
    _expect(port, tls_dir, "c", 401, "seq 5 serial-revoked")
    _expect(port, tls_dir, "a", 401, "seq 5 fp-revoked")
    _expect(port, tls_dir, "d", 200, "seq 5 grant")
    out = con.run(f"zt rev-add {b}", timeout=60)
    assert re.search(r"(?m)^zt rev-add: ok \(local revoke\)\s*$", out), out[-600:]
    _expect(port, tls_dir, "b", 401, "seq 5 local rev-add")
    out = con.run(f"zt unrestrict {b}", timeout=60)
    assert re.search(
        r"(?m)^zt unrestrict: sign-in required: --by <user> <password> <code>\s*$", out
    ), f"unrestrict without sign-in not refused: {out[-600:]}"
    _expect(port, tls_dir, "b", 401, "after refused unrestrict")
    _expect(port, tls_dir, "d", 200, "seq 5 after local rev-add of B")

    _load(con, "zt6", "refused (version-downgrade)")
    out = con.run("zt status", timeout=60)
    assert re.search(r"(?m)^zt bundle clients=3 revoked_fp=1 seq 5 grace=valid\s*$", out), out[-800:]
    assert re.search(r"(?m)^zt restrict revoked=1 dropped=0\s*$", out), out[-800:]
    out = con.run("zt rev-list", timeout=60)
    assert re.search(rf"(?m)^bundle revoked {a[:16]}\s*$", out), out[-600:]
    assert re.search(rf"(?m)^local revoked {b[:16]}\s*$", out), out[-600:]
    out = con.run("zt list", timeout=60)
    for fp, cid in ((b, 2), (c, 3), (d, 4)):
        assert re.search(rf"(?m)^client {fp[:16]} id={cid} scope=0x50000\s*$", out), out[-600:]


def _zt_boot2(con, port, tls_dir):
    out = con.run("zt status", timeout=60)
    assert re.search(r"(?m)^zt bundle clients=3 revoked_fp=1 seq 5 grace=valid\s*$", out), out[-800:]
    assert re.search(r"(?m)^zt restrict revoked=1 dropped=0\s*$", out), out[-800:]
    _wait_listener(port, tls_dir, "d")
    for who in ("a", "b", "c"):
        _expect(port, tls_dir, who, 401, "boot 2 restored")
    _expect(port, tls_dir, "d", 200, "boot 2 restored grant")

    # Final review I1: an empty v2 policy after enforcement = empty allowlist.
    _load(con, "zt7", "loaded bundle seq 7 (2 recipients)")
    out = con.run("zt status", timeout=60)
    assert re.search(r"(?m)^zt bundle clients=0 revoked_fp=0 seq 7 grace=valid\s*$", out), out[-800:]
    _expect(port, tls_dir, "d", 401, "seq 7 empty policy (no legacy fallback)")
    out = con.run("zt add 00", timeout=60)
    assert re.search(
        r"(?m)^zt: refused \u2014 client policy is managed by the trust bundle \(seq 7\)\s*$", out
    ), f"zt add not refused under an empty bundle policy: {out[-600:]}"


def run(kernel, log, cpu_args):
    disk = os.environ.get("NEXUSAI_CERT_TEST_DISK") or os.path.join(
        REPO, ".state", "cert-test", "disk.img"
    )
    assert os.path.isfile(disk), f"staged certificate disk is missing: {disk}"
    test_dir = os.environ.get("NEXUSAI_CERT_TEST_DIR") or os.path.dirname(disk)
    tls_dir = os.path.join(test_dir, "tls")
    with open(os.path.join(test_dir, "zt_clients.json")) as f:
        fps = json.load(f)["fp"]
    port = free_tcp_port()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:8443",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        _boot1(con)
        print("cert-bundle: boot 1 PASS (seq 1 -> seq 2; rollback/wrong-group/bundle-sig refused; status + audit)")
        _zt_boot1(con, port, tls_dir, fps)
        con.assert_not_transcript(r"watchdog (reset|expired|bite)", "zt steps tripped the watchdog")
    print("cert-bundle: boot 1 zt PASS (grant, verb refusal, fp revoke closes live session, "
          "serial revoke, local rev-add, unrestrict needs sign-in, v1 downgrade refused)")
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        con.assert_transcript(
            r"(?m)^cert: bundle seq 5, 2 recipients, valid until ",
            "second boot did not restore bundle seq 5",
        )
        con.assert_not_transcript(r"cert: (no bundle|not provisioned|stored bundle refused)", "second boot lost the bundle")
        _zt_boot2(con, port, tls_dir)
    print("cert-bundle: boot 2 PASS (persisted bundle seq 5 + local restriction restored; A/B/C refused, "
          "D granted; empty v2 seq 7 refuses D, no legacy fallback)")
