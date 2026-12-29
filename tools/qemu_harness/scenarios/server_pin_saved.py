"""test-server-pin-saved: pins typed at the console outlive a restart.

2026-12-28: `server-pin add-ca` changed RAM only while `web-search configure`
wrote a file, so after every restart a configured search was refused with
`hipaa-pin-required`.  Three boots on one
disk and two on damaged ones; the image has one pin of its own (baked.test):
  1. an anchor, a leaf pin and a revocation are typed; a cut-off hash saves
     nothing; no console write reaches the file.
  2. all three are back and the search passes the pin check with nothing
     typed (no server is there, so it fails later, for another reason); then
     the leaf pin and the revocation are taken back.
  3. only the anchor is left; taking the image's own pin away is said to
     last until the restart only.
  4. a saved list cut short: every outbound handshake is refused, nothing is
     written over it, until `server-pin reset-saved`.
  5. a volume that does not mount (another key): refused the same way, and
     `reset-saved` does not end it.
"""
import os
import subprocess
import sys
import tempfile

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
HOST = "search.test"
SAVED = r"server-pin: saved, also in force after a restart"


def run(kernel, log, cpu_args):
    disk = os.path.join(REPO, ".state", "server-pin-saved-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", "user,id=net0",
    ])
    status = lambda con, n, ca, rev: con.run(
        "server-pin status", expect=rf"entries={n} ca-anchors={ca} revoked-certs={rev}", timeout=60)
    try:
        with QemuConsole(argv, log + ".1") as con:
            con.boot(timeout=300)
            con.run(f"server-pin add-ca {HOST} {'4a' * 14}", expect=r"must be 64 hex", timeout=60)
            con.run(f"server-pin add-ca {HOST} {'4a' * 32}", expect=SAVED, timeout=60)
            con.run(f"server-pin add other.test {'5b' * 32}", expect=SAVED, timeout=60)
            con.run(f"server-pin revoke-cert {'6c' * 32}", expect=SAVED, timeout=60)
            con.run("write /etc/agentic/server-pins.saved x", expect=r"(?i)refused|denied|read-only|not allowed|acl",
                    timeout=60)
            con.run(f"web-search configure https://{HOST}", expect=r"web-search: configured", timeout=60)
            con.run("web-search proxy 10.0.2.2:1", expect=r"web-search: proxy set", timeout=60)
            status(con, 4, 1, 1)
        with QemuConsole(argv, log + ".2") as con:
            con.boot(timeout=300)
            con.wait_transcript(r"server-pins: saved installed=3 failed=0", timeout=60)
            status(con, 4, 1, 1)
            out = con.run("web-search hello", expect=r"web-search: failed \([a-z0-9-]+\)", timeout=240)
            assert "hipaa-pin-required" not in out, out
            con.run("server-pin remove other.test", expect=SAVED, timeout=60)
            con.run(f"server-pin unrevoke-cert {'6c' * 32}", expect=SAVED, timeout=60)
        with QemuConsole(argv, log + ".3") as con:
            con.boot(timeout=300)
            con.wait_transcript(r"server-pins: saved installed=1 failed=0", timeout=60)
            status(con, 2, 1, 0)
            con.run("server-pin remove baked.test", expect=r"until the next restart only: the image", timeout=60)

        def stage(td, seed):
            os.unlink(disk)
            subprocess.run([sys.executable, os.path.join(REPO, "tools/stage_nexusai_fs_image.py"), "--image", disk,
                            "--image-size", "64M", "--source-dir", td, "--guest-dir", "/", "--fs-encryption", "true",
                            "--fs-key-persistence-strategy", "provisioned-hmac", "--fs-key-seed", seed],
                           check=True, cwd=REPO)

        with tempfile.TemporaryDirectory() as td, tempfile.NamedTemporaryFile() as other:
            other.write(os.urandom(32))
            other.flush()
            os.makedirs(os.path.join(td, "etc/agentic"))
            with open(os.path.join(td, "etc/agentic/server-pins.saved"), "w") as fh:
                fh.write(f"nxpins 1\n* 4 {'6c' * 32}\n")  # no `end`
            stage(td, other.name)
            with QemuConsole(argv, log + ".5") as con:
                con.boot(timeout=300)
                con.wait_transcript(r"server-pins: storage is not mounted", timeout=60)
                con.run("server-pin reset-saved", expect=r"refused: storage is not mounted", timeout=60)
            stage(td, os.path.join(REPO, ".state/fs_key_seed.bin"))
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.wait_transcript(r"server-pins: the saved list could not be restored", timeout=60)
            status(con, 1, 0, 0)
            con.run(f"server-pin add-ca {HOST} {'4a' * 32}", expect=r"NOT saved: the saved list cannot be read",
                    timeout=60)
            con.run("server-pin reset-saved", expect=r"saved list deleted", timeout=60)
            con.run(f"server-pin add-ca {HOST} {'4a' * 32}", expect=SAVED, timeout=60)
    finally:
        os.unlink(disk)
