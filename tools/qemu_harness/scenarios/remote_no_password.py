"""test-remote-no-password: no Wi-Fi password reaches a remote model (2026-12-30).

Owner rule: "remote should not be allowed to access to password".  The remote
model is a stand-in on this machine (HTTPS, throw-away ML-DSA-65 key, OpenSSL
>= 3.5) that keeps every request whole.  The proof is what ARRIVES there, with
control requests before, between and after, so a dead link cannot pass.

Not covered: a real provider, a real Wi-Fi join (QEMU has no radio, its join is
simulated), the 5 Plus driver, the saved network at boot, an
answer of a local model, a password the device never used in a sentence it does
not recognise, encoded forms.
"""
import hashlib
import http.server
import json
import os
import pathlib
import ssl
import subprocess
import tempfile
import threading

from harness import QemuConsole, free_tcp_port, qemu_virt_argv
from scenarios.tls_client_pqc import connect_shim

HOST = "model.local"
TYPED = "Zq7-harbour-lamp"    # used by a person at the console
OPTION = "Hb5-violet-gate"    # typed behind options
UNUSED = "Vk3-meadow-cup"     # only ever in lines the device must recognise
AGENT = "Wd9-copper-bell"     # in the agent's own join


class Model(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    got = []

    def log_message(self, *a):
        pass

    def do_GET(self):
        self.got.append(self.requestline + str(self.headers))
        self.send_error(404)

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"])).decode("utf-8", "replace")
        self.got.append(f"{self.requestline}\n{self.headers}\n{body}")
        if json.loads(body).get("stream"):
            kind = "text/event-stream"
            out = 'data: {"choices":[{"delta":{"content":"Stand-in answer."}}]}\n\ndata: [DONE]\n\n'
        else:
            kind = "application/json"
            out = json.dumps({"choices": [{"message": {"role": "assistant", "content": "Stand-in answer."}}]})
        self.send_response(200)
        self.send_header("Content-Type", kind)
        if "event" in kind:
            self.send_header("Transfer-Encoding", "chunked")
            out = f"{len(out):x}\r\n{out}\r\n0\r\n\r\n"
        else:
            self.send_header("Content-Length", str(len(out)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(out.encode())


def serve(tmp):
    """-> (server, port, sha256 of its certificate)"""
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ML-DSA-65", "-nodes", "-keyout", "k.pem", "-out", "c.pem",
                    "-subj", f"/CN={HOST}", "-days", "2"], check=True, capture_output=True, cwd=tmp)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(tmp / "c.pem", tmp / "k.pem")
    port = free_tcp_port()
    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Model)
    server.socket = ctx.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, port, hashlib.sha256(ssl.PEM_cert_to_DER_cert((tmp / "c.pem").read_text())).hexdigest()


def run(kernel, log, cpu_args):
    tmp = tempfile.TemporaryDirectory(prefix="remote-no-password-")
    server, port, pin = serve(pathlib.Path(tmp.name))
    proxy, stop = free_tcp_port(), threading.Event()
    threading.Thread(target=connect_shim, args=(proxy, port, stop), daemon=True).start()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci", "-device", "virtio-net-pci,netdev=net0", "-netdev", "user,id=net0"])

    def clean(step):
        for word in (TYPED, OPTION, UNUSED, AGENT):
            assert not any(word in g for g in Model.got), f"{step}: a Wi-Fi password reached the remote model"

    def arrives(con, line, mark):
        """A line without a password gets through."""
        before = len(Model.got)
        out = con.run(line, timeout=240)
        new = Model.got[before:]
        assert any(mark in g for g in new), f"control request {mark} did not arrive ({len(new)} requests):\n{out[-1500:]}"
        clean(mark)

    def stays(con, line, *words):
        """Nothing at all is sent for this line, and the console says why."""
        before = len(Model.got)
        out = con.run(line, timeout=240)
        clean(line.split()[0])
        assert len(Model.got) == before, f"{len(Model.got) - before} request(s) for a line with a password:\n{out[-1500:]}"
        for w in words:
            assert w in out, f"{w!r} missing in:\n{out[-1500:]}"

    chat = "python -c import _llm; print('R', _llm.chat('be brief', '{}', 16))"
    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            con.run("hipaa baa-sign", timeout=60)
            con.run(f"server-pin add {HOST} {pin}", expect=r"server-pin: (added|.*already exists)")
            con.run(f"llm remote compatible {HOST} sk-stand-in stand-in", expect=r"llm remote: configured")
            con.run(f"llm remote host {HOST} 10.0.2.2", expect=r"endpoint updated")
            con.run(f"web-search configure https://{HOST}", expect=r"web-search: configured")
            con.run(f"web-search proxy 10.0.2.2:{proxy}", expect=r"proxy set")
            con.run("llm priority remote-first")
            con.run("agent autonomy full")

            arrives(con, "llm remote test", "ping")
            arrives(con, "tell me a short story about MARKONE", "MARKONE")
            arrives(con, chat.format("MARKTWO"), "MARKTWO")

            # Never used by the device: recognised by its wording.
            stays(con, f"join wifi LabNet with password {UNUSED}", "not sent", "Wi-Fi password")
            stays(con, f"please run wifi connect LabNet {UNUSED}", "not sent")
            # The agent's own join while a remote model is in use.
            stays(con, f"fault as-agent wifi connect LabNet {AGENT}", "refused for agent origin", "remote model")

            # A person types the join; then the password stands in texts
            # that nothing recognises by wording.
            con.run(f"wifi connect LabNet {TYPED}", timeout=120)
            stays(con, f"tell me a short story about {TYPED}", "holds-a-wifi-password")
            stays(con, chat.format(f"a story about {TYPED}"), "R")

            con.run(f"wifi connect --no-wait --wpa3 LabNet  {OPTION} ", timeout=120)
            stays(con, f"tell me a short story about {OPTION}", "holds-a-wifi-password")

            # The link still works, and no history brings a password along.
            arrives(con, "tell me a short story about MARKTHREE", "MARKTHREE")
            assert "MARKONE" in Model.got[-1], "the chat history did not travel, so this test says nothing about it"
            arrives(con, chat.format("MARKFOUR"), "MARKFOUR")
            clean("end")
            con.assert_not_transcript(r"PANIC|\bESR=|nested panic", "kernel fault")
    finally:
        stop.set()
        server.shutdown()
        tmp.cleanup()
