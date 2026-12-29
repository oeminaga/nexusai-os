"""test-app-sso: an app signs people in with OpenID Connect (2026-12-29).

The stand-in sign-in server below runs on this machine with a throw-away
ML-DSA-65 key (OpenSSL >= 3.5; the device asks for post-quantum TLS).  What it
answers depends on the client id.  Nobody holds a phone: `ada` is "approved"
after two polls.  No real sign-in server is involved.
"""
import base64
import hashlib
import http.server
import json
import os
import pathlib
import ssl
import subprocess
import tempfile
import threading
import time
import urllib.parse

from harness import QemuConsole, free_tcp_port, qemu_virt_argv
from qmp import Qmp


def need(out, *words):
    for w in words:
        if w not in out:
            raise AssertionError(f"{w!r} missing in:\n{out}")


class Login(http.server.BaseHTTPRequestHandler):
    polls, posts, issuer = {}, [], ""

    def log_message(self, *a):
        pass

    def answer(self, status, obj):
        body = obj if isinstance(obj, bytes) else json.dumps(obj, ensure_ascii=False).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        assert self.path == "/.well-known/openid-configuration", self.path
        iss = self.issuer
        self.answer(200, {"issuer": iss, "device_authorization_endpoint": iss + "/device",
                          "token_endpoint": iss + "/token"})

    def do_POST(self):
        raw = self.rfile.read(int(self.headers["Content-Length"])).decode()
        assert self.headers["Content-Type"] == "application/x-www-form-urlencoded"
        form = dict(urllib.parse.parse_qsl(raw, strict_parsing=True))
        self.posts.append((time.monotonic(), self.path, form))
        who = form["client_id"]
        if self.path == "/device":
            if who == "unknown":
                return self.answer(401, {"error": "invalid_client"})
            return self.answer(200, {
                "device_code": "DEVSECRET&=" + who, "user_code": "WDJB-MJHT", "interval": 1, "expires_in": 60,
                "verification_uri": self.issuer + "/go", "verification_uri_complete": self.issuer + "/go?code=WDJB-MJHT"})
        assert form["device_code"] == "DEVSECRET&=" + who and form["grant_type"].endswith(":device_code"), form
        n = self.polls[who] = self.polls.get(who, 0) + 1
        if who == "denied":
            return self.answer(400, {"error": "access_denied"})
        if who == "broken":
            return self.answer(502, b"<html>BODYSECRET</html>")
        if who == "esc" or n <= 2:
            return self.answer(400, {"error": "slow_down" if n == 2 else "authorization_pending"})
        claims = {"iss": self.issuer, "aud": "other" if who == "foreign" else who, "sub": "u-17",
                  "exp": int(time.time()) + (-86400 * 3650 if who == "old" else 86400), "name": "Zoë Müller",
                  "email": "zoe@example.org", "groups": ["ward-3", "nurses"]}
        part = base64.urlsafe_b64encode(json.dumps(claims, ensure_ascii=False).encode()).decode().rstrip("=")
        self.answer(200, {"id_token": f"TOKSECRET.{part}.sig", "access_token": "TOKSECRET", "token_type": "Bearer"})


def serve(tmp):
    """-> (server, port, sha256 of its certificate)"""
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ML-DSA-65", "-nodes", "-keyout", "k.pem", "-out", "c.pem",
                    "-subj", "/CN=10.0.2.2", "-days", "2"], check=True, capture_output=True, cwd=tmp)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(tmp / "c.pem", tmp / "k.pem")
    port = free_tcp_port()
    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Login)
    server.socket = ctx.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
    Login.issuer = f"https://10.0.2.2:{port}"
    threading.Thread(target=server.serve_forever, daemon=True).start()
    der = ssl.PEM_cert_to_DER_cert((tmp / "c.pem").read_text())
    return server, port, hashlib.sha256(der).hexdigest()


def run(kernel, log, cpu_args):
    disk = os.environ["NEXUSAI_SSO_TEST_DISK"]
    tmp = tempfile.TemporaryDirectory(prefix="sso-")
    server, port, pin = serve(pathlib.Path(tmp.name))
    sock = os.path.join(tmp.name, "qmp")
    argv = qemu_virt_argv(
        kernel, cpu_args=cpu_args, mem="2048M",
        extra=["-drive", f"file={disk},if=none,format=raw,id=hd0", "-device", "virtio-blk-pci,drive=hd0",
               "-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci", "-device", "virtio-net-pci,netdev=net0",
               "-netdev", "user,id=net0", "-qmp", f"unix:{sock},server=on,wait=off"])

    def app(con, who, *words):
        con.run(f"write /var/sso/who {who}")
        out = con.run("python run /sandbox/signin.py", timeout=180)
        need(out, *words, "done")

    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired|ip=10\.0\.2\.15", timeout=180)
            con.run(f"write /var/sso/issuer {Login.issuer}")
            app(con, "ada", "S ada Error this server is not on the outbound allow-list")
            con.run(f"net http3 probe 10.0.2.2:{port}", timeout=120)  # puts it on the list
            app(con, "ada", "S ada Error no secure connection")
            assert not Login.posts
            con.run(f"server-pin add 10.0.2.2 {pin}", expect=r"server-pin: (added|.*already exists)")
            app(con, "ada", "S ada ('Zoë Müller', 'zoe@example.org', ['ward-3', 'nurses'], 'u-17')")
            at = [t for t, path, _ in Login.posts if path == "/token"]
            assert len(at) == 3 and at[2] - at[1] >= 5, at  # slow_down was heard
            app(con, "denied foreign old unknown broken", "S denied None", "S foreign Error the answer",
                "S old Error the answer", "S unknown Error the sign-in server refused this app: invalid_client",
                "S broken Error the sign-in server gave no usable answer (502)")
            # The screen, then ESC.
            con.run("write /var/sso/who esc")
            qmp = Qmp(sock)
            con.send_line("python run /sandbox/signin.py")
            end = time.time() + 60
            while not Login.polls.get("esc"):
                assert time.time() < end, "no poll"
                time.sleep(0.2)
            shot = os.path.abspath(os.environ["NEXUSAI_SSO_TEST_SHOT"])
            qmp.screendump(shot)
            time.sleep(1)
            qmp.tap("esc")
            con.expect(r"S esc None", timeout=30)
            con.expect(r"done", timeout=10)
            try:
                import zxingcpp
                from PIL import Image
                got = [r.text for r in zxingcpp.read_barcodes(Image.open(shot))]
                assert got == [Login.issuer + "/go?code=WDJB-MJHT"], got
            except ImportError:
                print("zxing-cpp is not installed: QR code not read back")
            need(con.run("python -c print(6 * 7)"), "42")
            con.run("log stats", timeout=30)
            kept = con.run("grep SECRET /var/log/console.log") + con.run("grep SECRET /var/log/audit.log")
        for word in ("DEVSECRET", "TOKSECRET", "BODYSECRET"):
            assert word not in pathlib.Path(log).read_text(errors="replace"), word
            assert word not in kept, kept
    finally:
        server.shutdown()
        tmp.cleanup()
    print("test-app-sso: PASS")
