"""An app project from the editor's New App command, on a real device.

`tools/vscode-nexusai/src/app.js` assembles a MicroPython app from a GUI
template at its kernel defaults.  The host tests prove the project is
well-formed; this scenario proves the claim the project rests on: that
`nxdev tool push <name> <dir> --run` runs such a `main.py` in its sandbox.

  1. `alert_box` (closes itself after its interval): the template as
     scaffolded, unedited, opens an NXUI window and exits 0.
  2. A no-template project writes and reads back a file where the scaffold
     points template save paths (`/sandbox/<name>/`), through the same
     `_os.write_text` / `_os.read_text` the templates use.
  3. The same probe reports whether `/var/` is writable from the sandbox, so
     the generated rules ("files go under /sandbox/<name>/") stay a measured
     statement.  Either answer passes; it is printed.
  4. A Vision overlay app (`vision_overlay` template, all three layers):
     it passes `check-app`, all three assistant files hold the same text
     with the medical rules, it is pushed and opens (the detector is off:
     the window shows its state and closes on ESC with exit 0).  An app
     whose `ui.load` document has an invalid `ai=` value is refused by
     `check-app` (code `ai-task`) before anything is pushed.
  5. The sample apps in `examples/nxtools/` are run as an operator would use
     them: keys typed over QMP into the open window, ESC to close, then the
     file each one writes is downloaded and compared.
"""

import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time

from harness import QemuConsole, free_tcp_port, qemu_virt_argv
from qmp import Qmp
from scenarios.nxdev import invoke, wait_listening


REPO = pathlib.Path(__file__).resolve().parents[3]
NXDEV = REPO / "tools" / "nxdev.py"
APP_JS = REPO / "tools" / "vscode-nexusai" / "src" / "app.js"

SCAFFOLD = """
const app = require(process.argv[1]);
const parts = app.discoverParts(process.argv[2]);
for (const spec of JSON.parse(process.argv[4])) {
  app.scaffoldApp(process.argv[3], parts, spec);
}
"""

CHECK = """
const app = require(process.argv[1]);
const parts = app.discoverParts(process.argv[2]);
const problems = app.checkApp(process.argv[3], parts, process.argv[4], 'python3');
console.log(JSON.stringify(problems));
"""

BAD_AI = """import ui
app = ui.load('''
window "Bad"
  video #p src=detect ai="det,boxes"
''')
app.run()
"""

PROBE = """import _os
_P = '/sandbox/nxapp-probe/out.txt'
_os.write_text(_P, 'nxapp-sandbox-file')
print('read-back=' + _os.read_text(_P))
try:
    _os.write_text('/var/nxapp-probe.txt', 'x')
    print('var-write=allowed')
except Exception as e:
    print('var-write=refused')
print('nxapp-probe-done')
"""


KEYS = {" ": "spc", ".": "dot", "\n": "ret", "\t": "tab", "\x1b": "esc", ">": "right"}


def typed(qmp, text):
    for ch in text:
        qmp.tap(KEYS.get(ch, ch))


def use(base, qmp, name, keys, wait=6.0, source=None):
    """Push the sample, run it, type `keys` into its window, close it with
    ESC and return what it printed.  A traceback makes nxdev exit nonzero."""
    source = source or REPO / "examples" / "nxtools" / name
    invoke(base, ["tool", "push", name, str(source)], contains=("read-back verification passed",))
    process = subprocess.Popen(
        [*base, "tool", "run", name],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    time.sleep(wait)
    assert process.poll() is None, f"{name} exited before any key: {process.stdout.read().decode('utf-8', 'replace')}"
    typed(qmp, keys)
    time.sleep(1.0)
    typed(qmp, "\x1b")
    try:
        output = process.communicate(timeout=120)[0].decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        process.kill()
        raise AssertionError(f"{name} did not close on ESC") from None
    assert process.returncode == 0, f"{name}: rc={process.returncode}\n{output}"
    return output


def saved(base, root, name, file):
    local = root / f"{name}-{file}"
    invoke(base, ["pull", f"/sandbox/{name}/{file}", str(local)])
    return local.read_text()


def run(kernel, log, cpu_args):
    state = REPO / ".state"
    admin_key = state / "sshd_admin_ed25519"
    host_public_key = state / "sshd_host_ed25519.pub"
    assert admin_key.is_file(), f"missing test admin key: {admin_key}"
    assert host_public_key.is_file(), f"missing test host public key: {host_public_key}"

    port = free_tcp_port()
    sock = os.path.join(tempfile.mkdtemp(prefix="nxq"), "qmp.sock")
    disk = state / "nxapp-test.img"
    with disk.open("wb") as stream:
        stream.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        mem="2048M",
        extra=[
            "-device", "virtio-gpu-pci",
            "-device", "virtio-keyboard-pci",
            "-qmp", f"unix:{sock},server=on,wait=off",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
            "-device", "virtio-blk-pci,drive=vdisk0",
            "-device", "virtio-net-pci,netdev=net0",
            "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
        ],
    )
    with tempfile.TemporaryDirectory(prefix="nxapp-e2e-") as temporary:
        root = pathlib.Path(temporary)
        specs = (
            '[{"name":"nxapp-alert","task":"say that something happened","template":"alert_box"},'
            '{"name":"nxapp-probe","task":"write a file in the sandbox"},'
            '{"name":"nxapp-vision","task":"show detector boxes, mask and text","template":"vision_overlay",'
            '"layers":["det","seg","txt"]},'
            '{"name":"nxapp-badai","task":"an invalid ai value","libraries":["ui"]}]'
        )
        subprocess.run(
            ["node", "-e", SCAFFOLD, str(APP_JS), str(REPO), str(root), specs],
            check=True,
            timeout=60,
        )
        apps = root / "examples" / "nxtools"
        alert = (apps / "nxapp-alert" / "main.py").read_text()
        assert "{{" not in alert and "seconds=5" in alert, alert
        (apps / "nxapp-probe" / "main.py").write_text(PROBE)
        (apps / "nxapp-badai" / "main.py").write_text(BAD_AI)

        # check-app finds the device parser mirror under the repository root.
        (root / "tools").mkdir()
        shutil.copy(REPO / "tools" / "nxui_check.py", root / "tools" / "nxui_check.py")

        def check_app(name):
            out = subprocess.run(
                ["node", "-e", CHECK, str(APP_JS), str(REPO), str(root), name],
                check=True, capture_output=True, text=True, timeout=60,
            ).stdout
            return json.loads(out)

        vision = apps / "nxapp-vision"
        assert check_app("nxapp-vision") == [], check_app("nxapp-vision")
        rules = (vision / "AGENTS.md").read_text()
        for name in ("CLAUDE.md", ".github/copilot-instructions.md"):
            assert (vision / name).read_text() == rules, name
        for phrase in ("2 frame periods", "500 ms", "AI PAUSED", "NO PICTURE", "Generated text",
                       "cannot start, stop or configure detection", "check-app"):
            assert phrase in rules, phrase
        bad = check_app("nxapp-badai")
        assert len(bad) == 1 and "ai-task" in bad[0], bad
        print(f"nxapp: invalid ai= refused before push: {bad[0]}")

        public_fields = host_public_key.read_text().split()
        known_hosts = root / "known_hosts"
        known_hosts.write_text(f"[127.0.0.1]:{port} {public_fields[0]} {public_fields[1]}\n")
        base = [
            sys.executable, str(NXDEV),
            "--host", "127.0.0.1", "--port", str(port), "--user", "admin",
            "--identity", str(admin_key), "--known-hosts", str(known_hosts),
        ]
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.run("sshd start", expect=r"sshd: (started|already running)", timeout=120)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            wait_listening(con)

            invoke(
                base,
                ["tool", "push", "nxapp-alert", str(apps / "nxapp-alert"), "--run"],
                contains=("read-back verification passed",),
            )
            # The committed example: a project a coding agent finished from its
            # brief (alert_box changed to the door warning, 3 s).
            invoke(
                base,
                ["tool", "push", "door-alert", str(REPO / "examples" / "nxtools" / "door-alert"), "--run"],
                contains=("read-back verification passed",),
            )
            text = invoke(
                base,
                ["tool", "push", "nxapp-probe", str(apps / "nxapp-probe"), "--run"],
                contains=("read-back=nxapp-sandbox-file", "nxapp-probe-done"),
            )
            verdict = "allowed" if "var-write=allowed" in text else "refused"
            print(f"nxapp: /var write from the sandbox: {verdict}")

            qmp = Qmp(sock)
            try:
                out = use(base, qmp, "nxapp-vision", "", source=vision)
                print("nxapp: vision overlay app opened and closed on ESC")
                use(base, qmp, "shift-notes", "bed 4 stable\ncall lab\n")
                got = saved(base, root, "shift-notes", "notes.txt")
                assert got == "bed 4 stable\ncall lab\n", repr(got)

                use(base, qmp, "visitor-badge", "ada lovelace\tanalytical\n")
                got = saved(base, root, "visitor-badge", "visitors.txt")
                assert got == "Full name: ada lovelace; Company: analytical\n", repr(got)

                # First two boxes ticked with SPACE.
                use(base, qmp, "hand-hygiene", " \t ")
                got = saved(base, root, "hand-hygiene", "hygiene.txt")
                assert got == (
                    "Remove rings and watch=1\nWet hands, apply soap=1\n"
                    "Rub for 20 seconds=0\nRinse and dry=0\n"
                ), repr(got)

                # Select -> Masks, Tab to "+", press it twice, Tab to Save.
                use(base, qmp, "stock-count", ">\t\t\n\n\t\n")
                got = saved(base, root, "stock-count", "stock.txt")
                assert got == "Gloves=0\nMasks=2\nSyringes=0\nSwabs=0\n", repr(got)

                # Nothing is saved: a clean exit proves the conversion code
                # (integer parsing with find and slices) runs on the device.
                use(base, qmp, "temp-convert", "37.5\n")
            finally:
                qmp.close()
            con.run("version", expect=r".", timeout=60)
    print("nxapp: template app ran from a scaffolded project; sandbox file round-trip ok")
    print("nxapp: 5 sample apps used through their windows; saved files match")
