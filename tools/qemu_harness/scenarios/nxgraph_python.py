"""test-nxgraph-python: NXGraph models from device-side Python (2026-11-15).

`nn.NxModel` (micropython_port/nn.py) -> the native `nxgraph` module ->
`nexusai_nxgraph_run` in src/kernel/python.rs -> the same executor and NPU
backend as `ai nxgraph run`.  Until this scenario nothing exercised that
path end to end.

Stages the `seg_tiny` fixture (Conv, ConvTranspose, bilinear Resize,
Sigmoid — its ConvTranspose runs on the token-batched int8 path) plus its
input and onnxruntime float golden onto the device over the console, runs a
Python script that loads the model through `nn.NxModel`, and checks:

  * probe geometry (input_len 768, output_len 1024);
  * output cosine against the float golden >= 0.999, computed on the device;
  * the matvec counters show the NPU (emulated under QEMU) was used;
  * a wrong-length input raises ValueError instead of running.
"""
import os
import re
import sys

from harness import QemuConsole, qemu_virt_argv

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from stage_file import stage  # noqa: E402

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
FIX = os.path.join(REPO, "tests", "fixtures", "nxgraph", "seg_tiny")

SCRIPT = """\
import nn, struct
m = nn.NxModel('/var/nx/seg.nxgraph')
print('NXPY probe in=%d out=%d ops=%d' % (m.input_len, m.output_len, m.ops))
x = open('/var/nx/in.f32le', 'rb').read()
want = struct.unpack('<%df' % m.output_len, open('/var/nx/want.f32le', 'rb').read())
got = struct.unpack('<%df' % m.output_len, m.run(x))
ab = sum(a * b for a, b in zip(got, want))
aa = sum(a * a for a in got)
bb = sum(b * b for b in want)
cos = ab / (aa * bb) ** 0.5  # no `math`: MICROPY_PY_MATH is 0
r = m.last_run
print('NXPY run cos=%.5f npu=%d cpu=%d' % (cos, r['npu_matvecs'], r['cpu_matvecs']))
try:
    m.run(b'\\x00' * 8)
    print('NXPY badlen ran')
except ValueError:
    print('NXPY badlen ValueError')
print('NXPY PASS' if cos >= 0.999 and r['npu_matvecs'] > 0 else 'NXPY FAIL')
"""


def _read(name):
    with open(os.path.join(FIX, name), "rb") as f:
        return f.read()


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M",
                          extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run("mkdir /var/nx", timeout=60)
        stage(con, "/var/nx/seg.nxgraph", _read("seg_tiny.nxgraph"))
        stage(con, "/var/nx/in.f32le", _read("input.f32le"))
        stage(con, "/var/nx/want.f32le", _read("expected.f32le"))
        stage(con, "/var/nx/check.py", SCRIPT.encode())
        out = con.run("python run /var/nx/check.py", timeout=300)

    assert "Traceback" not in out, f"script raised: {out.strip()[-600:]}"
    m = re.search(r"NXPY probe in=(\d+) out=(\d+)", out)
    assert m and (m.group(1), m.group(2)) == ("768", "1024"), \
        f"probe geometry wrong: {out.strip()[-400:]}"
    m = re.search(r"NXPY run cos=([0-9.]+) npu=(\d+) cpu=(\d+)", out)
    assert m, f"no run line: {out.strip()[-400:]}"
    assert float(m.group(1)) >= 0.999, f"cosine vs golden {m.group(1)} < 0.999"
    assert int(m.group(2)) > 0, "expected NPU (emulated) matvecs > 0"
    assert "NXPY badlen ValueError" in out, f"bad input length not refused: {out.strip()[-400:]}"
    assert "NXPY PASS" in out, f"script did not pass: {out.strip()[-400:]}"
    print(f"test-nxgraph-python: PASS (cos={m.group(1)} npu_matvecs={m.group(2)} "
          f"cpu_matvecs={m.group(3)})")
