"""efs2_check: `fs check` and `fs repair` on QEMU (2026-12-18).  Host/QEMU
evidence only; nothing here is board-verified.

Needs a kernel built with a PERSISTENT FS key (provisioned-hmac) and the
`fault-injection` feature (`make test-fs-check`); the disk image is created
here (blank, 64 MiB).

Boot 1: the blank disk is formatted, files are written; `fs check` and
        `fs check data` are clean; `fs repair` asks for CONFIRM and
        `fs repair CONFIRM` writes nothing.  Then one committed log record
        is damaged on the medium (`fault inject fs-log-damage`): `fs check`
        reports it as correctable, `fs repair CONFIRM` rewrites the log and
        the scan after it is clean; the agent may not repair.
Boot 2: the repaired volume MOUNTS and the files are there (without the
        repair this boot degrades - boot 3 shows that).  The record is
        damaged again and left.
Boot 3: MOUNT FAILED (log-replay); `fs check` reads the untouched volume
        and points at `fs salvage`; `fs repair CONFIRM` is refused; after
        shutdown the image is byte-identical.
"""
import hashlib
import os
from pathlib import Path

from harness import QemuConsole, qemu_virt_argv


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


def run(kernel, log, cpu_args):
    disk = Path(os.environ.get("NEXUSAI_EFS2_CHECK_DISK", ".state/efs2-check.img"))
    disk.parent.mkdir(parents=True, exist_ok=True)
    with open(disk, "wb") as fh:
        fh.truncate(64 * 1024 * 1024)
    extra = [
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=extra)
    with QemuConsole(argv, log + ".boot1") as con:
        con.boot(timeout=300)
        con.assert_not_transcript(r"MOUNT FAILED", "boot 1: mount failed")
        con.run("write /var/check_known.txt kept-by-the-repair", timeout=60)
        for i in range(4):
            con.run(f"write /var/check_{i}.txt body-{i}", timeout=60)
        out = con.run("fs check", timeout=120)
        expect_in(out, "superblock=ok", "boot 1 check")
        expect_in(out, "lost=0 unreadable=0", "boot 1 check")
        expect_in(out, "fs check: clean", "boot 1 check")
        out = con.run("fs check data", timeout=300)
        expect_in(out, "readability only", "boot 1 check data")
        expect_in(out, "fs check: clean", "boot 1 check data")
        out = con.run("fs check everything", timeout=60)
        expect_in(out, "usage: fs check [data] | fs repair CONFIRM", "boot 1 usage")
        out = con.run("fs repair", timeout=60)
        expect_in(out, "Type `fs repair CONFIRM`", "boot 1 repair without CONFIRM")
        out = con.run("fs repair CONFIRM", timeout=120)
        expect_in(out, "nothing to correct - nothing written", "boot 1 repair of a clean volume")

        out = con.run("fault inject fs-log-damage", timeout=60)
        expect_in(out, "log slot 1 damaged on the medium", "boot 1 damage")
        out = con.run("fs check", timeout=120)
        expect_in(out, "lost=1 unreadable=0 first_bad_slot=1", "boot 1 check after damage")
        expect_in(out, "all correctable", "boot 1 check after damage")
        out = con.run("fault as-agent fs repair CONFIRM", timeout=60)
        if "metadata_records_written" in out:
            raise AssertionError(f"boot 1: the agent repaired the volume:\n{out}")
        out = con.run("fs check", timeout=120)
        expect_in(out, "lost=1", "boot 1: still damaged after the agent's attempt")
        out = con.run("fs repair CONFIRM", timeout=300)
        expect_in(out, "metadata_records_written=", "boot 1 repair")
        expect_in(out, "the scan after the repair is clean", "boot 1 repair")
        out = con.run("fs check", timeout=120)
        expect_in(out, "fs check: clean", "boot 1 check after repair")
        out = con.run("cat /var/check_known.txt", timeout=60)
        expect_in(out, "kept-by-the-repair", "boot 1 file after repair")
        power_off(con)
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        con.assert_not_transcript(r"MOUNT FAILED", "boot 2: the repaired volume did not mount")
        out = con.run("cat /var/check_known.txt", timeout=60)
        expect_in(out, "kept-by-the-repair", "boot 2 file")
        out = con.run("cat /var/check_3.txt", timeout=60)
        expect_in(out, "body-3", "boot 2 file")
        out = con.run("fs check", timeout=120)
        expect_in(out, "fs check: clean", "boot 2 check")
        out = con.run("fault inject fs-log-damage", timeout=60)
        expect_in(out, "log slot 1 damaged on the medium", "boot 2 damage")
        power_off(con)
    before = digest(disk)
    with QemuConsole(argv, log + ".boot3") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: fs: MOUNT FAILED \(log-replay: corrupted\)",
                              "boot 3: the unrepaired damage did not degrade the boot")
        out = con.run("fs check", timeout=300)
        expect_in(out, "did NOT mount this boot (stage=log-replay)", "boot 3 check")
        expect_in(out, "the superblock reads and verifies", "boot 3 check")
        expect_in(out, "fs salvage status", "boot 3 check advice")
        out = con.run("fs repair CONFIRM", timeout=120)
        expect_in(out, "fs repair: refused - the volume did not mount this boot", "boot 3 repair")
        power_off(con)
    if digest(disk) != before:
        raise AssertionError("boot 3: the degraded volume was written to")
    print("efs2_check: PASS (clean scan, live log damage found and rewritten, repaired volume "
          "mounts, unrepaired damage degrades, degraded volume untouched)", flush=True)
