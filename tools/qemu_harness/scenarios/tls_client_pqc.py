"""test-tls-client-pqc: the OUTBOUND TLS client negotiates X25519MLKEM768.

PQC-3 (2026-10-10): a host `openssl s_server` restricted to `-groups
X25519MLKEM768` (RFC 10024) sits behind a 40-line CONNECT shim (the kernel's
https_client always dials port 443, through a proxy if one is set).  The
guest pins the server's leaf cert (HIPAA mode requires a pin), points
web-search at it through the shim and runs one query.  Because the server
accepts no other group, a completed handshake is proof the kernel's client
offered and finished the hybrid; the s_server `-msg` log must show the
client's Finished, and the guest must report the HTTP 200 HTML page as
`no-results-in-response` (TLS + HTTP succeeded; `-www` is not a search
API).  `tls-handshake-failed` on the guest is the failure signature.
Needs OpenSSL >= 3.5 on the host (3.6.2 here).

2026-12-12, two more legs on the same boot:
  * revocation - `server-pin revoke-cert <sha256 of the pinned leaf>` makes
    the SAME pinned server fail (`tls-handshake-failed`): the operator's
    revocation list beats a matching pin.
  * chain validation - a second s_server presents an ML-DSA-65 leaf under an
    ML-DSA-65 root; the guest holds only `server-pin add-ca <host> <root>`
    (no leaf pin), so success is the full chain walk in x509_chain.rs on the
    kernel (signatures, SAN, validity against the guest's wall clock).  The
    same server under a host name its SAN does not carry is refused, and so
    is the valid chain once its leaf is revoked.
"""
import hashlib
import os
import re
import socket
import subprocess
import tempfile
import threading
import time

from harness import QemuConsole, free_tcp_port, qemu_virt_argv

HOST_NAME = "test.local"
CHAIN_HOST = "chain.local"
WRONG_HOST = "other.local"


def _run(*argv, **kw):
    return subprocess.run(list(argv), check=True, capture_output=True, **kw)


def make_mldsa_chain(tmp):
    """ML-DSA-65 root + leaf (SAN = CHAIN_HOST). -> (leaf.pem, leaf.key, root.pem, sha256(root DER), sha256(leaf DER))"""
    j = lambda n: os.path.join(tmp, n)
    _run("openssl", "genpkey", "-algorithm", "ML-DSA-65", "-out", j("root.key"))
    _run("openssl", "genpkey", "-algorithm", "ML-DSA-65", "-out", j("leaf.key"))
    open(j("root.ext"), "w").write("basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n")
    open(j("leaf.ext"), "w").write(
        "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
        f"extendedKeyUsage=serverAuth\nsubjectAltName=DNS:{CHAIN_HOST}\n")
    _run("openssl", "req", "-new", "-key", j("root.key"), "-subj", "/O=NexusAI test/CN=QEMU Test Root", "-out", j("root.csr"))
    _run("openssl", "x509", "-req", "-in", j("root.csr"), "-signkey", j("root.key"), "-days", "2",
         "-extfile", j("root.ext"), "-out", j("root.pem"))
    _run("openssl", "req", "-new", "-key", j("leaf.key"), "-subj", f"/O=NexusAI test/CN={CHAIN_HOST}", "-out", j("leaf.csr"))
    _run("openssl", "x509", "-req", "-in", j("leaf.csr"), "-CA", j("root.pem"), "-CAkey", j("root.key"),
         "-CAcreateserial", "-days", "2", "-extfile", j("leaf.ext"), "-out", j("leaf.pem"))
    fp = lambda pem: hashlib.sha256(_run("openssl", "x509", "-in", pem, "-outform", "DER").stdout).hexdigest()
    return j("leaf.pem"), j("leaf.key"), j("root.pem"), fp(j("root.pem")), fp(j("leaf.pem"))


def connect_shim(listen_port: int, upstream_port: int, stop: threading.Event) -> None:
    """Minimal HTTP CONNECT proxy: answer 200, then splice to s_server."""
    def splice(a, b):
        try:
            while True:
                data = a.recv(65536)
                if not data:
                    break
                b.sendall(data)
        except OSError:
            pass
        finally:
            for s in (a, b):
                try:
                    s.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def handle(client):
        with client:
            buf = b""
            client.settimeout(30)
            while b"\r\n\r\n" not in buf:
                chunk = client.recv(4096)
                if not chunk:
                    return
                buf += chunk
            up = socket.create_connection(("127.0.0.1", upstream_port), timeout=30)
            client.sendall(b"HTTP/1.1 200 Connection established\r\n\r\n")
            client.settimeout(None)
            up.settimeout(None)
            t = threading.Thread(target=splice, args=(up, client), daemon=True)
            t.start()
            splice(client, up)
            t.join(timeout=5)

    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", listen_port))
    srv.listen(8)
    srv.settimeout(0.5)
    while not stop.is_set():
        try:
            client, _ = srv.accept()
        except socket.timeout:
            continue
        threading.Thread(target=handle, args=(client,), daemon=True).start()
    srv.close()


def run(kernel, log, cpu_args):
    groups = subprocess.run(["openssl", "list", "-tls-groups"], capture_output=True, text=True).stdout
    assert "X25519MLKEM768" in groups, "host OpenSSL lacks X25519MLKEM768 (need >= 3.5)"
    tmp = tempfile.mkdtemp(prefix="tls-client-pqc-")
    cert, key = os.path.join(tmp, "c.pem"), os.path.join(tmp, "k.pem")
    # ML-DSA-65 leaf: since the PQ-only default the client offers no classical
    # signature scheme (an Ed25519 leaf ends in the server's alert 40,
    # "no suitable signature algorithm"; found 2026-12-12).
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ML-DSA-65", "-nodes", "-keyout", key,
                    "-out", cert, "-subj", f"/CN={HOST_NAME}", "-days", "2"],
                   check=True, capture_output=True)
    der = subprocess.run(["openssl", "x509", "-in", cert, "-outform", "DER"], check=True,
                         capture_output=True).stdout
    pin = hashlib.sha256(der).hexdigest()

    s_port = free_tcp_port()
    p_port = free_tcp_port()
    s_log = open(os.path.join(tmp, "s_server.log"), "w")
    s_server = subprocess.Popen(
        ["openssl", "s_server", "-accept", f"127.0.0.1:{s_port}", "-tls1_3", "-cert", cert, "-key", key,
         "-groups", "X25519MLKEM768", "-www", "-msg"],
        stdin=subprocess.DEVNULL, stdout=s_log, stderr=subprocess.STDOUT)
    stop = threading.Event()
    shim = threading.Thread(target=connect_shim, args=(p_port, s_port, stop), daemon=True)
    shim.start()
    # Chain leg: ML-DSA-65 leaf under an ML-DSA-65 root, root sent in the chain.
    c_leaf, c_key, c_root, root_fp, c_leaf_fp = make_mldsa_chain(tmp)
    c_port = free_tcp_port()
    cp_port = free_tcp_port()
    c_log = open(os.path.join(tmp, "s_server_chain.log"), "w")
    c_server = subprocess.Popen(
        ["openssl", "s_server", "-accept", f"127.0.0.1:{c_port}", "-tls1_3", "-cert", c_leaf, "-key", c_key,
         "-cert_chain", c_root, "-groups", "X25519MLKEM768", "-www", "-msg"],
        stdin=subprocess.DEVNULL, stdout=c_log, stderr=subprocess.STDOUT)
    threading.Thread(target=connect_shim, args=(cp_port, c_port, stop), daemon=True).start()
    time.sleep(1)
    assert s_server.poll() is None, "s_server exited early"
    assert c_server.poll() is None, "chain s_server exited early"

    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", "user,id=net0",
    ])
    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            con.run(f"server-pin add {HOST_NAME} {pin}", expect=r"server-pin: (added|.*already exists)", timeout=60)
            con.run(f"web-search configure https://{HOST_NAME}", expect=r"web-search: configured", timeout=60)
            con.run(f"web-search proxy 10.0.2.2:{p_port}", expect=r"web-search: proxy set", timeout=60)
            hello = lambda: con.run("web-search hello", expect=r"web-search: (failed \([a-z0-9-]+\)|.*result)", timeout=240)
            out = hello()
            # Revocation beats the matching pin.
            con.run(f"server-pin revoke-cert {pin}", expect=r"server-pin: certificate revoked", timeout=60)
            con.run("server-pin status", expect=r"revoked-certs=1", timeout=60)
            revoked_out = hello()
            # Chain validation to a CA trust anchor, no leaf pin.
            con.run(f"server-pin add-ca {CHAIN_HOST} {root_fp}", expect=r"server-pin: added", timeout=60)
            con.run(f"web-search configure https://{CHAIN_HOST}", expect=r"web-search: configured", timeout=60)
            con.run(f"web-search proxy 10.0.2.2:{cp_port}", expect=r"web-search: proxy set", timeout=60)
            chain_out = hello()
            # Same server and anchor, a host name the leaf's SAN does not carry.
            con.run(f"server-pin add-ca {WRONG_HOST} {root_fp}", expect=r"server-pin: added", timeout=60)
            con.run(f"web-search configure https://{WRONG_HOST}", expect=r"web-search: configured", timeout=60)
            wrong_out = hello()
            # The valid chain again, with its leaf revoked.
            con.run(f"server-pin revoke-cert {c_leaf_fp}", expect=r"server-pin: certificate revoked", timeout=60)
            con.run(f"web-search configure https://{CHAIN_HOST}", expect=r"web-search: configured", timeout=60)
            chain_revoked_out = hello()
            con.run("log show 40", expect=r".", timeout=60)
    finally:
        stop.set()
        s_server.terminate()
        s_server.wait(timeout=10)
        s_log.close()
        c_server.terminate()
        c_server.wait(timeout=10)
        c_log.close()
    assert "tls-handshake-failed" not in out, f"outbound hybrid handshake failed: {out.strip()}"
    assert re.search(r"no-results-in-response|result", out), f"unexpected web-search outcome: {out.strip()}"
    msg = open(os.path.join(tmp, "s_server.log")).read()
    # Host-side proof independent of the guest line: s_server's -msg log
    # shows its ServerHello (>>>) and the CLIENT's Finished (<<<), which only
    # verifies if the kernel derived the same hybrid secret.
    assert re.search(r">>>.*ServerHello", msg) and re.search(r"<<<.*Finished", msg), \
        f"s_server -msg log shows no client Finished:\n{msg[-1500:]}"
    # Guest lines: `tls-handshake-failed` = refused in the handshake;
    # `no-results-in-response` = TLS and HTTP succeeded (-www is no search API).
    refused = lambda text: "tls-handshake-failed" in text
    assert refused(revoked_out), f"a revoked pinned certificate was still accepted: {revoked_out.strip()}"
    assert not refused(chain_out) and re.search(r"no-results-in-response|result", chain_out), \
        f"chain validation to the CA anchor failed: {chain_out.strip()}\n" \
        f"{open(os.path.join(tmp, 's_server_chain.log')).read()[-1200:]}"
    assert refused(wrong_out), f"a chain for another host name was accepted: {wrong_out.strip()}"
    assert refused(chain_revoked_out), f"a valid chain with a revoked leaf was accepted: {chain_revoked_out.strip()}"
    con.assert_not_transcript(r"PANIC|\bESR=|nested panic", "kernel fault during the outbound hybrid handshake")
