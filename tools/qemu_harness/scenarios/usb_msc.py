"""test-usb-msc: the USB read-only drive above the driver (2026-11-21).

Spec: docs/superpowers/specs/2026-11-21-usb-readonly-drive-design.md;
plan: docs/superpowers/plans/2026-11-21-usb-readonly-drive.md Tasks 6-7.

One boot (fresh virtio disk, provisioned FS key, kernel built with
`usb-mtp`).  QEMU cannot be a USB device, so the PC side is the in-kernel
loopback `usb share selftest msc`: it plays a Bulk-Only host through exactly
the `usb_msc_transport` calls the DWC3 gadget makes (31-byte CBWs into
`on_bulk_out`, data and CSW out of `next_in`, ClearFeature / reset recovery
through `clear_stall_ep` / `mass_storage_reset`) and prints what the host
saw as `msc-selftest: <check> ...` lines.

Task 6 groups:
1. before sign-in: TEST UNIT READY -> medium-absent;
2. after an encrypted sign-in: becoming-ready (AE-2 tags being prepared),
   then medium-changed (unit attention), then ready; INQUIRY vendor
   NexusAI; READ CAPACITY > 0 sectors; MODE SENSE write-protect bit;
3. WRITE(10) -> write-protected, and the released file's sha256 is
   unchanged.
Fix round 1 (task review):
- finding 3: the group-2 sequence is deterministic — the first selftest
  (no session) attaches the loopback as the next session's host, and
  `tick` leaves that session's preparation to it; the scenario now waits
  3 s after the sign-in to prove no wall-clock window is involved;
- finding 1: in a plain `home` session, read every sector, add a recording
  that lists before /export/scan1, `usb share refresh`, read every sector
  again -> exactly one `object_read` row per file (the new one included):
  ids stay bound to their path across re-presentations.
Task 7 groups (2026-11-21), on the lines the loopback prints while it reads
the volume like a PC (boot region, root directory, the file clusters):
4. boot sector `EXFAT` with a valid boot checksum and an identical backup
   region, the root directory lists `scan1.zip` (parsed here from the
   dumped sectors, independently of the kernel), and the zip read through
   its MSC clusters decrypts with pyzipper to the original bytes;
5. exactly one `object_read` row for the file after two full reads;
6. `rec export` of a second file mid-session -> medium-absent, then a new
   volume serial, and `scan2.zip` appears (and decrypts);
7. `usb share stop` during a multi-sector READ (`selftest msc hold` /
   `resume`) -> nothing more served, CSW status 1, medium-absent (Review
   Focus 4);
8. `usb export scope home` while encrypted -> needs plain mode;
9. empty scope: `rec unexport` of both mid-session -> a valid volume with
   no files (Review Focus 5);
10. plain + home + admin: `rec/scan1` visible, no `etc`, no `var/log`; a
    scope change during that session -> Busy; a Clinician sign-in under
    `home` sees only the released files.
"""
import hashlib
import os
import re
import struct
import subprocess
import sys
import time

from harness import PROMPT, QemuConsole, qemu_virt_argv
from user_helpers import log_tail, secret_from

_MARK = [0]


def _object_reads(con):
    """(seq, target, kind and size) of every `object_read` row in the tail of audit.log
    (`log show event`, last 4 KiB — run right after the reads it checks;
    read to a unique sentinel because rows may contain anything)."""
    _MARK[0] += 1
    mark = f"EVEND{_MARK[0]:04d}x{os.getpid()}"
    start = len(con.transcript())
    con.send_line("log show event 200")
    con.send_line(f"echo {mark}")
    con.expect(rf"(?m)^{mark}\s*$", 120)
    con.expect(PROMPT, 60)
    out = con.transcript()[start:]
    rows = set(re.findall(r"seq=(\d+) \S+ \S+ action=object_read target=(\S+) outcome=\S+ reason=(\S+?)/via:", out))
    return {(int(q), t, d) for q, t, d in rows}

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

ADMIN_PW = "Adm1nPassw0rd!"
NURSE_PW = "Nurs3Passw0rd!"
SLOW = 300  # PBKDF2 600k iterations under TCG
CONTENT = "NexusAI MSC scenario recording 0123456789"
PASS_RE = r"usb: share passphrase \(secret, shown once\): ([0-9a-hjkmnp-tv-z]{5}(?:-[0-9a-hjkmnp-tv-z]{5}){5})"

FORBIDDEN = [ADMIN_PW, NURSE_PW]


def _check_log(con, what):
    tail = log_tail(con)
    for f in FORBIDDEN:
        assert f not in tail, f"secret leaked into /var/log/console.log after: {what}"


def _run(con, line, timeout=SLOW):
    """Run a console line, then prove nothing secret reached the log."""
    out = con.run(line, timeout=timeout)
    _check_log(con, line.split()[:3])
    return out


def _expect_in(out, text, what):
    assert text in out, f"{what}: expected {text!r} in {out[-800:]}"


def _selftest(con, quick=False):
    # `quick`: straight after a sign-in, without the log check in between,
    # so the host's first TEST UNIT READY lands while the tags are still
    # being prepared (the service starts preparing on its next 1 s tick).
    line = "usb share selftest msc"
    out = con.run(line, timeout=SLOW) if quick else _run(con, line, SLOW)
    _expect_in(out, "msc-selftest: done", "selftest did not finish")
    _expect_in(out, "msc-selftest: bot ok", "bulk-only framing")
    return out


def _boot(out):
    """Check the dumped boot region (exFAT spec §3.1-§3.4) and return the
    volume serial: jump + `EXFAT   ` + 0x55AA, sector 11 = the repeated
    boot checksum of sectors 0..10, backup region 12..23 identical."""
    secs = {int(i): bytes.fromhex(h) for i, h in re.findall(r"msc-selftest: boot-sector (\d+) ([0-9a-f]+)", out)}
    assert sorted(secs) == list(range(24)) and all(len(v) == 512 for v in secs.values()), f"boot dump: {sorted(secs)}"
    b = secs[0]
    assert b[0:3] == b"\xeb\x76\x90" and b[3:11] == b"EXFAT   " and b[510:512] == b"\x55\xaa", b[:16].hex()
    chk = 0
    for i, x in enumerate(b"".join(secs[k] for k in range(11))):
        if i in (106, 107, 112):  # VolumeFlags, PercentInUse
            continue
        chk = ((chk >> 1) | ((chk & 1) << 31)) + x & 0xFFFFFFFF
    assert secs[11] == struct.pack("<I", chk) * 128, "boot checksum"
    for k in range(12):
        assert secs[12 + k] == secs[k], f"backup boot sector {12 + k}"
    serial = struct.unpack_from("<I", b, 100)[0]
    _expect_in(out, f"msc-selftest: serial {serial:08x}", "kernel serial line")
    return serial


def _root(out):
    """Names of the file entry sets in the dumped root directory (set
    checksum verified) and the set of other entry types seen."""
    m = re.search(r"msc-selftest: root-hex ([0-9a-f]+)", out)
    assert m, f"no root dump: {out[-800:]}"
    raw = bytes.fromhex(m.group(1))
    names, types, i = [], set(), 0
    while i + 32 <= len(raw) and raw[i] != 0:
        t = raw[i]
        if t != 0x85:
            types.add(t)
            i += 32
            continue
        n = raw[i + 1]
        es = raw[i:i + 32 * (n + 1)]
        c = 0
        for j, x in enumerate(es):
            if j not in (2, 3):
                c = (((c >> 1) | ((c & 1) << 15)) + x) & 0xFFFF
        assert c == struct.unpack_from("<H", es, 2)[0], f"set checksum at {i}"
        assert es[32] == 0xC0, "stream extension"
        units = b"".join(es[64 + 32 * k + 2:64 + 32 * k + 32] for k in range(n - 1))
        names.append(units.decode("utf-16-le")[:es[35]])
        i += 32 * (n + 1)
    # The kernel's own walk must agree with this parse.
    top = [p for p in re.findall(r"msc-selftest: (?:entry|folder) (\S+)", out) if "/" not in p]
    assert sorted(top) == sorted(names), f"root {names} vs kernel {top}"
    return names, types


def _tree(out):
    _expect_in(out, "msc-selftest: tree ok", "directory walk")
    return re.findall(r"msc-selftest: (?:entry|folder) (\S+)", out)


def _check_zip(out, path, passphrase, plain, stem):
    m = re.search(rf"msc-selftest: hex {re.escape(path)} ([0-9a-f]+)", out)
    assert m, f"no hex line for {path}: {out[-800:]}"
    state = os.path.join(REPO, ".state")
    zpath = os.path.join(state, f"usb-msc-{stem}.zip")
    ppath = os.path.join(state, f"usb-msc-{stem}.plain")
    # The plaintext scratch copy goes even when the check itself fails.
    try:
        with open(zpath, "wb") as fh:
            fh.write(bytes.fromhex(m.group(1)))
        with open(ppath, "wb") as fh:
            fh.write(plain)
        r = subprocess.run(
            [sys.executable, os.path.join(REPO, "tools", "zip_aes_check.py"), zpath, passphrase, "--expect-file", ppath],
            capture_output=True,
            text=True,
        )
    finally:
        for f in (zpath, ppath):
            if os.path.exists(f):
                os.remove(f)
    assert r.returncode == 0, f"{path} did not decrypt: {r.stdout} {r.stderr}"
    assert f"zip_aes_check: {stem} OK" in r.stdout, r.stdout


def _sha_exported(con):
    out = _run(con, "rec exported", 60)
    m = re.search(r"scan1  \d+  sha256 ([0-9a-f]{64})", out)
    assert m, f"no export line: {out[-800:]}"
    return m.group(1)


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "usb-msc-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    plain = CONTENT.encode()
    sha = hashlib.sha256(plain).hexdigest()

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        boot = con.transcript()
        assert "usb export: sharing disabled, mode encrypted, 0 exported" in boot, boot[-1500:]

        # Users: admin (bootstrap) and a clinician.
        out = _run(con, f"user add admin1 admin {ADMIN_PW}")
        a = secret_from(out)
        FORBIDDEN.append(a.secret)
        _expect_in(_run(con, f"user confirm admin1 {ADMIN_PW} {a.fresh()}"), "user: admin1 active", "confirm admin1")
        out = _run(con, f"user add nurse1 clinician {NURSE_PW} --by admin1 {ADMIN_PW} {a.fresh()}")
        n = secret_from(out)
        FORBIDDEN.append(n.secret)
        _expect_in(_run(con, f"user confirm nurse1 {NURSE_PW} {n.fresh()}"), "user: nurse1 active", "confirm nurse1")

        _run(con, "rec create scan1", 60)
        _expect_in(_run(con, f"rec append scan1 {CONTENT}", 60), "rec: appended", "rec append")
        out = _run(con, f"usb share enable --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: sharing enabled", "enable")
        out = _run(con, f"rec export scan1 --by nurse1 {NURSE_PW} {n.fresh()}")
        _expect_in(out, f"rec: exported scan1 sha256 {sha}", "export")

        # Task 8: status shows scope and transport; the usage lists the verbs.
        out = _run(con, "usb share status", 60)
        _expect_in(out, "usb: scope released, transport msc", "status scope/transport")
        assert "preparing" not in out, f"preparing without a session: {out[-400:]}"
        out = _run(con, "usb share transport", 60)
        _expect_in(out, "usb share transport msc|mtp --by <admin> <password> <code>", "transport usage")
        _expect_in(out, "usb export scope released|home --by <admin> <password> <code>", "scope usage")
        out = _run(con, f"usb share transport mtp --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: transport mtp", "transport mtp")
        _expect_in(_run(con, "usb share status", 60), "usb: scope released, transport mtp", "status after mtp")
        out = _run(con, f"usb share transport usb --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb share transport msc|mtp", "bad transport -> usage")
        out = _run(con, f"usb share transport msc --by nurse1 {NURSE_PW} {n.fresh()}")
        _expect_in(out, "admin", "clinician cannot set the transport")
        out = _run(con, f"usb share transport msc --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: transport msc", "transport msc")

        # Group 1: no medium before sign-in.
        out = _selftest(con)
        _expect_in(out, "msc-selftest: tur medium-absent", "medium before sign-in")
        assert "msc-selftest: tur ready" not in out, f"medium ready before sign-in: {out[-800:]}"
        assert "msc-selftest: inquiry" not in out, out[-800:]

        # Group 2: encrypted sign-in -> becoming-ready -> medium-changed ->
        # ready; identity, capacity and the write-protect bit.
        out = con.run(f"usb share start --by nurse1 {NURSE_PW} {n.fresh()}", timeout=SLOW)
        _expect_in(out, "usb: share started for nurse1 (encrypted)", "share start")
        m = re.search(PASS_RE, out)
        assert m, f"no passphrase line: {out[-800:]}"
        FORBIDDEN.append(m.group(1))
        # Task 8: the loopback host has not polled yet, so the AE-2 tags are
        # still being prepared: the status shows a percentage, and the
        # sign-in window's state line is derived from the same number.
        out = _run(con, "usb share status", 60)
        assert re.search(r"usb: preparing \d{1,3}%", out), f"status while preparing: {out[-600:]}"
        _expect_in(out, "usb: scope released, transport msc", "status in session")
        # Finding 3: well past the old 1 s window — the attached loopback
        # still sees the preparation from its start.
        time.sleep(3)
        out = _selftest(con, quick=True)
        _check_log(con, "share start + selftest")
        seq = re.findall(r"msc-selftest: tur ([a-z-]+)", out)
        assert seq[:3] == ["becoming-ready", "medium-changed", "ready"], f"medium sequence {seq}: {out[-1200:]}"
        _expect_in(out, "msc-selftest: inquiry vendor=NexusAI", "INQUIRY")
        cap = re.search(r"msc-selftest: capacity sectors=(\d+) block=512", out)
        assert cap and int(cap.group(1)) > 0, f"READ CAPACITY: {out[-800:]}"
        _expect_in(out, "msc-selftest: mode-sense wp=1", "MODE SENSE write protect")

        # Group 3: WRITE(10) refused, the released file untouched.
        _expect_in(out, "msc-selftest: write10 write-protected", "WRITE(10)")
        assert _sha_exported(con) == sha, "released file changed after WRITE(10)"
        # Brief group 8 (fix round 1): `scope home` during a live encrypted
        # released session -> Busy (the session check comes first).
        busy = _run(con, f"usb export scope home --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(busy, "usb: a share session is already active", "scope home mid-session")

        # Group 4: the volume as a PC reads it.
        passphrase = m.group(1)
        serial1 = _boot(out)
        names, _ = _root(out)
        assert names == ["scan1.zip"], f"root directory: {names}"
        _tree(out)
        _check_zip(out, "scan1.zip", passphrase, plain, "scan1")

        # Group 5: a second full read in the same session -> still one row.
        out = _selftest(con)
        assert "msc-selftest: tur ready" in out, out[-800:]
        _check_zip(out, "scan1.zip", passphrase, plain, "scan1")
        rows = [t for _, t, _ in _object_reads(con)]
        assert rows.count(sha) == 1, f"object_read rows for {sha}: {rows}"

        # Group 6: a mid-session export re-presents with a new serial.
        _run(con, "rec create scan2", 60)
        plain2 = b"second recording for the drive"
        _expect_in(_run(con, f"rec append scan2 {plain2.decode()}", 60), "rec: appended", "rec append scan2")
        out = _run(con, f"rec export scan2 --by nurse1 {NURSE_PW} {n.fresh()}")
        _expect_in(out, "rec: exported scan2", "export scan2")
        out = _selftest(con)
        seq = re.findall(r"msc-selftest: tur ([a-z-]+)", out)
        assert seq and seq[0] == "medium-absent" and seq[-1] == "ready", f"re-presentation {seq}: {out[-1200:]}"
        serial2 = _boot(out)
        assert serial2 != serial1, f"serial unchanged {serial1:08x}"
        names, _ = _root(out)
        assert sorted(names) == ["scan1.zip", "scan2.zip"], f"root after export: {names}"
        _check_zip(out, "scan2.zip", passphrase, plain2, "scan2")

        # Group 7 (Review Focus 4): `usb share stop` in the middle of a
        # multi-sector READ.
        out = _run(con, "usb share selftest msc hold", SLOW)
        _expect_in(out, "msc-selftest: hold first chunk 4096 bytes", "READ held")
        _expect_in(_run(con, "usb share stop", 60), "usb: share stopped", "stop mid-READ")
        out = _run(con, "usb share selftest msc resume", SLOW)
        _expect_in(out, "msc-selftest: resume got=0 csw=1 residue=28672 sense=medium-absent", "READ after stop")
        _expect_in(out, "msc-selftest: tur medium-absent", "medium after stop")
        _expect_in(out, "msc-selftest: bot ok", "framing after stop")

        # Group 8: home needs plain mode.
        out = _run(con, f"usb export scope home --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: home scope needs plain mode", "home while encrypted")

        # Group 9 (Review Focus 5): unexport both mid-session -> empty volume.
        out = _run(con, f"usb share start --by nurse1 {NURSE_PW} {n.fresh()}")
        _expect_in(out, "usb: share started for nurse1 (encrypted)", "share start 2")
        m = re.search(PASS_RE, out)
        assert m, f"no passphrase line: {out[-800:]}"
        FORBIDDEN.append(m.group(1))
        for f in ("scan1", "scan2"):
            out = _run(con, f"rec unexport {f} --by nurse1 {NURSE_PW} {n.fresh()}")
            _expect_in(out, f"rec: unexported {f}", f"unexport {f}")
        out = _selftest(con)
        assert re.findall(r"msc-selftest: tur ([a-z-]+)", out)[-1:] == ["ready"], out[-1200:]
        _boot(out)
        names, types = _root(out)
        assert names == [] and {0x81, 0x82, 0x83} <= types, f"empty root: {names} {sorted(types)}"
        assert _tree(out) == [], out[-800:]
        _expect_in(_run(con, "usb share stop", 60), "usb: share stopped", "stop")
        out = _run(con, f"rec export scan1 --by nurse1 {NURSE_PW} {n.fresh()}")
        _expect_in(out, f"rec: exported scan1 sha256 {sha}", "re-export")

        # Finding 1: home ids stable across a re-presentation.
        out = _run(con, f"usb export mode plain --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: export mode plain", "plain mode")
        out = _run(con, f"usb export scope home --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: export scope home", "home scope")
        out = _run(con, f"usb share start --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: share started for admin1 (plain)", "home session")
        # Group 10: what `home` shows, and Busy during the session.
        out = _selftest(con)
        tree = _tree(out)
        assert "rec/scan1" in tree and "export/scan1" in tree, f"home tree: {tree}"
        # Fix round 1: the allowlist itself, not just two known-bad names.
        top = {p.split("/")[0] for p in tree}
        assert top <= {"rec", "export", "videos", "var", "sandbox"}, f"home top level: {sorted(top)}"
        bad = [p for p in tree if p.startswith("var/") and not (p == "var/medical" or p.startswith("var/medical/"))]
        assert not bad, f"home shows {bad}"
        assert re.search(r"msc-selftest: walk files=\d+ folders=\d+ bytes=\d+ depth=\d+", out), out[-800:]
        assert "msc-selftest: hex " not in out, "plain bytes on the console"
        out = _run(con, f"usb export scope released --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: a share session is already active", "scope change mid-session")
        out = _run(con, "usb share selftest msc readall", SLOW)
        _expect_in(out, "msc-selftest: read-all", "first full read")
        assert re.search(r"msc-selftest: read-all sectors=\d+ ok", out), out[-800:]
        first = _object_reads(con)
        # A row has the number of the file in this session, its kind and size,
        # never its name (2026-12-24): scan1 is there twice, /rec and /export.
        home = [(t, d) for _, t, d in first if t.startswith("home:")]
        assert len(home) == len(set(home)) >= 2, f"rows {sorted(first)}"
        assert [d for _, d in home].count(f"kind:none/size:{len(plain)}") >= 2, f"rows {sorted(first)}"
        assert not re.search(r"action=object_read [^\r\n]*(?:scan1|/rec|/export)", con.run("log show event 200", 120))
        last_seq = max(q for q, _, _ in first)
        _run(con, "rec create aaa", 60)
        _expect_in(_run(con, "rec append aaa second recording", 60), "rec: appended", "rec append aaa")
        _expect_in(_run(con, "usb share refresh", 60), "usb: drive refreshed", "refresh")
        out = _run(con, "usb share selftest msc readall", SLOW)
        assert re.search(r"msc-selftest: read-all sectors=\d+ ok", out), out[-800:]
        _expect_in(out, "msc-selftest: tur medium-absent", "absent before the re-presentation")
        new = sorted(r for r in _object_reads(con) if r[0] > last_seq)
        assert len(new) == 1 and new[0][1] not in {t for _, t, _ in first}, f"rows after refresh: {new}"
        assert re.fullmatch(r"home:\d+", new[0][1]) and new[0][2].startswith("kind:none/size:"), f"rows after refresh: {new}"
        _expect_in(_run(con, "usb share stop", 60), "usb: share stopped", "stop home")

        # Group 10 (cont.): a Clinician under `home` gets `released`.
        out = _run(con, f"usb share start --by nurse1 {NURSE_PW} {n.fresh()}")
        _expect_in(out, "usb: share started for nurse1 (plain)", "clinician under home")
        out = _selftest(con)
        assert _tree(out) == ["scan1"], f"clinician under home: {_tree(out)}"
        assert "msc-selftest: hex " not in out, "plain bytes on the console"
        _expect_in(_run(con, "usb share stop", 60), "usb: share stopped", "stop clinician")
