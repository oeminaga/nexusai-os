"""test-gui-chat-badge: a GUI request typed at the console, end to end (2026-11-04).

The board request "write a gui where it takes in one field full name and
generate barcode afterward. it should also save the inputs in a text file"
ran the badge with the template's First/Last name defaults, a QR code and no
file - and before that, on a no-model image, the legacy name-form arm ran the
one-line text app with no barcode at all.  It also printed the evaluation and
plan lines twice (the agent GUI session re-enters the chat handler).

This drives the real console chat path with no model loaded (keyword route):
- the evaluation and plan lines print once,
- the badge template is chosen with ONE "Full name" field, Code 128 and a
  save path derived from the field,
- two entries typed over QMP (N = next entry) are both appended to the file,
- the on-screen code decodes as Code 128 when zxing-cpp is installed.
"""
import os
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

try:
    import numpy as np
    import zxingcpp
except ImportError:  # CI runners: serial assertions only
    zxingcpp = None

PROMPT = (
    "write a gui where it takes in one field full name and generate barcode afterward. "
    "it should also save the inputs in a text file"
)


def _decode(ppm_path):
    with open(ppm_path, "rb") as fh:
        data = fh.read()
    parts = data.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    img = np.frombuffer(parts[3][: w * h * 3], dtype=np.uint8).reshape(h, w, 3)
    return [(r.format.name, r.text) for r in zxingcpp.read_barcodes(img.mean(axis=2).astype(np.uint8))]


def _type_words(qmp, text):
    # qmp.type_text maps lowercase letters and digits only.
    for i, word in enumerate(text.split(" ")):
        if i:
            qmp.tap("spc")
        qmp.type_text(word)


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="gcb")
    sock = os.path.join(tmp, "qmp.sock")
    extra = [
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-mouse-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    shot = os.path.join(os.path.dirname(os.path.abspath(log)), "gui-chat-badge.ppm")
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            con.send_line(PROMPT)
            con.expect(r"launching GUI app on display output", 300)
            time.sleep(8)
            _type_words(qmp, "ada lovelace")
            qmp.tap("ret")
            time.sleep(3)
            qmp.screendump(shot)
            # New is two Tabs from the field; Close follows it (2026-11-27),
            # so two more Tabs wrap back to the field.
            qmp.tap("tab")
            qmp.tap("tab")
            qmp.tap("ret")
            qmp.tap("tab")
            qmp.tap("tab")
            _type_words(qmp, "alan turing")
            qmp.tap("ret")
            time.sleep(2)
            qmp.tap("esc")
            con.expect(r"Refine", 120)
            con.send_line("1")
            con.expect(r" % ", 60)
            con.run("cat /var/full_name.txt", timeout=60)
        finally:
            qmp.close()

    text = con.transcript()
    assert "Traceback" not in text, "a Python traceback was printed (log: %s)" % log
    assert len(re.findall(r"console: evaluation ->", text)) == 1, "evaluation printed more than once"
    assert len(re.findall(r"console: plan 1/1 ->", text)) == 1, "plan printed more than once"
    assert "builtin gui template badge: ok" in text, "badge template not chosen (log: %s)" % log
    assert re.search(
        r"template params -> .*field1=Full name, field2=, field3=, symbology=code128, "
        r"save_path=/var/full_name\.txt", text
    ), "badge slots wrong (log: %s)" % log
    assert re.search(r"Full name: ada lovelace\s+Full name: alan turing", text), (
        "entries not appended to /var/full_name.txt (log: %s)" % log
    )
    if zxingcpp is None:
        print("gui-chat-badge: zxing-cpp not installed — screenshot decode SKIPPED")
        return
    got = _decode(shot)
    assert ("Code128", "ada lovelace") in got, f"want Code128 'ada lovelace', decoded {got}"
    print("gui-chat-badge: decoded Code128 'ada lovelace'")
