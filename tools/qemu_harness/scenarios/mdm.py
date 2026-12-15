"""test-mdm: a signed management profile on the device (2026-12-13).

The disk is staged by the Makefile target with profiles signed by a
throwaway config-signing key (tools/qemu_harness/mdm_stage.py); the kernel
is built with that key and the device id `ward3-bed2`.  "Delivery" is a copy
into /var/nxmdm/incoming, which is what `nxdev push` does.

One QEMU process, two boots (the profile's own reboot command):

- nothing delivered: the report says profile-seq 0, compliant yes;
- p1 is picked up BY ITSELF at the idle prompt: startup app set, its command
  runs the app once, the report names the missing required app;
- refusals, each leaving the applied state alone: tampered body (MD10),
  another device (MD07), an older sequence (MD08), an unknown command verb
  in a correctly signed file (MD03); agent origin may not run `mdm apply`
  nor write, replace or remove a file in the delivery folder;
  a console write to the kernel-only state and report files is refused;
- p2: command 1 is NOT run again, command 2 reboots the device;
- after that reboot: no second reboot, the startup app the profile chose
  is announced (a key cancels it), the profile still on the disk is applied with 0 commands.
"""
import os

from harness import BANNER, PROMPT, QemuConsole, qemu_virt_argv

INC = "/var/nxmdm/incoming"


def deliver(con, name):
    con.run(f"cp /var/mdmtest/{name}.conf {INC}/profile.conf", timeout=60)
    con.run(f"cp /var/mdmtest/{name}.conf.sig {INC}/profile.conf.sig", timeout=60)


def refused(con, name, code):
    con.run(f"rm {INC}/profile.conf.sig", timeout=60)
    con.run(f"rm {INC}/profile.conf", timeout=60)
    deliver(con, name)
    out = con.run("mdm apply", timeout=120)
    assert f"mdm: profile refused ({code})" in out, f"{name}: want {code}: {out[-400:]}"
    status = con.run("mdm status", timeout=60)
    assert "profile-seq 5" in status and "last-command 1" in status, \
        f"{name}: a refused profile changed the state: {status[-400:]}"
    assert f"profile-refused {code}" in status and "compliant no" in status, status[-400:]


def run(kernel, log, cpu_args):
    disk = os.environ["NEXUSAI_MDM_TEST_DISK"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        out = con.run("mdm status", timeout=60)
        assert "device ward3-bed2" in out and "profile-seq 0" in out and "compliant yes" in out, out[-400:]
        # An app that prints, so a run is visible on the console.
        con.run("write /sandbox/door-alert/main.py print('mdm ran the app')", timeout=60)

        # p1, picked up by itself.
        deliver(con, "p1")
        con.wait_transcript(r"mdm: profile seq 5 applied, 1 command\(s\)", 60)
        con.wait_transcript(r"mdm: command 1 run-app door-alert", 30)
        con.wait_transcript(r"mdm ran the app", 60)
        con.run("pwd", timeout=120)
        out = con.run("mdm report", timeout=60)
        for want in ("profile-seq 5", "last-command 1", "startup door-alert",
                     "app door-alert python", "missing missing-app", "compliant no",
                     "report written"):
            assert want in out, f"report lacks {want!r}: {out[-600:]}"
        assert "missing door-alert" not in out, out[-400:]
        out = con.run("cat /var/nxmdm/report.txt", timeout=60)
        assert "nxmdm-report 1" in out and "missing missing-app" in out, out[-400:]
        out = con.run("startup status", timeout=60)
        assert "saved: app door-alert" in out, f"the profile did not set the startup app: {out[-300:]}"
        runs = con.transcript().count("mdm ran the app")

        refused(con, "tamper", "MD10")
        refused(con, "other", "MD07")
        refused(con, "old", "MD08")
        refused(con, "wipe", "MD03")
        out = con.run("startup status", timeout=60)
        assert "saved: app door-alert" in out, f"a refused profile changed a setting: {out[-300:]}"

        # The agent may not deliver, withdraw or swap a profile.
        out = con.run(f"fault as-agent cp /var/mdmtest/p2.conf {INC}/profile.conf", timeout=60)
        out += con.run(f"fault as-agent rm {INC}/profile.conf.sig", timeout=60)
        out = con.run(f"ls {INC}", timeout=60)
        assert "profile.conf.sig" in out, f"the agent removed a delivered file: {out[-300:]}"
        out = con.run(f"cat {INC}/profile.conf", timeout=60)
        assert "command 9 wipe" in out, f"the agent replaced a delivered profile: {out[-300:]}"
        out = con.run("fault as-agent mdm apply", timeout=60)
        assert "denied" in out, f"agent origin applied a profile: {out[-300:]}"
        con.run("write /etc/agentic/mdm.state seq 0", timeout=60)
        con.run("write /var/nxmdm/report.txt compliant yes", timeout=60)
        out = con.run("mdm status", timeout=60)
        assert "profile-seq 5" in out, f"a console write reached the state file: {out[-300:]}"
        out = con.run("cat /var/nxmdm/report.txt", timeout=60)
        assert "nxmdm-report 1" in out, f"a console write reached the report: {out[-300:]}"
        assert con.transcript().count("mdm ran the app") == runs, "a refused profile ran a command"

        # p2: command 1 is known, command 2 reboots.
        con.run(f"rm {INC}/profile.conf.sig", timeout=60)
        con.run(f"rm {INC}/profile.conf", timeout=60)
        deliver(con, "p2")
        con.wait_transcript(r"mdm: profile seq 6 applied, 1 command\(s\)", 60)
        con.wait_transcript(r"mdm: command 2 reboot in 10 s", 30)
        assert con.transcript().count("mdm ran the app") == runs, "command 1 ran a second time"

        # The device comes back by itself.
        con.expect(BANNER, 300)
        con.expect(PROMPT, 120)
        con.wait_transcript(r"startup: running app door-alert in 5 s", 120)
        # The run itself is test-startup-app's subject; a key cancels it here.
        con.send_raw(b"\r")
        con.wait_transcript(r"startup: cancelled by a key", 30)
        out = con.run("mdm status", timeout=60)
        assert "profile-seq 6" in out and "last-command 2" in out and "compliant yes" in out, out[-400:]
        assert con.transcript().count("mdm: command 2 reboot") == 1, "the reboot command ran again"
        # The applied profile is still in the folder.  It does not undo what
        # an Admin sets on the device afterwards, at a look or at a boot.
        out = con.run("user add lab admin Correct-Horse-7!", timeout=120)
        con.run("user confirm lab Correct-Horse-7! 000000", timeout=120)
        out = con.run("startup off --by lab Correct-Horse-7! 000000", timeout=120)
        assert "startup: off" in out, out[-300:]
        out = con.run("mdm apply", timeout=120)
        assert "refused" not in out, out[-300:]
        out = con.run("startup status", timeout=60)
        assert "at boot: nothing" in out, f"an applied profile overrode the operator: {out[-300:]}"
        assert con.transcript().count("profile seq 6 applied") == 1, "the applied profile was applied again"
    print("mdm: PASS")
