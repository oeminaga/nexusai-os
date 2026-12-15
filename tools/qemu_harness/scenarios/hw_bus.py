"""test-hw-bus: I2C/SPI app access on a default QEMU build (2026-11-05).

QEMU (and every non-5B build) carries an EMPTY bus table: the console verbs and
`machine` still exist but nothing is openable.  This pins the fail-closed side
that CI can see: `bus list` says so, `i2c scan 1` is refused cleanly and the
prompt returns, `machine.I2C(1)` raises OSError(ENODEV = 19), and the two
MicroPython options the sensor drivers need (struct, memoryview) are compiled
in.  Real-bus behaviour is the operator board checklist (docs/python_api/machine.md).
"""
import re

from harness import QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        b_out = con.run("bus list", timeout=60)
        s_out = con.run("i2c scan 1", timeout=60)
        # The prompt must come back after the refusal: a second command answers.
        s2_out = con.run("bus list", timeout=60)
        m_out = con.run("python -c import machine; machine.I2C(1)", timeout=120)
        u_out = con.run("python -c import struct; print(struct.unpack('<h', b'\\x01\\x02') == (513,))", timeout=120)
        v_out = con.run("python -c print(len(memoryview(bytearray(4))[1:3]))", timeout=120)

    assert re.search(r"no buses on this board", b_out), f"bus list: {b_out.strip()[-300:]}"
    # Off the 5B the cfg-gated executor answers "no buses on this board"; a
    # table-backed build answers "no such bus" for an unknown name.  Either is
    # the clean refusal (observed text on this build: "i2c: 1: no buses ...").
    assert re.search(r"no such bus|no buses on this board", s_out), f"i2c scan 1 not refused: {s_out.strip()[-300:]}"
    assert re.search(r"no buses on this board", s2_out), f"prompt did not return after refusal: {s2_out.strip()[-300:]}"
    assert re.search(r"OSError: (\[Errno )?19\b|OSError.*ENODEV", m_out), (
        f"machine.I2C(1) did not raise OSError errno 19: {m_out.strip()[-300:]}"
    )
    assert re.search(r"(?m)^True\s*$", u_out), f"struct.unpack mismatch: {u_out.strip()[-300:]}"
    assert re.search(r"(?m)^2\s*$", v_out), f"memoryview slice length != 2: {v_out.strip()[-300:]}"
