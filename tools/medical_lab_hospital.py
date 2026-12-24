#!/usr/bin/env python3
"""A hospital with made-up patients on this computer, for trying `medical remote`
on a real board (2026-12-24).

The servers are those of `make test-medical-remote`, the patients those of
tools/med_agent_bench.json.  FHIR (port 8443, SMART Backend Services) and HL7
patient queries (port 2576, mutual TLS), TLS 1.3.  Made-up data only: they
listen on the local network and are not meant for anything else.

    make lab-hospital [IP=<this computer's address>]
    pbpaste | make lab-hospital-key     what `medical remote key` printed

Certificates and the device's public keys are kept in .state/lab-hospital, so
a restart needs no new setup on the board.  Another IP makes new certificates.
"""
import argparse
import json
import os
import re
import signal
import socket
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.join(HERE, "qemu_harness")]
import hospital  # noqa: E402
import med_agent_bench as bench  # noqa: E402

STATE = os.path.join(os.path.dirname(HERE), ".state", "lab-hospital")
FHIR_PORT, HL7_PORT = 8443, 2576


def device_keys(text):
    """(key set, certificate PEM) from a console copy of `medical remote key`.
    A terminal may have broken the long line; colours and CRs are dropped."""
    text = re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", text).replace("\r", "")
    m = re.search(r'\{\s*"keys".*?\]\s*\}', text, re.S)
    c = re.search(r"-----BEGIN CERTIFICATE-----(.*?)-----END CERTIFICATE-----", text, re.S)
    if not m or not c:
        raise ValueError('copy everything from {"keys" to END CERTIFICATE')
    keys = json.loads(re.sub(r"\s+", "", m.group(0)))
    body = re.sub(r"\s+", "", c.group(1))
    pem = "\n".join(["-----BEGIN CERTIFICATE-----", *re.findall(".{1,64}", body), "-----END CERTIFICATE-----", ""])
    hospital.x509.load_pem_x509_certificate(pem.encode())
    return keys, pem


def save_device(text, state=STATE):
    keys, pem = device_keys(text)
    os.makedirs(state, exist_ok=True)
    for name, body in (("device.jwks", json.dumps(keys)), ("device.pem", pem)):
        with open(os.path.join(state, name), "w", encoding="utf8") as fh:
            fh.write(body)


def certificates(ip, state=STATE):
    """(CA fingerprint, HL7 certificate fingerprint); made once per address."""
    from cryptography.hazmat.primitives.asymmetric import ec, rsa
    os.makedirs(state, mode=0o700, exist_ok=True)
    note = os.path.join(state, "servers.json")
    try:
        with open(note, encoding="utf8") as fh:
            have = json.load(fh)
        if have["ip"] == ip and have["until"] > time.time() + 86400:
            return have["ca"], have["leaf"]
    except (OSError, ValueError, KeyError):
        pass
    days = 30
    ca_key, key = ec.generate_private_key(ec.SECP256R1()), ec.generate_private_key(ec.SECP256R1())
    ca = hospital.make_cert("Lab Hospital CA", ca_key, ca=True, days=days)
    rsa_key = rsa.generate_private_key(65537, 2048)
    leaf = hospital.make_cert("mpi", rsa_key, days=days)
    old = os.umask(0o077)
    try:
        hospital.save_pem(os.path.join(state, "fhir.pem"), key, hospital.make_cert("ehr", key, ca, ca_key, days=days), ca)
        hospital.save_pem(os.path.join(state, "hl7.pem"), rsa_key, leaf)
    finally:
        os.umask(old)
    out = {"ip": ip, "until": time.time() + days * 86400, "ca": hospital.fingerprint(ca), "leaf": hospital.fingerprint(leaf)}
    with open(note, "w", encoding="utf8") as fh:
        json.dump(out, fh)
    return out["ca"], out["leaf"]


class LabHospital(hospital.Hospital):
    def __init__(self, patients, state=STATE):
        super().__init__()
        self.patients, self.state = patients, state
        for p in patients:
            self.pdq[f"MRN-{p['id']}"] = [hospital.pid_segment(
                f"MRN-{p['id']}", family=p["family"], given=p["given"], birth=p["birth"].replace("-", ""),
                sex=p["sex"][0].upper())]

    @property
    def jwks(self):  # read each time: the key is registered while the server runs
        try:
            with open(os.path.join(self.state, "device.jwks"), encoding="utf8") as fh:
                return json.load(fh)
        except (OSError, ValueError):
            return None

    @jwks.setter
    def jwks(self, _):
        pass

    def answer(self, path):
        return bench.answer(self.patients, path)


def own_address():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect(("192.0.2.1", 9))  # sends nothing: asks which address would be used
        return s.getsockname()[0]


def reachable(ip, port):
    """None when a connection to our own network address works, else why not.
    The macOS firewall resets it, also from this computer (seen 2026-12-24)."""
    import ssl
    ctx = ssl.create_default_context()
    ctx.check_hostname, ctx.verify_mode = False, ssl.CERT_NONE  # reachability only, sends nothing
    try:
        with socket.create_connection((ip, port), timeout=5) as s, ctx.wrap_socket(s):
            return None
    except OSError as e:
        return str(e)


def start(ip, bind="0.0.0.0", ports=(FHIR_PORT, HL7_PORT), state=STATE):
    """(hospital, web server, HL7 port, stop event, lines for the console)."""
    hospital.HOST, hospital.BIND = ip, bind
    ca, leaf = certificates(ip, state)
    h, stop = LabHospital(bench.load()["patients"], state), threading.Event()
    web = hospital.fhir_server(h, os.path.join(state, "fhir.pem"), ports[0])
    hl7 = hospital.pdq_server(h, os.path.join(state, "hl7.pem"), os.path.join(state, "device.pem"), stop, ports[1])
    return h, web, hl7, stop, [
        f"medical remote add fhir ehr https://{ip}:{h.port}/fhir/r4 client={hospital.CLIENT} ca={ca} --by lab <password> <code>",
        f"medical remote add hl7 mpi {ip}:{hl7} leaf={leaf} --by lab <password> <code>"]


def printable(text):
    """One request on one line: text from the network must not reach the terminal as control characters."""
    return "".join(c if c.isprintable() else "?" for c in text)[:300]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("what", nargs="?", choices=("serve", "key"), default="serve")
    ap.add_argument("--ip", help="address of this computer that the board can reach")
    a = ap.parse_args()
    if a.what == "key":
        try:
            save_device(sys.stdin.read())
        except ValueError as e:
            sys.exit(f"lab-hospital: no key read: {e}")
        print("lab-hospital: the device's key and certificate are registered")
        return
    ip = a.ip or own_address()
    try:
        h, _, _, stop, lines = start(ip)
    except OSError as e:
        sys.exit(f"lab-hospital: cannot listen: {e} (is another one running?)")
    print(f"lab-hospital: made-up patients, listening on {ip}; Ctrl-C ends it\n\nType on the board:\n")
    print("\n".join(lines))
    why = reachable(ip, h.port)
    if why:
        print(f"\nNOT REACHABLE at {ip}: {why}\nA firewall on this computer is the usual reason. macOS: System Settings, Network, "
              f"Firewall, Options:\nallow incoming connections for Python ({os.path.realpath(sys.executable)}),\n"
              "then start this again. Take the permission back after the test.")
    print("\nThen `medical remote key --by ...`, copy what it prints and run:  pbpaste | make lab-hospital-key")
    print(f"Device key registered: {'yes' if h.jwks else 'not yet'}\n\nRequests:", flush=True)
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    done = [0, 0, 0]
    try:
        while not stop.wait(0.3):
            for i, (rows, show) in enumerate(((h.seen, lambda r: f"fhir {r[0]} {r[1]}"),
                                              (h.queries, lambda r: f"hl7 {r[-2]} {r[-1]}"),
                                              (h.problems, lambda r: f"PROBLEM {r}"))):
                for r in rows[done[i]:]:
                    print(time.strftime("%H:%M:%S"), printable(show(r)), flush=True)
                    done[i] += 1
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
