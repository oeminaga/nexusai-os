"""tools/get_image.py against a local server: parts, resume, damage, refusals."""
import hashlib
import http.server
import json
import os
import re
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tools"))
import get_image as gi  # noqa: E402

DATA = os.urandom(300_000)
CUT = [DATA[:128_000], DATA[128_000:256_000], DATA[256_000:]]


class Handler(http.server.BaseHTTPRequestHandler):
    files, drop, ranges = {}, 0, []

    def log_message(self, *_):
        pass

    def do_HEAD(self):
        self.do_GET(body=False)

    def do_GET(self, body=True):
        data = self.files.get(self.path)
        if data is None:
            return self.send_error(404)
        m = re.match(r"bytes=(\d+)-", self.headers.get("Range", ""))
        start = int(m.group(1)) if m else 0
        self.send_response(206 if m else 200)
        self.send_header("Content-Length", str(len(data) - start))
        self.end_headers()
        if body:
            Handler.ranges.append((self.path, start))
            if Handler.drop and len(data) > 10_000:  # the line breaks mid-file
                Handler.drop -= 1
                self.wfile.write(data[start:start + 50_000])
                self.close_connection = True
            else:
                self.wfile.write(data[start:])


class GetImageTests(unittest.TestCase):
    def setUp(self):
        self.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.addCleanup(self.srv.server_close)
        self.addCleanup(self.srv.shutdown)
        self.url = f"http://127.0.0.1:{self.srv.server_port}/"
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        for p in (mock.patch.object(gi, "RELEASES", self.url), mock.patch.object(gi.time, "sleep")):
            p.start()
            self.addCleanup(p.stop)
        self.entry = {"board": "orangepi-5b", "tier": "official", "models": True, "created": "2026-12-21",
                      "version": "v1", "size": len(DATA), "sha256": hashlib.sha256(DATA).hexdigest(),
                      "urls": [f"{self.url}x.img.xz.part-a{c}" for c in "abc"]}
        Handler.files = {f"/x.img.xz.part-a{c}": d for c, d in zip("abc", CUT)}
        Handler.drop, Handler.ranges = 0, []

    def run_it(self):
        Handler.files["/images.json"] = json.dumps([self.entry]).encode()
        with open(os.devnull, "w") as n, mock.patch("sys.stdout", n), mock.patch("sys.stderr", n):
            return gi.main(["orangepi-5b", "--models", "--dir", str(self.dir), "--list", self.url + "images.json"])

    def test_parts_become_one_file(self):
        self.assertEqual(self.run_it(), 0)
        self.assertEqual((self.dir / "x.img.xz").read_bytes(), DATA)
        self.assertEqual(len(list(self.dir.iterdir())), 1)

    def test_a_broken_line_is_continued(self):
        Handler.drop = 2
        self.assertEqual(self.run_it(), 0)
        self.assertEqual((self.dir / "x.img.xz").read_bytes(), DATA)
        self.assertIn(("/x.img.xz.part-aa", 50_000), Handler.ranges)

    def test_a_second_run_continues_and_skips_finished_parts(self):
        (self.dir / "x.img.xz.partial").write_bytes(DATA[:200_000])
        self.assertEqual(self.run_it(), 0)
        self.assertEqual((self.dir / "x.img.xz").read_bytes(), DATA)
        self.assertNotIn("/x.img.xz.part-aa", [p for p, _ in Handler.ranges])

    def test_damage_never_gets_the_final_name(self):
        Handler.files["/x.img.xz.part-ab"] = bytes(128_000)
        self.assertEqual(self.run_it(), 1)
        self.assertEqual(list(self.dir.iterdir()), [])

    def test_missing_part_and_foreign_host_are_refused(self):
        del Handler.files["/x.img.xz.part-ac"]
        self.assertEqual(self.run_it(), 1)
        self.assertFalse((self.dir / "x.img.xz").exists())
        self.entry["urls"][0] = "http://example.org/x.img.xz.part-aa"
        self.assertEqual(self.run_it(), 1)


if __name__ == "__main__":
    unittest.main()
