"""Interaction-log collector on an SSD or eMMC (2026-12-09).

`make test-interaction-collector` builds an `io-log-backup,blk-emmc,
blk-nvme-m2` kernel with a sealing key and boots it with an emulated NVMe
drive and an eMMC on QEMU's PCI SDHCI next to the boot virtio disk.

Boot 1 - neither device is marked: both are judged `unmarked` and the
    kernel writes nothing to them.
Boot 2 - the NVMe is marked for ANOTHER key, the eMMC for ours: the NVMe
    is refused (`foreign-key`), the eMMC is the collector; the vendor reads
    rows and sealed text off the eMMC image.
Boot 3 - the NVMe is marked for our key: it is preferred.  The NVMe then
    refuses every transfer (fault verb): after three refused batches the
    collector moves to the eMMC, a `collector-switch nvme-to-emmc` row says
    so, and the rows the NVMe never took are on the eMMC.
Boot 4 - no NVMe fitted: the eMMC is the collector again.
"""

import pathlib
import re
import subprocess
import sys

from harness import QemuConsole, qemu_virt_argv

REPO = pathlib.Path(__file__).resolve().parents[3]
STATE = REPO / ".state"
SECTOR = 512
DEV_LBA = 2048
DEV_SECTORS = 8192
KEY_DIR = STATE / "iolog-test-key"
TOOL = REPO / "tools" / "iolog_tool.py"
SLOW = 180


def tool(*args: str) -> str:
    return subprocess.run([sys.executable, str(TOOL), *args], check=True,
                          capture_output=True, text=True).stdout


def blank(path: pathlib.Path) -> None:
    path.write_bytes(b"")
    with path.open("r+b") as fh:
        fh.truncate(64 << 20)


def region_bytes(path: pathlib.Path) -> bytes:
    with path.open("rb") as fh:
        fh.seek(DEV_LBA * SECTOR)
        return fh.read(DEV_SECTORS * SECTOR)


def argv_for(kernel, cpu_args, boot, nvme, emmc):
    extra = [
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={boot},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ]
    if nvme is not None:
        extra += ["-drive", f"if=none,file={nvme},format=raw,id=nv",
                  "-device", "nvme,drive=nv,serial=iolog1"]
    extra += ["-device", "sdhci-pci",
              "-drive", f"if=none,file={emmc},format=raw,id=em",
              "-device", "emmc,drive=em"]
    return qemu_virt_argv(kernel, cpu_args=cpu_args, extra=extra)


def collector_line(report: str, dev: str) -> str:
    m = re.search(rf"^log: io collector dev={dev} .*$", report, re.M)
    assert m, report
    return m.group(0)


def run(kernel, log, cpu_args):
    boot = STATE / "interaction-collector-boot.img"
    assert boot.exists(), "the Makefile target stages the boot disk"
    nvme = STATE / "interaction-collector-nvme.img"
    emmc = STATE / "interaction-collector-emmc.img"
    blank(nvme)
    blank(emmc)
    pub = str(KEY_DIR / "iolog-seal.pub")

    # ── Boot 1: nothing marked ──────────────────────────────────────────
    with QemuConsole(argv_for(kernel, cpu_args, boot, nvme, emmc), log + ".boot1") as con:
        con.boot(timeout=300)
        report = con.run("log io collector", timeout=60)
        assert "verdict=unmarked" in collector_line(report, "nvme"), report
        assert "verdict=unmarked" in collector_line(report, "emmc"), report
        assert "ACTIVE" not in report, report
        assert "collector=not-reserved" in con.run("log io stats", timeout=60)
        con.run("echo nothing-marked", timeout=60)
        con.run("log io 1", timeout=60)
    assert region_bytes(nvme) == bytes(DEV_SECTORS * SECTOR), "wrote to an unmarked NVMe"
    assert region_bytes(emmc) == bytes(DEV_SECTORS * SECTOR), "wrote to an unmarked eMMC"

    # ── Boot 2: NVMe marked for another key, eMMC for ours ──────────────
    tool("mark", str(nvme), str(DEV_LBA), str(DEV_SECTORS), "--no-key")
    tool("mark", str(emmc), str(DEV_LBA), str(DEV_SECTORS), "--pub", pub)
    nvme_marked = region_bytes(nvme)
    with QemuConsole(argv_for(kernel, cpu_args, boot, nvme, emmc), log + ".boot2") as con:
        con.boot(timeout=300)
        report = con.run("log io collector", timeout=60)
        assert "verdict=foreign-key" in collector_line(report, "nvme"), report
        line = collector_line(report, "emmc")
        assert "verdict=marked sectors=8192 ACTIVE" in line, report
        con.run("echo emmc-text-5521", timeout=60)
        con.run("net status", timeout=60)
        stats = con.run("log io stats", timeout=60)
        assert "collector=ok" in stats, stats
        assert re.search(r"collector region sectors=8190 ", stats), stats
        verify = con.run("log io verify", timeout=120)
        assert re.search(r"collector region lines=\d+ device-breaks=0 chain OK", verify), verify
    assert region_bytes(nvme) == nvme_marked, "wrote to a foreign-key NVMe"
    rows = tool("rows", str(emmc), str(DEV_LBA))
    assert re.search(r"^io seq=\d+ .*what=net note=command", rows, re.M), rows[-2000:]
    opened = tool("read", str(emmc), str(DEV_LBA), "--key", str(KEY_DIR / "iolog-seal.pem"))
    assert "'echo emmc-text-5521'" in opened, opened[-2000:]
    assert b"emmc-text-5521" not in region_bytes(emmc), "text stored in the clear"

    # ── Boot 3: NVMe preferred, then it fails: failover to the eMMC ─────
    tool("mark", str(nvme), str(DEV_LBA), str(DEV_SECTORS), "--pub", pub)
    with QemuConsole(argv_for(kernel, cpu_args, boot, nvme, emmc), log + ".boot3") as con:
        con.boot(timeout=300)
        report = con.run("log io collector", timeout=60)
        assert "ACTIVE" in collector_line(report, "nvme"), report
        assert "ACTIVE" not in collector_line(report, "emmc"), report
        con.run("echo nvme-text-8812", timeout=60)
        con.run("log io 1", timeout=60)
        con.run("fault inject io-log-dev-fail-nvme", timeout=60)
        for cmd in ("storage status", "net status", "htop", "echo after-fail-3307"):
            con.run(cmd, timeout=60)
            con.run("log io 1", timeout=60)
        con.wait_transcript(r"interaction log: collector on nvme gave up; now on emmc", timeout=120)
        report = con.run("log io collector", timeout=60)
        assert "GIVEN-UP" in collector_line(report, "nvme"), report
        assert "ACTIVE" in collector_line(report, "emmc"), report
        assert "switches=1" in report, report
        assert "flag=clear" in con.run("log io stats", timeout=60), "failover raised the flag"
        con.run("log io 1", timeout=60)
        assert "what=nvme-to-emmc note=collector-switch" in con.run("log io 40 chan=log", timeout=60)
    nvme_rows = tool("rows", str(nvme), str(DEV_LBA))
    assert "what=echo note=command" in nvme_rows, nvme_rows[-2000:]
    emmc_rows = tool("rows", str(emmc), str(DEV_LBA))
    assert "what=nvme-to-emmc note=collector-switch" in emmc_rows, emmc_rows[-2000:]
    assert re.search(r"what=htop note=command", emmc_rows), "rows the NVMe refused are missing"
    opened = tool("read", str(nvme), str(DEV_LBA), "--key", str(KEY_DIR / "iolog-seal.pem"))
    assert "'echo nvme-text-8812'" in opened, opened[-2000:]
    opened = tool("read", str(emmc), str(DEV_LBA), "--key", str(KEY_DIR / "iolog-seal.pem"))
    assert "'echo after-fail-3307'" in opened, opened[-2000:]

    # ── Boot 4: no NVMe fitted ──────────────────────────────────────────
    with QemuConsole(argv_for(kernel, cpu_args, boot, None, emmc), log + ".boot4") as con:
        con.boot(timeout=300)
        report = con.run("log io collector", timeout=60)
        assert "verdict=absent" in collector_line(report, "nvme"), report
        assert "ACTIVE" in collector_line(report, "emmc"), report
        # The eMMC holds no rows of the time the NVMe was active: the chain
        # restarts at the break line, and verify says so.
        verify = con.run("log io verify", timeout=120)
        assert re.search(r"collector region lines=\d+ device-breaks=1 chain OK between breaks", verify), verify
