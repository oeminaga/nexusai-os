"""test-stt: `listen <file.wav>` speech-to-text end to end (2026-12-01).

The disk image (Makefile `test-stt`) is a CONFINED EFS2 volume holding
/rec/jfk.wav (the 11 s JFK clip, tests/fixtures/stt) and /rec/jfk_long.wav
(the clip three times, 33 s), with the whisper-tiny.en `.nxstt` pack as a
NXSTTPK1BLOB raw blob at LBA 65535 below it. Checks:

  1. before `listen load`: the no-model refusal, not a crash;
  2. `listen load 65535` binds the pack; `listen status` names the LBA;
  3. `listen /rec/jfk.wav` prints the sentence ("fellow Americans") and the
     on-device-model notice;
  4. a missing file is refused cleanly;
  5. the 33 s file reports the 30 s truncation;
  6. Ctrl-C during a transcription cancels it and the console answers.
"""
import os

from harness import PROMPT, QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_STT_DISK"
PACK_LBA = 65535
# TCG runs the f32 reference path at a few GFLOP/s at best.
LISTEN_TIMEOUT = 1200
JFK = "And so my fellow Americans ask not what your country can do for you, ask what you can do for your country."


def run(kernel, log, cpu_args):
    disk = os.environ.get(DISK_ENV)
    assert disk, f"{DISK_ENV} not set (the Makefile target passes the prepared image)"
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    autoload = os.environ.get("TEST_STT_AUTOLOAD") == "1"
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        smp=1 if accel == "hvf" else 4,
        mem="2G",
        extra=[
            *accel_args,
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0,snapshot=on",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ],
    )
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)

        if autoload:
            out = con.run("listen status", timeout=60)
            assert "no speech model loaded" in out, f"model unexpectedly preloaded:\n{out}"
        else:
            out = con.run("listen /rec/jfk.wav", timeout=60)
            assert "no speech model loaded" in out, f"expected the no-model refusal:\n{out}"
            out = con.run(f"listen load {PACK_LBA}", timeout=600)
            assert "listen: speech model loaded" in out, f"pack failed to load:\n{out}"

        out = con.run("listen /rec/jfk.wav", timeout=LISTEN_TIMEOUT)
        assert JFK in out, f"transcript wrong:\n{out}"
        assert "Not for clinical dictation" in out, f"model notice missing:\n{out}"
        out = con.run("listen status", timeout=60)
        assert f"disk-blob:{PACK_LBA}" in out, f"status does not name the LBA:\n{out}"

        # The transcript must not be persisted (PHI): not in the console tee.
        # `log show console` force-flushes the tee's RAM ring first.  The
        # log holds earlier prompts, which `con.run` would mistake for the
        # live one, so read between two markers of this run instead.
        con.send_line("log show console")
        con.expect(r"listen: transcribing", 120)
        start = con._cursor
        con.expect(r"Not for clinical dictation", 120)
        seg = con.transcript()[start:con._cursor]
        assert "fellow" not in seg.lower(), f"transcript persisted to console.log:\n{seg}"
        con.wait_transcript(r"clinical dictation[\s\S]*" + PROMPT, 120)
        con.run("pwd", timeout=60)

        # Microphone master switch (2026-12-02): OFF by default, so the
        # console mic check is refused by policy before touching hardware.
        out = con.run("speech ambient", timeout=60)
        assert "ambient microphone OFF" in out, f"switch not off by default:\n{out}"
        out = con.run("listen mic 1", timeout=60)
        assert "microphone is off on this device" in out, f"mic not gated:\n{out}"
        out = con.run("speech ambient on", timeout=60)
        assert "ambient microphone ON (saved)" in out, f"switch not saved:\n{out}"
        # No codec on QEMU: past the gate, the live-mic check must refuse
        # cleanly, not hang.
        out = con.run("listen mic 1", timeout=60)
        assert "audio init failed" in out or "microphone start failed" in out or "no audio from the microphone" in out, f"listen mic on QEMU:\n{out}"

        # Push-to-talk (2026-12-02): right after a typed command the gate
        # opens (MIC ON, then QEMU's missing codec fails the start, MIC OFF);
        # six quiet seconds later, a script without the signed AmbientListen
        # grant is refused.
        out = con.run("python -c import audio; audio.record_start()", timeout=120)
        assert "speech: MIC ON" in out and "speech: MIC OFF" in out, f"push-to-talk start:\n{out}"
        # One press, one capture (security review 2026-12-02): the token is
        # consumed by the first start.
        out = con.run("python run /rec/mic_twice.py", timeout=180)
        assert "TWICE-1[5]" in out and "TWICE-2[1]" in out, f"press token reused:\n{out}"
        out = con.run("python run /rec/mic_background.py", timeout=180)
        assert "BG-REFUSED[1]" in out, f"background start not refused:\n{out}"
        assert "MIC ON" not in out, f"background start opened the mic:\n{out}"
        out = con.run("log show event", timeout=120)
        for ev in ("mic_on", "mic_off", "mic_refused", "speech_ambient"):
            assert ev in out, f"event log has no {ev}:\n{out[-3000:]}"

        out = con.run("speech ambient off", timeout=60)
        assert "ambient microphone OFF (saved)" in out, f"switch not turned off:\n{out}"

        out = con.run("listen /rec/missing.wav", timeout=60)
        assert "listen: cannot read file" in out, f"missing file not refused:\n{out}"

        out = con.run("listen /rec/jfk_long.wav", timeout=LISTEN_TIMEOUT)
        assert "input truncated to 30 s" in out, f"truncation not reported:\n{out}"
        assert out.count("And so my fellow Americans") >= 2, f"long transcript wrong:\n{out}"
        assert "ask what you can do for your country" in out, f"long transcript cut:\n{out}"

        # Python: audio.listen / audio.talk / audio.say (2026-12-01).
        # asyncio (2026-12-14): tasks get turns while speech is recognised.
        out = con.run("python run /rec/async_tick.py", timeout=5 * LISTEN_TIMEOUT)
        assert "ASYNC_TICK True True" in out, f"tick during recognition: {out.strip()[-400:]}"
        assert "ASYNC_NESTED True" in out, f"nested voice call: {out.strip()[-400:]}"
        assert "ASYNC_AFTER True" in out, f"recogniser after a refused nested call: {out.strip()[-400:]}"
        assert "ASYNC_CONSOLE True" in out, f"console from a tick: {out.strip()[-400:]}"
        assert "ASYNC_MUTABLE True True" in out, f"audio changed during the call: {out.strip()[-400:]}"

        out = con.run("python run /rec/talk_test.py", timeout=5 * LISTEN_TIMEOUT)
        assert f"PY-LISTEN[{JFK}]" in out, f"audio.listen wrong:\n{out}"
        assert "PY-MISSING-OSERROR" in out, f"missing file not OSError:\n{out}"
        assert "PY-TRAVERSAL-REFUSED" in out, f"dot-segment path was read:\n{out}"
        assert f"MEM-WAV[{JFK}]" in out, f"listen(bytes) wrong:\n{out}"
        assert f"MEM-PCM[{JFK}]" in out, f"listen(raw pcm) wrong:\n{out}"
        assert "MEM-BADRATE-REFUSED" in out, f"raw pcm rate bound missing:\n{out}"
        assert "TALK-REMOTE-REFUSED" in out, f"talk sent speech to a remote LLM:\n{out}"
        assert f"TALK-Q[{JFK}]" in out, f"talk question wrong:\n{out}"
        assert "TALK-A[You can do it.] calls=1" in out, f"talk answer wrong:\n{out}"
        assert "RMS[10000,0]" in out, f"_audio.rms wrong:\n{out}"
        assert "EP[wait,speech,done]" in out, f"Endpointer on device:\n{out}"
        assert "SLEEP[ok]" in out, f"time.sleep wrong:\n{out}"
        assert "MIC-REFUSED[1]" in out, f"record_start not refused (EPERM) with the switch off:\n{out}"
        assert "SAY-ERR[" in out and "voice pack unavailable" in out, f"say binding:\n{out}"

        con.send_line("listen /rec/jfk.wav")
        con.expect(r"transcribing \(Ctrl-C cancels\)", 60)
        con.send_raw(b"\x03")
        con.expect(r"listen: cancelled", LISTEN_TIMEOUT)
        out = con.run("pwd", timeout=60)
        assert "/" in out and "unknown command" not in out, f"console unusable after cancel:\n{out}"
