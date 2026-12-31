"""test-sensor-agent: an agent origin can neither start, answer nor drive the
sensor wizard or connect a sensor (2026-12-01), nor join or leave a Wi-Fi
network (2026-12-17).

Needs the test-only `fault as-agent <line>` verb (feature `fault-injection`),
which runs a console line through the real command funnel with an agent
origin - the way delegated agent scripts and SSH exec reach it.  The
operator's own lines are typed normally in between to prove the wizard is
undisturbed by the refused ones.
"""
import re

from harness import QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    extra = ["-device", "virtio-gpu-pci"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        deny = "vitals: denied: a sensor source is connected by the operator, never by an agent"

        # Verbs refuse an agent origin.
        for line in ("vitals source add", "vitals source confirm", "vitals source remove",
                     "vitals source wizard"):
            out = con.run(f"fault as-agent {line}", timeout=60)
            assert deny in out, (line, out)
        out = con.run("vitals source list", timeout=60)
        assert "vitals: no sensor source bound" in out, out

        # The operator starts the wizard; an agent line cannot answer it.
        con.send_line("vitals source wizard")
        con.expect(r"wizard: question -> Type the number of the product\.", 60)
        con.send_line("fault as-agent 1")
        con.expect(r"wizard: denied: the sensor wizard only takes answers typed by the operator", 30)
        # ...and cancelling by agent does not end it either.
        con.send_line("fault as-agent cancel")
        con.expect(r"wizard: denied: the sensor wizard only takes answers typed by the operator", 30)
        # Still waiting exactly where it was: the operator's own answer works.
        con.send_line("hmm")
        con.expect(r"wizard: question -> Please type a number from 0 to 1\.", 30)
        con.send_line("cancel")
        con.expect(r"wizard: cancelled, nothing was connected", 30)
        out = con.run("vitals source list", timeout=60)
        assert "vitals: no sensor source bound" in out, out
        assert not re.search(r"streaming|found \(not confirmed\)", out), out

        # The Wi-Fi radio, saved networks and settings are operator-only
        # (2026-12-17); reading the state stays allowed, and since 2026-12-30
        # (owner decision) the agent may join a network without a password
        # and leave one; it never carries a password (review, same day).
        wifi_deny = "wifi: refused for agent origin"
        for line in ("wifi connect LabNet notasecret", "wifi connect --wpa3 LabNet notasecret",
                     "wifi configure LabNet notasecret", "wifi forget", "wifi enterprise LabNet peap",
                     "wifi on", "wifi off", "wifi hw probe", "wifi newverb"):
            out = con.run(f"fault as-agent {line}", timeout=60)
            assert wifi_deny in out, (line, out)
        for line in ("wifi status", "wifi", "wifi scan", "wifi hw",
                     "wifi connect LabNet", "wifi disconnect"):
            out = con.run(f"fault as-agent {line}", timeout=60)
            assert wifi_deny not in out, (line, out)
    print("sensor_agent: PASS")
    return 0
