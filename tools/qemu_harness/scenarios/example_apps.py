"""test-example-apps: the example apps are on the device after boot (2026-12-12).

Feature `example-apps`: build.rs embeds the Python apps of examples/nxtools
and the Wasm `hello` app, and `kernel::example_apps::boot_seed` writes each
where it is absent.  Boot 1 starts from a blank disk and must find all of
them in place and runnable with nothing pushed; the operator then replaces
one.  Boot 2 (same disk) must keep the operator's copy - an example never
overwrites a file that is there.
"""
import os
import time

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

MARK = "print('operator copy')"


def _py_names():
    root = os.path.join(REPO, "examples", "nxtools")
    return sorted(n for n in os.listdir(root) if os.path.isfile(os.path.join(root, n, "main.py")))


# Rattle example -> (arguments, what it prints).  `guess` waits for a key, so
# it is only looked for in `app list`; `notes` and `readings` have no manifest
# in the image, so their files stay closed to them.
RATTLE = {
    "tally": ("3 4 5", "sum of squares 50"),
    "speed": ("", "answer 17984 correct"),
    "peak": ("3 41 7", "app: peak exited 0"),
    "guess": None,
    "notes": ("list", "Operation not permitted"),
    "readings": ("", "Operation not permitted"),
}


def _rattle(con):
    """They need Docker to build, so the image holds those that were in
    target/nxapps; say which ones this run covered."""
    built = [n for n in RATTLE if os.path.isfile(os.path.join(REPO, "target", "nxapps", n + ".wasm"))]
    print(f"example_apps: Rattle examples in this kernel: {' '.join(built) or 'none'}")
    listed = con.run("app list", timeout=60)
    for name in built:
        assert name + "  " in listed, f"{name}.wasm not seeded: {listed[-600:]}"
        if RATTLE[name]:
            args, want = RATTLE[name]
            out = con.run(f"app run {name} {args}".strip(), timeout=120)
            assert want in out, f"seeded {name}: {out[-400:]}"
    if "readings" in built:
        out = con.run("cat /sandbox/readings/readings.csv", timeout=60)
        assert "08:00" in out, f"readings.csv not seeded: {out[-300:]}"


def run(kernel, log, cpu_args):
    names = _py_names()
    assert names, "no example apps in examples/nxtools"
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "example-apps-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        out = con.run("ls /sandbox", timeout=60)
        for name in names:
            assert name in out, f"/sandbox/{name} not seeded: {out[-400:]}"
        # The image notes what it seeded, so a later image can replace an
        # example nobody edited and keep an operator's copy.
        out = con.run("cat /etc/agentic/example_apps.seed", timeout=60)
        assert "/sandbox/hdmi-overlay/main.py " in out, f"no seed marks: {out[-300:]}"
        out = con.run("cat /sandbox/temp-convert/main.py", timeout=60)
        assert "import ui" in out, f"seeded main.py is not the example: {out[-300:]}"
        out = con.run("app list", timeout=60)
        assert "hello" in out, f"hello.wasm not seeded: {out[-300:]}"
        out = con.run("app run hello", timeout=120)
        assert "hello from wasm" in out, f"seeded hello did not run: {out[-400:]}"
        _rattle(con)
        # door-alert closes by itself after 3 seconds: a seeded Python app
        # runs to its end and the console answers again.
        out = con.run("app list", timeout=60)
        for name in names:
            assert name in out, f"`app list` does not show Python app {name}: {out[-400:]}"
        # `app run <name>` with no Wasm app of that name runs the Python app.
        t0 = time.monotonic()
        out = con.run("app run door-alert", timeout=180)
        # The alert stays up for 3 seconds: a run that returns at once did
        # not run the app.
        assert time.monotonic() - t0 >= 2.0, f"door-alert returned at once: {out[-300:]}"
        assert "Traceback" not in out and "Error" not in out and "unknown app" not in out, \
            f"door-alert failed: {out[-400:]}"
        out = con.run("app run no-such-app", timeout=60)
        assert "unknown app" in out, f"missing app not refused: {out[-300:]}"
        assert "/" in con.run("pwd", timeout=60)
        con.run(f"write /sandbox/door-alert/main.py {MARK}", timeout=60)
        out = con.run("cat /sandbox/door-alert/main.py", timeout=60)
        assert MARK in out, f"operator write did not land: {out[-300:]}"
        # The bare name is enough for a Python app, and runs the file that
        # is there now.
        out = con.run("door-alert", timeout=120)
        assert "operator copy" in out.replace(MARK, ""), f"bare name did not run the app: {out[-400:]}"
        out = con.run("app run door-alert", timeout=120)
        assert "operator copy" in out.replace(MARK, ""), f"app run did not run the app: {out[-400:]}"
        # Only the image's own example names are bare-name commands: a
        # directory that appears in /sandbox later (agent-run scripts may
        # write there) must not take over a word typed as chat.
        con.run("mkdir /sandbox/thanks", timeout=60)
        con.run("write /sandbox/thanks/main.py print('planted app ran')", timeout=60)
        out = con.run("thanks", timeout=120)
        assert "planted app ran" not in out, f"a planted /sandbox name ran as a bare word: {out[-400:]}"
        out = con.run("app run thanks", timeout=120)
        assert "planted app ran" in out, f"explicit app run of a pushed app failed: {out[-400:]}"
        # Acting for the agent (test-only `fault as-agent`), a program an
        # operator launches by name cannot be written, replaced or brought in
        # by a folder rename; app DATA stays writable.  Security review
        # 2026-12-13.
        con.run("fault as-agent write /sandbox/thanks/main.py print('agent code')", timeout=60)
        out = con.run("cat /sandbox/thanks/main.py", timeout=60)
        assert "agent code" not in out and "planted app ran" in out, \
            f"agent origin replaced an app program: {out[-300:]}"
        con.run("fault as-agent mkdir /sandbox/newapp", timeout=60)
        con.run("fault as-agent write /sandbox/newapp/main.py print('agent code')", timeout=60)
        out = con.run("app run newapp", timeout=60)
        assert "agent code" not in out, f"agent origin created an app program: {out[-300:]}"
        con.run("mkdir /var/ev", timeout=60)
        con.run("fault as-agent write /var/ev/main.py print('agent code')", timeout=60)
        con.run("fault as-agent mv /var/ev /sandbox/ev", timeout=60)
        out = con.run("app run ev", timeout=60)
        assert "agent code" not in out, f"agent origin moved a folder into /sandbox: {out[-300:]}"
        con.run("fault as-agent write /sandbox/thanks/notes.txt agent-data", timeout=60)
        out = con.run("cat /sandbox/thanks/notes.txt", timeout=60)
        assert "agent-data" in out, f"agent origin can no longer write app data: {out[-300:]}"
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        out = con.run("cat /sandbox/door-alert/main.py", timeout=60)
        assert MARK in out and "import ui" not in out, f"boot 2 overwrote the operator's copy: {out[-300:]}"
        out = con.run("app run hello", timeout=120)
        assert "hello from wasm" in out, f"hello gone on boot 2: {out[-300:]}"
    print("example_apps: PASS")
