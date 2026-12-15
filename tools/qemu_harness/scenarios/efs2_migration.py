"""test-efs2-migration: EFS2 on-disk format v5 -> v6 in-place migration and
the degraded (never-format) boot, on QEMU (owner decisions 1 + 2,
2026-11-26).

The Make target stages a format-v5 image with the PRE-v6 staging tool
(`git show <pre-v6 commit>:tools/stage_nexusai_fs_image.py`) under the same
provisioned FS key the kernel is built with, so the kernel meets a volume
exactly as an older kernel / tool left it.

Boot 1: the volume is migrated in place (one UART line), the staged file
        reads back, `fs` says mounted; a new file is written; guest shutdown.
Boot 2: no second migration; both files there.  Then the host flips one
        byte of the v6 superblock body (an existing volume that no longer
        mounts) and records the image digest.
Boot 3: MOUNT FAILED ... NOT formatted; PERSISTENCE OFF; `fs` shows
        DEGRADED; the prompt reminder appears; a /var write and `rec create`
        are refused (2026-11-27); after the guest's shutdown the image is
        byte-identical (nothing wrote to it, the power-off path included).
Boot 3b: still degraded; `format fs CONFIRM` at the (local) console
        resolves it, says reboot REQUIRED, and the new persisted audit chain
        exists at once (`audit verify`).
Boot 4: the operator-formatted volume mounts (empty of the old files); its
        chain starts with the operator-format and session-ended rows.

R1 (owner decision 2026-11-26, the migration waits for a confirmed boot), on
a SECOND v5 image staged past the 72 MiB OTA window (so a boot-control block
fits below it), the BCB written with `tools/ota_skeleton_sim.py`'s own
`BootControlBlock` encoder (the mechanism `test-ota-ab` uses):
Boot P0: BCB pending slot B, tries 7 (no first stage writes that: corrupt,
         gate review M-2 2026-11-27): DeferUnknown before the mount; after
         the mount the reconcile verdict (pending_unknown_to_kernel) shows a
         trial may be running, so the boot is taken out of the bound count
         (I-2) and `fs migrate CONFIRM` is refused (I-3).
Boot P1: BCB pending slot B, tries 2 (a probationary boot granted by the
         first stage): NO migration, the deferral line, `fs`/`svc status`
         say v5 deferred, the staged file reads, a file is written.
Boot P2: BCB confirmed (active B, nothing pending): the volume migrates in
         place and BOTH files read — so the probation boot's writes were a
         valid v5 volume (the v5 reader the migration uses accepted them).
"""
import hashlib
import importlib.util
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


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def expect_in(out: str, needle: str, what: str) -> None:
    if needle not in out:
        raise AssertionError(f"{what}: {needle!r} not in:\n{out}")


REPO = Path(__file__).resolve().parents[3]
SECTOR = 512


def _skeleton_sim():
    spec = importlib.util.spec_from_file_location("ota_skeleton_sim", REPO / "tools" / "ota_skeleton_sim.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def write_bcb(disk: Path, active: int, pending: int, tries: int, seq: int) -> None:
    sim = _skeleton_sim()
    block = sim.BootControlBlock(active, pending, tries, [1, 2], seq, seq, 0)
    with open(disk, "r+b") as fh:
        fh.seek(sim.BCB_LBA * SECTOR)
        fh.write(block.encode())
        fh.seek(sim.BCB_MIRROR_LBA * SECTOR)
        fh.write(b"\x00" * SECTOR)


def run_probation(kernel, log, cpu_args, disk: Path) -> None:
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk1",
        "-device", "virtio-blk-pci,drive=vdisk1",
    ])
    sim = _skeleton_sim()
    write_bcb(disk, sim.SLOT_A, sim.SLOT_B, 7, 1)
    with QemuConsole(argv, log + ".probation0") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: fs: on-disk format 5 kept, v6 migration deferred \(boot-state-unknown, boot 1 of 3\)",
                              "corrupt-tries boot: no unknown deferral line")
        con.assert_transcript(r"nexusai: fs: an OTA trial is pending - this boot does not count toward the v6 migration bound",
                              "corrupt-tries boot: trial not taken out of the count")
        con.assert_not_transcript(r"a local operator may ask for the v6 migration", "corrupt-tries boot invited fs migrate")
        con.assert_not_transcript(r"migrated in place", "corrupt-tries boot migrated")
        out = con.run("fs", timeout=60)
        expect_in(out, "FS format v5 (migration deferred: boot-state-unknown, OTA trial pending, 0/3)",
                  "corrupt-tries boot fs")
        out = con.run("fs migrate CONFIRM", timeout=60)
        expect_in(out, "fs migrate: refused - an OTA trial boot is in progress", "corrupt-tries boot fs migrate")
        power_off(con)
    write_bcb(disk, sim.SLOT_A, sim.SLOT_B, 2, 2)
    with QemuConsole(argv, log + ".probation1") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: fs: on-disk format 5 kept, v6 migration deferred \(probation, boot 1\)",
                              "probation boot: no deferral line")
        con.assert_not_transcript(r"migrated in place", "probation boot migrated")
        con.assert_not_transcript(r"MOUNT FAILED", "probation boot: mount failed")
        out = con.run("cat /var/migtest/hello.txt", timeout=60)
        expect_in(out, "staged-by-the-v5-tool", "probation boot staged file")
        out = con.run("fs", timeout=60)
        expect_in(out, "FS format v5 (migration deferred: probation, 1/3)", "probation boot fs")
        out = con.run("svc status", timeout=60)
        expect_in(out, "svc: fs format v5 (migration deferred: probation, 1/3)", "probation boot svc status")
        out = con.run("fs migrate CONFIRM", timeout=60)
        expect_in(out, "fs migrate: refused - an OTA trial boot is in progress", "probation boot fs migrate")
        con.run("write /var/migtest/probation.txt written-on-probation", timeout=60)
        power_off(con)
    write_bcb(disk, sim.SLOT_B, sim.SLOT_NONE, 0, 3)
    with QemuConsole(argv, log + ".probation2") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: fs: volume migrated in place from on-disk format 5 to 6 \(\d+ log records",
                              "confirmed boot: no migration line")
        out = con.run("cat /var/migtest/probation.txt", timeout=60)
        expect_in(out, "written-on-probation", "confirmed boot: probation write lost")
        out = con.run("cat /var/migtest/hello.txt", timeout=60)
        expect_in(out, "staged-by-the-v5-tool", "confirmed boot staged file")
        out = con.run("fs", timeout=60)
        expect_in(out, "FS format v6", "confirmed boot fs")
        power_off(con)


def run(kernel, log, cpu_args):
    probation_disk = os.environ.get("NEXUSAI_EFS2_PROBATION_DISK")
    if probation_disk:
        run_probation(kernel, log, cpu_args, Path(probation_disk))
    disk = Path(os.environ["NEXUSAI_EFS2_MIGRATION_DISK"])
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log + ".boot1") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: fs: volume migrated in place from on-disk format 5 to 6 \(\d+ log records",
                              "boot 1: no migration line")
        con.assert_not_transcript(r"MOUNT FAILED", "boot 1: mount failed")
        out = con.run("cat /var/migtest/hello.txt", timeout=60)
        expect_in(out, "staged-by-the-v5-tool", "boot 1 staged file")
        out = con.run("fs", timeout=60)
        expect_in(out, "FS mount=mounted", "boot 1 fs")
        con.run("write /var/migtest/after.txt written-after-migration", timeout=60)
        power_off(con)
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        con.assert_not_transcript(r"migrated in place", "boot 2 migrated again")
        out = con.run("cat /var/migtest/hello.txt", timeout=60)
        expect_in(out, "staged-by-the-v5-tool", "boot 2 staged file")
        out = con.run("cat /var/migtest/after.txt", timeout=60)
        expect_in(out, "written-after-migration", "boot 2 new file")
        power_off(con)
    # Damage the v6 superblock body (sector 0, region base 0 on a 64 MiB
    # image): the magic still reads, the HMAC no longer verifies.
    data = bytearray(disk.read_bytes())
    data[100] ^= 0x01
    disk.write_bytes(bytes(data))
    before = digest(disk)
    with QemuConsole(argv, log + ".boot3") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: fs: MOUNT FAILED \(superblock-hmac: corrupted\) - existing volume NOT formatted; PERSISTENCE OFF",
                              "boot 3: degraded line missing")
        out = con.run("fs", timeout=60)
        expect_in(out, "FS mount=DEGRADED persistence=off stage=superblock-hmac", "boot 3 fs")
        expect_in(out, "fs: PERSISTENCE OFF", "boot 3 prompt reminder")
        out = con.run("svc status", timeout=60)
        expect_in(out, "svc: fs persistence=OFF", "boot 3 svc status")
        out = con.run("cat /var/migtest/hello.txt", timeout=60)
        if "staged-by-the-v5-tool" in out:
            raise AssertionError("boot 3 read the unmounted volume")
        # degraded-review I-2 (2026-11-27): a save where the user would
        # believe data is kept is REFUSED, not acknowledged into RAM.
        out = con.run("write /var/ram-only.txt in-ram", timeout=60)
        expect_in(out, "refused - storage is OFF", "boot 3 /var write refused")
        out = con.run("rec create case1", timeout=60)
        expect_in(out, "rec: refused - storage is OFF", "boot 3 rec refused")
        # Degraded final review I-2 (2026-11-27): a pin saved into RAM says so.
        out = con.run("zt add " + "ab" * 32, timeout=60)
        expect_in(out, "zt add: ok - NOT SAVED", "boot 3 zt add says NOT SAVED")
        power_off(con)
    # degraded-review m-9 (2026-11-27): hashed AFTER the guest shut down, so
    # the deferred flushers and the power-off path are covered too.
    if digest(disk) != before:
        raise AssertionError("boot 3: the degraded boot (incl. its power-off) wrote to the unmounted volume")
    with QemuConsole(argv, log + ".boot3b") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: fs: MOUNT FAILED \(superblock-hmac", "boot 3b: still degraded")
        out = con.run("format fs CONFIRM", timeout=180)
        expect_in(out, "the volume that did not mount was formatted and is in use again", "boot 3b format")
        expect_in(out, "reboot REQUIRED", "boot 3b format says reboot required")
        if "did not reach the new volume" in out:
            raise AssertionError("boot 3b: the format's audit rows did not land")
        # Degraded final review m-1 (2026-11-27): the seed sidecar names the
        # new chain at once — the first command after the format sees a
        # verdict a power cut right now would leave (no stale sidecar).
        out = con.run("audit verify", timeout=120)
        expect_in(out, "audit: persisted chain OK", "boot 3b chain anchored right after the format")
        out = con.run("fs", timeout=60)
        expect_in(out, "FS mount=formatted-by-operator", "boot 3b fs after format")
        expect_in(out, "reboot REQUIRED", "boot 3b reminder")
        # degraded-review I-1: the new persisted chain exists at once.
        out = con.run("audit verify", timeout=120)
        expect_in(out, "audit: persisted records=", "boot 3b audit verify")
        expect_in(out, "links=ok", "boot 3b chain links")
        power_off(con)
    with QemuConsole(argv, log + ".boot4") as con:
        con.boot(timeout=300)
        con.assert_not_transcript(r"MOUNT FAILED", "boot 4 mount failed")
        out = con.run("fs", timeout=60)
        expect_in(out, "FS mount=mounted", "boot 4 fs")
        out = con.run("cat /var/migtest/hello.txt", timeout=60)
        if "staged-by-the-v5-tool" in out:
            raise AssertionError("boot 4: old file survived the operator format")
        # The first rows of the new chain say what happened (ids/counts).
        out = con.run("audit verify", timeout=120)
        expect_in(out, "links=ok", "boot 4 chain links")
        out = con.run("cat /var/log/audit.chain", timeout=120)
        expect_in(out, "existing_volume_formatted_by_operator_after_failed_mount", "boot 4: format row missing")
        expect_in(out, "persistence_off_session_ended", "boot 4: session row missing")
        power_off(con)
    print("efs2-migration: probation kept v5 writable, confirmed boot migrated; v5 migrated in place, degraded boot left the volume untouched, operator format resolved it",
          flush=True)
