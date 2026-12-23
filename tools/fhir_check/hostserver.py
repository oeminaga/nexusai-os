"""Start the real FHIR code of the kernel on a plain HTTP port of this host.

It is the env-gated test `fhir_conformance_host::serve_when_asked` in
`tests/kernel_unit_tests.rs`, filled with synthetic HL7 v2 messages.  No TLS,
no client certificate, no operator switch: those are checked in QEMU.
"""

from __future__ import annotations

import contextlib
import json
import os
import pathlib
import signal
import subprocess
import time
import urllib.error
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[2]
MESSAGES = ROOT / "tests/fixtures/fhir_conformance/messages.hl7"
CARGO = ["cargo", "test", "--locked", "--target", "host-tuple", "--test", "kernel_unit_tests"]


def get(url: str) -> tuple[int, dict]:
    try:
        with urllib.request.urlopen(url, timeout=10) as r:
            return r.status, json.load(r)
    except urllib.error.HTTPError as e:
        return e.code, json.load(e)


@contextlib.contextmanager
def serve(log: pathlib.Path, bind: str = "127.0.0.1", port: int = 18080):
    """Yield the FHIR base URL as seen from this host."""
    subprocess.run([*CARGO, "--no-run"], cwd=ROOT, check=True, stderr=subprocess.DEVNULL)
    env = dict(os.environ, FHIR_HOST_ADDR=f"{bind}:{port}", FHIR_HOST_HL7=str(MESSAGES))
    log.parent.mkdir(parents=True, exist_ok=True)
    with log.open("w") as out:
        p = subprocess.Popen(
            [*CARGO, "serve_when_asked", "--", "--nocapture"],
            cwd=ROOT, env=env, stdout=out, stderr=out, start_new_session=True,
        )
        base = f"http://127.0.0.1:{port}/fhir"
        try:
            for _ in range(240):
                if p.poll() is not None:
                    raise SystemExit(f"the FHIR host server stopped; see {log}")
                try:
                    get(f"{base}/metadata")
                    break
                except OSError:
                    time.sleep(0.5)
            else:
                raise SystemExit(f"the FHIR host server did not answer; see {log}")
            yield base
        finally:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(p.pid, signal.SIGTERM)
            p.wait()
