"""test-gui-browser: `gui.Browser` in QEMU (2026-12-29).

A page from a file with CSS and a picture, links by key and mouse, back,
scrolling; then the same from an HTTPS server on this machine (throw-away
ML-DSA-65 key, OpenSSL >= 3.5; the device asks for post-quantum TLS): not on
the allow-list, not trusted, loaded, a missing page, a refused picture server.
"""
import hashlib
import http.server
import os
import pathlib
import re
import ssl
import subprocess
import tempfile
import threading
import time

from harness import QemuConsole, free_tcp_port, qemu_virt_argv
from qmp import Qmp

HELP = pathlib.Path(__file__).resolve().parents[3] / "tests" / "fixtures" / "html" / "device" / "help"
BLUE, RED, GREEN = (0xD0, 0xE4, 0xFF), (220, 20, 30), (0xC8, 0xF0, 0xC8)


class Site(http.server.BaseHTTPRequestHandler):
    asked = []

    def log_message(self, *a):
        pass

    def do_GET(self):
        self.asked.append(self.path)
        name = self.path.lstrip("/")
        there = name in ("index.html", "two.html", "style.css", "red.png")
        body = (HELP / name).read_bytes() if there else b"no"
        kind = {"html": "text/html", "css": "text/css", "png": "image/png"}.get(name.split(".")[-1], "text/plain")
        if name == "far.html":
            there, kind = True, "text/html"
            body = b"<title>Far</title><p>Text stays<img src='https://192.0.2.9/a.png' alt='far picture'>"
        self.send_response(200 if there else 404)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def serve(tmp):
    """-> (server, address, sha256 of its certificate)"""
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ML-DSA-65", "-nodes", "-keyout", "k.pem", "-out", "c.pem",
                    "-subj", "/CN=10.0.2.2", "-days", "2"], check=True, capture_output=True, cwd=tmp)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(tmp / "c.pem", tmp / "k.pem")
    port = free_tcp_port()
    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Site)
    server.socket = ctx.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    der = ssl.PEM_cert_to_DER_cert((tmp / "c.pem").read_text())
    return server, f"10.0.2.2:{port}", hashlib.sha256(der).hexdigest()


class Shot:
    def __init__(self, qmp, path):
        time.sleep(0.4)
        qmp.screendump(path)
        head, size, _, self.px = pathlib.Path(path).read_bytes().split(b"\n", 3)
        assert head == b"P6"
        self.w, self.h = map(int, size.split())

    def count(self, rgb):
        px = self.px
        return sum(px[i:i + 3] == bytes(rgb) for i in range(0, len(px) - 2, 3))

    def first(self, rgb):
        want = bytes(rgb)
        for i in range(0, len(self.px) - 2, 3):
            if self.px[i:i + 3] == want:
                return i // 3 % self.w, i // 3 // self.w
        raise AssertionError(f"{rgb} is not on the screen")


def state(title="", error="", scroll="0", sel="-2"):
    """The line of browse.py once nothing is loading any more."""
    return rf"B \('{title}', '{error}', {scroll}, {sel}, True\)"


def run(kernel, log, cpu_args):
    disk = os.environ["NEXUSAI_BROWSER_TEST_DISK"]
    shots = pathlib.Path(os.environ["NEXUSAI_BROWSER_TEST_SHOTS"]).resolve()
    tmp = tempfile.TemporaryDirectory(prefix="browser-")
    server, host, pin = serve(pathlib.Path(tmp.name))
    sock = os.path.join(tmp.name, "qmp")
    argv = qemu_virt_argv(
        kernel, cpu_args=cpu_args, mem="2048M",
        extra=["-drive", f"file={disk},if=none,format=raw,id=hd0", "-device", "virtio-blk-pci,drive=hd0",
               "-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci", "-device", "virtio-mouse-pci",
               "-device", "virtio-net-pci,netdev=net0", "-netdev", "user,id=net0",
               "-qmp", f"unix:{sock},server=on,wait=off"])
    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired|ip=10\.0\.2\.15", timeout=180)
            qmp = Qmp(sock)

            def start(source, want, timeout=60):
                con.run(f"write /var/browse/start {source}")
                con.send_line("python run /sandbox/browse.py")
                con.expect(want, timeout=timeout)

            def leave():
                qmp.tap("esc")
                con.expect(r"browse done", timeout=20)
                con.run("version")

            def walk(name):
                """Links, sections and back; ends on the first page at its top."""
                shot = Shot(qmp, str(shots / f"{name}.ppm"))
                assert shot.count(BLUE) > shot.w * shot.h // 3, "no background from the stylesheet"
                assert 9000 <= shot.count(RED) <= 9600, ("the picture", shot.count(RED))
                qmp.tap("tab")
                con.expect(state("Help", sel="-1"), timeout=20)
                qmp.tap("tab")
                con.expect(state("Help", sel="0"), timeout=20)
                Shot(qmp, str(shots / f"{name}-focus.ppm"))
                qmp.tap("ret")
                con.expect(state("Two"), timeout=60)
                assert Shot(qmp, str(shots / f"{name}-two.ppm")).count(GREEN) > 50000
                qmp.tap("backspace")
                con.expect(state("Help"), timeout=60)
                return shot

            # From files.
            start("/sandbox/help/index.html", state("Help"))
            shot = walk("file")
            qmp.tap("end")
            con.expect(state("Help", scroll=r"[1-9]\d{3}"), timeout=20)
            assert Shot(qmp, str(shots / "end.ppm")).count(RED) == 0
            qmp.tap("home")
            con.expect(state("Help"), timeout=20)
            for _ in range(3):
                qmp.tap("tab")
            con.expect(state("Help", sel="1"), timeout=20)
            qmp.tap("ret")  # the section at the end
            con.expect(state("Help", scroll=r"[1-9]\d{3}", sel="1"), timeout=20)
            qmp.tap("backspace")
            con.expect(state("Help"), timeout=20)
            # With the mouse: the link two lines over the picture.
            x, y = shot.first(RED)
            qmp.mouse_to(x + 20, y - 26)
            qmp.click()
            con.expect(state("Two"), timeout=30)
            leave()
            start("/sandbox/help/none.html", state(error="there is no such file"))
            Shot(qmp, str(shots / "failed.ppm"))
            leave()
            start("show", state("Shown"))
            Shot(qmp, str(shots / "shown.ppm"))
            leave()
            start("hostile", state("Deep"), timeout=120)
            leave()

            # From the server.
            page = f"https://{host}/index.html"
            start(page, state(error="this server is not on the outbound allow-list"))
            leave()
            con.run(f"net http3 probe {host}", timeout=120)  # puts it on the list
            start(page, state(error="no secure connection.*"))
            leave()
            assert not Site.asked, Site.asked
            con.run(f"server-pin add 10.0.2.2 {pin}", expect=r"server-pin: (added|.*already exists)")
            start(page, state("Help"), timeout=120)
            assert Site.asked == ["/index.html", "/style.css", "/red.png"], Site.asked
            walk("server")
            assert Site.asked[3:] == ["/two.html"], Site.asked  # back did not load it again
            leave()
            start(f"https://{host}/none.html", state(error="the server answered 404"))
            leave()
            start(f"https://{host}/far.html", state("Far"), timeout=120)
            Shot(qmp, str(shots / "far.ppm"))
            leave()
            assert "42" in con.run("python -c print(6 * 7)")
            con.run("log stats", timeout=30)
            kept = con.run("grep Text /var/log/console.log") + con.run("grep Text /var/log/audit.log")
            assert not re.search("Text stays", kept), kept
    finally:
        server.shutdown()
        tmp.cleanup()
    print("test-gui-browser: PASS")
