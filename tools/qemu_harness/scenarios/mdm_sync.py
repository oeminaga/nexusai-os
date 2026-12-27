"""test-mdm-sync: the management check-in against the real certsvc
(2026-12-26).  LOCAL ONLY (Docker), like cert_sync.py, whose stack it uses.

The hospital's part goes the hospital's way: its public key is registered with
the console command, and an admin uploads and an approver releases each profile
through the portal (`tools/nxmdm.py sign` made the upload text).  Everything
the device sees comes from the service over its board listener.

- an unmanaged board: the check-in is healthy and says so;
- `mdm sync` fetches, applies and runs the command; its result reaches the
  service by itself; a second check-in fetches nothing;
- the agent cannot start a check-in;
- a profile changed in the service's database is refused by the DEVICE (MD10),
  the service learns it, and it is not judged again;
- service down: `mdm sync` fails, and the retry runs from inside an open app -
  the lock takes effect there;
- after a restart the first check-in lifts the lock by itself;
- a deactivated board is refused and keeps its state.
"""
import os
import pathlib
import shutil
import subprocess
import sys
import time

from harness import PROMPT, QemuConsole, qemu_virt_argv
from scenarios.cert_sync import E2E, KIOSK, crun, expect_in, host, power_off

APP = "ward-app"


class Service:
    """The hospital's side."""

    def __init__(self):
        sys.path.insert(0, str(E2E))
        import common
        import flows
        self.common = common
        state = flows.load_state()
        self.board = state["board_id"]
        self.admin, self.approver, self.tenant = flows.tenant_admin(state)
        self.device = f"/portal/api/tenants/{self.tenant}/devices/{self.board}"
        self.profiles = {}

    def sql(self, text):
        done = self.common.compose("exec", "-T", "postgres", "psql", "-U", "certsvc", "-d", "certsvc",
                                   "-v", "ON_ERROR_STOP=1", "-tAc", text, capture=True)
        return done.stdout.strip()

    def register_key(self):
        keys = pathlib.Path(os.environ["NEXUSAI_MDM_TEST_PROFILES"]).parent
        ed25519 = subprocess.run(
            [sys.executable, str(E2E.parent / "sign_config.py"), "pubkey-hex", "--key", str(keys / "mgmt.pem")],  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host test tool; argument list, no shell
            check=True, capture_output=True, text=True).stdout.strip()
        shutil.copy(keys / "mgmt-pq.pub", self.common.OUT / "to-service" / "mgmt-pq.pub")
        said = self.common.certsvc_cli("mdm-key", "register", self.tenant, ed25519, "/e2e/mgmt-pq.pub")
        assert "management key registered; fingerprint " in said, said

    def manage(self, device):
        self.admin.post_json(f"{self.device}/device-id", {"device_id": device})

    def upload(self, name):
        text = (pathlib.Path(os.environ["NEXUSAI_MDM_TEST_PROFILES"]) / f"{name}.conf.upload").read_text()
        done = self.admin.post_json(f"{self.device}/profiles", {"profile": text}, expect=(201,))
        self.profiles[name] = done["profile_id"]

    def release(self, name):
        self.upload(name)
        self.decide(self.approver, name, "approve")

    def decide(self, who, name, word):
        who.post_json(f"{self.device}/profiles/{self.profiles[name]}/{word}", {})

    def tamper(self, name):
        """Somebody with the database changes a released profile."""
        self.sql("ALTER TABLE mdm_profiles DISABLE TRIGGER mdm_profiles_guard; "
                 "UPDATE mdm_profiles SET body = convert_to(replace(convert_from(body, 'UTF8'), "
                 f"'{APP}', 'ward-spy'), 'UTF8') WHERE id = '{self.profiles[name]}'; "
                 "ALTER TABLE mdm_profiles ENABLE TRIGGER mdm_profiles_guard")

    def outcome(self):
        return self.sql(f"SELECT outcome FROM mdm_reports WHERE board_id = '{self.board}'")

    def wait_outcome(self, want, timeout=120):
        deadline = time.monotonic() + timeout
        while want not in (have := self.outcome()):
            assert time.monotonic() < deadline, f"the service has {have!r}, not {want!r}"
            time.sleep(2)


def sync(con, want):
    out = crun(con, "mdm sync", timeout=180, expect=r"mdm: (check-in (done|failed)|no check-in)")
    expect_in(out, want, "mdm sync")
    return out


def status(con, *wanted):
    out = crun(con, "mdm status", timeout=60)
    for want in wanted:
        expect_in(out, want, "mdm status")
    return out


def run(kernel, log, cpu_args):
    disk = os.environ["NEXUSAI_MDM_TEST_DISK"]
    service = Service()
    argv = qemu_virt_argv(str(kernel), cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", "user,id=net0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        managed(con, service)
        in_open_app(con, service)
    with QemuConsole(argv, f"{log}.boot2") as con:
        con.boot(timeout=300)
        # The lock is still on; what lifts it was released meanwhile.
        con.wait_transcript(r"mdm: profile seq 8 applied", 180)
        status(con, "lock off", "profile-seq 8")
        service.wait_outcome("seq 8; lock off")
        host("actions.py", "deactivate-board")
        sync(con, "mdm: check-in failed (server-refused-403)")
        status(con, "profile-seq 8", "last check-in failed: server-refused-403")
        out = crun(con, "audit verify", timeout=120)
        expect_in(out, "OK", "audit chain")
        power_off(con)
    print("mdm_sync: PASS")


def managed(con, service):
    con.wait_transcript(r"mdm: check-in done: device not set up at the service", 240)
    status(con, "profile-seq 0", "last check-in device not set up at the service")
    service.register_key()
    service.manage("ward3-bed2")
    sync(con, "mdm: check-in done: no profile yet")
    assert service.outcome().startswith("seq 0; lock off; compliant yes"), service.outcome()

    # Uploaded alone, it goes nowhere.
    service.upload("s5")
    sync(con, "mdm: check-in done: no profile yet")
    service.decide(service.approver, "s5", "approve")
    out = crun(con, "fault as-agent mdm sync", timeout=60)
    expect_in(out, "mdm: denied", "agent")
    status(con, "profile-seq 0")
    out = sync(con, "mdm: check-in done: profile fetched")
    expect_in(out, "mdm: profile seq 5 applied, 1 command(s)", "applied")
    con.wait_transcript(r"mdm ran the app", 60)
    # Nobody asks for this one.
    service.wait_outcome(f"command 1 run-app {APP} done")
    sync(con, "mdm: check-in done: up to date")

    service.release("s6")
    service.tamper("s6")
    out = sync(con, "mdm: check-in done: profile fetched")
    expect_in(out, "mdm: profile refused (MD10 ", "changed at the service")
    assert "refused MD10" in service.outcome(), service.outcome()
    status(con, "profile-seq 5", "profile-refused MD10")
    sync(con, "mdm: check-in done: profile not taken")
    service.decide(service.admin, "s6", "withdraw")
    sync(con, "mdm: check-in done: up to date")


def in_open_app(con, service):
    body = ", ".join(repr(line) for line in KIOSK)
    crun(con, f"python -c f=open('/var/kiosk.py','w'); f.write(chr(10).join([{body}])); f.close()",
         timeout=120)
    service.release("s7")
    host("stack.py", "stop-service")
    sync(con, "mdm: check-in failed (tcp-connect)")
    mark = len(con.transcript())
    con.send_line("python -c exec(open('/var/kiosk.py').read())")
    con.expect(r"KIOSK-READY", 180)
    host("stack.py", "service", "full")
    con.expect(r"mdm: profile seq 7 applied, 0 command\(s\)", 420)
    assert "KIOSK-DONE" not in con.transcript()[mark:], "the app was ended"
    service.wait_outcome("seq 7; lock on")
    con.send_raw(b"\x03")
    con.expect(r"KIOSK-DONE", 60)
    con.expect(PROMPT, 60)
    expect_in(crun(con, "ls /", timeout=60), "locked by management", "locked")
    service.release("s8")
    # `shutdown` is a refused line here: give the log writers time to end.
    time.sleep(10)
