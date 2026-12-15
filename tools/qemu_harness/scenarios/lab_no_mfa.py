"""test-lab-no-mfa: the lab-only `lab-no-mfa` build (2026-11-23).

Operator request: bench-test the USB drive on the board without an
authenticator app.  With the feature, any 6-digit code (e.g. 000000) passes
the TOTP step; the password is still checked.  Proves:
* the boot banner says MFA is off (an operator can never miss it);
* the first admin confirms with 000000 and can `usb share enable`;
* a wrong password is still refused;
* every skipped code check leaves an audit row.
"""
import os

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PW = "LabPassw0rd!"
SLOW = 300  # PBKDF2 600k iterations under TCG


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "lab-no-mfa-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        boot = con.transcript()
        add = con.run(f"user add lab admin {PW}", SLOW)
        confirm = con.run(f"user confirm lab {PW} 000000", SLOW)
        enable = con.run(f"usb share enable --by lab {PW} 000000", SLOW)
        wrong = con.run("usb share disable --by lab WrongPassw0rd! 000000", SLOW)
        audit = con.run("log show event 200", 120)

    assert "MFA codes are NOT checked" in boot, f"no lab banner at boot: {boot[-1500:]}"
    assert "user: added lab (admin)" in add, f"bootstrap add: {add[-600:]}"
    assert "user: lab active" in confirm, f"confirm with 000000: {confirm[-600:]}"
    assert "usb: sharing enabled" in enable, f"usb share enable with 000000: {enable[-600:]}"
    assert "user: bad credentials" in wrong, f"wrong password accepted: {wrong[-600:]}"
    assert "lab_no_mfa" in audit, f"no audit row for the skipped code check: {audit[-1500:]}"
