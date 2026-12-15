"""test-ota-ab: OTA-8b multi-boot A/B harness (gap plan OTA-8, second half).

OTA-8a (tools/ota_skeleton_sim.py, merged/reviewed) is a pure-Python port of
the RK3588 skeleton's BCB decode/encode/choose() logic. QEMU never runs that
skeleton -- the kernel ELF boots directly against a raw disk image -- so
this module drives the simulator AS A SEPARATE SUBPROCESS, between
successive QEMU boots of the SAME disk image, to mutate the on-disk BCB
exactly as the real first-stage skeleton would between power cycles. This
is the first automated test to reboot the kernel at all, and the first to
exercise Probation, the production auto-confirm health gate, Reject/
abandon, Adopted, RolledBack, StagedNotArmed and NotChosen end to end
(`test-ota-delivery` never reboots). (No scenario here drives `ota
confirm` manually -- `force_confirm`'s operator-mode override path is
NOT exercised by this file; only the automatic health-gate confirm is.)

`-no-reboot` semantics determination (read before touching this file):
`tools/qemu_harness/harness.py`'s `qemu_virt_argv()` does NOT pass
`-no-reboot` -- that is deliberate for scenarios like `test-fault-response`
that need a GUEST-internal reboot (same QEMU process, RAM/.noinit intact)
to see a second boot banner on the same transcript. This scenario needs
the OPPOSITE: full teardown between boots so the disk file is free for
`ota_skeleton_sim.py` to mutate on the host side, including when the
KERNEL ITSELF triggers the reset (`fault::safe_reset`) at the end of
scenario (d)'s probation-deadline reject and scenario (e)'s simulated power
cut. So every boot in this file adds `-no-reboot` explicitly: any guest
PSCI SYSTEM_RESET then terminates the QEMU PROCESS instead of looping back
into the kernel, which this harness detects via `QemuConsole.wait_exit()`.
Each "boot" is therefore its own `QemuConsole` context manager, and the
disk file is mutated on the host (via `ota_skeleton_sim.py` as a
subprocess, direct sector reads/writes, or left untouched) strictly
between a `close()`/`wait_exit()` and the next `QemuConsole(...).boot()`.

Off-by-one correction to the plan's narrative for scenario (c): starting
from the default `tries_remaining=3`, `choose()` decrements tries on each
probationary boot (3 -> 2 -> 1 -> 0 over three calls); the FOURTH call is
the one that observes `tries == 0` and performs the rollback writeback
(clears `pending_slot`, `tries_remaining` stays 0). So this file calls
`ota_skeleton_sim.py hang <image> 4`, not 3.

Verdict/cause strings are the REAL ones read out of `src/main.rs` (verdict
labels: `nexusai: ota verdict=<name>`, underscore-separated, NOT
dash-separated as an earlier draft of the plan guessed) and
`src/kernel/ota_boot_reconcile.rs` (rollback `cause=` labels:
`tries_exhausted` / `fallback` / `bcb_reported_rollback`).

Required criteria in THIS build (derived from `ota_required_mask.rs`, not
guessed): `REQUIRED_MASK_ALWAYS` (fs_persistent, ota_state_persisted,
supervisor_clean, service_pump_live, audit_persist_ready) plus
`net_driver_up` (QEMU is not `soc-rk3588`, so `NIC_DRIVER_BUILT` is always
true here) -- `watchdog_armed` needs `hw-watchdog` (not built),
`sshd_listening` needs `ssh::transport_policy_ready()` (false on this
seeded-but-unprovisioned-SSH-key build, confirmed by the boot transcript's
"sshd initialized (listener gated by SSH key policy)"), and
`medical_listeners_bound` needs a medical feature (none built). So
`net_driver_up` is the criterion this file forces absent in scenarios (d)
and (e) -- `sshd_listening` would have been a silent no-op, since it was
never in the required mask to begin with (a real bug in an earlier draft
of this file, caught in review).

`NEXUSAI_OTA_PROBATION_STABLE_S` and `_DEADLINE_S` are BOTH shortened by
the `test-ota-ab` Make target (stable well below the deadline). Without
a short stable window the production auto-confirm path can never be
proven in this harness at all -- an earlier draft only shortened the
deadline, which means `evaluate()` always hits the deadline before
stability could ever be reached, so EVERY scenario would reject
regardless of health, and scenario (a)'s manual `ota confirm` was masking
that the auto-confirm path was completely untested. Scenario (a) now
waits out the real health-gate tick instead of calling `ota confirm`
manually, proving auto-confirm works end to end. Because the stable
window is now short, scenario (e) must force `net_driver_up` absent
BEFORE sending `ota reject`, or the health gate's own tick could
auto-confirm the candidate out from under the test in a race -- this file
does that.

Known discrepancies between the plan's narrative and the actual kernel,
found while building this file (reported, not silently patched -- see
task-8b-report.md for the full writeup):

  (d) health fail: `src/kernel/ota_probation.rs` has NO uart print at all
  on probation confirm/reject (no "ota: probation passed" / "ota: probation
  failed (timeout: sshd)" strings exist anywhere in the tree). The health
  gate's deadline-exceeded path is observable only indirectly: `ota
  probation` is polled to show the forced criterion as "missing" while
  probation is still active, then the deadline fires, `do_reject` ->
  `reject_and_reset` -> BCB `abandon()` -> state persist -> audit ->
  `fault::safe_reset(OtaRollback)` (printing "nexusai: safe-reset
  reason=ota-rollback"), which (with `-no-reboot`) ends the QEMU PROCESS.
  This file asserts on all of those observable signals, not on a
  probation-specific UART message that does not exist.

  (d) vs (e) -- now genuinely distinct branches: (d) runs
  `ota_skeleton_sim.py choose` once between the deadline-reject's process
  exit and the next boot (mirroring the real skeleton actually running
  again after the reset), which clears `pending_slot` in the BCB and
  reconciles to `RolledBack{cause=bcb_reported_rollback}` -- the full
  kernel-abandon -> skeleton-choose -> reconcile chain. (e) deliberately
  skips that `choose()` call (no skeleton ever runs again before the next
  kernel boot), so its BCB still shows `pending_slot` set with `tries=0`,
  which reconciles to `RolledBack{cause=tries_exhausted}` instead. An
  earlier draft of this file dropped the (d) `choose()` step, which made
  (d) and (e) assert the identical skeleton-less path and cover only one
  of the two branches twice.

  (e) power cut: `ota_probation::test_stop_after_persist()` only guards
  the REJECT path (`reject_and_reset`'s `STOP_AFTER_PERSIST` check), not a
  stage/install race -- it fires strictly AFTER both the BCB `abandon()`
  write and the `/ota/state.bin` persist have already landed, parking in
  a `wfe` loop instead of resetting. Tracing `ota_boot_reconcile::reconcile`
  by hand for that exact on-disk state gives
  `BootVerdict::RolledBack { cause: TriesExhausted }` on the next boot --
  the SAME verdict shape as scenario (d) (same `cause`, since (e) skips
  the extra `choose()` that would turn it into `bcb_reported_rollback`),
  NOT `StagedNotArmed` as an earlier draft of the plan assumed.
  `StagedNotArmed` requires the BCB to have NEVER received the staged
  version at all (a race in the INSTALL path, which THIS file's (h)
  scenario exercises directly by snapshotting/restoring the BCB sectors
  around a real install) -- `stop-after-persist` does not simulate that.
  This file asserts the verified real verdict and documents the mismatch
  rather than silently chasing the plan's guess. Concern for whoever owns
  `ota_probation.rs` (NOT fixed here -- production code, out of this
  task's scope): `test_stop_after_persist`'s own doc comment says it halts
  "before the BCB write"; the real code runs it on the REJECT path only,
  strictly AFTER every write (BCB abandon + state persist) has already
  landed. The doc comment and the code disagree.

  (h) StagedNotArmed and (i) Adopted were NOT exercised by an earlier
  draft of this file despite being claimed in this module's own docstring
  and the Makefile's target comment -- that was an overclaim, caught in
  review. Both are now exercised directly:
    - (h): snapshot the two BCB sectors (LBA 16382/16383) before an
      otherwise-normal `ota fetch`, let the fetch succeed (kernel state
      persists `PendingBoot` + the new candidate version), then RESTORE
      the pre-fetch BCB bytes -- reproducing "power cut between
      persisting PendingBoot and writing the BCB" without needing a new
      kernel-side hook.
    - (i): zero the EFS2 superblock sectors (just past the OTA window)
      on a disk whose BCB already shows a confirmed active slot --
      `fs.rs`'s `read_superblock` sees a bad magic, `mount_or_format`
      reformats, and the kernel's own persisted OTA state (which slot is
      active, the anti-rollback floor) is gone, while the BCB survives
      untouched. The kernel's state no longer agrees with the BCB, so
      `reconcile()` falls through to `Adopted`.

Minor, noted but not chased further in this harness:
  - The shared `NEXUSAI_OTA_PROBATION_DEADLINE_S=20` / `_STABLE_S=5`
    window is a flakiness risk on a slow/loaded CI runner (a stalled
    scheduler tick could blow either budget) -- if `test-ota-ab` ever
    flakes in CI, widen both before touching the scenario logic.
  - The `ota_ab_*` fixtures use `target='host-test'` (matching the
    existing `ota2_*` fixture convention they were cloned from), not the
    `docs/superpowers/plans/...` OTA-9 plan's `qemu-virt` target string.
    Flagged for whoever picks up OTA-9: if that task's target-check
    lands, it will need to either accept `host-test` here too or this
    file's fixtures will need re-signing. Not fixed here -- out of
    OTA-8b's scope.
  - `test-ota-ab` is not yet wired into any CI workflow (`.github/
    workflows/ci.yml` et al.) -- it is a `make`-only target today, same
    as `test-ota-delivery` was before its own CI wiring landed. Follow-up,
    not this task's scope.

IMPORTANT -- a real, previously undiscovered bug, found while building
this harness and NOT patched (out of this task's scope; see
task-8b-report.md and docs/PRODUCTION_READINESS.md for the tracked
writeup): `src/kernel/cpufeatures.rs`'s `sha256()` dispatches to EITHER
`sha256_hw()` (ARM SHA2-NEON, selected when `FEAT_SHA2` is detected --
true under QEMU `-cpu max`) OR `sha256_sw()` (the portable fallback) --
and BOTH copy at most `min(input.len(), 1900)` bytes into a fixed
2048-byte stack buffer before hashing, UNCONDITIONALLY, regardless of
which path is taken. This is not a hardware-path-specific defect: reading
`sha256_sw()` line by line shows the identical `1900`/`2048` truncation.
`hmac_sha256()` has the same class of bug on its own, separate 2048-byte
buffer: its inner buffer could hold up to 1984 payload bytes, but it then
calls the same capped `sha256()` over `64 + payload_len` bytes, so the
EFFECTIVE truncation cap is lower than the raw buffer size suggests --
roughly 1836 payload bytes (`1900 - 64`), not ~1984. `ota_doorbell::
verify_readback` calls `cpufeatures::sha256` on the just-written candidate
image, so any OTA image over 1900 bytes deterministically fails "post-write
readback digest mismatch" the first time it is actually pushed through the
full write+verify path -- confirmed by direct repro on the hardware
(`sha256_hw`) path, which is what QEMU `-cpu max` always selects: on-disk
bytes verified byte-identical to the source image (only the recomputed
digest was wrong), and the failure threshold binary-searched to between
1024 B (passes) and 2048 B (fails). The software (`sha256_sw`) path's
identical `1900`/`2048` truncation was confirmed by reading its source
directly, not by an independent binary search on that path.
This does NOT affect TLS/audit/filesystem/sshd, which all use the separate,
correct `crypto::sha256` (the real `sha2` crate) -- only call sites that
go through `cpufeatures::sha256`/`sha256_hw`/`sha256_sw`/`hmac_sha256`
directly. To keep this harness exercising the real multi-boot state
machine instead of this unrelated bug, every fetch below uses
`tests/fixtures/ota/ota_ab_v{5,7,8}_ed25519.nxota` over `ota_ab_image.bin`
(512 bytes, well under the 1900-byte cliff) -- new fixtures signed with
the SAME already-committed OTA-2 dev key (seed 0404...04, key_id 0xD604,
`ota2_fixture.pub`) rather than reusing the existing
`ota2_v{5,7,8}_ed25519.nxota` artifacts, which are signed over the
4096-byte `ota2_image.bin` and trip the bug every time.
"""
import os
import pathlib
import shutil
import subprocess
import sys
import time

from harness import QemuConsole, qemu_virt_argv

REPO = pathlib.Path(__file__).resolve().parents[3]
SIM = str(REPO / "tools" / "ota_skeleton_sim.py")
CHECK_BCB = str(REPO / "tools" / "check_ota_bcb.py")
FIXTURES = REPO / "tests" / "fixtures" / "ota"

SECTOR = 512
# Mirrors tools/ota_skeleton_sim.py's BCB_LBA/BCB_MIRROR_LBA (16383/16382):
# the two mirrored BCB copies, lowest LBA first so a 2-sector read/write
# covers both in one go.
BCB_SNAPSHOT_BASE_LBA = 16382
BCB_SNAPSHOT_SECTORS = 2
# Mirrors ota_doorbell_plan.rs's OTA_WINDOW_HI_LBA (72 MiB) -- the first
# LBA an EFS2 region may start at on a shared device, and where this
# repo's 256 MiB scratch disks (well above the 72 MiB + MIN_REGION_SECTORS
# threshold) actually mount. Only the superblock's SB_SECTORS (8, from
# fs.rs) need zeroing to force a reformat; zeroing the whole region is not
# necessary.
EFS2_WINDOW_HI_LBA = 147456
EFS2_SB_SECTORS = 8


def _sim(*args):
    out = subprocess.run([sys.executable, SIM, *args], capture_output=True, text=True)
    if out.returncode != 0:
        raise AssertionError(f"ota_skeleton_sim.py {' '.join(args)} failed: "
                              f"rc={out.returncode}\nstdout={out.stdout}\nstderr={out.stderr}")
    return out.stdout


def _check_bcb(disk, *args):
    rc = subprocess.run([sys.executable, CHECK_BCB, disk, *args]).returncode
    return rc


def _fresh_disk(state_dir, name, size_mib):
    disk = os.path.join(state_dir, name)
    with open(disk, "wb") as fh:
        fh.truncate(size_mib * 1024 * 1024)
    return disk


def _copy_disk(src, dst):
    shutil.copy(src, dst)
    return dst


def _read_sectors(disk, base_lba, count):
    with open(disk, "rb") as fh:
        fh.seek(base_lba * SECTOR)
        return fh.read(count * SECTOR)


def _write_sectors(disk, base_lba, data):
    with open(disk, "r+b") as fh:
        fh.seek(base_lba * SECTOR)
        fh.write(data)
        fh.flush()


def _zero_efs2_superblock(disk):
    """Corrupts just the EFS2 superblock (not the whole region -- cheap and
    sufficient): `fs.rs`'s `read_superblock` rejects an all-zero magic,
    `try_mount` fails, and `set_backend`'s `VirtioBlk` arm falls back to
    `mount_or_format`, which reformats -- discarding whatever was
    persisted (including `/ota/state.bin`) without touching the BCB
    window at all (LBA 16382 is far below `EFS2_WINDOW_HI_LBA`)."""
    _write_sectors(disk, EFS2_WINDOW_HI_LBA, b"\x00" * (EFS2_SB_SECTORS * SECTOR))


def _copy_fixture(served_dir, name):
    shutil.copy(str(FIXTURES / name), served_dir)


def _serve_dir(served_dir):
    import functools
    import http.server
    import threading

    class _Quiet(http.server.SimpleHTTPRequestHandler):
        def log_message(self, fmt, *args):
            pass

    handler = functools.partial(_Quiet, directory=served_dir)
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    port = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return httpd, port


def _fetch_line(port, artifact_name, image_name="ota_ab_image.bin"):
    return f"ota fetch 10.0.2.2 {port} /{artifact_name} /{image_name}"


def _poll_ota_status(con, pattern, timeout, poll_interval=2.0):
    """`do_confirm()`/the health-gate tick print NOTHING to the UART on
    their own (see module doc: no probation-specific message exists at
    all) -- the only way to observe an asynchronous confirm/reject is to
    repeatedly RE-ASK via `ota status`. `QemuConsole.run()` sends its
    command exactly once and then waits for a match in the transcript; it
    does not re-send, so a single `con.run("ota status", expect=...)`
    call only ever samples one instant and will time out if confirm
    hasn't landed in that exact instant (found by this fix's first
    verification run: scenario (a) timed out this way). This polls by
    re-sending `ota status` every `poll_interval` seconds until `pattern`
    matches or the overall `timeout` elapses."""
    import re
    deadline = time.monotonic() + timeout
    last = ""
    while True:
        last = con.run("ota status", timeout=min(30.0, max(5.0, timeout)))
        if re.search(pattern, last):
            return last
        if time.monotonic() >= deadline:
            raise AssertionError(
                f"timed out after {timeout}s polling 'ota status' for /{pattern}/; "
                f"last response: {last!r}")
        time.sleep(poll_interval)


def _qemu_virt_argv_net(kernel, cpu_args, disk):
    return qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-no-reboot",
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", "user,id=net0",
    ])


def _qemu_virt_argv_noreboot(kernel, cpu_args, disk):
    """No EXPLICIT net device is added here, but QEMU's `-M virt` still
    attaches its own default user-mode NIC when none is given on the
    command line (confirmed empirically: boot2 transcripts in every
    scenario below show "dhcp lease acquired" despite no `-device
    virtio-net-pci`/`-netdev` in this argv) -- an earlier draft of this
    docstring wrongly claimed "no net device" outright. This helper is
    kept distinct from `_qemu_virt_argv_net` only because it does not
    explicitly serve the HTTP fixture port; it is NOT network-isolated."""
    return qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-no-reboot",
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])


def scenario_a(kernel, log, cpu_args, state_dir, served_dir, port):
    """(a) Happy path, auto-confirm: install v7, skeleton choose()s it once
    (probation, tries 3->2), boot into probation, and WAIT for the
    production health gate to auto-confirm on its own (short stable
    window from the Makefile) rather than driving `ota confirm` manually
    -- proving the real auto-confirm path, not just the operator-mode
    manual override. Verify the BCB settles to active=B/pending=none and
    the floor reads 7."""
    disk = _fresh_disk(state_dir, "ota-ab-a.img", 256)
    with QemuConsole(_qemu_virt_argv_net(kernel, cpu_args, disk), log + ".a.boot1") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run(_fetch_line(port, "ota_ab_v7_ed25519.nxota"),
                expect=r"ota: candidate staged slot=B version=7", timeout=120)
        con.run("ota status", expect=r"OTA stage=pending-boot", timeout=30)
    rc = _check_bcb(disk, "--expect-pending", "1", "--expect-tries", "3", "--expect-version-b", "7")
    assert rc == 0, "(a) after install: BCB must show pending=B tries=3 version_b=7"

    _sim("choose", disk)  # tries 3 -> 2, probationary

    with QemuConsole(_qemu_virt_argv_noreboot(kernel, cpu_args, disk), log + ".a.boot2") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: ota verdict=probation slot=1 version=7 tries_left=2",
                              "(a) boot2 must reconcile to Probation{slot=B,version=7,tries_left=2}")
        # No `ota test fail ...` here and no manual `ota confirm` -- every
        # required criterion is naturally satisfiable in this build
        # (fs_persistent/ota_state_persisted/supervisor_clean/
        # service_pump_live/audit_persist_ready/net_driver_up), so the
        # health-gate tick confirms on its own once the short stable
        # window elapses. Poll rather than a single fixed sleep: the tick
        # runs at ~1 Hz and the exact tick alignment is not worth pinning.
        _poll_ota_status(con, r"OTA stage=confirmed active=1 pending=0 floor=7", timeout=60)
    rc = _check_bcb(disk, "--expect-active", "1", "--expect-pending", "255")
    assert rc == 0, "(a) after auto-confirm: BCB must show active=B, pending=none"
    return disk


def scenario_b(kernel, log, cpu_args, state_dir, served_dir, port, disk_from_a):
    """(b) Downgrade: on the SAME disk/boot state (a) left behind (active=B
    v7, floor=7), `ota install`-equivalent (`ota fetch`) a v5 artifact must
    be refused by the version floor, and the BCB must be byte-for-byte
    unchanged."""
    disk = disk_from_a
    before = _sim("show", disk)
    with QemuConsole(_qemu_virt_argv_net(kernel, cpu_args, disk), log + ".b.boot1") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run(_fetch_line(port, "ota_ab_v5_ed25519.nxota"),
                expect=r"ota install: failed|ota fetch: failed", timeout=120)
        # The specific floor-rejection reason (ota_doorbell.rs's
        # `ota_error_reason(OtaError::RollbackRejected)`), not just the
        # generic wrapper string -- an earlier draft of this assertion
        # only checked "artifact verification failed", which is also what
        # EVERY other verify_artifact failure (bad signature, digest
        # mismatch, untrusted key, ...) prints, so it proved nothing
        # downgrade-specific.
        con.assert_transcript(
            r"ota doorbell: verify_artifact rejected \(manifest version below anti-rollback floor\)",
            "(b) a v5 artifact over a v7 floor must be refused specifically for the anti-rollback floor")
    after = _sim("show", disk)
    assert before == after, "(b) a refused downgrade must leave the BCB completely unchanged"


def scenario_c(kernel, log, cpu_args, state_dir, served_dir, port):
    """(c) Tries exhausted, corrected count: `hang <image> 4` (NOT 3, see
    module doc) brings tries 3->2->1->0 across three choose() calls, and
    the fourth observes tries==0 and performs the rollback writeback.
    Boot 2 must reconcile to RolledBack{cause=bcb_reported_rollback} (NOT
    tries_exhausted -- QEMU has no skeleton measured-boot handoff, so
    `ota_boot_reconcile::reconcile` cannot disambiguate "candidate on its
    last try" from "candidate already abandoned": with `booted=None` it
    takes the branch that reports BcbReportedRollback, verified by reading
    `ota_boot_reconcile.rs`'s final `BootVerdict::RolledBack` arm in the
    no-handoff branch), and the anti-rollback floor must be UNCHANGED at 1
    (a rolled-back candidate must never raise it -- asserted directly via
    the printed `floor=` field, not merely inferred from a re-install
    succeeding, since a v7 re-install would succeed whether the floor
    stayed at 1 or had wrongly been raised to 7). Then install v7 again
    onto the now-clear BCB and confirm it is accepted."""
    disk = _fresh_disk(state_dir, "ota-ab-c.img", 256)
    with QemuConsole(_qemu_virt_argv_net(kernel, cpu_args, disk), log + ".c.boot1") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run(_fetch_line(port, "ota_ab_v7_ed25519.nxota"),
                expect=r"ota: candidate staged slot=B version=7", timeout=120)
    rc = _check_bcb(disk, "--expect-pending", "1", "--expect-tries", "3")
    assert rc == 0, "(c) after install: BCB must show pending=B tries=3"

    hang_out = _sim("hang", disk, "4")
    assert "rolled_back=true after 4 attempt(s)" in hang_out, \
        f"(c) hang 4 must report terminal rollback; got:\n{hang_out}"

    with QemuConsole(_qemu_virt_argv_noreboot(kernel, cpu_args, disk), log + ".c.boot2") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: ota verdict=rolled_back active=0 abandoned_slot=1 "
                              r"abandoned_version=7 cause=bcb_reported_rollback",
                              "(c) boot2 after tries exhaustion must reconcile to RolledBack "
                              "{active=A, abandoned_slot=B, abandoned_version=7, "
                              "cause=bcb_reported_rollback}")
        # Corrected expected value (verified against the real transcript,
        # not guessed): `adopt_boot_verdict`'s `RolledBack` arm calls
        # `trigger_rollback()`, which leaves `OtaStage::RolledBack`
        # ("rolled-back"), not `Idle` -- an earlier draft of this assertion
        # wrongly expected "idle". The floor must read 1 (unchanged from
        # the initial build) -- a rollback must never raise it.
        con.run("ota status", expect=r"OTA stage=rolled-back active=0 pending=0 floor=1", timeout=30)

    with QemuConsole(_qemu_virt_argv_net(kernel, cpu_args, disk), log + ".c.boot3") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run(_fetch_line(port, "ota_ab_v7_ed25519.nxota"),
                expect=r"ota: candidate staged slot=B version=7", timeout=120)
    rc = _check_bcb(disk, "--expect-pending", "1", "--expect-tries", "3", "--expect-version-b", "7")
    assert rc == 0, "(c) re-install after rollback must be accepted (BCB pending=B tries=3 v7)"


def scenario_f(kernel, log, cpu_args, state_dir, served_dir, port):
    """(f) Legacy volume: a 64 MiB disk is too small for the 72 MiB OTA
    window plus a minimum-size EFS2 region (`efs2_base_for_shared_disk`
    returns 0 for any capacity < OTA_WINDOW_HI_LBA + MIN_REGION_SECTORS,
    which this disk is), so the FIRST boot's own format-on-mount logic
    mounts EFS2 at LBA 0 covering the whole disk -- no manual pre-staging
    tool is needed. `ota fetch` must then be refused with the window-
    overlap message."""
    disk = _fresh_disk(state_dir, "ota-ab-f.img", 64)
    with QemuConsole(_qemu_virt_argv_net(kernel, cpu_args, disk), log + ".f.boot1") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run(_fetch_line(port, "ota_ab_v7_ed25519.nxota"), expect=r"ota fetch: failed", timeout=120)
        con.assert_transcript(
            r"OTA window overlaps the mounted filesystem on this disk \(use a >=128 MiB disk\)",
            "(f) a 64 MiB disk must refuse ota fetch with the window-overlap message")


def scenario_g(kernel, log, cpu_args, state_dir, served_dir, port):
    """(g) Plain reboot without the sim: stage a candidate (BCB pending=B,
    tries still TRIES_DEFAULT=3 -- nothing ever decremented it, since no
    real or simulated skeleton choose() ran), then reboot directly. Boot 2
    must reconcile to NotChosen. `ota_boot_reconcile::reconcile`'s
    `NotChosen` arm fires purely off `tries_remaining == TRIES_DEFAULT`
    with `has_pending`, with NO adoption/confirm side effect --
    `adopt_boot_verdict`'s `NotChosen` arm calls `cancel_pending_boot()`,
    which settles `OtaStage::PendingBoot` into `OtaStage::Failed`
    ("failed"), never into `Confirmed`. (Corrected expected value, verified
    against the real transcript: an earlier draft of this assertion wrongly
    expected the stage to still read "pending-boot".) The BCB itself is
    untouched by `NotChosen` (nothing a kernel-side verdict does writes the
    BCB) -- confirmed directly via `check_ota_bcb.py`, not merely inferred."""
    disk = _fresh_disk(state_dir, "ota-ab-g.img", 256)
    with QemuConsole(_qemu_virt_argv_net(kernel, cpu_args, disk), log + ".g.boot1") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run(_fetch_line(port, "ota_ab_v7_ed25519.nxota"),
                expect=r"ota: candidate staged slot=B version=7", timeout=120)
    rc = _check_bcb(disk, "--expect-pending", "1", "--expect-tries", "3")
    assert rc == 0, "(g) after install, before any choose(): BCB must still show tries=TRIES_DEFAULT=3"

    with QemuConsole(_qemu_virt_argv_noreboot(kernel, cpu_args, disk), log + ".g.boot2") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: ota verdict=not_chosen",
                              "(g) boot2 without any choose() must reconcile to NotChosen")
        con.run("ota status", expect=r"OTA stage=failed", timeout=30)
    rc = _check_bcb(disk, "--expect-active", "0", "--expect-pending", "1", "--expect-tries", "3")
    assert rc == 0, "(g) NotChosen must not touch the BCB at all (still active=A pending=B tries=3)"


def scenario_d(kernel_hooks, log, cpu_args, state_dir, served_dir, port):
    """(d) Health fail -- built against the `ota-test-hooks` kernel with a
    short `NEXUSAI_OTA_PROBATION_DEADLINE_S`. Stage+choose to reach
    Probation, force `net_driver_up` permanently absent (the REQUIRED
    criterion in this build an earlier draft wrongly used `sshd_listening`
    for, which is not required here at all and made the forced-fail call a
    silent no-op -- see module doc), confirm via `ota probation` that it
    is listed as missing while probation is still active, then wait past
    the deadline. See module doc: there is no probation-specific UART
    message anywhere in the tree, so this asserts on the REAL observable
    signals -- the deadline-triggered reject prints
    "nexusai: safe-reset reason=ota-rollback" and (under `-no-reboot`)
    ends the QEMU PROCESS -- then runs a real skeleton `choose()` before
    the next boot (unlike (e), see module doc) and asserts the resulting
    `BootVerdict::RolledBack{cause=bcb_reported_rollback}`."""
    disk = _fresh_disk(state_dir, "ota-ab-d.img", 256)
    with QemuConsole(_qemu_virt_argv_net(kernel_hooks, cpu_args, disk), log + ".d.boot1") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run(_fetch_line(port, "ota_ab_v7_ed25519.nxota"),
                expect=r"ota: candidate staged slot=B version=7", timeout=120)

    _sim("choose", disk)  # tries 3 -> 2, probationary

    with QemuConsole(_qemu_virt_argv_noreboot(kernel_hooks, cpu_args, disk), log + ".d.boot2") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: ota verdict=probation slot=1 version=7 tries_left=2",
                              "(d) boot2 must reconcile to Probation before the health-fail hook fires")
        con.run("ota test fail net_driver_up", expect=r"ota test fail: criterion forced absent",
                timeout=30)
        con.run("ota probation", expect=r"ota probation:   net_driver_up = missing", timeout=30)
        # Deadline is short (build-time NEXUSAI_OTA_PROBATION_DEADLINE_S);
        # the health-gate tick task runs at ~1 Hz and will reject on its
        # own once the deadline elapses -- no further console command
        # needed. The reject resets the board; under -no-reboot that ends
        # this QEMU process. Allow generous margin over the deadline.
        con.wait_transcript(r"nexusai: safe-reset reason=ota-rollback", timeout=90)
        rc = con.wait_exit(timeout=30)
        assert rc == 0, f"(d) QEMU must exit cleanly (PSCI reset under -no-reboot) after the " \
                         f"probation deadline rejects the candidate; got rc={rc}"

    # Unlike (e): run a real skeleton choose() against the now-abandoned
    # BCB (pending=B tries=0, per reject_and_reset's abandon()) before the
    # next boot -- this clears pending_slot, exercising the full
    # kernel-abandon -> skeleton-choose -> reconcile chain end to end, and
    # changes the resulting cause to bcb_reported_rollback (see module
    # doc for the (d)-vs-(e) derivation).
    choose_out = _sim("choose", disk)
    assert "rolled_back=true" in choose_out, \
        f"(d) the post-reject choose() must itself observe the rollback; got:\n{choose_out}"

    with QemuConsole(_qemu_virt_argv_noreboot(kernel_hooks, cpu_args, disk), log + ".d.boot3") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: ota verdict=rolled_back active=0 abandoned_slot=1 "
                              r"abandoned_version=7 cause=bcb_reported_rollback",
                              "(d) boot3, after the post-reject skeleton choose(), must reconcile to "
                              "RolledBack{cause=bcb_reported_rollback} (not tries_exhausted -- that's "
                              "scenario (e)'s branch, which skips this choose() call)")


def scenario_e(kernel_hooks, log, cpu_args, state_dir, served_dir, port):
    """(e) Power cut -- `ota test stop-after-persist` arms a hook that
    halts `reject_and_reset` in a `wfe` loop AFTER the BCB abandon() write
    and the /ota/state.bin persist have both already landed, but BEFORE
    the actual reset. Because the stable window is now short enough for
    the health gate to auto-confirm on its own (scenario (a)), this
    scenario must ALSO force `net_driver_up` absent before sending `ota
    reject`, or the health-gate tick could confirm the candidate out from
    under the manual reject in a race. After arming the hook and sending
    `ota reject`, this asserts QEMU is STILL RUNNING (the process has not
    exited) before proceeding -- proving the hook actually parked the
    kernel in its `wfe` loop rather than being a silent no-op that let the
    reject run straight through to a real reset. Only then does this
    harness kill the QEMU process itself to simulate the power cut (per
    the task brief's explicit allowance). See module doc for why the
    resulting verdict is RolledBack{cause=tries_exhausted}, not
    StagedNotArmed as an earlier draft of the plan assumed, and for a
    documented concern about `test_stop_after_persist`'s doc comment
    disagreeing with its own code."""
    disk = _fresh_disk(state_dir, "ota-ab-e.img", 256)
    with QemuConsole(_qemu_virt_argv_net(kernel_hooks, cpu_args, disk), log + ".e.boot1") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run(_fetch_line(port, "ota_ab_v7_ed25519.nxota"),
                expect=r"ota: candidate staged slot=B version=7", timeout=120)

    _sim("choose", disk)  # tries 3 -> 2, probationary

    with QemuConsole(_qemu_virt_argv_noreboot(kernel_hooks, cpu_args, disk), log + ".e.boot2") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: ota verdict=probation slot=1 version=7 tries_left=2",
                              "(e) boot2 must reconcile to Probation before arming the power-cut hook")
        # Must come before `ota reject`: with the short stable window the
        # health gate could otherwise auto-confirm this candidate first.
        con.run("ota test fail net_driver_up", expect=r"ota test fail: criterion forced absent",
                timeout=30)
        con.run("ota test stop-after-persist", expect=r"ota test stop-after-persist: armed",
                timeout=30)
        con.send_line("ota reject")
        # force_reject() runs abandon_pending_bcb() + the state persist,
        # hits the armed hook, and parks in a wfe loop -- it never prints
        # "ota reject: rejected" (force_reject never returns Ok on a real
        # reject) and never resets. Give the write/persist/flush a little
        # real time to land.
        time.sleep(3)
        # Prove the hook actually held the process (not a no-op): if
        # `stop-after-persist` had done nothing, `ota reject` would have
        # run straight through to `fault::safe_reset`, and under
        # `-no-reboot` the QEMU process would already have exited by now.
        rc = con._proc.poll()
        assert rc is None, (
            f"(e) QEMU must still be running after 'ota reject' + the stop-after-persist hook -- "
            f"the hook was supposed to park the kernel in a wfe loop before any reset, but the "
            f"process already exited (rc={rc}), which would mean the hook is a silent no-op"
        )
        # con.close() terminates the process (SIGTERM then SIGKILL) --
        # exactly the ungraceful interruption this scenario is simulating.

    with QemuConsole(_qemu_virt_argv_noreboot(kernel_hooks, cpu_args, disk), log + ".e.boot3") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: ota verdict=rolled_back active=0 abandoned_slot=1 "
                              r"abandoned_version=7 cause=tries_exhausted",
                              "(e) boot3 after the simulated power cut must reconcile to RolledBack "
                              "{cause=tries_exhausted} -- see module doc for why this is NOT "
                              "StagedNotArmed")


def scenario_h(kernel, log, cpu_args, state_dir, served_dir, port, disk_from_a):
    """(h) StagedNotArmed: on a COPY of (a)'s confirmed disk (active=B v7,
    floor=7), snapshot the two BCB sectors (LBA 16382/16383) BEFORE an
    otherwise-ordinary `ota fetch` of v8 (candidate slot = the other slot,
    A). The fetch succeeds normally: the kernel persists `PendingBoot` +
    candidate=A + pending_version=8 to `/ota/state.bin` BEFORE the doorbell
    writes the BCB. This harness then RESTORES the pre-fetch BCB bytes,
    reproducing exactly "power cut between persisting PendingBoot and
    writing the BCB" (`ota_doorbell.rs`'s own `StagedNotArmed` doc comment)
    without needing a new kernel-side hook. The next boot must reconcile
    to `StagedNotArmed` (kernel thinks a candidate is pending at version 8,
    but the BCB's slot-A version is still 1, the pre-fetch value) and
    `adopt_boot_verdict`'s shared `StagedNotArmed | NotChosen | BcbInvalid`
    arm cancels it into `OtaStage::Failed`, same as scenario (g)."""
    disk = os.path.join(state_dir, "ota-ab-h.img")
    _copy_disk(disk_from_a, disk)
    snapshot = _read_sectors(disk, BCB_SNAPSHOT_BASE_LBA, BCB_SNAPSHOT_SECTORS)

    with QemuConsole(_qemu_virt_argv_net(kernel, cpu_args, disk), log + ".h.boot1") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run(_fetch_line(port, "ota_ab_v8_ed25519.nxota"),
                expect=r"ota: candidate staged slot=A version=8", timeout=120)

    _write_sectors(disk, BCB_SNAPSHOT_BASE_LBA, snapshot)

    with QemuConsole(_qemu_virt_argv_noreboot(kernel, cpu_args, disk), log + ".h.boot2") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: ota verdict=staged_not_armed",
                              "(h) a BCB restored to its pre-fetch bytes after a successful install "
                              "must reconcile to StagedNotArmed")
        con.run("ota status", expect=r"OTA stage=failed", timeout=30)


def scenario_i(kernel, log, cpu_args, state_dir, served_dir, port, disk_from_a):
    """(i) Adopted: on a COPY of (a)'s confirmed disk (BCB active=B v7),
    zero the EFS2 superblock sectors (just past the OTA window, far from
    the BCB) so the next boot's `fs.rs::try_mount` sees a bad magic and
    `mount_or_format` reformats -- discarding the kernel's own persisted
    OTA state (which slot is active, the anti-rollback floor) while the
    BCB itself is completely untouched. The kernel then boots with no
    memory of ever having confirmed anything, disagreeing with the BCB's
    active=B/floor=7, so `reconcile()` falls through to
    `Adopted{active=1, floor=7}` -- the BCB is the source of truth the
    kernel catches up to."""
    disk = os.path.join(state_dir, "ota-ab-i.img")
    _copy_disk(disk_from_a, disk)
    _zero_efs2_superblock(disk)

    with QemuConsole(_qemu_virt_argv_noreboot(kernel, cpu_args, disk), log + ".i.boot1") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"nexusai: ota verdict=adopted active=1 floor=7",
                              "(i) a reformatted (state-amnesiac) kernel booting a disk whose BCB "
                              "already shows active=B/floor=7 must reconcile to Adopted{active=1,"
                              "floor=7}")


def run(kernel, log, cpu_args):
    state_dir = os.path.join(REPO, ".state")
    os.makedirs(state_dir, exist_ok=True)
    served = os.path.join(state_dir, "ota-ab-served")
    os.makedirs(served, exist_ok=True)
    for name in ("ota_ab_v5_ed25519.nxota", "ota_ab_v7_ed25519.nxota", "ota_ab_v8_ed25519.nxota",
                 "ota_ab_image.bin"):
        _copy_fixture(served, name)

    httpd, port = _serve_dir(served)
    try:
        failures = []

        def guarded(name, fn, *args):
            try:
                return fn(*args)
            except AssertionError as exc:
                failures.append(f"scenario {name}: {exc}")
                return None
            except Exception as exc:  # harness/infra error -- still attribute it
                failures.append(f"scenario {name}: unexpected {type(exc).__name__}: {exc}")
                return None

        disk_a = guarded("a", scenario_a, kernel, log, cpu_args, state_dir, served, port)
        if disk_a is not None:
            guarded("b", scenario_b, kernel, log, cpu_args, state_dir, served, port, disk_a)
            guarded("h", scenario_h, kernel, log, cpu_args, state_dir, served, port, disk_a)
            guarded("i", scenario_i, kernel, log, cpu_args, state_dir, served, port, disk_a)
        guarded("c", scenario_c, kernel, log, cpu_args, state_dir, served, port)
        guarded("f", scenario_f, kernel, log, cpu_args, state_dir, served, port)
        guarded("g", scenario_g, kernel, log, cpu_args, state_dir, served, port)

        # (d) and (e) need the ota-test-hooks feature; run_scenario.py's
        # --kernel is shared across every sub-case in THIS harness (per
        # the Makefile's single-build-covers-everything decision -- see
        # task-8b-report.md), so `kernel` here is already the
        # ota-test-hooks build when invoked from `make test-ota-ab`.
        guarded("d", scenario_d, kernel, log, cpu_args, state_dir, served, port)
        guarded("e", scenario_e, kernel, log, cpu_args, state_dir, served, port)

        if failures:
            raise AssertionError("ota_ab: " + str(len(failures)) + " scenario(s) failed:\n" +
                                  "\n".join(failures))
    finally:
        httpd.shutdown()
        shutil.rmtree(served, ignore_errors=True)
