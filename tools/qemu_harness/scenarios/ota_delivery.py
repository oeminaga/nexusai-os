"""test-ota-delivery: RFC 0002 Phase 3 doorbell end-to-end.

PQC-4a (2026-10-11): the fetched artifact is the hybrid Ed25519 + ML-DSA-65
`NXOTAMF2` fixture (both halves must verify against slots 0xD604 / 0xF706
baked in by the Make target). Since 2026-12-03 the default build first refuses
classical `NXOTAMF1`, then refuses a copy with one flipped ML-DSA signature
byte. `test-net-routing` fetches MF1 under the explicit N-1 migration override.

Same contract as the old Makefile recipe (serial lines + the mirrored BCB
pair via tools/check_ota_bcb.py, which reads both copies at LBA 16383 and
16382 and checks the newest valid one — on this blank disk the stage write
lands on the mirror copy, 16382, since OTA-3/4b), without BSD-only
`dd bs=1m`, without xxd, with an in-process HTTP server on a free port, and
prompt-driven.

Scope, stated honestly (final whole-branch review 2026-10-10, I6): single
boot on a blank disk, so boot reconcile only ever sees `no_medium`.  It does
NOT exercise probation, confirm, reject/abandon, Adopted, RolledBack,
StagedNotArmed, NotChosen or the skeleton's choose() — the host tests pin
those, and OTA-8's multi-boot harness is the real end-to-end gate for
everything this scenario does not reach.  The scratch disk is 128 MiB: the kernel FS (EFS2) is
virtio-backed on QEMU and, since 2026-10-10 (gap review N1), mounts past the
72 MiB OTA window on disks that fit both; on a 64 MiB disk it would sit at
LBA 0 and the doorbell would refuse `ota fetch` with "overlaps the mounted
filesystem".
"""
import functools
import http.server
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import threading

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "ota-delivery-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    # PQC-4a (2026-10-11): serve the hybrid NXOTAMF2 fixture plus a copy with
    # one flipped byte inside its ML-DSA-65 signature (byte 100 of the 3309:
    # header 25 + payload + manifest_hash 32 + ed25519 64 + 100).  The
    # tampered one must be refused with "signature mismatch" — the Ed25519
    # half still verifies, so only the post-quantum half can reject it.
    fixtures = os.path.join(REPO, "tests", "fixtures", "ota")
    served = tempfile.mkdtemp(prefix="ota-delivery-")
    for name in ("fixture_image.bin", "artifact_ed25519.nxota", "artifact_hybrid.nxota"):
        shutil.copy(os.path.join(fixtures, name), served)
    with open(os.path.join(fixtures, "artifact_hybrid.nxota"), "rb") as fh:
        hybrid = bytearray(fh.read())
    assert hybrid[:8] == b"NXOTAMF2", "fixture is not a hybrid artifact"
    payload_len = struct.unpack_from("<I", hybrid, 21)[0]
    hybrid[25 + payload_len + 32 + 64 + 100] ^= 0x01
    with open(os.path.join(served, "artifact_hybrid_tampered.nxota"), "wb") as fh:
        fh.write(hybrid)
    handler = functools.partial(_QuietHandler, directory=served)
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    port = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", "user,id=net0",
    ])
    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            con.run(f"ota fetch 10.0.2.2 {port} /artifact_ed25519.nxota /fixture_image.bin",
                    expect=r"ota fetch: failed", timeout=300)
            con.run(f"ota fetch 10.0.2.2 {port} /artifact_hybrid_tampered.nxota /fixture_image.bin",
                    expect=r"ota fetch: failed", timeout=300)
            con.run(f"ota fetch 10.0.2.2 {port} /artifact_hybrid.nxota /fixture_image.bin",
                    expect=r"ota: candidate staged slot=B version=7", timeout=300)
            con.run("ota status", expect=r"OTA stage=pending-boot", timeout=60)
    finally:
        httpd.shutdown()
        shutil.rmtree(served, ignore_errors=True)
    con.assert_transcript(r"ota doorbell: verify_artifact rejected \(unsupported algorithm\)",
                          "classical MF1 was not refused by the default policy")
    con.assert_transcript(r"ota doorbell: verify_artifact rejected \(signature mismatch\)",
                          "tampered ML-DSA half was not refused as a signature mismatch")
    con.assert_transcript(r"ota doorbell: manifest v7 .*alg=hybrid-ed25519-mldsa65",
                          "hybrid manifest line missing")
    assert con.transcript().count("ota fetch: failed") == 2, "exactly MF1 and the tampered fetch may fail"
    rc = subprocess.run([sys.executable, os.path.join(REPO, "tools", "check_ota_bcb.py"), disk,
                         "--expect-pending", "1", "--expect-tries", "3", "--expect-version-b", "7"]).returncode
    assert rc == 0, "newest valid BCB copy (LBA 16383/16382) does not show slot B pending with 3 tries at version 7"
