#!/usr/bin/env python3
"""QEMU gate for access tokens on the FHIR patient-data routes.

Driven by run_e2e.sh with E2E_SMART=1 (`make test-smart`).  The host plays
the hospital's SMART server (`smart_lab.py`) and three mutual-TLS clients:
two apps the settings file names and one it does not.  Design:
docs/superpowers/specs/2026-12-23-smart-app-launch-design.md.

Not covered: a real authorization server (`make test-smart-keycloak`), the
upload over SFTP (the console copies the files into the upload folder; both
go through the same write rule), a board.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import ssl
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import clients  # noqa: E402
import smart_lab  # noqa: E402
from medstream_e2e import PW, Guest  # noqa: E402

HOST = "127.0.0.1"
SUB = "dr-subject-7731"
SIGN_IN = f"--by lab {PW} 000000"


class Client:
    """One app: its certificate and, if it wants, one open connection."""

    def __init__(self, port: int, cert: pathlib.Path | None):
        self.port = port
        self.ctx = clients.make_ctx(cert, cert.with_suffix(".key") if cert else None)

    def open(self) -> ssl.SSLSocket:
        return clients.connect(HOST, self.port, self.ctx)

    def ask(self, path: str, token: str | None = None, form: str | None = None,
            tls: ssl.SSLSocket | None = None) -> tuple[int, dict, bytes]:
        own = tls is None
        tls = tls or self.open()
        try:
            head = [f"{'GET' if form is None else 'POST'} {path} HTTP/1.1", "Host: nexusai-device:8443"]
            if token is not None:
                head.append(f"Authorization: Bearer {token}")
            if form is not None:
                head += ["Content-Type: application/x-www-form-urlencoded", f"Content-Length: {len(form)}"]
            tls.sendall(("\r\n".join(head) + "\r\n\r\n" + (form or "")).encode())
            buf = b""
            while b"\r\n\r\n" not in buf:
                buf += self._more(tls)
            top, _, body = buf.partition(b"\r\n\r\n")
            lines = top.decode("latin-1").split("\r\n")
            headers = {k.lower(): v.strip() for k, v in (l.split(":", 1) for l in lines[1:])}
            while len(body) < int(headers.get("content-length", 0)):
                body += self._more(tls)
            return int(lines[0].split()[1]), headers, body
        finally:
            if own:
                tls.close()

    @staticmethod
    def _more(tls: ssl.SSLSocket) -> bytes:
        chunk = tls.recv(16384)
        if not chunk:
            raise clients.CheckFailed("connection closed before the reply ended")
        return chunk


def main() -> int:
    ap = argparse.ArgumentParser()
    for a in ("--fifo-in", "--serial-log", "--state-dir", "--server-cert"):
        ap.add_argument(a, required=True)
    for a in ("--fhir-port", "--mllp-port"):
        ap.add_argument(a, type=int, required=True)
    args = ap.parse_args()

    state = pathlib.Path(args.state_dir)
    clients.SERVER_CERT = pathlib.Path(args.server_cert)
    g = Guest(args.fifo_in, args.serial_log)
    suite = clients.Suite("smart")
    start = g.mark()
    keys = smart_lab.signers(state)
    rounds = Client(args.fhir_port, state / "client.crt")
    station = Client(args.fhir_port, state / "smart_station.crt")
    unlisted = Client(args.fhir_port, state / "smart_unlisted.crt")
    nobody = Client(args.fhir_port, None)
    issued: list[str] = []

    def token(kid: str, scope: str, client: str = smart_lab.ROUNDS, age: int = 0, life: int = 300) -> str:
        now = int(time.time()) - age
        claims = {"iss": smart_lab.ISSUER, "aud": smart_lab.BASE, "iat": now, "exp": now + life,
                  "client_id": client, "scope": scope,
                  "sub": SUB if scope.startswith("user/") else client}
        issued.append(keys[kid].token(claims))
        return issued[-1]

    def status(c: Client, path: str, *a, **kw) -> int:
        return c.ask(path, *a, **kw)[0]

    def expect(label: str, got, want) -> None:
        suite.check(f"{label} -> {want}", got == want, f"got {got}")

    def console(line: str, signed: bool = True, wait: float = 30) -> str:
        """The answer line of a `medstream` change."""
        what = line.removeprefix("fault as-agent ").removeprefix("medstream ")
        m, end = g.mark(), time.time() + wait
        g.run(line + (f" {SIGN_IN}" if signed else ""), f"medstream {what}: ", wait)
        while True:
            # The whole line, not the part printed so far.
            out = g.since(m)
            out = out[out.rindex(f"medstream {what}: "):]
            if "\n" in out or time.time() > end:
                time.sleep(0.3)
                return out.splitlines()[0]
            time.sleep(0.1)

    def upload(name: str) -> None:
        for ext, dst in (("conf", smart_lab.DEVICE_PATH), ("sig", smart_lab.DEVICE_PATH + ".sig")):
            g.send(f"rm {dst}")
            time.sleep(0.5)
            g.send(f"cp /var/smart-lab/{name}.{ext} {dst}")
            time.sleep(1.0)

    def set_clock() -> None:
        stamp = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        g.run(f"time set {stamp} CONFIRM", "time:", 20)

    everything = "user/*.rs"
    try:
        print("== smart: setup ==")
        g.run(f"user add lab admin {PW}", "", 5)
        time.sleep(3)
        g.send(f"user confirm lab {PW} 000000")
        time.sleep(3)
        g.send("llm paging off")
        for d in ("/var/nxsmart", "/var/nxsmart/incoming"):
            g.send(f"mkdir {d}")
            time.sleep(0.5)
        set_clock()
        msh = "MSH|^~\\&|E2E|LAB|NX|WARD|20261223||{}|SMART{}|P|2.5\r"
        pid = "PID|1||SMARTMRN1^^^E2EHOSP^MR||Testpatient^Synthetic||19700101|F\r"
        for n, (kind, rest) in enumerate((
            ("ADT^A01", "EVN|A01|20261223\r" + pid + "PV1|1|I|ICU^1^A^MAIN||||||||||||||||V1\r"),
            ("ORU^R01", pid + "OBR|1|P1|F1|2345-7^Glucose^LN\r"
             "OBX|1|NM|2345-7^Glucose^LN||5.4|mmol/L|3.9-5.6|N|||F|||20261223093000+0100\r"),
        ), 1):
            ack = clients.mllp_send(HOST, args.mllp_port, rounds.ctx, (msh.format(kind, n) + rest).encode())
            suite.check(f"{kind} acknowledged", b"MSA|AA" in ack, repr(ack[:80]))

        print("== smart: 1 off, no file ==")
        wellknown = "/fhir/.well-known/smart-configuration"
        st, _, body = rounds.ask("/fhir/Patient")
        expect("certificate-only read", st, 200)
        patient = json.loads(body)["entry"][0]["resource"]["id"]
        expect("discovery", status(nobody, wellknown), 404)
        _, _, meta = rounds.ask("/fhir/metadata")
        suite.check("the capability statement offers no SMART", b"SMART App Launch is not offered" in meta)

        print("== smart: 2 what a load refuses ==")
        upload("badsig")
        out = console("medstream smart load", signed=False)
        suite.check("load without a sign-in", "sign-in required" in out, out)
        out = console("medstream smart load")
        suite.check("load with a bad signature", "refused" in out and "ok" not in out.split(": ")[1], out)
        upload("first")
        out = console("medstream smart load")
        suite.check("load of a good file", "ok (seq=5)" in out, out)

        print("== smart: 9 a file while SMART is off ==")
        expect("off: listed client", status(rounds, "/fhir/Patient"), 403)
        expect("off: unlisted client", status(unlisted, "/fhir/Patient"), 200)
        expect("off: discovery", status(nobody, wellknown), 404)

        print("== smart: 3 on ==")
        out = console("medstream enable smart")
        suite.check("enable smart", ": ok" in out, out)
        st, hdr, body = nobody.ask(wellknown)
        doc = json.loads(body) if st == 200 else {}
        suite.check("discovery without a client certificate", st == 200
                    and hdr.get("content-type") == "application/json"
                    and doc.get("token_endpoint") == "https://login.hospital.example/token",
                    f"{st} {body[:200]!r}")
        _, _, meta = rounds.ask("/fhir/metadata")
        suite.check("the capability statement names the hospital's server",
                    b"https://login.hospital.example/token" in meta and b"SMART-on-FHIR" in meta)
        expect("discovery is the only public route", status(nobody, "/fhir/Patient"), 401)

        print("== smart: 4 the listed client ==")
        st, hdr, _ = rounds.ask("/fhir/Patient")
        suite.check("no token -> 401, Bearer", (st, hdr.get("www-authenticate")) == (401, "Bearer"), f"{st} {hdr}")
        for kid in ("es-1", "rs-1", "pq-1"):
            expect(f"user token, {kid}", status(rounds, "/fhir/Patient", token(kid, everything)), 200)
            expect(f"system token, {kid}", status(rounds, "/fhir/Patient", token(kid, "system/*.rs")), 200)
        good = token("es-1", everything)
        st, hdr, _ = rounds.ask("/fhir/Patient", good[:-8] + "AAAAAAAA")
        suite.check("a changed signature -> 401, invalid_token",
                    st == 401 and "invalid_token" in hdr.get("www-authenticate", ""), f"{st} {hdr}")

        print("== smart: 5 another app's token ==")
        expect("rounds-app's token, ward-station's certificate", status(station, "/fhir/Patient", good), 401)
        expect("ward-station's own token", status(
            station, "/fhir/Patient", token("es-1", "system/Patient.rs", smart_lab.STATION)), 200)

        print("== smart: 6 scopes, before a store is read ==")
        narrow = token("es-1", "user/Observation.rs")
        known = rounds.ask(f"/fhir/Patient/{patient}", narrow)
        unknown = rounds.ask("/fhir/Patient/pt-0000000000000000", narrow)
        suite.check("a patient who is here and one who is not: the same 403",
                    known[0] == 403 and (known[0], known[2]) == (unknown[0], unknown[2])
                    and "insufficient_scope" in known[1].get("www-authenticate", ""), f"{known} {unknown}")
        expect("its own type", status(rounds, "/fhir/Observation", narrow), 200)
        expect("_include of a type it may not read",
               status(rounds, "/fhir/Observation?_include=Observation:patient", narrow), 403)
        expect("posted search, no token", status(rounds, "/fhir/Patient/_search", form="name=Test"), 401)
        expect("posted search, token", status(rounds, "/fhir/Patient/_search", good, form="name=Test"), 200)

        print("== smart: 7 a token ends while the connection stays open ==")
        # Ended 30 s ago, still inside the 60 s clock tolerance: 30 s to go.
        ending = token("es-1", everything, age=90, life=60)
        with rounds.open() as tls:
            first = status(rounds, "/fhir/Patient", ending, tls=tls)
            t0, now = time.time(), first
            while now == 200 and time.time() - t0 < 60:
                time.sleep(3)
                now = status(rounds, "/fhir/Patient", ending, tls=tls)
        suite.check("200, then 401 on the same connection", (first, now) == (200, 401), f"{first}, {now}")

        print("== smart: 8 a client the file does not name ==")
        expect("smart-only off", status(unlisted, "/fhir/Patient"), 200)
        out = console("medstream enable smart-only")
        suite.check("enable smart-only", ": ok" in out, out)
        expect("smart-only on", status(unlisted, "/fhir/Patient"), 403)

        print("== smart: 10 files that do not replace the good one ==")
        for name, why in (("damaged", "SM"), ("older", "SM10")):
            upload(name)
            out = console("medstream smart load")
            suite.check(f"load of the {name} file", "refused" in out and why in out, out)
            expect("  the installed file still answers", status(rounds, "/fhir/Patient", good), 200)
        for line in (f"rm {smart_lab.DEVICE_PATH}", f"rm {smart_lab.DEVICE_PATH}.sig",
                     "rmdir /var/nxsmart/incoming", "rmdir /var/nxsmart"):
            g.send(line)
            time.sleep(0.7)
        expect("upload folder deleted", status(rounds, "/fhir/Patient", good), 200)
        for d in ("/var/nxsmart", "/var/nxsmart/incoming"):
            g.send(f"mkdir {d}")
            time.sleep(0.5)

        print("== smart: a damaged copy of the file number ==")
        out = g.run("fault inject smart-seq-damage", "SMART file number", 10)
        suite.check("one copy is damaged", "is damaged" in out, out)
        upload("older")
        out = console("medstream smart load")
        suite.check("an older file is still refused", "SM10" in out, out)
        upload("badkey")
        out = console("medstream smart load")
        suite.check("a key that is no point on the curve", "SM07" in out, out)
        expect("  the installed file still answers", status(rounds, "/fhir/Patient", good), 200)

        print("== smart: 11 the hospital changes its key ==")
        upload("both")
        out = console("medstream smart load")
        suite.check("load the file with both keys", "ok (seq=7)" in out, out)
        fresh = token("es-2", everything)
        expect("old key", status(rounds, "/fhir/Patient", good), 200)
        expect("new key", status(rounds, "/fhir/Patient", fresh), 200)
        upload("new")
        out = console("medstream smart load")
        suite.check("load the file with the new key", "ok (seq=8)" in out, out)
        expect("old key", status(rounds, "/fhir/Patient", token("es-1", everything)), 401)
        expect("new key", status(rounds, "/fhir/Patient", fresh), 200)

        print("== smart: 12 no clock ==")
        g.run("fault inject smart-no-clock", "see no clock", 10)
        st, hdr, _ = rounds.ask("/fhir/Patient", fresh)
        suite.check("a good token without a clock -> 503, no challenge",
                    st == 503 and "www-authenticate" not in hdr, f"{st} {hdr}")
        out = g.run("medstream status", "clients=", 10)
        suite.check("status names the reason", "last-refusal=no-clock" in out and "seq=8" in out, out[-400:])
        g.run("fault inject smart-clock-ok", "clock again", 10)
        expect("clock back", status(rounds, "/fhir/Patient", fresh), 200)

        print("== smart: 13 the agent ==")
        for what in ("disable smart-only", "disable smart", "enable smart", "smart load", "smart remove"):
            out = console(f"fault as-agent medstream {what}")
            suite.check(f"agent: {what}, with a valid sign-in", "refused" in out and ": ok" not in out, out)
        expect("nothing changed", (status(unlisted, "/fhir/Patient"), status(rounds, "/fhir/Patient", fresh)), (403, 200))

        print("== smart: 15 what the logs hold ==")
        g.send("write /var/smart_end ENDOFLOGS")
        time.sleep(1)
        m = g.mark()
        # Printed lines wait in a queue of 64 until the device is idle, and a
        # long listing pushes them out unwritten: let it empty, and read the
        # console log before the listings (2026-12-23).
        for _ in range(20):
            at = g.mark()
            g.run("log stats", "console-tee queued=", 10)
            time.sleep(3)
            if int(re.search(r"console-tee queued=(\d+) ", g.since(at))[1]) < 16:
                break
        m = g.mark()
        # Both start anew when full, and the run is longer than that.
        for f in ("console.log.1", "console.log", "audit.log.1", "audit.log", "interaction.log"):
            g.send(f"tail -n 600 /var/log/{f}")
            time.sleep(4)
        g.send("cat /var/smart_end")
        logs = g.wait("ENDOFLOGS\r", 120, m)
        suite.check("the logs name the refusals and the app (control)",
                    all(w in logs for w in ("fhir/smart/no-clock", f"actor={smart_lab.ROUNDS}", "person-", "smart-only")),
                    logs[-300:])

        print("== smart: restart ==")
        m = g.mark()
        g.send("reboot")
        g.wait("NexusAI OS: uart cli ready", 240, m)
        g.wait("dhcp lease acquired", 90, m)
        time.sleep(4)
        out = g.run("medstream status", "clients=", 20)
        suite.check("status after a restart", "smart-only=on file=valid" in out and "seq=8" in out, out[-400:])
        set_clock()
        expect("listed client, no token", status(rounds, "/fhir/Patient"), 401)
        expect("listed client, token", status(rounds, "/fhir/Patient", token("es-2", everything)), 200)
        expect("unlisted client", status(unlisted, "/fhir/Patient"), 403)
        upload("older")
        out = console("medstream smart load")
        suite.check("an older file after a restart", "SM10" in out, out)

        print("== smart: 14 remove ==")
        console("medstream disable smart-only")
        out = console("medstream smart remove")
        suite.check("remove while SMART is on says that nobody reads",
                    "every remote patient read is refused" in out and "can read" not in out, out)
        expect("on and no file", status(rounds, "/fhir/Patient", token("es-2", everything)), 503)
        upload("older")
        out = console("medstream smart load")
        suite.check("an older file after a remove", "SM10" in out, out)
        console("medstream disable smart")
        expect("off and no file: certificate only", status(rounds, "/fhir/Patient"), 200)
        out = g.run("medstream status", "last-refusal=", 20)
        suite.check("status after the remove", "file=none" in out, out[-400:])

        print("== smart: 16 a volume that does not mount ==")
        # Sign-ins and client pins are on that volume too, so what can be
        # seen from outside is the state the boot settled on.
        out = g.run("fault inject fs-log-damage", "log slot", 30)
        suite.check("the volume is damaged", "damaged on the medium" in out, out)
        m = g.mark()
        g.send("reboot")
        g.wait("NexusAI OS: uart cli ready", 240, m)
        suite.check("the boot did not mount it", "MOUNT FAILED" in g.since(m))
        out = g.run("medstream status", "until the next boot", 20)
        suite.check("a missing file is not taken for no file", "file=unknown" in out, out[-400:])

        seen = g.since(start)
        pieces = {t[i:i + 20] for t in issued for i in range(0, len(t) - 20, 10)}
        suite.check("no token, no piece of one and no person's id on the console or in a log",
                    SUB not in seen and not any(p in seen for p in pieces))
    except (TimeoutError, RuntimeError, OSError, ValueError, KeyError, IndexError, clients.CheckFailed) as exc:
        suite.check("scenario completed", False, f"{type(exc).__name__}: {exc}")

    if suite.failures:
        print(f"smart: FAIL ({len(suite.failures)} check(s))")
        return 1
    print("smart: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
