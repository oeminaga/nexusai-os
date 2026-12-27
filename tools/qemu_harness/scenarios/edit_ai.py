"""test-edit-ai: the editor's Ask-AI panel (^T in `edit` / `nano`) end to end.

Boots QEMU with the synthetic tiny OLMoE pack that `test-llm-moe` uses
(tools/gen_tiny_moe_pack.py -- random weights, NOT a language model), built
with a 2048-token context so the editor's prompt fits, opens it, and drives
the panel over the serial console:

  1. ^T opens the prompt box; a request starts a local decode and the
     spinner row ("esc to interrupt") is painted while it runs;
  2. the reply comes back as a change to review ("Proposed change"), `y`
     applies it ("AI change applied"), and ^Z takes it back out as ONE undo
     step, leaving the buffer exactly as typed;
  3. a second request is interrupted with ^C ("Interrupted") and the editor
     keeps working: the file saves and reads back unchanged.

What the model writes is noise by construction, so nothing here checks the
generated text -- only that the request -> stream -> review -> accept / undo
/ interrupt loop holds together around a real engine decode.

  4. with a second pack in the coder slot (`llm coder open`) the panel names
     the coder for a `.py` file and the primary for any other file, a request
     on the `.py` file runs, and the primary is the live model again after it.

The disk image path comes from NEXUSAI_LLM_MOE_DISK (see `test-edit-ai`).
"""
import os
import time

from harness import QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_LLM_MOE_DISK"
PACK_LBA = 65535
CODER_LBA = 98304
PRIMARY_FAMILY, CODER_FAMILY = "olmoe-tiny-test-q4", "tiny-coder-test"
CTRL_C, CTRL_S, CTRL_T, CTRL_X, CTRL_Z, ESC = b"\x03", b"\x13", b"\x14", b"\x18", b"\x1a", b"\x1b"


def run(kernel, log, cpu_args):
    disk = os.environ.get(DISK_ENV)
    assert disk, f"{DISK_ENV} not set (the Makefile target passes the prepared image)"
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        extra=[
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0,snapshot=on",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ],
    )
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)

        out = con.run(f"llm model register 0 disk-blob:{PACK_LBA} small", timeout=60)
        assert "registered" in out or "slot=0" in out, f"register failed:\n{out}"
        con.run("llm model select 0", timeout=60)
        # Same CPU-admission retry as the llm_moe scenario.
        out = ""
        for _ in range(18):
            out = con.run("llm open selected", timeout=180)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        else:
            raise AssertionError(f"tiny pack never admitted (CPU gate stuck?):\n{out}")
        assert "error" not in out.lower() and "failed" not in out.lower(), f"open failed:\n{out}"

        con.send_line("edit /var/ai.py")
        con.expect(r"New File", 60)
        con.send_raw(b"x = 1")
        time.sleep(1)

        # 1 + 2: request -> spinner -> review -> accept -> undo.
        con.send_raw(CTRL_T)
        con.expect(r"Ask AI", 30)
        con.send_raw(b"write a loop\r")
        con.expect(r"esc to interrupt", 120)
        verdict = con.expect(
            r"Proposed change|returned no code|model failed|took too long|Too much text", 900
        )
        assert verdict.group(0) == "Proposed change", (
            f"no change came back for review: {verdict.group(0)!r}"
        )
        con.send_raw(b"y")
        con.expect(r"AI change applied", 30)
        con.send_raw(CTRL_Z)
        time.sleep(1)

        # 3: interrupt a running request, then leave the panel.
        con.send_raw(CTRL_T)
        con.expect(r"Ask AI", 30)
        con.send_raw(b"again\r")
        con.expect(r"esc to interrupt", 120)
        con.send_raw(CTRL_C)
        con.expect(r"Interrupted", 120)
        con.send_raw(ESC)
        time.sleep(1)

        con.send_raw(CTRL_S)
        con.expect(r"Wrote 1 line", 30)
        con.send_raw(CTRL_X)
        out = con.run("cat /var/ai.py", timeout=60)
        body = [ln for ln in out.splitlines() if ln.strip() and "cat /var/ai.py" not in ln]
        assert body and body[0].strip() == "x = 1", f"undo did not restore the typed text:\n{out}"
        assert len([ln for ln in body if not ln.startswith("root@")]) == 1, (
            f"the accepted change survived the undo:\n{out}"
        )

        # 4: Python files go to the coder slot, everything else does not.
        out = ""
        for _ in range(18):
            out = con.run(f"llm coder open disk-blob:{CODER_LBA}", timeout=180)
            if CODER_FAMILY in con.run("llm coder status", timeout=60):
                break
            time.sleep(10)
        else:
            raise AssertionError(f"coder pack never loaded:\n{out}")

        con.send_line("edit /var/ai.py")
        con.expect(r"x = 1", 60)
        con.send_raw(CTRL_T)
        name = con.expect(f"{CODER_FAMILY}|{PRIMARY_FAMILY}", 30).group(0)
        assert name == CODER_FAMILY, f"a .py file asked {name}"
        con.send_raw(b"write a loop\r")
        con.expect(r"esc to interrupt", 120)
        verdict = con.expect(
            r"Proposed change|returned no code|model failed|took too long|Too much text", 900
        )
        assert verdict.group(0) == "Proposed change", (
            f"no change from the coder: {verdict.group(0)!r}"
        )
        con.send_raw(b"n")
        time.sleep(1)
        con.send_raw(ESC)
        time.sleep(1)
        con.send_raw(CTRL_X)
        out = con.run("llm status", timeout=60)
        assert PRIMARY_FAMILY in out, f"the primary is not live after the request:\n{out}"

        con.send_line("edit /var/ai.txt")
        con.expect(r"New File", 60)
        con.send_raw(CTRL_T)
        name = con.expect(f"{CODER_FAMILY}|{PRIMARY_FAMILY}", 30).group(0)
        assert name == PRIMARY_FAMILY, f"a .txt file asked {name}"
        con.send_raw(ESC)
        time.sleep(1)
        con.send_raw(CTRL_X)
        con.run("llm coder status", timeout=60)
