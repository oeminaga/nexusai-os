"""file_dates: `ls -a` / `ls -l` show size and date, and the date is saved
with the file (2026-12-22).  QEMU evidence only, not board-verified.

Needs a kernel with a PERSISTENT FS key (provisioned-hmac), like
`make test-fs-check`; the blank disk is created here.  Boot 1: a file written
after `time set` carries that date, an unknown flag is refused.  Boot 2: the
date is still there.
"""
import datetime
import os
import re
from pathlib import Path

from harness import QemuConsole, qemu_virt_argv
from scenarios.efs2_check import expect_in, power_off


def run(kernel, log, cpu_args):
    disk = Path(os.environ.get("NEXUSAI_FILE_DATES_DISK", ".state/file-dates.img"))
    disk.parent.mkdir(parents=True, exist_ok=True)
    with open(disk, "wb") as fh:
        fh.truncate(64 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    now = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=1)
    day = now.strftime("%Y-%m-%d")
    line = rf"-rw-r--r--  1 root root +5 {day} \d\d:\d\d dated\.txt"
    with QemuConsole(argv, log + ".boot1") as con:
        con.boot(timeout=300)
        out = con.run(f"time set {now.strftime('%Y-%m-%dT%H:%M:%SZ')} CONFIRM", timeout=60)
        expect_in(out, "time: set source=manual", "boot 1 clock")
        con.run("write /var/dated.txt hello", timeout=60)
        for flag in ("-a", "-l", "-la"):
            out = con.run(f"ls {flag} /var", timeout=60)
            if not re.search(line, out):
                raise AssertionError(f"boot 1: ls {flag} shows no size and date:\n{out}")
        expect_in(con.run("ls /var", timeout=60), "[F] dated.txt", "boot 1 plain ls")
        out = con.run("ls -lh /var", timeout=60)
        expect_in(out, "ls: unknown option -lh", "boot 1 unknown flag")
        power_off(con)
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        out = con.run("ls -a /var", timeout=60)
        if not re.search(line, out):
            raise AssertionError(f"boot 2: the date did not survive the reboot:\n{out}")
        print(con.run("ls -a", timeout=60), out, sep="\n", flush=True)
        power_off(con)
