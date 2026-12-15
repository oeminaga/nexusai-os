"""test-python-shim-truth: device-side truth for the Python surface.

TRUTH workstream (2026-09-29; python-runtime-gui-08/v01, APPX
python-runtime-gui-v02): stdlib modules the docs used to promise are absent,
shims that are not embedded fail to import, and cloud raises
NotImplementedError instead of AttributeError on the nonexistent _os.shell.
Prompt-driven on the harness (no fifos or sleeps).
"""
import re

from harness import QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        json_out = con.run("python -c import json; print('JSON_OK')", timeout=120)
        sk_out = con.run("python -c import sklearn; print('SKLEARN_OK')", timeout=120)
        cloud_out = con.run('python -c import cloud; cloud.mount_s3("b", "b", "r", "k", "s")', timeout=120)
        # 2026-11-03: the REPL banner advertises nexusdoc, but it (and agent_os)
        # were missing from mp_import_stat -> "ImportError: module not found".
        doc_out = con.run('python -c import nexusdoc, agent_os; print("NXDOC_OK")', timeout=120)
    assert re.search(r"JSON_OK", json_out), f"stock json did not import: {json_out.strip()[-300:]}"
    assert re.search(r"SKLEARN_OK", sk_out), f"embedded sklearn did not import: {sk_out.strip()[-300:]}"
    assert re.search(r"NotImplementedError", cloud_out), f"cloud did not raise NotImplementedError: {cloud_out.strip()[-300:]}"
    assert re.search(r"(?m)^NXDOC_OK\s*$", doc_out), f"nexusdoc/agent_os import failed: {doc_out.strip()[-300:]}"
    con.assert_not_transcript(r"AttributeError: .*'shell'", "cloud still reaches the nonexistent _os.shell")
