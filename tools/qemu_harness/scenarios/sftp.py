"""The SFTP server against a real OpenSSH `sftp` client.

`nxdev` only ever does mkdir + put + get of small files.  This scenario is
the rest of what a person or a deploy tool does over SFTP: files from empty
to several MiB (every size around the 32 KiB request boundary), overwrite
with a shorter file, resume, listing, rename of files and directories,
remove, the refusals (missing file, read-only area, non-empty directory),
path spellings, two sessions at once, and a transfer that starts while a
GUI app owns the foreground.
"""

import hashlib
import os
import pathlib
import subprocess
import sys
import tempfile
import time

from harness import QemuConsole, free_tcp_port, qemu_virt_argv
from qmp import Qmp
from scenarios.nxdev import NXDEV, REPO, wait_listening


SIZES = (0, 1, 4095, 32767, 32768, 32769, 65536, 100_000, 1024 * 1024 + 3, 5 * 1024 * 1024)

WINDOW = """import ui
app = ui.load('''window "Busy"
  label "sftp is held while this window is open"
''')
app.run()
print('sftp-busy-window-closed')
"""


def pattern(size, salt):
    """Deterministic bytes that differ at every offset and between files, so
    a chunk written to the wrong offset or the wrong file cannot compare
    equal."""
    out = bytearray()
    counter = 0
    while len(out) < size:
        out += hashlib.sha256(f"{salt}:{counter}".encode()).digest()
        counter += 1
    return bytes(out[:size])


class Client:
    def __init__(self, port, key, known_hosts):
        self.argv = [
            "sftp", "-q", "-P", str(port), "-i", str(key),
            "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
            "-o", "StrictHostKeyChecking=yes", "-o", f"UserKnownHostsFile={known_hosts}",
            "-o", "ConnectTimeout=60", "-b", "-", "admin@127.0.0.1",
        ]

    def start(self, commands):
        process = subprocess.Popen(
            self.argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
        )
        process.stdin.write(("\n".join(commands) + "\n").encode())
        process.stdin.close()
        return process

    def batch(self, commands, expected=0, timeout=900):
        """Run one batch.  A command without a leading `-` ends the batch
        with exit 1 when the server refuses it."""
        process = self.start(commands)
        try:
            process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            process.kill()
            raise AssertionError(f"sftp timed out: {commands}") from None
        text = process.stdout.read().decode("utf-8", "replace")
        assert process.returncode == expected, (
            f"sftp {commands}: rc={process.returncode}, want {expected}\n{text}"
        )
        return text

    def ok(self, *commands):
        return self.batch(list(commands))

    def refused(self, *commands):
        return self.batch(list(commands), expected=1)


def names(listing):
    """File names from `ls -1` output (the echoed command and the closing
    line of the connection are not names)."""
    return sorted(
        line.strip().rsplit("/", 1)[-1]
        for line in listing.splitlines()
        if line.strip() and not line.startswith(("sftp>", "Connection to"))
    )


def run(kernel, log, cpu_args):
    state = REPO / ".state"
    admin_key = state / "sshd_admin_ed25519"
    host_public_key = state / "sshd_host_ed25519.pub"
    assert admin_key.is_file(), f"missing test admin key: {admin_key}"
    assert host_public_key.is_file(), f"missing test host public key: {host_public_key}"

    port = free_tcp_port()
    sock = os.path.join(tempfile.mkdtemp(prefix="nxq"), "qmp.sock")
    disk = state / "sftp-test.img"
    with disk.open("wb") as stream:
        stream.truncate(256 * 1024 * 1024)
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        mem="2048M",
        extra=[
            "-device", "virtio-gpu-pci",
            "-device", "virtio-keyboard-pci",
            "-qmp", f"unix:{sock},server=on,wait=off",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
            "-device", "virtio-blk-pci,drive=vdisk0",
            "-device", "virtio-net-pci,netdev=net0",
            "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
        ],
    )
    with tempfile.TemporaryDirectory(prefix="sftp-e2e-") as temporary:
        root = pathlib.Path(temporary)
        public_fields = host_public_key.read_text().split()
        known_hosts = root / "known_hosts"
        known_hosts.write_text(f"[127.0.0.1]:{port} {public_fields[0]} {public_fields[1]}\n")
        sftp = Client(port, admin_key, known_hosts)
        nxdev = [
            sys.executable, str(NXDEV),
            "--host", "127.0.0.1", "--port", str(port), "--user", "admin",
            "--identity", str(admin_key), "--known-hosts", str(known_hosts),
        ]
        files = {}
        for size in SIZES:
            path = root / f"f{size}.bin"
            path.write_bytes(pattern(size, size))
            files[size] = path

        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.run("sshd start", expect=r"sshd: (started|already running)", timeout=120)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            wait_listening(con)

            print("sftp: step 1", flush=True)
            # 1. Every size up and down, byte for byte.
            sftp.ok("mkdir /var/sftp")
            for size, path in files.items():
                back = root / f"back{size}.bin"
                started = time.monotonic()
                sftp.ok(f"put {path} /var/sftp/f{size}.bin", f"get /var/sftp/f{size}.bin {back}")
                assert back.read_bytes() == path.read_bytes(), f"{size} bytes came back different"
                print(f"sftp: {size} bytes up and down in {time.monotonic() - started:.1f} s", flush=True)
            listing = sftp.ok("ls -1 /var/sftp")
            assert names(listing) == sorted(f"f{size}.bin" for size in SIZES), listing
            long = sftp.ok("ls -l /var/sftp")
            assert f" {SIZES[-1]} " in long, long

            print("sftp: step 2", flush=True)
            # 2. A shorter file over a longer one leaves no tail behind.
            sftp.ok(f"put {files[4095]} /var/sftp/f65536.bin", f"get /var/sftp/f65536.bin {root / 'short.bin'}")
            assert (root / "short.bin").read_bytes() == files[4095].read_bytes(), "overwrite kept old bytes"

            print("sftp: step 3", flush=True)
            # 3. Resume in both directions.
            whole = files[100_000].read_bytes()
            (root / "part.bin").write_bytes(whole[:40_000])
            sftp.ok(f"put {root / 'part.bin'} /var/sftp/resume.bin")
            (root / "part.bin").write_bytes(whole)
            sftp.ok(f"reput {root / 'part.bin'} /var/sftp/resume.bin", f"get /var/sftp/resume.bin {root / 'resumed.bin'}")
            assert (root / "resumed.bin").read_bytes() == whole, "reput changed the file"
            (root / "down.bin").write_bytes(whole[:33_333])
            sftp.ok(f"reget /var/sftp/resume.bin {root / 'down.bin'}")
            assert (root / "down.bin").read_bytes() == whole, "reget changed the file"

            print("sftp: step 4", flush=True)
            # 4. Rename: a file, onto a taken name (refused, nothing lost), a
            #    directory with a file in it.
            sftp.ok("rename /var/sftp/resume.bin /var/sftp/moved.bin", f"get /var/sftp/moved.bin {root / 'moved.bin'}")
            assert (root / "moved.bin").read_bytes() == whole, "rename changed the file"
            sftp.refused("get /var/sftp/resume.bin /dev/null")
            sftp.refused("rename /var/sftp/moved.bin /var/sftp/f1.bin")
            sftp.ok(f"get /var/sftp/f1.bin {root / 'kept.bin'}", f"get /var/sftp/moved.bin {root / 'moved.bin'}")
            assert (root / "kept.bin").read_bytes() == files[1].read_bytes(), "refused rename overwrote the target"
            sftp.ok(
                "mkdir /var/sftp/dir", "mkdir /var/sftp/dir/sub",
                f"put {files[32769]} /var/sftp/dir/sub/x.bin",
                "rename /var/sftp/dir /var/sftp/dir2",
                f"get /var/sftp/dir2/sub/x.bin {root / 'x.bin'}",
            )
            assert (root / "x.bin").read_bytes() == files[32769].read_bytes(), "directory rename lost the file"

            # A directory with an access rule inside it cannot be moved: the
            # rule is a path, and the files would leave it behind.
            con.run("fs acl set deny /var/sftp/dir2/sub", expect=r".", timeout=60)
            assert "deny" in con.run("fs acl check /var/sftp/dir2/sub/x.bin", expect=r".", timeout=60)
            sftp.refused("rename /var/sftp/dir2 /var/sftp/dir3")
            sftp.refused("get /var/sftp/dir2/sub/x.bin /dev/null")
            con.run("fs acl remove /var/sftp/dir2/sub", expect=r".", timeout=60)
            # The folder form of a rule on the directory itself.
            con.run("fs acl set deny /var/sftp/dir2/", expect=r".", timeout=60)
            assert "deny" in con.run("fs acl check /var/sftp/dir2/sub/x.bin", expect=r".", timeout=60)
            sftp.refused("rename /var/sftp/dir2 /var/sftp/dir3")
            sftp.refused("get /var/sftp/dir2/sub/x.bin /dev/null")
            sftp.refused("ls -l /var/sftp/dir2/sub/x.bin")
            con.run("fs acl remove /var/sftp/dir2/", expect=r".", timeout=60)
            sftp.ok("rename /var/sftp/dir2 /var/sftp/dir3", "rename /var/sftp/dir3 /var/sftp/dir2")

            print("sftp: step 5", flush=True)
            # 5. Refusals a client must be able to tell apart from success.
            sftp.refused("get /var/sftp/nothing.bin /dev/null")
            sftp.refused("ls /var/sftp/nothing")
            sftp.refused(f"put {files[1]} /etc/sftp-not-allowed")
            # The audit files are the system's (2026-12-24): read, never changed.
            sftp.ok(f"get /var/log/audit.chain {root / 'chain.bin'}")
            assert (root / "chain.bin").stat().st_size > 0
            for name in ("audit.chain", "audit.chain.prev", "audit.seed", "audit.format"):
                for line in (f"put {files[1]} /var/log/{name}", f"reput {files[4095]} /var/log/{name}",
                             f"rm /var/log/{name}", f"rename /var/log/{name} /var/sftp/taken",
                             f"rename /var/sftp/f1.bin /var/log/{name}", f"mkdir /var/log/{name}",
                             f"mkdir /var/log/{name}/x"):
                    sftp.refused(line)
            sftp.refused("rename /var/log /var/log2")
            sftp.refused(f"put {files[1]} /var/sftp/no-such-dir/x.bin")
            sftp.refused("mkdir /etc/sftp-not-allowed")
            sftp.refused("rmdir /var/sftp/dir2")          # not empty
            sftp.refused("rm /var/sftp/dir2/sub")         # rm is for files
            sftp.refused("rmdir /var/sftp/f1.bin")        # rmdir is for directories
            sftp.ok(f"get /var/sftp/dir2/sub/x.bin {root / 'x.bin'}", f"get /var/sftp/f1.bin {root / 'kept.bin'}")
            sftp.refused(f"put {files[1]} /var/sftp/../../etc/escape")

            print("sftp: step 6", flush=True)
            # 6. Path spellings: relative to a cd, trailing slash, dot segments.
            sftp.ok(
                "cd /var/sftp", "pwd", f"put {files[1]} rel.bin", "cd dir2/sub/", "ls x.bin",
                "cd ..", "cd ..", f"get ./rel.bin {root / 'rel.bin'}", f"get dir2/./sub/x.bin {root / 'x.bin'}",
            )
            assert (root / "rel.bin").read_bytes() == files[1].read_bytes()

            print("sftp: step 7", flush=True)
            # 7. Forty files in one session, then all of them listed.
            many = root / "many"
            many.mkdir()
            for index in range(40):
                (many / f"m{index:02d}.txt").write_bytes(pattern(700 + index, f"m{index}"))
            sftp.ok("mkdir /var/sftp/many", f"put {many}/* /var/sftp/many/")
            assert names(sftp.ok("ls -1 /var/sftp/many")) == sorted(p.name for p in many.iterdir())
            (root / "manyback").mkdir()
            sftp.ok(f"get /var/sftp/many/* {root / 'manyback'}/")
            for path in many.iterdir():
                assert (root / "manyback" / path.name).read_bytes() == path.read_bytes(), path.name

            print("sftp: step 8", flush=True)
            # 8. Two sessions at once.
            #    The server allows two connections per client address
            #    (net::MAX_CONNS_PER_IP, a connection-exhaustion defence), so
            #    the previous step's connection must be gone first.
            deadline = time.monotonic() + 60
            while "sessions=0" not in con.run("sshd status", expect=r"listening=(yes|no)", timeout=60):
                assert time.monotonic() < deadline, "the previous SFTP session never closed"
                time.sleep(1)
            time.sleep(2)
            #    Not in the same instant: QEMU's port forwarding on macOS then
            #    drops one of the two before the guest sees a packet (about 4
            #    in 10 paired connects, 0 of 300 with the pause; packet
            #    capture, 2026-12-26).  The transfers still overlap.
            first = sftp.start([f"put {files[1024 * 1024 + 3]} /var/sftp/a.bin", f"get /var/sftp/a.bin {root / 'a.bin'}"])
            time.sleep(0.3)
            second = sftp.start([f"put {files[100_000]} /var/sftp/b.bin", f"get /var/sftp/b.bin {root / 'b.bin'}"])
            for process in (first, second):
                assert process.wait(timeout=900) == 0, "one of two sessions: " + process.stdout.read().decode("utf-8", "replace")
            assert (root / "a.bin").read_bytes() == files[1024 * 1024 + 3].read_bytes(), "session 1 corrupted"
            assert (root / "b.bin").read_bytes() == files[100_000].read_bytes(), "session 2 corrupted"

            print("sftp: step 9", flush=True)
            # 9. A transfer that starts while a GUI app owns the foreground is
            #    held and finishes when the window closes (it used to be cut
            #    by the "device busy" text landing in the SFTP stream).
            tool = root / "sftp-busy"
            tool.mkdir()
            (tool / "main.py").write_text(WINDOW)
            subprocess.run([*nxdev, "tool", "push", "sftp-busy", str(tool)], check=True, capture_output=True, timeout=600)
            window = subprocess.Popen(
                [*nxdev, "tool", "run", "sftp-busy"],
                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            )
            time.sleep(6)
            assert window.poll() is None, window.stdout.read().decode("utf-8", "replace")
            held = sftp.start([f"put {files[65536]} /var/sftp/held.bin", f"get /var/sftp/held.bin {root / 'held.bin'}"])
            time.sleep(8)
            qmp = Qmp(sock)
            try:
                qmp.tap("esc")
            finally:
                qmp.close()
            text = window.communicate(timeout=120)[0].decode("utf-8", "replace")
            assert window.returncode == 0 and "sftp-busy-window-closed" in text, text
            assert held.wait(timeout=300) == 0, "held transfer: " + held.stdout.read().decode("utf-8", "replace")
            assert (root / "held.bin").read_bytes() == files[65536].read_bytes(), "held transfer corrupted"

            print("sftp: step 10", flush=True)
            # 10. Clean up through SFTP; the device agrees it is gone.
            sftp.ok("rm /var/sftp/many/*", "rmdir /var/sftp/many", "rm /var/sftp/dir2/sub/x.bin",
                    "rmdir /var/sftp/dir2/sub", "rmdir /var/sftp/dir2", "rm /var/sftp/*", "rmdir /var/sftp")
            sftp.refused("ls /var/sftp")
            out = con.run("ls /var", expect=r".", timeout=60)
            assert "sftp" not in out.replace("sftp-", ""), out
            con.run("audit verify", expect=r"(?i)ok|verified|valid", timeout=120)
    print("sftp: sizes, overwrite, resume, rename, refusals, paths, 40 files, 2 sessions, held transfer: ok")
