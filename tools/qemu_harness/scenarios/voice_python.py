"""test-voice-python: the `voice` Python module on a board with no codec.

2026-12-13.  QEMU has no audio codec, no staged voice pack and no loaded
model, so this proves the module's SHAPE and its refusals, not sound: the
module imports, text is cut into short pieces, and every call that cannot
work here ends with the documented exception instead of a hang or a
NameError.  Real speech is a board test.
"""
import os
import re

from harness import QemuConsole, qemu_virt_argv


MORE_ASYNC = """import asyncio, _llm, agent_os, camera, cv2
n = [0]

async def bg():
    while True:
        n[0] += 1
        await asyncio.sleep(0)

async def main():
    asyncio.create_task(bg())
    # No model on this image: the awaited call ends with the plain call's
    # error, and the engine lock is free again afterwards.
    for i in range(2):
        try:
            await agent_os.aio.chat('hello')
            print('CHAT_AIO no error')
        except RuntimeError as e:
            print('CHAT_AIO', i, '_llm.chat' in str(e))
    try:
        _llm.chat('s', 'u', 8, 5)
    except TypeError:
        print('CHAT_TICK_TYPE')
    for mod in (camera, cv2):
        cap = mod.VideoCapture(0)
        if mod is camera:
            cap.open()
        before = n[0]
        got = 0
        for _ in range(5):
            ok, frame = await cap.read_async()
            if ok and frame:
                got += 1
        cap.release()
        print('CAM_AIO', mod.__name__, got, n[0] - before >= 5)

asyncio.run(main())
"""

GUI_ASYNC = """import asyncio, ui
app = ui.load('window "T"\\n  label #a "x"')
n = [0]

async def bg():
    while True:
        n[0] += 1
        await asyncio.sleep(0.02)

async def main():
    asyncio.create_task(bg())
    try:
        await asyncio.wait_for(app.run_async(), 0.5)
    except asyncio.TimeoutError:
        print('GUI_ASYNC', n[0] > 3)

asyncio.run(main())
"""


def _stage(con, path, data):
    """Write `data` to `path` on the device (64 bytes per console line)."""
    for i in range(0, len(data), 64):
        verb = "appendhex" if i else "writehex"
        out = con.run(verb + " " + path + " " + data[i:i + 64].hex(), timeout=60)
        assert "hex:" not in out, f"staging {path}: {out.strip()[-300:]}"


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        out = con.run(
            "python -c import voice, audio; print('VOICE_API', "
            "all(hasattr(voice, n) for n in ('say', 'wait', 'listen', 'ask', 'chat', 'MicUnavailable')), "
            "all(hasattr(audio, n) for n in ('answer', 'wait')))",
            timeout=120,
        )
        assert re.search(r"VOICE_API True True", out), f"voice module surface: {out.strip()[-400:]}"

        out = con.run(
            "python -c import audio; print('PIECES', audio._pieces('Take one tablet now, then rest for a while and drink water.'))",
            timeout=120,
        )
        assert "PIECES ['Take one tablet now,', 'then rest for a while and', 'drink water.']" in out, f"pieces: {out.strip()[-400:]}"

        # Tool matching and the spoken yes are plain text rules.
        out = con.run(
            "python -c import voice; t = {'lights on': 1, 'lights': 2, 'pump': 3}; print('TOOLS', "
            "voice.pick_tool('Turn the lights on, please.', t), voice.pick_tool('How do the lights work?', t), "
            "voice.pick_tool('Tell me a joke', t), voice.is_yes('Yes.'), voice.is_yes('yes no stop'), voice.is_yes('maybe'))",
            timeout=120,
        )
        assert "TOOLS lights on None None True False None" in out, f"tools: {out.strip()[-400:]}"

        # Nothing queued: wait() returns at once.
        out = con.run("python -c import voice; voice.wait(); print('WAIT_OK')", timeout=120)
        assert re.search(r"(?m)^WAIT_OK\s*$", out), f"wait: {out.strip()[-300:]}"

        # No voice pack on this image: a RuntimeError, never a hang.
        out = con.run("python -c import voice; voice.say('hello there')", timeout=180)
        assert "RuntimeError" in out and "voice pack unavailable" in out, f"say without a voice: {out.strip()[-400:]}"

        # Microphone switch is off by default: the module's own exception
        # with the operator's remedy in it.
        out = con.run("python -c import voice; voice.listen()", timeout=180)
        assert "MicUnavailable" in out and "speech ambient on" in out, f"listen with the switch off: {out.strip()[-400:]}"
        assert "MIC ON" not in out, f"microphone opened with the switch off: {out.strip()[-400:]}"

        # No local model loaded on this image.
        out = con.run("python -c import voice; voice.ask('hello', speak=False)", timeout=180)
        assert "RuntimeError" in out and "_audio.answer" in out, f"ask without a model: {out.strip()[-400:]}"

        # asyncio: the host test file itself, run by the device's Python.
        src = open(os.path.join(os.path.dirname(__file__), "..", "..", "..", "tests", "python", "test_asyncio.py"), "rb").read()
        _stage(con, "/var/t_async.py", src)
        out = con.run("python -c exec(open('/var/t_async.py').read())", timeout=300)
        assert "PASS: test_asyncio" in out, f"asyncio on the device: {out.strip()[-600:]}"

        out = con.run(
            "python -c import voice, audio; print('AIO', "
            "all(hasattr(voice.aio, n) for n in ('say', 'wait', 'listen', 'ask', 'chat')), audio.speaking())",
            timeout=120,
        )
        assert "AIO True False" in out, f"voice.aio surface: {out.strip()[-400:]}"

        # Awaited calls end with the same documented errors as the plain ones.
        out = con.run(
            "python -c exec(\"import asyncio, voice\\nasync def m():\\n try:\\n  await voice.aio.ask('hello', speak=False)\\n except RuntimeError as e:\\n  print('AIO_ASK', '_audio.answer' in str(e))\\n await voice.aio.wait()\\n print('AIO_WAIT_OK')\\nasyncio.run(m())\")",
            timeout=180,
        )
        assert "AIO_ASK True" in out and "AIO_WAIT_OK" in out, f"await voice.aio: {out.strip()[-400:]}"

        # Model chat and camera reads as awaitables.
        _stage(con, "/var/t_more_async.py", MORE_ASYNC.encode())
        out = con.run("python -c exec(open('/var/t_more_async.py').read())", timeout=300)
        assert "CHAT_AIO 0 True" in out and "CHAT_AIO 1 True" in out, f"await agent_os.aio.chat: {out.strip()[-600:]}"
        assert "CHAT_TICK_TYPE" in out, f"_llm.chat tick type check: {out.strip()[-600:]}"
        assert "CAM_AIO camera 5 True" in out and "CAM_AIO cv2 5 True" in out, f"await cap.read_async: {out.strip()[-600:]}"

        # A window as a task: another task runs while it is open, and
        # stopping the task closes the window.
        _stage(con, "/var/t_gui_async.py", GUI_ASYNC.encode())
        out = con.run("python -c exec(open('/var/t_gui_async.py').read())", timeout=180)
        assert "GUI_ASYNC True" in out, f"window as an asyncio task: {out.strip()[-500:]}"

        out = con.run("pwd", timeout=60)
        assert "/" in out, "console did not come back"
