"""test-usb-cert: CMS certificate export through the real USB services.

The Make target prepares OpenSSL 3 fixtures and five signed NXCB bundles in
.state/usb-cert-test, builds with usb-mtp + fault-injection, and stages only
public bundles and two synthetic recordings. Private keys never enter the
guest. The fault-injection-only `selftest attach`, `cert-drop`, `cert-open`,
`cert-stream`, and `unplug` verbs drive the same production attach/transfer
paths as the board; they are not present in shipped images.

Acceptance core: the in-kernel MSC loopback dumps NX-0001.p7m, NX-0002.p7m,
and INDEX.p7m. OpenSSL 3 decrypts every object with the RSA workstation,
P-256 workstation, and recovery key (nine successful decryptions). The wrong
unregistered key is refused, and a flipped authentication tag is refused by
the correct recipient too. INDEX is checked as RFC-4180 CSV, including the
deleted-user numeric-id fallback, and its nonce/wrapped keys are compared
with both recordings.

Deliberate evidence boundaries (also recorded in the Task 5 ledger): the
existing `fault inject` verbs have no FS/GHASH/exFAT hooks and there is no
short idle/max/prepare timer hook. Full-service recording/INDEX GHASH and
exFAT construction failures, timer expiry, interrupted preparation, and
reverse reads therefore remain covered by the real_modules/cms_env host
suites and the Task 4 code review, not claimed as QEMU evidence here. A
missing/expired bundle prevents cert mode from being configured at all, so
those two gates are asserted through their real settings-failure audit rows;
an automatic session_denied row cannot exist before cert mode is configured.
The no-workstation/no-recovery/disabled and re-presentation arms do exercise
the automatic session_denied path. QEMU's PL031 RTC anchors wall time during
boot, so the clock-unset gate is likewise a recorded host-policy-test coverage
item rather than a claimed live-guest arm in this scenario.
"""

import argparse
import csv
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO / "tools"))
sys.path.insert(0, str(REPO / "tools" / "qemu_harness"))

from cms_check import decrypt_assertions, generate_fixtures, openssl3
from harness import PROMPT, QemuConsole, qemu_virt_argv
from scenarios.usb_msc import _boot as check_boot, _root as check_root
from stage_file import stage
from user_helpers import secret_from

ADMIN_PW = "Adm1nPassw0rd!"
NURSE_PW = "Nurs3Passw0rd!"
GONE_PW = "Gone3Passw0rd!"
SLOW = 300
RECIPIENTS = ["rsa2048", "p256", "rsa4096"]
OBJECTS = ["NX-0001.p7m", "NX-0002.p7m", "INDEX.p7m"]
INDEX_HANDLE = 0x7FFF_FFFF
_MARK = [0]


def _expect(out, text, what):
    assert text in out, f"{what}: expected {text!r} in {out[-1200:]}"


def _audit(con, lines=200):
    _MARK[0] += 1
    mark = f"CERTEND{_MARK[0]:04d}x{os.getpid()}"
    start = len(con.transcript())
    con.send_line(f"log show event {lines}")
    # Rotation moves older rows to audit.log.1; the fixed log-show verb reads
    # only the current file. Include the previous generation without modifying it.
    con.send_line("tail -n 40 /var/log/audit.log.1")
    con.send_line(f"echo {mark}")
    con.expect(rf"(?m)^{mark}\s*$", 120)
    con.expect(PROMPT, 60)
    return con.transcript()[start:]


def _load(con, name, recipients=3):
    out = con.run(f"cert load /var/certtest/{name}.nxcb", timeout=180)
    _expect(out, f"cert: loaded bundle seq ", f"load {name}")
    _expect(out, f"({recipients} recipients)", f"load {name} recipient count")
    return out


def _set_mode(con, mode, admin):
    out = con.run(f"usb export mode {mode} --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW)
    _expect(out, f"usb: export mode {mode}", f"set {mode} mode")
    return out


def _set_transport(con, transport, admin):
    out = con.run(f"usb share transport {transport} --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW)
    _expect(out, f"usb: transport {transport}", f"set {transport} transport")
    return out


def _attach(con, automatic):
    out = con.run("usb share selftest attach", timeout=SLOW)
    expected = "automatic" if automatic else "sign-in-required"
    _expect(out, f"usb-selftest: attach {expected}", "attach policy")
    return out


def _no_session(con):
    out = con.run("usb share status", timeout=60)
    assert "usb: no session" in out and "usb: session " not in out, out[-600:]
    return out


def _no_medium(con):
    out = con.run("usb share selftest msc", timeout=SLOW)
    _expect(out, "msc-selftest: tur medium-absent", "medium absent")
    assert "msc-selftest: tur ready" not in out, out[-800:]
    assert "msc-selftest: entry " not in out and "msc-selftest: hex " not in out, out[-800:]
    assert ".zip" not in out, out[-800:]
    return out


def _no_storage(con):
    out = con.run("usb share selftest", timeout=SLOW)
    _expect(out, "mtp-selftest: storages=0", "MTP store absent")
    assert "mtp-selftest: object " not in out, out[-800:]
    return out


def _denied(con, target, reason):
    pattern = rf"action=session_denied target={re.escape(target)} outcome=denied reason=reason:{re.escape(reason)}(?:\s|$)"
    out = ""
    # Each `log show` force-drains 64 deferred records. The loopbacks can
    # leave a larger backlog; never mistake a not-yet-flushed row for a
    # missing audit, but still fail closed after a bounded number of drains.
    for _ in range(3):
        out = _audit(con, 40)
        rows = re.findall(pattern, out)
        if len(rows) == 1:
            return out
        if len(rows) > 1:
            break
    assert False, f"wanted exactly one Denied {target}/{reason} row after 3 queue drains: {out[-2400:]}"


def _settings_failure(con, code):
    out = _audit(con)
    pattern = rf"action=settings target=usb_export outcome=failure reason=[^\r\n]*err:{re.escape(code)}(?:\s|$)"
    assert re.search(pattern, out), f"no settings failure for {code}: {out[-2000:]}"
    return out


def _start_cert_mtp(con, nurse):
    out = con.run(f"usb share start --by nurse1 {NURSE_PW} {nurse.fresh()}", timeout=SLOW)
    _expect(out, "usb: share started for nurse1 (cert)", "authenticated cert+MTP start")
    assert "passphrase" not in out, out[-600:]
    return out


def _neutral_mtp(out):
    _expect(out, "mtp-selftest: storages=1", "cert+MTP store")
    names = re.findall(r"mtp-selftest: object h=\d+ name=(\S+) size=\d+ sha256=[0-9a-f]{64}", out)
    assert len(names) == 3 and set(names) == set(OBJECTS), f"cert+MTP objects: {names}: {out[-1200:]}"
    _expect(out, "mtp-selftest: handles=3", "cert+MTP handle count")
    _expect(out, "mtp-selftest: partial ok", "cert+MTP 97-byte partial reads")
    assert "scan1" not in out and "scan2" not in out and "nurse1" not in out and "gone1" not in out, out[-1200:]


def _assert_metadata_clear(out, forbidden):
    chunks = [bytes.fromhex(h) for h in re.findall(r"msc-selftest: boot-sector \d+ ([0-9a-f]+)", out)]
    root = re.search(r"msc-selftest: root-hex ([0-9a-f]+)", out)
    assert root, f"root directory missing: {out[-800:]}"
    chunks.append(bytes.fromhex(root.group(1)))
    raw = b"".join(chunks)
    for text in forbidden:
        for encoded in (text.encode(), text.encode("utf-16-le")):
            assert encoded not in raw, f"clear-text metadata leaked {text!r}"
        assert text not in out, f"PC-facing output leaked {text!r}"
    assert ".zip" not in out and "share passphrase" not in out, "AE-2/plain fallback appeared"


def _dump(con, directory, forbidden):
    out = con.run("usb share selftest msc", timeout=SLOW)
    _expect(out, "msc-selftest: tree ok", "MSC tree")
    check_boot(out)
    names, _ = check_root(out)
    # exfat_view::Volume::build canonicalizes directory path order. The
    # manifest contract is the NX numbering (and INDEX CSV row order), not a
    # different insertion order in the filesystem directory.
    assert len(names) == 3 and set(names) == set(OBJECTS), f"neutral object set: {names}"
    assert [name for name in names if name != "INDEX.p7m"] == OBJECTS[:2], f"NX manifest order: {names}"
    _assert_metadata_clear(out, forbidden)
    dumped = {}
    for name in OBJECTS:
        match = re.search(rf"msc-selftest: hex {re.escape(name)} ([0-9a-f]+)", out)
        assert match, f"no loopback dump for {name}: {out[-1200:]}"
        data = bytes.fromhex(match.group(1))
        assert data, f"empty dump for {name}"
        (directory / name).write_bytes(data)
        dumped[name] = data
    return out, dumped


def _der_tlv(data, offset, limit):
    assert offset + 2 <= limit, "truncated DER tag"
    tag = data[offset]
    first = data[offset + 1]
    pos = offset + 2
    if first < 0x80:
        length = first
    else:
        count = first & 0x7F
        assert count and count <= 4 and first != 0x80 and pos + count <= limit, "invalid DER length"
        assert data[pos] != 0, "non-minimal DER length"
        length = int.from_bytes(data[pos:pos + count], "big")
        pos += count
        assert length >= 128, "non-minimal long DER length"
    end = pos + length
    assert end <= limit, "truncated DER value"
    return tag, pos, end, end


def _der_children(data, start, end):
    children = []
    while start < end:
        tlv = _der_tlv(data, start, end)
        children.append(tlv)
        start = tlv[3]
    assert start == end
    return children


def _wrapped_octets(data, start, end, out):
    for tag, content_start, content_end, next_offset in _der_children(data, start, end):
        if tag == 0x04 and content_end - content_start in (40, 256, 512):
            out.append(data[content_start:content_end])
        elif tag & 0x20:
            _wrapped_octets(data, content_start, content_end, out)
        assert next_offset <= end


def _cms_material(data):
    # ContentInfo -> [0] -> AuthEnvelopedData. This implementation emits no
    # originatorInfo, so recipientInfos and encryptedContentInfo are fields 1/2.
    outer = _der_tlv(data, 0, len(data))
    assert outer[0] == 0x30 and outer[3] == len(data), "not one DER ContentInfo"
    outer_fields = _der_children(data, outer[1], outer[2])
    assert len(outer_fields) == 2 and outer_fields[0][0] == 0x06 and outer_fields[1][0] == 0xA0
    auth = _der_tlv(data, outer_fields[1][1], outer_fields[1][2])
    assert auth[0] == 0x30 and auth[3] == outer_fields[1][2]
    fields = _der_children(data, auth[1], auth[2])
    assert len(fields) >= 3 and fields[0][0] == 0x02 and fields[1][0] == 0x31 and fields[2][0] == 0x30
    recipients = fields[1]
    encrypted = fields[2]
    wrapped = []
    _wrapped_octets(data, recipients[1], recipients[2], wrapped)
    assert len(wrapped) == 3, f"expected three wrapped content keys, got {len(wrapped)}"
    eci = _der_children(data, encrypted[1], encrypted[2])
    assert len(eci) == 3 and eci[0][0] == 0x06 and eci[1][0] == 0x30
    algorithm = _der_children(data, eci[1][1], eci[1][2])
    assert len(algorithm) == 2 and algorithm[0][0] == 0x06 and algorithm[1][0] == 0x30
    params = _der_children(data, algorithm[1][1], algorithm[1][2])
    assert params and params[0][0] == 0x04 and params[0][2] - params[0][1] == 12
    return data[params[0][1]:params[0][2]], set(wrapped)


def _assert_independent_material(directory):
    material = {name: _cms_material((directory / name).read_bytes()) for name in OBJECTS}
    for name in OBJECTS[1:]:
        assert material[name][0] != material["NX-0001.p7m"][0], f"nonce reused with NX-0001: {name}"
        assert material[name][0] != material["NX-0002.p7m"][0] if name == "INDEX.p7m" else True
        assert not (material[name][1] & material["NX-0001.p7m"][1]), f"wrapped key reused with NX-0001: {name}"
        assert not (material[name][1] & material["NX-0002.p7m"][1]) if name == "INDEX.p7m" else True
    print("CMS independence: INDEX nonce and all wrapped keys differ from both recordings")


def _openssl_decrypt(openssl, directory, cms_path, recipient, output):
    result = subprocess.run(
        [
            openssl, "cms", "-decrypt", "-binary", "-inform", "DER",
            "-in", str(cms_path), "-recip", str(directory / f"{recipient}.pem"),
            "-inkey", str(directory / f"{recipient}-key.pem"), "-out", str(output),
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    assert result.returncode == 0, f"OpenSSL decrypt {cms_path.name}/{recipient} failed: {result.stderr}"
    return output.read_bytes()


def _validate_index(plain, expected, gone_id, issued_at):
    assert b"\r\n" in plain and b"\n" not in plain.replace(b"\r\n", b""), "INDEX is not CRLF RFC-4180"
    text = plain.decode("utf-8")
    rows = list(csv.reader(io.StringIO(text, newline="")))
    assert rows[0] == ["file", "recording", "size", "sha256", "released_by", "released_at"], rows[0]
    assert len(rows) == 3, rows
    for index, row in enumerate(rows[1:]):
        name = OBJECTS[index]
        recording = f"scan{index + 1}"
        content, sha = expected[recording]
        assert row[0] == name and row[1] == recording, row
        assert row[2] == str(len(content)) and row[3] == sha, row
        assert row[5].isdigit() and issued_at <= int(row[5]) <= issued_at + 86400, row
    assert rows[1][4] == "nurse1", rows[1]
    assert rows[2][4] == str(gone_id) and rows[2][4] != "gone1", rows[2]
    print("INDEX CSV: two recordings, sizes/sha256, nurse1 + deleted-user id, decimal times, CRLF: PASS")


def _decrypt_index(directory, openssl, expected, gone_id, issued_at):
    plaintexts = []
    for recipient in RECIPIENTS:
        output = directory / f"index-{recipient}.plain"
        plain = _openssl_decrypt(openssl, directory.parent, directory / "INDEX.p7m", recipient, output)
        if not plaintexts:
            _validate_index(plain, expected, gone_id, issued_at)
        else:
            assert plain == plaintexts[0], f"INDEX plaintext differs for {recipient}"
        plaintexts.append(plain)
        print(f"decrypt INDEX.p7m {recipient}: OK ({len(plain)} bytes, plaintext identical)")
    wrong = subprocess.run(
        [
            openssl, "cms", "-decrypt", "-binary", "-inform", "DER",
            "-in", str(directory / "INDEX.p7m"), "-recip", str(directory.parent / "wrong.pem"),
            "-inkey", str(directory.parent / "wrong-key.pem"), "-out", str(directory / "index-wrong.plain"),
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    assert wrong.returncode != 0, "wrong private key decrypted INDEX.p7m"
    print("decrypt INDEX.p7m wrong key: REFUSED as expected")


def _tampered_tag_refusal(directory, openssl):
    original = bytearray((directory / "NX-0001.p7m").read_bytes())
    original[-1] ^= 1
    tampered = directory / "NX-0001-tampered.p7m"
    tampered.write_bytes(original)
    output = directory / "tampered.plain"
    result = subprocess.run(
        [
            openssl, "cms", "-decrypt", "-binary", "-inform", "DER", "-in", str(tampered),
            "-recip", str(directory.parent / "rsa2048.pem"),
            "-inkey", str(directory.parent / "rsa2048-key.pem"), "-out", str(output),
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    assert result.returncode != 0, "modified GCM tag unexpectedly authenticated"
    assert "Error decrypting CMS structure" in result.stderr, result.stderr
    # OpenSSL can leave a partial output file even when authentication fails;
    # its exit status is the verdict. Never retain that scratch plaintext.
    output.unlink(missing_ok=True)
    print("tampered GCM tag: REFUSED as expected (nonzero authenticated-decryption exit)")


def prepare(directory):
    directory.mkdir(parents=True, exist_ok=True)
    if any(directory.iterdir()):
        raise RuntimeError(f"fixture directory is not empty: {directory}")
    openssl, version = openssl3()
    generate_fixtures(directory, openssl, version)
    staged = directory / "staged"
    staged.mkdir()
    (directory / "ca.der").write_bytes(b"\x30\x03\x02\x01\x01")
    now = int(time.time())
    (directory / "now.txt").write_text(f"{now}\n")
    good = [
        {"kind": "workstation", "name": "workstation-rsa", "cert": "rsa2048.der"},
        {"kind": "workstation", "name": "workstation-p256", "cert": "p256.der"},
        {"kind": "recovery", "name": "recovery-1", "cert": "rsa4096.der"},
    ]
    no_workstation = [good[2]]
    no_recovery = good[:2] + [{"kind": "recovery", "name": "recovery-bad-usage", "cert": "rsa-bad-ku.der"}]
    common = {
        "tenant": "00112233445566778899aabbccddeeff",
        "group": "ffeeddccbbaa99887766554433221100",
        "issued_at": now - 1,
        "ca": ["ca.der"],
        "revoked": [],
        "identities": [],
    }
    specs = [
        ("expiring", 1, now + 120, good),
        ("good", 2, now + 86400, good),
        ("no-workstation", 3, now + 86400, no_workstation),
        ("no-recovery", 4, now + 86400, no_recovery),
        ("final", 5, now + 86400, good),
    ]
    for name, seq, not_after, recipients in specs:
        (directory / f"{name}.json").write_text(json.dumps({**common, "seq": seq, "not_after": not_after, "recipients": recipients}))
    plain1 = (b"NexusAI USB certificate scenario recording one\x00" + bytes(range(64)) + b"\xff\x00binary-one\n")
    plain2 = (b"NexusAI USB certificate scenario recording two\x00" + bytes(reversed(range(64))) + b"\xfe\x00binary-two\n")
    for name, plain in (("scan1", plain1), ("scan2", plain2)):
        (staged / name).write_bytes(plain)
    print(f"usb-cert fixtures: PASS ({version}; public bundles staged separately)")


def run(kernel, log, cpu_args):
    state = Path(os.environ.get("NEXUSAI_USB_CERT_TEST_DIR", REPO / ".state" / "usb-cert-test"))
    disk = Path(os.environ.get("NEXUSAI_USB_CERT_TEST_DISK", state / "disk.img"))
    assert disk.is_file(), f"staged USB certificate disk missing: {disk}"
    issued_at = int((state / "now.txt").read_text().strip())
    dump = state / "dumped"
    dump.mkdir()
    expected = {}
    for name in ("scan1", "scan2"):
        content = (state / "staged" / name).read_bytes()
        expected[name] = (content, hashlib.sha256(content).hexdigest())
        (dump / f"{name}.plain").write_bytes(content)
    metadata = {}
    for line in (state / "metadata.txt").read_text().splitlines():
        key, value = line.split("=", 1)
        metadata[key] = value
    fingerprints = [metadata[f"{name}.fingerprint"][:16] for name in RECIPIENTS]
    forbidden = ["scan1", "scan2", "nurse1", "gone1", "file,recording,size,sha256,released_by,released_at"] + [sha for _, sha in expected.values()]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    openssl, version = openssl3()
    assert version.startswith("OpenSSL 3."), version

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        _expect(con.transcript(), "cert: no bundle", "fresh certificate state")
        out = con.run(f"user add admin1 admin {ADMIN_PW}", timeout=SLOW)
        admin = secret_from(out)
        _expect(con.run(f"user confirm admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW), "user: admin1 active", "confirm admin")

        out = con.run(f"usb export mode cert --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW)
        _expect(out, "no trust bundle — cert load first", "no-bundle gate")
        _no_session(con)
        _no_medium(con)
        _settings_failure(con, "no_bundle")
        print("usb-cert: clock-unset arm GAP (QEMU PL031 RTC anchors the clock at boot; host policy tests cover NeedsClock)")

        _load(con, "expiring")
        time.sleep(121)
        out = con.run(f"usb export mode cert --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW)
        _expect(out, "trust bundle expired — run `cert sync` at the console, or `cert load` a new bundle offline", "expired-bundle gate")
        _no_session(con)
        _no_medium(con)
        _settings_failure(con, "bundle_expired")

        _load(con, "good")
        nurse = None
        gone = None
        for name, password in (("nurse1", NURSE_PW), ("gone1", GONE_PW)):
            out = con.run(f"user add {name} clinician {password} --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW)
            codes = secret_from(out)
            _expect(con.run(f"user confirm {name} {password} {codes.fresh()}", timeout=SLOW), f"user: {name} active", f"confirm {name}")
            if name == "nurse1":
                nurse = codes
            else:
                gone = codes
        assert nurse is not None and gone is not None

        _set_mode(con, "cert", admin)
        for name in ("scan1", "scan2"):
            _expect(con.run(f"rec create {name}", timeout=60), "rec: created", f"create {name}")
            stage(con, f"/rec/{name}", expected[name][0], timeout=60)
        out = con.run("rec exported", timeout=60)
        _expect(out, "rec: no exports", "exports initially empty")
        out = con.run(f"rec export scan1 --by nurse1 wrongpassword 000000", timeout=SLOW)
        _expect(out, "user: bad credentials", "rec export requires valid sign-in")
        _expect(con.run("rec exported", timeout=60), "rec: no exports", "failed sign-in exported nothing")
        out = con.run(f"rec export scan1 --by nurse1 {NURSE_PW} {nurse.fresh()}", timeout=SLOW)
        _expect(out, f"rec: exported scan1 sha256 {expected['scan1'][1]}", "export scan1")
        out = con.run(f"rec export scan2 --by gone1 {GONE_PW} {gone.fresh()}", timeout=SLOW)
        _expect(out, f"rec: exported scan2 sha256 {expected['scan2'][1]}", "export scan2")
        release_audit = _audit(con)
        for name in ("scan1", "scan2"):
            assert "action=export" in release_audit and expected[name][1] in release_audit, f"missing release audit for {name}"
        _expect(con.run("fs acl set rw /export/", timeout=60), "fs acl: set rw /export/", "test-only export ACL")

        out = _attach(con, True)
        _expect(out, "usb: sharing is disabled", "sharing-disabled auto gate")
        _no_session(con)
        _no_medium(con)
        _denied(con, "usb_export", "disabled")
        _expect(con.run(f"usb share enable --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW), "usb: sharing enabled", "enable sharing")

        _load(con, "no-workstation", recipients=1)
        out = _attach(con, True)
        _expect(out, "no usable workstation certificate", "no-workstation auto gate")
        _no_session(con)
        _no_medium(con)
        _denied(con, "usb_export", "no_workstation")

        _load(con, "no-recovery")
        out = _attach(con, True)
        _expect(out, "no usable recovery certificate", "no-recovery auto gate")
        _no_session(con)
        _no_medium(con)
        _denied(con, "usb_export", "no_recovery")

        _load(con, "final")
        _set_transport(con, "mtp", admin)
        _attach(con, False)
        _no_session(con)
        _no_storage(con)
        _start_cert_mtp(con, nurse)
        _neutral_mtp(con.run("usb share selftest", timeout=SLOW))

        for verb in ("cert-open", "cert-stream"):
            out = con.run(f"usb share selftest {verb} 424242", timeout=SLOW)
            _expect(out, f"usb-selftest: {'open' if verb == 'cert-open' else 'stream'} err=not_exported", f"unknown handle {verb}")
        _expect(con.run("usb share status", timeout=60), "usb: session nurse1 cert", "unknown handles keep session")

        out = con.run("rm /export/scan1", timeout=60)
        assert "rm: failed" not in out and "denied" not in out, out[-500:]
        out = con.run("usb share selftest cert-open 1", timeout=SLOW)
        _expect(out, "usb-selftest: open err=not_exported", "known recording open failure")
        _expect(out, "usb: export preparation failed for NX-0001.p7m: rec: not exported", "recording object-named note")
        _denied(con, "NX-0001.p7m", "not_exported")
        _no_session(con)
        _no_storage(con)
        out = con.run("cp /rec/scan1 /export/scan1", timeout=60)
        assert "cp:" not in out and "denied" not in out, out[-500:]

        _start_cert_mtp(con, nurse)
        _expect(con.run(f"usb share selftest cert-drop {INDEX_HANDLE}", timeout=60), "usb-selftest: cert-drop removed=1", "drop INDEX CMS object")
        out = con.run(f"usb share selftest cert-stream {INDEX_HANDLE}", timeout=SLOW)
        _expect(out, "usb-selftest: stream err=cert_prepare", "missing INDEX stream failure")
        _expect(out, "usb: export preparation failed for INDEX.p7m: usb: certificate export preparation failed", "INDEX object-named note")
        _denied(con, "INDEX.p7m", "cert_prepare")
        _no_session(con)
        _no_storage(con)
        print("usb-cert: authenticated MTP matrix + known/unknown open/stream failure arms PASS")

        _set_mode(con, "encrypted", admin)
        _attach(con, False)
        _no_session(con)
        _no_storage(con)
        _set_transport(con, "msc", admin)
        _attach(con, False)
        _no_session(con)
        _no_medium(con)
        _set_mode(con, "plain", admin)
        _attach(con, False)
        _no_session(con)
        _no_medium(con)
        _set_transport(con, "mtp", admin)
        _attach(con, False)
        _no_session(con)
        _no_storage(con)
        _set_mode(con, "cert", admin)
        _set_transport(con, "msc", admin)
        print("usb-cert: cert/encrypted/plain × MSC/MTP sign-in matrix PASS")

        out = con.run(f"user list --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW)
        match = re.search(r"(?m)^gone1\s+clinician\s+active\s+id=(\d+)\s*$", out)
        assert match, f"gone1 id missing: {out[-800:]}"
        gone_id = int(match.group(1))
        _expect(con.run(f"user remove gone1 --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW), "user: removed gone1", "remove INDEX fallback user")

        _attach(con, True)
        _expect(con.run("usb share status", timeout=60), "usb: session auto(cert) cert", "sign-in-free automatic session")
        out, first = _dump(con, dump, forbidden)
        _expect(out, "Sharing encrypted files (certificate mode)", "exact automatic board line")
        auto_audit = _audit(con)
        # Status carries the canonical auto(cert) owner (asserted above);
        # sanitize_field maps the parentheses to underscores in audit.log.
        assert re.search(r"actor=auto_cert_ action=session_start target=usb_export outcome=success", auto_audit), auto_audit[-2000:]
        for fingerprint in fingerprints:
            assert re.search(rf"actor=auto_cert_ action=session_start target={fingerprint} outcome=success reason=recipient", auto_audit), f"fingerprint {fingerprint} missing"

        decrypt_assertions(state, "dumped/NX-0001.p7m", "dumped/scan1.plain", RECIPIENTS, openssl, version)
        decrypt_assertions(state, "dumped/NX-0002.p7m", "dumped/scan2.plain", RECIPIENTS, openssl, version)
        _decrypt_index(dump, openssl, expected, gone_id, issued_at)
        _tampered_tag_refusal(dump, openssl)
        _assert_independent_material(dump)
        print("usb-cert: 3 files × 3 recipient keys = 9 decryptions PASS; wrong keys + GCM tamper refused")

        _expect(con.run("usb share refresh", timeout=SLOW), "usb: drive refreshed", "unchanged refresh")
        _, second = _dump(con, dump, forbidden)
        assert first == second, "unchanged refresh changed neutral objects or CMS bytes"
        print("usb-cert: neutral names and CMS objects stable across refresh PASS")

        out = con.run("rm /export/scan2", timeout=60)
        assert "rm: failed" not in out and "denied" not in out, out[-500:]
        out = con.run("usb share refresh", timeout=SLOW)
        _expect(out, "usb: export preparation failed for NX-0002.p7m: rec: not exported", "re-presentation object-named note")
        _denied(con, "NX-0002.p7m", "not_exported")
        _no_session(con)
        _no_medium(con)
        out = con.run("cp /rec/scan2 /export/scan2", timeout=60)
        assert "cp:" not in out and "denied" not in out, out[-500:]

        _attach(con, True)
        _dump(con, dump, forbidden)
        _expect(con.run("usb share selftest msc hold", timeout=SLOW), "msc-selftest: hold first chunk 4096 bytes", "hold MSC read")
        _expect(con.run("usb share selftest unplug", timeout=60), "usb-selftest: unplug ended=1", "unplug automatic session")
        out = con.run("usb share selftest msc resume", timeout=SLOW)
        _expect(out, "msc-selftest: resume got=0 csw=1 residue=28672 sense=medium-absent", "held cursor invalidated")
        _expect(out, "msc-selftest: tur medium-absent", "no medium after unplug")
        _expect(con.run("usb share status", timeout=60), "usb: no session (last ended: unplugged)", "unplug status")
        assert "unplugged" in _audit(con), "missing unplug session_end"

        _attach(con, True)
        _dump(con, dump, forbidden)
        out = con.run("usb share selftest msc-eject", timeout=SLOW)
        _expect(out, "msc-selftest: eject ok", "SCSI START STOP UNIT eject")
        _expect(out, "msc-selftest: tur medium-absent", "no medium after eject")
        _expect(con.run("usb share status", timeout=60), "usb: no session (last ended: ejected)", "eject status")
        assert "ejected" in _audit(con), "missing eject session_end"
        out = con.run("audit verify", timeout=180)
        _expect(out, "audit: in-memory chain OK", "in-memory audit chain")
        _expect(out, "audit: persisted chain OK", "persisted audit chain")
        print("usb-cert: re-presentation denial + unplug/eject teardown + audit chain PASS")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prepare", type=Path)
    args = parser.parse_args()
    if args.prepare is None:
        parser.error("use --prepare DIRECTORY, or run through run_scenario.py")
    prepare(args.prepare)
    return 0


if __name__ == "__main__":
    sys.exit(main())
