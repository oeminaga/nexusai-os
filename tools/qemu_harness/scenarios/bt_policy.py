"""test-bt-policy: the hospital's signed Bluetooth policy (2026-12-29).

Disk and keys as in scenarios/mdm.py, the simulated sensor as in
scenarios/bt.py; no radio.  `fault inject bt-sim-io` changes what the sensor
can show (1 = digits and yes/no, 3 = nothing) from the next start of the radio.
A restarted radio is a sensor that forgot its pairings.

Boot 1, a sensor with a display:
- no policy: as before, only an Admin pairs, and the report says nothing;
- `high`: an unpaired link is good for nothing, console and Python alike, not
  even the agent's; an app is staff: no switch, no forget; staff pair with the typed yes; the saved pairing is taken
  up again; an Admin can switch the radio off and not on;
- `high` with another sensor listed: the link is closed, no new one;
- the radio switched off by a profile under an open app: the app reads on, no
  new link, off once the app has ended.
Boot 2: the policy and the Admin's switch are there before anything else.
Boot 3, with a damaged policy: nothing uses the radio, no Admin gets past it,
`mdm apply` brings it back.  Then a sensor without a display: `standard` wants
an Admin, `high` does not use that pairing, `basic` lets staff pair,
`unmanaged` gives the device back to its Admin.
The sensor's address is in no event row and not in the report.
"""
import os
import re
import time

from harness import QemuConsole, qemu_virt_argv
from scenarios.mdm import INC, deliver, set_clock

PASSWORD = "Correct-Horse-7!"
BY = f"--by lab {PASSWORD} 000000"
SLOW = 300  # PBKDF2 under TCG
PEER = "c0:ff:ee:00:00:01"
RECORD = "bt: handle 12: 300 bytes"
READ = (
    "python -c exec(%r)" % (
        "import bluetooth as b\ntry:\n print('PY read', len(b.Device(0,'x').read(12)))\n"
        "except b.Denied as e:\n print('PY Denied', e.args[0])"
    )
)
CONNECT = (
    "python -c exec(%r)" % (
        "import bluetooth as b\ntry:\n b.connect('" + PEER + "')\n print('PY connected')\n"
        "except b.Denied as e:\n print('PY Denied', e.args[0])"
    )
)

# An app is staff (2026-12-30): neither switch nor forget; it pairs what staff may.
APP_ADMIN = (
    "python -c exec(%r)" % (
        "import bluetooth as b\nfor f in (b.on, b.off, lambda: b.forget('" + PEER + "')):\n"
        " try:\n  f()\n  print('PY allowed')\n except b.Denied as e:\n  print('PY staff', e.args[0])"
    )
)
APP_PAIR = (
    "python -c exec(%r)" % (
        "import bluetooth as b\nd=b.Device(0,'x')\ntry:\n r=d.pair()\n"
        " if r['state']=='confirm': r=d.confirm(True)\n print('PY pair', r['state'], r.get('authenticated'))\n"
        "except b.Denied as e:\n print('PY Denied', e.args[0])"
    )
)


class Bed:
    def __init__(self, con):
        self.con = con

    def say(self, line, *wanted, never=(), timeout=120):
        out = self.con.run(line, timeout=timeout)
        for want in wanted:
            assert want in out, f"{line!r}: want {want!r}: {out[-700:]}"
        for word in never:
            assert word not in out, f"{line!r}: must not say {word!r}: {out[-700:]}"
        return out

    def until(self, line, want, tries=25):
        for _ in range(tries):
            out = self.con.run(line, timeout=60)
            if want in out:
                return out
            time.sleep(1)  # the idle prompt looks every five seconds
        raise AssertionError(f"{line!r} never said {want!r}: {out[-700:]}")

    def on_record(self, *wanted):
        """The rows of what was just done, without the sensor's address.  Asked
        at once: the event file keeps 14 KiB and `log show` the end of it."""
        rows = [r for r in self.say("log show event 40").splitlines() if "target=bluetooth" in r]
        for want in wanted:
            assert any(want in r for r in rows), f"no row {want!r}: {rows[-8:]}"
        assert not any(PEER in r for r in rows), f"an address in an event row: {rows[-8:]}"

    def app_is_no_admin(self):
        out = self.say(APP_ADMIN, never=("PY allowed",))
        assert out.count("PY staff 129") == 3, f"an app acted as the Admin: {out[-700:]}"

    def profile(self, name, seq):
        deliver(self.con, name)
        self.con.wait_transcript(rf"mdm: profile seq {seq} applied", 90)

    def connect(self):
        self.say(f"bt connect {PEER}", "bt: connected, connection 0")

    def pair(self, by=""):
        """With the digits: compares them and types yes."""
        out = self.say(f"bt pair 0 {by}".strip(), timeout=SLOW)
        if re.search(r"must show \d{6}", out):
            # A second request must not take the open question away.
            self.say("bt pair 0", "busy", never=("must show",))
            out = self.say("bt confirm 0 yes")
        return out


def machine(kernel, cpu_args):
    return qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={os.environ['NEXUSAI_MDM_TEST_DISK']},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-rtc", "base=1990-01-01T00:00:00",
    ])


def run(kernel, log, cpu_args):
    for number, boot in enumerate((with_display, restarted, damaged_then_no_display), 1):
        with QemuConsole(machine(kernel, cpu_args), f"{log}.{number}") as con:
            con.boot(timeout=300)
            boot(Bed(con))
        print(f"bt_policy: boot {number} ok")
    print("bt_policy: PASS")


def with_display(bed):
    say = bed.say
    set_clock(bed.con)
    say(f"user add lab admin {PASSWORD}", timeout=SLOW)
    say(f"user confirm lab {PASSWORD} 000000", "user: lab active", timeout=SLOW)

    # No policy.
    say("bt status", "bt: off (a signed profile switches it on", never=("policy",))
    say("bt on", "bt: denied: sign in")
    say(f"bt on {BY}", "bt: on (saved)", timeout=SLOW)
    bed.until("bt status", "bt: up")
    bed.connect()
    say("bt pair 0", "bt: denied: sign in")
    say("mdm report", never=("bluetooth",))

    # high, this sensor listed: the open link stays and is worth nothing yet.
    bed.profile("high", 5)
    bed.until("bt status", "bt: policy high (profile 5), 1 sensors listed")
    say("bt chars 0", "refused by policy: this level needs a six-digit code")
    say("bt subscribe 0 7", "refused by policy: this level needs a six-digit code")
    say(READ, "PY Denied 129")
    bed.app_is_no_admin()
    say("bt status", "bt: up")
    # The agent pairs only a device it connected itself (2026-12-30).
    say("fault as-agent bt pair 0", "no such connection", never=("must show",))
    # A file of console lines must not pair: nobody would compare the digits.
    say("write /var/pair.txt bt pair 0")
    say("write /var/yes.txt bt confirm 0 yes")
    say("script run /var/pair.txt", "bt: denied: a person types this", never=("must show",))
    bed.on_record("target=bluetooth/bond outcome=denied")
    say("bt pair 0", "must show", timeout=SLOW)
    say("script run /var/yes.txt", "bt: denied: a person types this", never=("identity is proven",))
    say("bt confirm 0 yes | grep bt", never=("identity is proven",))
    say("bt confirm 0 no")
    say("bt bonds", "no saved pairings")
    if "not encrypted" not in say("bt status"):
        bed.connect()
    assert "identity is proven" in bed.pair(), "staff could not pair a listed sensor"
    bed.on_record("target=bluetooth/bond outcome=success", "by_policy")
    say("bt read 0 12", RECORD)
    say(READ, "PY read 300")
    say("bt disconnect 0", "bt: disconnected")
    bed.connect()
    say("bt read 0 12", RECORD)
    say("bt on", "at level high only a profile switches Bluetooth on", never=("sign in",))
    say("mdm report", "bluetooth on high listed 1", never=(PEER,))

    # high, another sensor listed.
    bed.profile("other", 6)
    bed.con.wait_transcript("connection 0 closed: the signed policy does not list this sensor", 60)
    say(f"bt connect {PEER}", "refused by policy: this sensor is not listed")
    bed.on_record("target=bluetooth/policy outcome=denied")
    say(CONNECT, "PY Denied 129")
    say("bt bonds", PEER)

    # Off, under an open app.
    bed.profile("again", 7)
    bed.connect()
    say("bt read 0 12", RECORD)
    say("python -c import _gui; _gui.set_background_active(1, 1)")
    bed.profile("dark", 8)
    say("bt status", "bt: policy high (profile 8)", "connection 0")
    say(READ, "PY read 300")
    say(f"bt connect {PEER}", "switched off")
    say("bt scan 1", "switched off")
    say("mdm report", "bluetooth on high listed 1")
    say("python -c import _gui; _gui.set_background_active(0, 0)")
    bed.until("bt status", "bt: off (only a signed profile switches it on)")
    say("mdm report", "bluetooth off high listed 1")

    # A profile switches it on, an Admin off.
    bed.profile("light", 9)
    bed.until("bt status", "bt: up")
    say(f"bt off {BY}", "bt: off (saved)", timeout=SLOW)
    say(f"bt on {BY}", "at level high only a profile", timeout=SLOW)
    say("cat /var/nxmdm/report.txt", "bluetooth off high listed 1")
    quiet(bed)


def restarted(bed):
    say = bed.say
    say("bt status", "bt: policy high (profile 9), 1 sensors listed", "bt: off")
    say("bt on", "at level high only a profile")
    say(f"rm {INC}/profile.conf")
    say("write /etc/agentic/bt/policy.conf x", never=("written",))
    say("fault inject bt-policy-damage", "restart to see it")


def damaged_then_no_display(bed):
    say = bed.say
    bed.con.wait_transcript("bt: off: the signed policy cannot be read; run mdm apply", 10)
    say("bt status", "the signed policy cannot be read")
    say(f"bt connect {PEER}", "refused: the signed Bluetooth policy cannot be read")
    say(f"bt on {BY}", "refused: the signed Bluetooth policy cannot be read", timeout=SLOW)
    say(READ, "PY Denied 129")
    say("mdm report", "bluetooth damaged")
    say(f"cp /var/mdmtest/light.conf {INC}/profile.conf")
    say("mdm apply")
    say("bt status", "bt: policy high (profile 9), 1 sensors listed", "bt: off")

    # standard, and a sensor that cannot show digits.  It is a new one to the
    # device: connected by the typed address, before any scan.
    set_clock(bed.con)
    say("fault inject bt-sim-io 3")
    bed.profile("standard", 10)
    bed.until("bt status", "bt: up")
    say(f"bt forget {PEER}", "bt: denied: sign in")
    say(f"bt forget {PEER} {BY}", "bt: pairing removed", timeout=SLOW)
    bed.connect()
    say("bt pair 0", "refused by policy: an Admin has to pair this sensor")
    # The same end for an app: without a code nothing is saved.
    say(APP_PAIR, "PY pair failed", timeout=SLOW)
    if "connection 0" not in say("bt status"):
        bed.connect()
    say("bt bonds", never=(PEER,))
    say("bt read 0 12", never=(RECORD,))
    assert "paired WITHOUT a code" in bed.pair(BY), "an Admin could not pair at standard"
    say("bt read 0 12", RECORD)

    bed.profile("strict", 11)
    bed.until("bt status", "bt: policy high (profile 11)")
    say("bt read 0 12", "this sensor was paired without a code", never=(RECORD,))
    say(READ, "PY Denied 129")

    # Another profile under an open app keeps links in use, not this one.
    say("python -c import _gui; _gui.set_background_active(1, 1)")
    bed.profile("stricter", 12)
    say("bt status", "bt: policy high (profile 12)", "connection 0")
    say(READ, "PY Denied 129")
    # Nor by way of a profile that ends the policy in between.
    bed.profile("released", 13)
    say(READ, never=("PY read",))
    bed.profile("retaken", 14)
    say("bt status", "bt: policy high (profile 14)", "connection 0")
    say(READ, "PY Denied 129")
    say("python -c import _gui; _gui.set_background_active(0, 0)")

    bed.profile("basic", 15)
    bed.until("bt status", "bt: policy basic (profile 15)")
    say(f"bt forget {PEER} {BY}", "bt: pairing removed", timeout=SLOW)
    say("bt disconnect 0", "bt: disconnected")
    bed.connect()
    assert "paired WITHOUT a code" in bed.pair(), "staff could not pair at basic"
    say("bt read 0 12", RECORD)

    bed.profile("unmanaged", 16)
    bed.until("bt status", "bt: off (a signed profile switches it on")
    say("bt status", never=("policy",))
    say("mdm report", never=("bluetooth",))
    say(f"bt on {BY}", "bt: on (saved)", timeout=SLOW)
    bed.until("bt status", "bt: up")
    bed.connect()
    say("bt pair 0", "bt: denied: sign in")

    # A profile that excludes the sensor while its six digits are compared.
    # The radio restarts, so that the sensor can show digits again.
    say("fault inject bt-sim-io 4")
    say(f"bt off {BY}", "bt: off (saved)", timeout=SLOW)
    bed.profile("late", 17)
    bed.until("bt status", "bt: up")
    say(f"bt forget {PEER} {BY}", "bt: pairing removed", timeout=SLOW)
    bed.connect()
    # An app pairs a listed sensor with its six digits, like staff.
    say(APP_PAIR, "PY pair done True", timeout=SLOW)
    bed.on_record("target=bluetooth/bond outcome=success reason=paired_authenticated_by_app")
    say("bt read 0 12", RECORD)
    bed.app_is_no_admin()
    say("bt bonds", PEER)
    say(f"bt forget {PEER} {BY}", "bt: pairing removed", timeout=SLOW)
    say("bt disconnect 0", "bt: disconnected")
    bed.connect()
    say("python -c import _gui; _gui.set_background_active(1, 1)")
    say("bt pair 0", "must show", timeout=SLOW)
    bed.profile("later", 18)
    say("bt confirm 0 yes", "the signed policy does not allow this pairing")
    say("bt bonds", never=(PEER,))
    say("python -c import _gui; _gui.set_background_active(0, 0)")
    quiet(bed)


def quiet(bed):
    bed.say("audit verify", "audit: persisted chain OK", never=("BROKEN",), timeout=SLOW)
