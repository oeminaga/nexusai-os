"""efs2_salvage: `fs salvage` on QEMU (2026-11-27, PRODUCTION_READINESS
blocker 9).  Host/QEMU evidence only; nothing here is board-verified.

Needs a kernel built with a PERSISTENT FS key (provisioned-hmac), exactly as
`make test-efs2-migration` builds it; the disk image is created here (blank,
64 MiB, so the region starts at LBA 0).

Boot 1: the blank disk is formatted; a known small (inline) file is written,
        then a few more; guest shutdown.
Host:   one log slot a few records before the end of the log is destroyed
        (first byte of its first sector), with later records intact: a hole
        in the MIDDLE of the log (replay rule 3).
Boot 2: MOUNT FAILED (log-replay), the salvage hint; `fs salvage status`
        counts; `fs salvage mount CONFIRM`; the normal `cat` still sees the
        RAM store only, `fs salvage cat|ls` read the view, a copy into /var
        is refused (degraded); `fs salvage off`; after the
        guest's shutdown the image is byte-identical (nothing wrote to it).
Boot 3: still degraded (salvage is never persisted).
"""
import hashlib
import os
import re
import subprocess
import time
from pathlib import Path

from harness import QemuConsole, free_tcp_port, qemu_virt_argv

# Fix round 1 C-1: a name and content that must never reach a persisted log.
SECRET_NAME = "zqpatient7731.txt"
SECRET_BODY = "zqcontent4492"

SECTOR = 512
SLOT_SECTORS = 8
SB_SECTORS = 8
LOG_SLOTS = 4096  # upper bound for a 64 MiB region (log = about region / 4)


def power_off(con) -> None:
    con.send_line("shutdown")
    con.expect(r"nexusai: system power off now", 120)
    try:
        con.wait_exit(30)
    except Exception:  # noqa: BLE001 - parked guest, the context manager terminates it
        pass


def expect_in(out: str, needle: str, what: str) -> None:
    if needle not in out:
        raise AssertionError(f"{what}: {needle!r} not in:\n{out}")


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def slot_offset(slot: int) -> int:
    return (SB_SECTORS + slot * SLOT_SECTORS) * SECTOR


def punch_hole(disk: Path) -> int:
    data = bytearray(disk.read_bytes())
    # The log is written strictly from slot 0 on a fresh volume: its end is
    # the first all-zero slot (data extents sit past the log and are not
    # zero, so "the highest non-zero slot" would land in the data area).
    last = -1
    for slot in range(LOG_SLOTS):
        off = slot_offset(slot)
        if not any(data[off:off + SLOT_SECTORS * SECTOR]):
            break
        last = slot
    if last < 8:
        raise AssertionError(f"too few log records on the disk (last slot {last})")
    hole = last - 3
    data[slot_offset(hole)] ^= 0xFF
    disk.write_bytes(bytes(data))
    return hole


def ssh_session(port: int, key: str, lines) -> str:
    """Fix round 1 I-2: an AUTHORISED interactive session on the baked-in
    ssh-admin key (same shape as sshd.ssh_utf8_session); returns stdout."""
    argv = ["ssh", "-tt", "-p", str(port), "-i", key,
            "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
            "-o", "PreferredAuthentications=publickey",
            "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
            "-o", "ConnectTimeout=60", "-o", "LogLevel=ERROR",
            "admin@127.0.0.1"]
    proc = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True)
    try:
        time.sleep(6)
        for line in list(lines) + ["exit"]:
            try:
                proc.stdin.write(line + "\n")
                proc.stdin.flush()
            except (BrokenPipeError, OSError):
                break
            time.sleep(3)
        out, _ = proc.communicate(timeout=120)
    except subprocess.TimeoutExpired:
        proc.kill()
        out, _ = proc.communicate()
    return out


def dump(con, cmd: str, n: int, timeout: float = 120) -> str:
    """Output of a command that prints log content (which holds prompts, so
    `con.run`'s prompt match would stop early): delimited by a sentinel
    command whose echo appears nowhere before."""
    start = len(con.transcript())
    con.send_line(cmd)
    sentinel = f"fs acl check /zz-dump-end-{n}"
    con.run(sentinel, timeout=timeout)
    t = con.transcript()
    return t[start:t.rfind(sentinel)]


def wait_sshd(con, timeout: float) -> None:
    deadline = time.monotonic() + timeout
    while True:
        out = con.run("sshd status", expect=r"listening=(yes|no)", timeout=60)
        if re.search(r"listening=yes", out):
            return
        if time.monotonic() > deadline:
            raise AssertionError(f"sshd never listening: {out.strip()}")
        time.sleep(2)


def run(kernel, log, cpu_args):
    disk = Path(os.environ.get("NEXUSAI_EFS2_SALVAGE_DISK", ".state/efs2-salvage.img"))
    disk.parent.mkdir(parents=True, exist_ok=True)
    with open(disk, "wb") as fh:
        fh.truncate(64 * 1024 * 1024)
    admin_key = os.environ.get("NEXUSAI_TEST_SSH_ADMIN_KEY")
    port = free_tcp_port()
    extra = [
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ]
    if admin_key:
        extra += ["-device", "virtio-net-pci,netdev=net0",
                  "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=extra)
    with QemuConsole(argv, log + ".boot1") as con:
        con.boot(timeout=300)
        con.assert_not_transcript(r"MOUNT FAILED", "boot 1: mount failed")
        con.run("write /var/salvage_known.txt kept-by-the-prefix", timeout=60)
        out = con.run("cat /var/salvage_known.txt", timeout=60)
        expect_in(out, "kept-by-the-prefix", "boot 1 write")
        con.run(f"write /var/{SECRET_NAME} {SECRET_BODY}", timeout=60)
        for i in range(6):
            con.run(f"write /var/later_{i}.txt later-{i}", timeout=60)
        power_off(con)
    hole = punch_hole(disk)
    before = digest(disk)
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: fs: MOUNT FAILED \(log-replay: corrupted\) - existing volume NOT formatted",
                              "boot 2: degraded line missing")
        con.assert_transcript(r"nexusai: fs: the intact part of the volume can be read back first",
                              "boot 2: salvage hint missing")
        out = con.run("cat /var/salvage_known.txt", timeout=60)
        if "kept-by-the-prefix" in out:
            raise AssertionError("boot 2 read the unmounted volume before salvage")
        out = con.run("fs salvage status", timeout=120)
        expect_in(out, f"prefix_records={hole} first_hole_slot={hole}", "boot 2 status")
        expect_in(out, "(counted, NOT merged)", "boot 2 status")
        out = con.run("fs salvage mount", timeout=60)
        expect_in(out, "usage: fs salvage status", "boot 2 mount without CONFIRM")
        out = con.run("fs salvage mount CONFIRM", timeout=120)
        expect_in(out, "committed prefix opened READ-ONLY", "boot 2 mount")
        # Security review (2026-11-27): the view is a separate instance —
        # the normal readers (this `cat`, SFTP, Python, agents, config
        # loads) still see the RAM store only.
        out = con.run("cat /var/salvage_known.txt", timeout=60)
        if "kept-by-the-prefix" in out:
            raise AssertionError("boot 2: the normal read path sees the salvage view")
        out = con.run("fs salvage cat /var/salvage_known.txt", timeout=60)
        expect_in(out, "kept-by-the-prefix", "boot 2 salvaged file")
        out = con.run("fs salvage ls /var", timeout=60)
        expect_in(out, "salvage_known.txt", "boot 2 salvage ls")
        expect_in(out, "entries (salvage view, read-only)", "boot 2 salvage ls")
        out = con.run("fs salvage copy /var/salvage_known.txt /var/copied.txt", timeout=60)
        expect_in(out, "fs salvage: copy refused - storage is OFF", "boot 2 copy into /var refused while degraded")
        if "refused - refused" in out:
            raise AssertionError("boot 2: doubled refusal text")
        # H-1: system and secret trees are never read out, even here.
        for secret in ("/var/log/audit.chain", "/etc/agentic/users.db", "/etc/ssh_authkeys.bin"):
            out = con.run(f"fs salvage cat {secret}", timeout=60)
            expect_in(out, "are never read out of a salvage view", f"boot 2 cat {secret}")
        out = con.run("fs salvage copy /var/log/audit.chain /var/x", timeout=60)
        expect_in(out, "are never read out of a salvage view", "boot 2 copy of the audit chain")
        # C-1: a distinctive name and body, shown on the wire only.
        out = con.run("fs salvage ls /var", timeout=60)
        expect_in(out, SECRET_NAME, "boot 2 salvage ls shows the name on the wire")
        out = con.run(f"fs salvage cat /var/{SECRET_NAME}", timeout=60)
        expect_in(out, SECRET_BODY, "boot 2 salvage cat shows the body on the wire")
        out = con.run(f"fs salvage copy /var/{SECRET_NAME} /var/c2", timeout=60)
        expect_in(out, "copy refused", "boot 2 copy of the distinctive file")
        # Fix round 2: never a pipeline source or under a wrapper verb (the
        # captured output would be printed teed); typo lines kept out of
        # history.  Each typed line below carries the distinctive name.
        for wrapped in (f"fs salvage cat /var/{SECRET_NAME} | grep .",
                        "fs salvage ls /var | head",
                        f"watch fs salvage cat /var/{SECRET_NAME}",
                        f"nexusos-agent shell fs salvage cat /var/{SECRET_NAME}"):
            out = con.run(wrapped, timeout=60)
            expect_in(out, "not in a pipeline or under another verb", f"boot 2 {wrapped.split()[0]} refused")
            if SECRET_BODY in out:
                raise AssertionError(f"boot 2: wrapped salvage printed the body: {wrapped}")
        con.run(f"fs salvag /var/{SECRET_NAME}", timeout=60)
        # Fix round 3: indirection — a stored line run by `script run`, as a
        # pipeline source and plainly.  The typed lines never mention
        # salvage; the handler's own capture/nesting check refuses.
        out = con.run(f'write /agent-chat.py "fs salvage cat /var/{SECRET_NAME}"', timeout=60)
        # (`grep` is a substring filter: `head` keeps the refusal line visible.)
        for indirect in ("script run /agent-chat.py | head", "script run /agent-chat.py"):
            out = con.run(indirect, timeout=60)
            expect_in(out, "not in a pipeline or under another verb", f"boot 2 {indirect!r} refused")
            if SECRET_BODY in out:
                raise AssertionError(f"boot 2: {indirect!r} printed the body")
        ssh_note = "ssh refusal checked"
        if not admin_key:
            # Fix round 2: a skip is said out loud — the admin key has to be
            # baked into the kernel at build time, so the scenario cannot
            # make a throwaway one itself.
            ssh_note = "SKIPPED: ssh refusal (no key)"
            print(ssh_note, flush=True)
        if admin_key:
            # I-2: over SSH every salvage verb is refused end to end.
            wait_sshd(con, timeout=180)
            ssh_out = ssh_session(port, admin_key, [
                "fs salvage status",
                "fs salvage mount CONFIRM",
                f"fs salvage cat /var/{SECRET_NAME}",
                "fs salvage ls /var",
            ])
            if ssh_out.count("fs salvage: refused - local console only") < 4:
                raise AssertionError(f"SSH salvage not refused 4x:\n{ssh_out[-1500:]}")
            if SECRET_BODY in ssh_out or "prefix_records=" in ssh_out:
                raise AssertionError("SSH saw salvage output")
        # The persisted trails (RAM store): the console tee, the command
        # history, the audit chain.  Canaries prove each was written.
        tee = dump(con, "log show console 200", 1)
        expect_in(tee, "entries (salvage view, read-only)", "console.log canary (count line is teed)")
        hist = dump(con, "cat /var/log/console-command-history.log", 2)
        expect_in(hist, "cat /var/salvage_known.txt", "history canary")
        chain = dump(con, "cat /var/log/audit.chain", 3)
        for name, text in (("console.log", tee), ("history", hist), ("audit chain", chain)):
            body = text
            for needle in (SECRET_NAME, SECRET_BODY):
                if needle in body:
                    raise AssertionError(f"C-1: {needle!r} reached the persisted {name}")
            if "fs salvage" in body and name == "history":
                raise AssertionError("C-1: an fs salvage line reached the command history")
        out = con.run("fs", timeout=60)
        expect_in(out, "FS salvage=mounted read-only", "boot 2 fs")
        expect_in(out, "DEGRADED persistence=off stage=log-replay", "boot 2 fs still degraded")
        out = con.run("format fs CONFIRM", timeout=60)
        expect_in(out, "format: refused - a salvage mount is active", "boot 2 format refused")
        out = con.run("fs salvage off", timeout=60)
        expect_in(out, "salvage view dropped", "boot 2 off")
        out = con.run("fs salvage cat /var/salvage_known.txt", timeout=60)
        expect_in(out, "no salvage view is mounted", "boot 2: off still serves the view")
        power_off(con)
    if digest(disk) != before:
        raise AssertionError("boot 2: status/mount/reads/off (or the power-off path) wrote to the damaged volume")
    with QemuConsole(argv, log + ".boot3") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: fs: MOUNT FAILED \(log-replay", "boot 3: salvage persisted?")
        out = con.run("fs", timeout=60)
        if "FS salvage=mounted" in out:
            raise AssertionError("boot 3: salvage survived a reboot")
        power_off(con)
    if digest(disk) != before:
        raise AssertionError("boot 3: the degraded boot wrote to the damaged volume")
    print(f"efs2-salvage: hole at slot {hole}, prefix read back read-only through the console verbs only, image unchanged; {ssh_note}",
          flush=True)
