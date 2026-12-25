"""test-python-fresh: the interpreter starts fresh on the same memory
(2026-12-24, app medical access).

A signed app will run between two resets, so nothing of an earlier script may
reach it and nothing of it may stay.  A script leaves state in every place it
can (names, patched modules, sys.modules, sys.path, the random seed, a
background GUI app, a theme, native GUI caches, a webhook, the inference
precision, a search document, an open camera), `fault inject python-reset`
runs, and none of it is there.  Then: 20 resets cost no memory, a reset under
a running script is refused, `python-wipe` leaves no byte of a marker in the
interpreter's memory.  Needs a `fault-injection` build.
"""
import re

from harness import PROMPT, QemuConsole, qemu_virt_argv

SEEDED = "import random; random.seed(1); print('S=%d' % random.getrandbits(32))"


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    failed = []
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)

        def py(code, timeout=120):
            # One console line: newlines travel as \\n inside an exec string.
            if "\\n" in code and '"' not in code:
                code = f'exec("{code}")'
            return con.run(f"python -c {code}", timeout=timeout)

        def check(name, code, want):
            out = py(code)
            if want not in [line.strip() for line in out.splitlines()]:
                failed.append(f"{name}: wanted {want!r}, got {out.strip()[-400:]!r}")

        def verb(line):
            out = con.run(f"fault inject {line}", timeout=120)
            m = re.search(r"fault: python-(?:reset|wipe) ok heap=(\d+) frames=(\d+) bg=(\d>\d) taint=(\d>\d)", out)
            assert m, f"{line} did not answer: {out.strip()[-400:]}"
            return int(m[1]), int(m[2]), m[3], m[4]

        def find(text):
            m = re.search(r"fault: python-find (\d+)", con.run(f"fault inject python-find {text}", timeout=120))
            assert m, "python-find did not answer"
            return int(m[1])

        def settings():
            out = py("import webhook, onnx, _gui, _rag, _camera\\ntry:\\n c = _camera.info() is not None\\n"
                     "except OSError:\\n c = False\\np = onnx.get_precision()\\n"
                     "print('SET hooks=%d precision=%d/%d/%d theme=%d rag=%d camera=%d' % (webhook.count(), "
                     "p['input'], p['weight'], p['output'], _gui.get_theme_color(0), _rag.count(), c))")
            m = re.search(r"(?m)^SET (.*)", out)
            assert m, f"no settings: {out.strip()[-400:]}"
            return dict(kv.split("=") for kv in m[1].split())

        # A reset before the first script only starts the interpreter.
        verb("python-reset")

        before = settings()
        if (before["hooks"], before["precision"], before["camera"]) != ("0", "1/1/1", "0"):
            failed.append(f"unexpected settings at boot: {before}")

        # Every kind of trace a script can leave.
        check("plant-names", "leak = 1; import sys; sys.modules['x'] = 1; sys.path.append('/planted'); "
              "sys.argv.append('planted'); print('PLANTED')", "PLANTED")
        # This port has no writable `builtins` dict; if that ever changes, the
        # NameError check below covers it too.
        check("plant-builtins", "import builtins\\ntry:\\n builtins.leak2 = 1\\nexcept AttributeError:\\n pass\\nprint('PLANTED')",
              "PLANTED")
        check("plant-module", "import fhir; fhir.kept = None; import json, math; print(fhir.kept)", "None")
        check("c-modules-fixed", "import math\\ntry:\\n math.pi = 3\\n print('PATCHED')\\nexcept AttributeError:\\n print('FIXED')",
              "FIXED")
        m = re.search(r"(?m)^S=(\d+)", py(SEEDED))
        assert m, "random did not answer"
        first_after_seed = m[1]
        next_draw = py("import random; random.seed(1); random.getrandbits(32); print('N=%d' % random.getrandbits(32)); "
                       "random.seed(1); random.getrandbits(32)")
        next_draw = re.search(r"(?m)^N=(\d+)", next_draw)[1]
        # An agent's line leaves the app: its handlers are marked as an agent's.
        out = con.run("fault as-agent python -c import gui; a = gui.App('Left behind'); a.run_background(); "
                      "gui.App = None; print('BG')", timeout=120)
        assert re.search(r"(?m)^BG", out), f"no background app: {out.strip()[-400:]}"
        check("plant-native", "import _gui, _graph; _gui.hittest_begin(); _gui.hittest_add(7, 0, 0, 50, 50, 1); "
              "_gui.theme_set(0, 0x123456); _gui.set_custom_theme_color(16, 0x010203); _gui.scroll_set_max(0, 100); "
              "print(_gui.hittest_query(5, 5), hex(_gui.get_theme_color(16)), _graph.build(2, [(0, 1, 1)]))",
              "7 0x10203 0")
        check("plant-window", "import ui; print('H', type(ui.load('window \"Kept\"\\n  label \"t\"')).__name__ != '')", "H True")

        check("plant-kept", "import _camera; "
              "_camera.raw_stream_open(4, 4, 1, 48); print(_camera.raw_stream_upload(0, bytes(48)))", "48")

        # Settings a script can change that decide where a later script's data
        # goes or how its own code computes.
        check("plant-settings", "import webhook, onnx, _gui, _rag, _camera; "
              "print(webhook.register(1, 'https://planted.example/x'), webhook.register(1, 'https://second.example/x'), "
              "onnx.set_precision(0, 0, 0), _gui.set_theme(3), _rag.index_text('/planted', 'zebrafish planted answer'), "
              "_camera.open(320, 240, 30))", "True False None None 1 True")
        planted = settings()
        want = {"hooks": "1", "precision": "0/0/0", "theme": planted["theme"], "rag": str(int(before["rag"]) + 1),
                "camera": "1"}
        if planted != want or planted["theme"] == before["theme"]:
            failed.append(f"the settings were not planted: before {before}, planted {planted}")

        # Without a reset the next script finds all of it: the checks after
        # the reset would prove nothing if these did not hold.
        check("control-names", "import sys, fhir; print(leak, 'x' in sys.modules, '/planted' in sys.path, fhir.kept)",
              "1 True True None")
        check("control-native", "import _gui, _camera; print(_gui.hittest_query(5, 5), "
              "_camera.raw_stream_upload(0, bytes(48)))", "7 48")

        _, _, bg, taint = verb("python-reset")
        if (bg, taint) != ("1>0", "1>0"):
            failed.append(f"background app and its agent mark before>after the reset: bg={bg} taint={taint}")

        after = settings()
        if after != before:
            failed.append(f"settings an earlier script changed: before {before}, after the reset {after}")

        check("name", "try:\\n leak\\nexcept NameError:\\n print('GONE')", "GONE")
        check("builtins", "try:\\n leak2\\nexcept NameError:\\n print('GONE')", "GONE")
        check("sys", "import sys; print('x' in sys.modules, 'gui' in sys.modules, 'fhir' in sys.modules, "
              "'/planted' in sys.path, 'planted' in sys.argv)", "False False False False False")
        check("module", "import fhir; print(type(fhir.kept).__name__)", "function")
        out = py("import random; print('D=%d' % random.getrandbits(32))")
        draw = re.search(r"(?m)^D=(\d+)", out)
        if not draw or draw[1] in (next_draw, first_after_seed):
            failed.append(f"a script's random.seed() decides the next app's numbers: {out.strip()[-200:]!r}")
        check("native", "import _gui, _graph; print(_gui.hittest_query(5, 5), _gui.get_theme_color(16) == 0x010203, "
              "_gui.scene_cache_valid(), _graph.build(2, [(0, 1, 1)]))", "-1 False False 0")
        check("frames", "import _camera\\ntry:\\n print('KEPT', _camera.raw_stream_upload(0, bytes(48)))\\n"
              "except ValueError:\\n print('GONE')", "GONE")
        check("gui", "import gui; print(gui.App is None, len(gui._background_apps))", "False 0")

        # A reset takes nothing and gives everything back.
        used = []
        for i in range(20):
            used.append(verb("python-reset")[:2])
            check(f"round-{i}", "import gui, numpy\\ntry:\\n 1 / 0\\nexcept ZeroDivisionError:\\n print('CAUGHT')", "CAUGHT")
        if used[19][1] != used[1][1]:
            failed.append(f"frames in use grew over 18 resets: {used}")
        # The heap counter also holds what the console and the logs keep.
        # One lost interpreter (33 MiB), or its Python stack (1 MiB), is far above this.
        if used[19][0] - used[1][0] > 256 * 1024:
            failed.append(f"kernel heap in use grew over 18 resets: {used}")

        # Refused while a script runs, which then ends undisturbed.
        con.run("fault inject python-reset-busy", timeout=60)
        out = py("n = 0\\nfor i in range(300000):\\n n += 1\\nprint('N=%d' % n)")
        if "fault: python-reset-busy refused kernel=1 c=1" not in out or "N=300000" not in out:
            failed.append(f"a reset under a running script: {out.strip()[-400:]!r}")

        # Nothing stays after a wipe.  The marker is put together by the
        # script, so the console's own copy of the line does not hold it.
        check("marker", "kept = ['PAT' + 'IENT-%d-MARK' % i for i in range(41, 44)]; print(len(kept))", "3")
        if find("PATIENT-42-MARK") < 1:
            failed.append("python-find does not see the marker before the wipe")
        verb("python-reset")
        if find("PATIENT-42-MARK") < 1:
            failed.append("the plain reset overwrote the heap: the wipe check below proves nothing")
        verb("python-wipe")
        hits = find("PATIENT-42-MARK")
        if hits:
            failed.append(f"the marker stands {hits} times in the interpreter's memory after a wipe")
        check("after-wipe", "import gui, fhir; print('READY')", "READY")
        assert re.search(PROMPT, con.transcript()), "no prompt"
    assert not failed, "\n".join(failed)
    print("python_fresh: PASS")
