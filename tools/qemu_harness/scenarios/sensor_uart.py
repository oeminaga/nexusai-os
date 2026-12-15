"""test-sensor-uart: an EXTERNAL sensor over a real byte stream (2026-11-30).

The kernel (feature `sensor-uart-qemu`) talks over QEMU's second serial port
to `tools/nxss_ref_sensor.py`, a separate process-side implementation of the
sensor protocol (not the in-kernel emulator), so the two ends share no code:

- plug and play: a sensor that is plugged in is announced on the console
  with nothing typed; a declined one is not announced again;
  `vitals source add` with no port and no wire form scans,
  gives up cleanly when nobody is there, and detects text or binary itself,
- text form: found, confirmed, sensor-origin readings, finger off / on,
- the sensor is unplugged (`no data`, readings stale) and plugged in again:
  the same sensor resumes without a new confirmation,
- boot 2: the saved binding reconnects when the same sensor answers,
- boot 3: a sensor with another serial number is NOT connected, the sensor
  wizard (started by "how to connect sensors to monitor") walks scan, a
  non-answer, confirm and connect, and cancel leaves nothing connected,
- binary form: the same sensor code path in the other wire form.
"""
import os
import re
import sys
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.join(REPO, "tools"))
import nxss_ref_sensor  # noqa: E402


def ask(con, line, pattern, timeout=60):
    """Send `line` and wait for `pattern` (a `%` reading contains the
    harness's prompt marker, so `con.run` cannot be used for those)."""
    con.send_line(line)
    con.expect(pattern, timeout)


def wait_for(con, line, pattern, timeout, what):
    deadline = time.monotonic() + timeout
    while True:
        out = con.run(line, timeout=60)
        if re.search(pattern, out):
            return out
        assert time.monotonic() < deadline, f"{what}: {out}"
        time.sleep(1)


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "sensor-uart-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    tmp = tempfile.mkdtemp(prefix="nxs")
    sock = os.path.join(tmp, "sensor.sock")
    extra = [
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        # The second -serial is the guest's pl011@9040000: the sensor wire.
        "-chardev", f"socket,id=sensor,path={sock},server=on,wait=off",
        "-serial", "chardev:sensor",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)

    sensor = None
    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            # Nobody on the wire.
            out = con.run("vitals source add", timeout=60)
            assert "vitals: no sensor answered on uart" in out, out
            out = con.run("vitals source list", timeout=60)
            assert "vitals: no sensor source bound" in out, out
            out = con.run("vitals source add nosuch", timeout=60)
            assert "this build has: emulator uart" in out, out

            # The watch is off until the operator turns it on.
            out = con.run("vitals source list", timeout=60)
            assert "vitals: watching for a sensor on uart: off" in out, out
            out = con.run("vitals source watch on", timeout=60)
            assert "vitals: watching for a plugged-in sensor: on (saved)" in out, out

            # Plug and play: plug the sensor in and type nothing.  The device
            # notices it and asks.
            sensor = nxss_ref_sensor.over_socket(sock, wire="text").start()
            con.expect(r"vitals: sensor plugged in on uart: NexusAI Ref oximeter serial REF-0001, feeds spo2 pr pleth\.", 30)
            # Declined: it is not offered again by itself...
            out = con.run("vitals source cancel", timeout=60)
            assert "vitals: source not connected" in out, out
            time.sleep(7)
            out = con.run("vitals source list", timeout=60)
            assert con.transcript().count("sensor plugged in on uart") == 1, "announced again after cancel"
            assert "vitals: no sensor source bound" in out, out
            # ...but a scan the operator asks for finds it.
            out = con.run("vitals source add", timeout=60)
            assert "vitals: found NexusAI Ref oximeter serial REF-0001 on uart" in out, out
            assert "vitals: it will feed spo2 pr pleth on bed0" in out, out
            time.sleep(2)
            ask(con, "vitals show spo2", r"spo2 --- % disconnected")
            out = con.run("vitals source confirm", timeout=60)
            assert "vitals: source connected on bed0" in out, out
            assert "vitals: saved" in out, out
            time.sleep(3)
            ask(con, "vitals status", r"spo2 97 % ok sensor")
            con.expect(r"pr 72 bpm ok sensor", 60)
            out = con.run("vitals source list", timeout=60)
            assert "REF-0001 uart bed0 streaming UNVERIFIED" in out, out

            sensor.set_contact(False)
            time.sleep(2)
            ask(con, "vitals show spo2", r"spo2 --- % lead_off")
            sensor.set_contact(True)
            time.sleep(3)
            ask(con, "vitals show spo2", r"spo2 97 % ok")

            # Unplugged.
            sensor.stop()
            sensor._sock.close()
            wait_for(con, "vitals source list", r"no data UNVERIFIED", 30, "unplugged sensor not noticed")
            # Plugged in again: the same sensor resumes by itself.
            sensor = nxss_ref_sensor.over_socket(sock, wire="text", spo2=95).start()
            wait_for(con, "vitals source list", r"streaming UNVERIFIED", 30, "replugged sensor did not resume")
            time.sleep(2)
            ask(con, "vitals show spo2", r"spo2 95 % ok")
            sensor.stop()
            sensor._sock.close()
            sensor = None

        # Boot 2: the sensor is plugged in AFTER boot; it reconnects by itself.
        with QemuConsole(argv, log + ".boot2") as con:
            con.boot(timeout=300)
            out = con.run("vitals source list", timeout=60)
            assert "NexusAI Ref oximeter serial REF-0001 uart bed0 waiting for the saved sensor" in out, out
            sensor = nxss_ref_sensor.over_socket(sock, wire="text").start()
            wait_for(con, "vitals source list", r"streaming UNVERIFIED", 30, "saved sensor did not reconnect")
            time.sleep(2)
            ask(con, "vitals status", r"spo2 97 % ok sensor")
            sensor.stop()
            sensor._sock.close()
            sensor = None

        # Boot 3: another device answers on the saved wire - not connected.
        with QemuConsole(argv, log + ".boot3") as con:
            con.boot(timeout=300)
            sensor = nxss_ref_sensor.over_socket(sock, wire="text", serial="REF-9999").start()
            wait_for(con, "vitals source list", r"a different sensor answered", 30, "different sensor not refused")
            time.sleep(2)
            ask(con, "vitals show spo2", r"spo2 --- % disconnected")
            sensor.stop()
            sensor._sock.close()
            sensor = None
            out = con.run("vitals source cancel", timeout=60)

            # Binary form, same reference sensor.
            sensor = nxss_ref_sensor.over_socket(sock, wire="binary", serial="REF-0002").start()
            # The wizard, started by the question that began this work.
            con.send_line("how to connect sensors to monitor")
            con.expect(r"console: connecting a sensor -> starting the sensor wizard", 60)
            # One product profile ships (unreviewed): the wizard asks, and
            # shows no wiring from a profile nobody has signed.
            con.expect(r"wizard: which sensor product is it\?", 30)
            con.expect(r"1\) NexusAI NXSS reference oximeter", 30)
            con.expect(r"wizard: question -> Type the number of the product\.", 30)
            con.send_line("1")
            con.expect(r"wizard: sensor port uart", 30)
            con.expect(r"has not been reviewed, so its wiring is not shown here", 30)
            con.expect(r"wizard: this port needs no wiring", 30)
            con.expect(r"wizard: question -> Is the sensor wired and powered on\?", 30)
            con.send_line("yes")
            con.expect(r"vitals: found NexusAI Ref oximeter serial REF-0002 on uart", 60)
            con.expect(r"wizard: question -> Connect this sensor and show its readings as UNVERIFIED SOURCE\?", 30)
            # Anything but a yes connects nothing.
            con.send_line("maybe")
            con.expect(r"wizard: question -> Connect this sensor", 30)
            con.send_line("yes")
            con.expect(r"wizard: running -> vitals source confirm", 30)
            con.expect(r"vitals: source connected on bed0", 30)
            con.expect(r"wizard: connected\. Open a monitor screen", 30)
            time.sleep(3)
            ask(con, "vitals status", r"spo2 97 % ok sensor")
            out = con.run("vitals source list", timeout=60)
            assert "dropped frames=0 values=0" in out, out
            out = con.run("vitals source remove", timeout=60)
            assert "vitals: source removed from bed0" in out, out

            # Cancelling leaves nothing connected.
            con.send_line("vitals source wizard")
            con.expect(r"wizard: question -> Type the number of the product\.", 60)
            con.send_line("0")  # not sure: generic instructions
            con.expect(r"wizard: question -> Is the sensor wired and powered on\?", 30)
            con.send_line("cancel")
            con.expect(r"wizard: cancelled, nothing was connected", 30)
            out = con.run("vitals source list", timeout=60)
            assert "vitals: no sensor source bound" in out, out
            # The wizard is over: a normal command runs as one.
            out = con.run("vitals source add", timeout=60)
            assert "vitals: found NexusAI Ref oximeter serial REF-0002 on uart" in out, out
            con.run("vitals source cancel", timeout=60)
    finally:
        if sensor is not None:
            sensor.stop()
    os.unlink(disk)
    print("sensor_uart: PASS")
    return 0
