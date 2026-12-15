"""Bare-metal RTOS policy, production ELF launch, and EL0 pre-emption gate."""

import os
from pathlib import Path
import subprocess
import sys

from harness import QemuConsole, qemu_virt_argv
from rtos_elf_fixture import build_args_elf, build_hello_elf, build_sleep_elf

REPO = Path(__file__).resolve().parents[3]


def run(kernel, log, cpu_args):
    state = REPO / ".state"
    root = state / "rtos-exec-root"
    guest = root / "opt" / "nxapps"
    guest.mkdir(parents=True, exist_ok=True)
    (guest / "hello.elf").write_bytes(build_hello_elf())
    (guest / "sleep.elf").write_bytes(build_sleep_elf())
    (guest / "args.elf").write_bytes(build_args_elf())
    disk = state / "rtos-test.img"
    subprocess.run(
        [
            sys.executable,
            str(REPO / "tools" / "stage_nexusai_fs_image.py"),
            "--image",
            str(disk),
            "--image-size",
            "128M",
            "--fs-key-persistence-strategy",
            "provisioned-hmac",
            "--fs-key-seed",
            str(state / "fs_key_seed.bin"),
            "--source-dir",
            str(root),
            "--guest-dir",
            "/",
        ],
        check=True,
        cwd=REPO,
        stdout=subprocess.DEVNULL,
    )
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        mem="2048M",
        extra=[
            "-device",
            "virtio-gpu-pci",
            "-drive",
            f"if=none,file={disk},format=raw,id=vdisk0",
            "-device",
            "virtio-blk-pci,drive=vdisk0",
        ],
    )
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run(
            "rtos status",
            expect=r"rtos: tasks=0 queues=8 mutexes=8 semaphores=8 queue_depth=16 preempt=on \(EL0\)",
            timeout=60,
        )
        con.run(
            "rtos selftest",
            expect=r"rtos selftest: PASS \(queue notification timeout priority-inheritance timer\)",
            timeout=60,
        )
        con.run(
            "rtos exec /opt/nxapps/hello.elf",
            expect=r"rtos exec: EL0 PASS",
            timeout=60,
        )
        con.assert_transcript(r"rtos exec: pid=[1-9][0-9]* exited", "ELF process did not return to the launcher")
        con.run(
            "rtos exec /opt/nxapps/sleep.elf",
            expect=r"rtos exec: SLEEP PASS",
            timeout=60,
        )
        con.run(
            "rtos exec /opt/nxapps/args.elf ok",
            expect=r"rtos exec: ARGS PASS",
            timeout=60,
        )
        con.assert_transcript(r"okrtos exec: ARGS PASS", "argv[1] did not contain the expected bytes")
        con.assert_transcript(r"rtos exec: pid=[0-9]+ exited status=42", "exit status was not propagated")
        con.run(
            "rtos status",
            expect=r"rtos sched: selections=[0-9]+ switches=[0-9]+ preemptions=[1-9][0-9]*",
            timeout=60,
        )
        con.send_line("rtos el0test")
        con.wait_transcript(r"rtos-el0: A PASS", timeout=120)
        con.wait_transcript(r"rtos-el0: B PASS", timeout=120)
        con.assert_not_transcript(r"rtos-el0: [AB] [A-Z]*FAIL", "EL0 worker reported failure")
