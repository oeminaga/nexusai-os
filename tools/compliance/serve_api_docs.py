#!/usr/bin/env python3
"""
Local doc server for the NexusAI OS Management API.

Frameworks: SOC2 CC6.1, ISO 27001 A.5.16, IEC 81001-5-1 §5.4.1.

Serves `docs/api/` from a tiny HTTP server on the operator's
workstation.  Optionally proxies a live device's `/api/v1/openapi.yaml`
into Swagger UI so the operator can fire authenticated requests against
the device from their browser.

Three modes:

    # 1. Pure static — render the in-repo spec.
    serve_api_docs.py --port 8080

    # 2. Live spec — pull the spec the device is actually serving.
    serve_api_docs.py --port 8080 \\
        --device sensor-01.local:443 \\
        --client-cert admin.crt --client-key admin.key --ca-cert ca.crt

    # 3. Mixed — keep the in-repo spec but proxy /api/v1/* to the
    # device so Swagger UI's "Try it out" actually fires real requests.
    serve_api_docs.py --port 8080 \\
        --device sensor-01.local:443 \\
        --client-cert admin.crt --client-key admin.key --ca-cert ca.crt \\
        --proxy

Then open <http://localhost:8080/>.

Dependencies (only required for --device / --proxy):
    pip install requests
"""
from __future__ import annotations

import argparse
import http.server
import os
import sys
from functools import partial
from pathlib import Path
from urllib.parse import urlparse

DOCS_DIR = Path(__file__).resolve().parent.parent.parent / "docs" / "api"


# ─── Dependency probe ────────────────────────────────────────────────────────


def _need_requests():
    try:
        import requests  # noqa: F401
    except ImportError:
        print(
            "error: --device / --proxy require `requests`.  Install with:\n"
            "    pip install requests",
            file=sys.stderr,
        )
        sys.exit(2)


# ─── Handler ─────────────────────────────────────────────────────────────────


class DocHandler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *args, device: str | None, mtls, proxy: bool, **kwargs):
        # SimpleHTTPRequestHandler wants `directory` to know where to
        # serve from.  We override the default cwd-based behaviour.
        self.device = device
        self.mtls = mtls
        self.proxy = proxy
        super().__init__(*args, directory=str(DOCS_DIR), **kwargs)

    # Quieter logging — suppress every-request stdout noise.
    def log_message(self, format, *args):
        return

    def do_GET(self):  # noqa: N802 (BaseHTTPRequestHandler API)
        # 1) Serve the live device's OpenAPI when requested directly.
        if self.path == "/device/openapi.yaml" and self.device:
            self._proxy_get("/api/v1/openapi.yaml", "application/yaml")
            return
        if self.path == "/device/schema.graphql" and self.device:
            self._proxy_get("/api/v1/schema.graphql", "text/plain; charset=utf-8")
            return

        # 2) When --proxy, forward /api/v1/* and /graphql to the device.
        if self.proxy and self._is_api_path(self.path):
            self._proxy_get(self.path, None)
            return

        # 3) Otherwise serve the in-repo file.
        super().do_GET()

    def do_POST(self):  # noqa: N802
        if self.proxy and self._is_api_path(self.path):
            content_length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(content_length)
            self._proxy_post(self.path, body, self.headers.get("Content-Type"))
            return
        self.send_error(405, "POST only supported with --proxy")

    # ─── helpers ────────────────────────────────────────────────────────

    @staticmethod
    def _is_api_path(path: str) -> bool:
        return path.startswith("/api/v1/") or path.startswith("/graphql")

    def _proxy_get(self, device_path: str, force_content_type: str | None) -> None:
        import requests

        try:
            r = requests.get(
                f"https://{self.device}{device_path}",
                cert=self.mtls["cert"],
                verify=self.mtls["ca"],
                timeout=15,
            )
        except requests.exceptions.RequestException as e:
            self.send_error(502, f"upstream error: {e}")
            return
        self.send_response(r.status_code)
        ctype = force_content_type or r.headers.get("Content-Type", "application/octet-stream")
        self.send_header("Content-Type", ctype)
        body = r.content
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _proxy_post(self, device_path: str, body: bytes, content_type: str | None) -> None:
        import requests

        try:
            r = requests.post(
                f"https://{self.device}{device_path}",
                cert=self.mtls["cert"],
                verify=self.mtls["ca"],
                data=body,
                headers={"Content-Type": content_type or "application/json"},
                timeout=15,
            )
        except requests.exceptions.RequestException as e:
            self.send_error(502, f"upstream error: {e}")
            return
        self.send_response(r.status_code)
        ctype = r.headers.get("Content-Type", "application/json")
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(r.content)))
        self.end_headers()
        self.wfile.write(r.content)


# ─── CLI ────────────────────────────────────────────────────────────────────


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--port", type=int, default=8080)
    p.add_argument("--bind", default="127.0.0.1", help="bind address (default 127.0.0.1)")
    p.add_argument("--device", help="hostname:port of a live device")
    p.add_argument("--client-cert", help="operator mTLS client cert (PEM)")
    p.add_argument("--client-key", help="operator mTLS client key (PEM)")
    p.add_argument("--ca-cert", help="device CA bundle (PEM)")
    p.add_argument(
        "--proxy",
        action="store_true",
        help="forward /api/v1/* and /graphql requests through to the live device",
    )
    args = p.parse_args()

    if args.device or args.proxy:
        if not (args.device and args.client_cert and args.client_key and args.ca_cert):
            p.error("--device / --proxy require --device + --client-cert + --client-key + --ca-cert")
        _need_requests()

    mtls = {"cert": (args.client_cert, args.client_key), "ca": args.ca_cert} if args.device else None

    if not DOCS_DIR.exists():
        print(f"error: docs directory not found at {DOCS_DIR}", file=sys.stderr)
        sys.exit(1)

    handler_class = partial(
        DocHandler,
        device=args.device,
        mtls=mtls,
        proxy=args.proxy,
    )

    with http.server.ThreadingHTTPServer((args.bind, args.port), handler_class) as httpd:
        url = f"http://{args.bind}:{args.port}/"
        print(f"serving docs/api/ at {url}")
        if args.device:
            print(f"  /device/openapi.yaml   →  https://{args.device}/api/v1/openapi.yaml")
            print(f"  /device/schema.graphql →  https://{args.device}/api/v1/schema.graphql")
        if args.proxy:
            print(f"  /api/v1/*              →  https://{args.device}/api/v1/* (mTLS-proxied)")
            print(f"  /graphql               →  https://{args.device}/graphql       (mTLS-proxied)")
        print()
        print("Open in a browser:")
        print(f"  Swagger UI:  {url}index.html")
        print(f"  ReDoc:       {url}redoc.html")
        if args.device:
            print(f"  Live spec:   {url}index.html?url=/device/openapi.yaml")
        print()
        print("Press Ctrl+C to stop.")
        try:
            httpd.serve_forever()
        except KeyboardInterrupt:
            print("\nstopping.")


if __name__ == "__main__":
    main()
