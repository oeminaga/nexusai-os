#!/usr/bin/env python3
"""Hostile stand-in for the certsvc board API (test attacker, not product code).

It holds the VALID board-service TLS identity (the same leaf + key the
kernel's pin was computed from), so the board's pin check passes and the
ONLY thing standing between the board and a bad bundle is the bundle
verification itself.  TLS 1.3 only, client certificate required (verified
against the main tenant's issuing CA from the bundle), answers
`GET /v1/boards/self/bundle?...` with a chosen file, `200`.

  hostile_server.py make-files [--rollback-seq N]
      hostile/other-tenant.nxcb  the second tenant's real bundle (same signer,
                                 valid signatures, wrong tenant)
      hostile/rollback.nxcb      an older real main-tenant bundle (saved under
                                 bundles/ before a newer one was built)
      hostile/badsig.nxcb        the latest real main-tenant bundle with one
                                 byte of its Ed25519 bundle signature flipped
      hostile/mldsa-badsig.nxcb  the same bundle with one byte of its ML-DSA-65
                                 bundle signature flipped (Ed25519 intact)
      hostile/signer-badsig.nxcb the same bundle with one byte of the ROOT's
                                 ML-DSA-65 signature over the signer
                                 certificate flipped (bundle signatures intact)
  hostile_server.py serve --file other-tenant|rollback|badsig|mldsa-badsig|signer-badsig|<path>
                          [--port P] [--max-requests N]
      Default port = the certsvc board port (58453), so the kernel's baked
      NEXUSAI_CERT_SYNC_HOST/PORT/PIN reach it unchanged; stop certsvc first
      (`stack.py stop-service`).  Binds 127.0.0.1 only.  Prints
      `hostile: listening ...` when ready and one `hostile: served ...` line
      per request.
  hostile_server.py stall [--port P] [--seconds S]
      Same VALID identity and client-certificate check; completes the mTLS
      handshake, reads the request and then answers NOTHING for S seconds
      (default 120) — the "black-holed service" the operator Ctrl-Cs.
      Prints `hostile: stalling ...` once a request has been read.
  hostile_server.py wrong-identity [--port P] [--max-connections N]
      A throwaway self-signed ML-DSA-65 leaf the kernel has NOT pinned (client
      certificate requested, optional).  One line per connection:
      `hostile: wrong-identity handshake=<ok|failed:...> client-cert=<yes|no> (<why>) observed=msg-callback`
      — what the board disclosed before its pin check refused the server.
      OBSERVED, not inferred (2026-11-26 harness review I3): an OpenSSL
      message callback records every TLS handshake message read from the
      client, so `client-cert=no` means no Certificate message (or an empty
      one) arrived, whatever happened to the handshake afterwards.
"""

from __future__ import annotations

import argparse
import http.server
import json
import socket
import ssl
import sys
import tempfile
import time
from pathlib import Path

import flows
import nxcb
from common import E2EError, log, openssl, out, stack_settings

NAMED = ("other-tenant", "rollback", "badsig", "mldsa-badsig", "signer-badsig")


def make_files(rollback_seq: int | None) -> int:
    state = flows.load_state()
    admin, _, tenant = flows.tenant_admin(state)
    o_admin, _, other = flows.tenant_admin(state, "other")
    hdir = out("hostile")
    hdir.mkdir(parents=True, exist_ok=True)
    manifest = {}

    raw = flows.latest_bundle(o_admin, other)
    if raw is None:
        raise E2EError("the other tenant has no bundle")
    (hdir / "other-tenant.nxcb").write_bytes(raw)
    manifest["other-tenant"] = {"tenant": other, "seq": nxcb.parse(raw).seq}

    raw = flows.latest_bundle(admin, tenant)
    if raw is None:
        raise E2EError("the main tenant has no bundle")
    current = nxcb.parse(raw)
    flows.save_bundle(raw, tenant)
    saved = sorted(
        (nxcb.load(p) for p in out("bundles").glob(f"{tenant}-*.nxcb")),
        key=lambda b: b.seq)
    older = [b for b in saved if b.seq < current.seq]
    if rollback_seq is not None:
        older = [b for b in older if b.seq == rollback_seq]
    if not older:
        raise E2EError(f"no saved main-tenant bundle older than seq {current.seq} "
                       "(make one first: e.g. actions.py revoke-recipient ws1)")
    rollback = older[-1]
    (hdir / "rollback.nxcb").write_bytes(rollback.raw)
    manifest["rollback"] = {"tenant": tenant, "seq": rollback.seq, "latest_seq": current.seq}

    flipped = bytearray(current.raw)
    flipped[current.ed_sig_offset] ^= 0x01
    (hdir / "badsig.nxcb").write_bytes(bytes(flipped))
    manifest["badsig"] = {"tenant": tenant, "seq": current.seq,
                          "flipped_offset": current.ed_sig_offset,
                          "flipped": "first byte of the signer's Ed25519 bundle signature"}
    # Harness review I4: the post-quantum half and the root -> signer link
    # are refused on their own too (each file is otherwise the valid latest
    # bundle; selfcheck.py proves exactly one signature fails in each).
    for name, offset, what in (
            ("mldsa-badsig", current.ml_sig_offset,
             "first byte of the signer's ML-DSA-65 bundle signature"),
            ("signer-badsig", current.root_ml_sig_offset,
             "first byte of the root's ML-DSA-65 signature over the signer certificate")):
        flipped = bytearray(current.raw)
        flipped[offset] ^= 0x01
        (hdir / f"{name}.nxcb").write_bytes(bytes(flipped))
        manifest[name] = {"tenant": tenant, "seq": current.seq, "flipped_offset": offset,
                          "flipped": what}
    (hdir / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    for name, info in manifest.items():
        log(f"hostile/{name}.nxcb: {info}")
    return 0


def server_context() -> ssl.SSLContext:
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.maximum_version = ssl.TLSVersion.TLSv1_3
    ctx.verify_mode = ssl.CERT_REQUIRED
    ctx.load_verify_locations(cafile=str(out("service", "issuing-cas.pem")))
    ctx.load_cert_chain(str(out("service", "board-service.crt.pem")),
                        str(out("service", "board-service.key.pem")))
    return ctx


def serve(file_arg: str, port: int, max_requests: int | None) -> int:
    path = out("hostile", f"{file_arg}.nxcb") if file_arg in NAMED else Path(file_arg)
    payload = path.read_bytes()
    try:
        seq = str(nxcb.parse(payload).seq)
    except E2EError:
        seq = None
    served = {"n": 0}

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *args):  # quiet default stderr log
            pass

        def do_GET(self):
            peer = self.connection.getpeercert() or {}
            subject = ",".join(f"{k}={v}" for rdn in peer.get("subject", ()) for k, v in rdn)
            if self.path.split("?", 1)[0] != "/v1/boards/self/bundle":
                self.send_response(404)
                self.send_header("content-length", "0")
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("content-type", "application/octet-stream")
            self.send_header("cache-control", "no-store")
            self.send_header("content-length", str(len(payload)))
            if seq is not None:
                self.send_header("x-nxcb-seq", seq)
            self.end_headers()
            self.wfile.write(payload)
            served["n"] += 1
            print(f"hostile: served {path.name} ({len(payload)} B) to {self.path} "
                  f"tls={self.connection.version()} client=[{subject}]", flush=True)

    httpd = http.server.HTTPServer(("127.0.0.1", port), Handler)
    httpd.socket = server_context().wrap_socket(httpd.socket, server_side=True)
    print(f"hostile: listening 127.0.0.1:{port} TLS1.3-only, client cert required, "
          f"file={path.name}", flush=True)
    try:
        while max_requests is None or served["n"] < max_requests:
            httpd.handle_request()
    except KeyboardInterrupt:
        pass
    finally:
        httpd.server_close()
    return 0


def _listener(port: int) -> socket.socket:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind(("127.0.0.1", port))
    sock.listen(4)
    return sock


def stall(port: int, seconds: float) -> int:
    ctx = server_context()
    sock = _listener(port)
    print(f"hostile: listening 127.0.0.1:{port} TLS1.3-only, client cert required, "
          f"stall {seconds:.0f}s", flush=True)
    try:
        conn, _ = sock.accept()
        try:
            tls = ctx.wrap_socket(conn, server_side=True)
        except (ssl.SSLError, OSError) as error:
            print(f"hostile: stall handshake failed: {error}", flush=True)
            return 1
        tls.settimeout(30)
        request = b""
        while b"\r\n\r\n" not in request:
            chunk = tls.recv(4096)
            if not chunk:
                break
            request += chunk
        line = request.split(b"\r\n", 1)[0].decode(errors="replace")
        print(f"hostile: stalling after request [{line}] tls={tls.version()}", flush=True)
        tls.settimeout(1)
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            try:
                if not tls.recv(4096):
                    print("hostile: stall peer closed", flush=True)
                    break
            except (socket.timeout, TimeoutError):
                continue
            except (ssl.SSLError, OSError):
                print("hostile: stall peer closed", flush=True)
                break
        tls.close()
    finally:
        sock.close()
    return 0


def wrong_identity(port: int, max_connections: int) -> int:
    with tempfile.TemporaryDirectory() as tmp:
        key, crt = Path(tmp) / "wrong.key.pem", Path(tmp) / "wrong.crt.pem"
        # ML-DSA-65: a default device ends the handshake at a P-256 leaf before
        # it ever looks at the pin, which is what this stand-in tests.
        openssl("req", "-x509", "-newkey", "ML-DSA-65", "-nodes",
                "-keyout", str(key), "-out", str(crt), "-days", "2", "-subj",
                "/CN=cert-e2e unpinned stand-in", "-addext", "subjectAltName=IP:10.0.2.2")
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_3
        ctx.maximum_version = ssl.TLSVersion.TLSv1_3
        # Ask for a certificate but do not require one: what the board
        # sends (or withholds) is the evidence.
        ctx.verify_mode = ssl.CERT_OPTIONAL
        ctx.load_verify_locations(cafile=str(out("service", "issuing-cas.pem")))
        ctx.load_cert_chain(str(crt), str(key))
        # Record every client Certificate handshake message (decrypted; the
        # callback sees TLS 1.3 handshake messages after record decryption).
        # SSLContext._msg_callback is CPython's (private, 3.8+) binding of
        # SSL_CTX_set_msg_callback; without it nothing can be observed and
        # the line says so, which fails the scenario's assertion.
        seen: list[bytes] = []

        def on_message(_conn, direction, _version, content_type, msg_type, data):
            if (direction == "read" and content_type == ssl._TLSContentType.HANDSHAKE
                    and msg_type == ssl._TLSMessageType.CERTIFICATE):
                seen.append(bytes(data))

        observable = hasattr(ctx, "_msg_callback")
        if observable:
            ctx._msg_callback = on_message
        sock = _listener(port)
    print(f"hostile: listening 127.0.0.1:{port} TLS1.3-only, UNPINNED identity", flush=True)
    try:
        for _ in range(max_connections):
            conn, _ = sock.accept()
            conn.settimeout(30)
            seen.clear()
            try:
                tls = ctx.wrap_socket(conn, server_side=True)
                handshake = "ok"
                # TLS 1.3: the client's Certificate arrives after the server
                # Finished; read once so the server has processed its flight.
                try:
                    tls.recv(1)
                except (ssl.SSLError, OSError):
                    pass
                tls.close()
            except (ssl.SSLError, OSError) as error:
                handshake = "failed:" + str(getattr(error, "reason", None) or type(error).__name__)
                conn.close()
            print(f"hostile: wrong-identity handshake={handshake} "
                  f"{client_cert_verdict(seen, observable)}", flush=True)
    finally:
        sock.close()
    return 0


def client_cert_verdict(messages: list[bytes], observable: bool) -> str:
    """`client-cert=<yes|no> (<why>) observed=...` from the client Certificate
    handshake messages seen (type 11 | u24 len | u8 ctx_len | ctx | u24 list_len)."""
    if not observable:
        return "client-cert=unknown (no message callback) observed=none"
    if not messages:
        return "client-cert=no (no Certificate message) observed=msg-callback"
    for msg in messages:
        if len(msg) < 5:
            return f"client-cert=yes (malformed {len(msg)} B Certificate message) observed=msg-callback"
        ctx_len = msg[4]
        list_len = int.from_bytes(msg[5 + ctx_len:8 + ctx_len], "big")
        if list_len:
            return f"client-cert=yes ({list_len} B certificate list) observed=msg-callback"
    return "client-cert=no (empty Certificate message) observed=msg-callback"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("make-files")
    p.add_argument("--rollback-seq", type=int)
    p = sub.add_parser("serve")
    p.add_argument("--file", required=True, help=f"{'|'.join(NAMED)} or a path")
    p.add_argument("--port", type=int)
    p.add_argument("--max-requests", type=int)
    p = sub.add_parser("stall")
    p.add_argument("--port", type=int)
    p.add_argument("--seconds", type=float, default=120.0)
    p = sub.add_parser("wrong-identity")
    p.add_argument("--port", type=int)
    p.add_argument("--max-connections", type=int, default=1)
    args = parser.parse_args(argv)
    try:
        if args.cmd == "make-files":
            return make_files(args.rollback_seq)
        port = args.port or stack_settings()["ports"]["board"]
        if args.cmd == "stall":
            return stall(port, args.seconds)
        if args.cmd == "wrong-identity":
            return wrong_identity(port, args.max_connections)
        return serve(args.file, port, args.max_requests)
    except (E2EError, OSError) as error:
        print(f"cert-e2e: ERROR: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
