"""Host regression tests for tools/nxdev.py (no device or network required)."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import os
import pathlib
import shlex
import sys
import tempfile


ROOT = pathlib.Path(__file__).resolve().parents[2]
MODULE_PATH = ROOT / "tools" / "nxdev.py"


def _load_module():
    spec = importlib.util.spec_from_file_location("nxdev", MODULE_PATH)
    module = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


class FakeDevice:
    def __init__(self, nxdev):
        self.nxdev = nxdev
        self.files = {}
        self.config = {}
        self.commands = []
        self.corrupt_reads = False
        self.no_listing = False

    def run(self, argv, input=None, capture_output=False, check=False):
        assert capture_output and not check
        if argv[0] == "sftp":
            return self._sftp(input)
        assert argv[0] == "ssh"
        command = argv[-1]
        self.commands.append(command)
        return self._exec(command)

    def _result(self, stdout="", returncode=0):
        return self.nxdev.ProcessResult(returncode, stdout.encode(), b"")

    def _list(self, line, folder):
        """The lines OpenSSH's sftp prints for `ls -lan` of an absolute path."""
        rest = {path[len(folder) + 1:] for path in self.files if path.startswith(folder + "/")}
        out = f"sftp> {line}\n"
        if not rest or self.no_listing:
            return out + f'Can\'t ls: "{folder}" not found\n'
        for name in sorted({".", ".."} | {path.split("/")[0] for path in rest}):
            kind = "-rw-r--r--" if name in rest else "drwxr-xr-x"
            out += f"{kind}    ? 0        0               9 Jan  1  1970 {folder}/{name}\n"
        return out

    def _sftp(self, batch):
        listing = ""
        try:
            for line in batch.decode().splitlines():
                words = shlex.split(line)
                operation = words[0]
                if operation == "-mkdir":
                    continue
                if operation == "put":
                    self.files[words[2]] = pathlib.Path(words[1]).read_bytes()
                elif operation == "get":
                    data = self.files[words[1]]
                    if self.corrupt_reads:
                        data += b"corrupt"
                    pathlib.Path(words[2]).write_bytes(data)
                elif operation == "-ls":
                    assert words[1] == "-lan"
                    listing += self._list(line, words[2])
                else:
                    return self._result("unknown operation", 1)
            return self._result(listing)
        except (OSError, KeyError) as error:
            return self._result(str(error), 1)

    def _exec(self, command):
        if command == "sshd status":
            return self._result("sshd: running\n")
        if command == "net status":
            return self._result("net: ipv4=192.0.2.20\n")
        if command == "ls /sandbox":
            names = sorted(
                path.split("/")[2]
                for path in self.files
                if path.startswith("/sandbox/")
            )
            return self._result("\n".join(names) + "\n")
        if command == "app list":
            names = sorted(
                path.rsplit("/", 1)[-1][:-5]
                for path in self.files
                if path.startswith("/opt/nxapps/") and path.endswith(".wasm")
            )
            return self._result("\n".join(names) + "\n")
        if command.startswith("app info "):
            name = command.split()[-1]
            return self._result(f"name: {name}\n")
        if command.startswith("app run "):
            name = command.split()[4] if command.split()[2] == "--time" else command.split()[2]
            if f"/opt/nxapps/{name}.wasm" not in self.files:
                return self._result(f"app: {name} load failed: missing\n")
            if " --exit 7" in command or command.endswith(" --exit 7"):
                return self._result(f"app: {name} exited 7\n")
            if " --trap" in command:
                return self._result(f"app: {name} trapped: unreachable\n")
            return self._result(f"hello from fake wasm\napp: {name} exited 0\n")
        if command.startswith("python run /sandbox/"):
            name = command.split("/")[2]
            if f"/sandbox/{name}/main.py" not in self.files:
                return self._result("python run: read failed\n")
            return self._result(f"hello from fake python {name}\n")
        if command == "nexusos-agent config show":
            return self._result(
                "\n".join(f"{key}={value}" for key, value in self.config.items()) + "\n"
            )
        if command.startswith("nexusos-agent config set "):
            _, key, value = command.split(" ", 4)[2:]
            self.config[key] = value
            return self._result("nexusos-agent config set: stored\n")
        if command.startswith("nexusos-agent config get "):
            key = command.split()[-1]
            if key not in self.config:
                return self._result("nexusos-agent config get: failed\n")
            return self._result(f"nexusos-agent config get {key}={self.config[key]}\n")
        if command.startswith("nexusos-agent config unset "):
            key = command.split()[-1]
            existed = self.config.pop(key, None) is not None
            marker = "removed" if existed else "(not found)"
            return self._result(f"nexusos-agent config unset: {marker}\n")
        return self._result(f"executed: {command}\n")


def _invoke(module, device, arguments):
    target = module.Target(
        host="192.0.2.20",
        port=22,
        user="admin",
        identity="/tmp/test-id",
        known_hosts="/tmp/known-hosts",
        insecure=False,
        connect_timeout=10,
    )
    client = module.SshClient(target, runner=device.run)
    args = module.build_parser().parse_args(arguments)
    return module.dispatch(args, client)


def main() -> None:
    nxdev = _load_module()

    target = nxdev.Target("192.0.2.20", 22, "admin", "/tmp/id", "/tmp/hosts", False, 10)
    options = target.options()
    assert "StrictHostKeyChecking=yes" in options
    assert "UserKnownHostsFile=/tmp/hosts" in options
    assert "BatchMode=yes" in options
    assert target.options(sftp=True)[0] == "-P"
    insecure = nxdev.Target("127.0.0.1", 2222, "admin", None, None, True, 10)
    assert "StrictHostKeyChecking=no" in insecure.options()
    assert "UserKnownHostsFile=/dev/null" in insecure.options()

    assert nxdev.validate_remote_path("/sandbox/demo/main.py", writable=True)
    for path in ("/etc/demo.py", "/sandbox/../etc/demo.py", "/sandbox/a b.py", "/sandbox/a\nb"):
        try:
            nxdev.validate_remote_path(path, writable=True)
        except nxdev.NxdevError:
            pass
        else:
            raise AssertionError(f"unsafe path accepted: {path!r}")
    assert nxdev.remote_parents("/sandbox/demo/main.py") == ["/sandbox", "/sandbox/demo"]
    assert nxdev.app_run_command("demo", 60, ["--", "one", "--exit", "7"]) == (
        "app run --time 60 demo one --exit 7"
    )
    assert nxdev.config_command("set", "debug.level", ["verbose", "safe"]) == (
        "nexusos-agent config set debug.level verbose safe"
    )

    class FailedPythonClient:
        def exec(self, command):
            return nxdev.ProcessResult(0, b"python: script execution failed\n", b"")

    assert nxdev.run_tool(FailedPythonClient(), "demo") == 1

    with tempfile.TemporaryDirectory(prefix="nxdev-test-") as temporary:
        root = pathlib.Path(temporary)
        tool = root / "tool dir"
        (tool / "nested").mkdir(parents=True)
        (tool / "empty").mkdir()
        (tool / "main.py").write_text("print('hello')\n")
        (tool / "nested" / "helper.py").write_text("VALUE = 6\n")
        plan = nxdev.tool_plan("demo", str(tool))
        assert len(plan.uploads) == 2
        assert f"/sandbox/demo/empty" in plan.directories
        batch = nxdev.transfer_batch(plan)
        assert any(line.startswith('-mkdir "/sandbox/demo"') for line in batch)
        assert any('put ' in line and 'tool dir' in line for line in batch)

        if hasattr(os, "symlink"):
            (tool / "link.py").symlink_to(tool / "main.py")
            try:
                nxdev.tool_plan("demo", str(tool))
            except nxdev.NxdevError:
                pass
            else:
                raise AssertionError("symlinked tool upload was accepted")
            (tool / "link.py").unlink()

        # 2026-12-24: a signed Python app = the folder + its manifest.
        manifest = root / "any.nsmf"
        manifest.write_bytes(b"NSMF" + bytes(3421))
        device = FakeDevice(nxdev)
        assert _invoke(nxdev, device, ["app", "push-py", "ward", str(tool), "--manifest", str(manifest)]) == 0
        assert device.files["/sandbox/ward/main.py"] == b"print('hello')\n"
        assert device.files["/sandbox/ward/nested/helper.py"] == b"VALUE = 6\n"
        assert device.files["/opt/nxapps/ward.py.nsmf"] == manifest.read_bytes()
        device = FakeDevice(nxdev)
        assert _invoke(nxdev, device, ["app", "push-py", "ward", str(tool)]) == 0
        assert sorted(device.files) == ["/sandbox/ward/main.py", "/sandbox/ward/nested/helper.py"]

        # Code of an older version is not in the new manifest, so the device
        # refuses the app: it is named, and nothing is deleted (2026-12-24).
        def push(device, *arguments):
            out = io.StringIO()
            with contextlib.redirect_stderr(out):
                code = _invoke(nxdev, device, ["app", *arguments])
            return code, out.getvalue()

        signed = ["push-py", "ward", str(tool), "--manifest", str(manifest)]
        device = FakeDevice(nxdev)
        assert push(device, *signed) == (0, "")
        kept = {"/sandbox/ward/old.py": b"1", "/sandbox/ward/lib/.x/deep.mpy": b"2",
                "/sandbox/ward/data.json": b"{}", "/sandbox/wards/other.py": b"3"}
        device.files.update(kept)
        code, text = push(device, *signed)
        assert code == 3
        assert "refused" in text
        named = [line.strip() for line in text.splitlines() if line.startswith("  ")]
        assert named == ["rm /sandbox/ward/lib/.x/deep.mpy", "rm /sandbox/ward/old.py"], text
        assert all(device.files[path] == data for path, data in kept.items())
        assert not any(command.startswith("rm") for command in device.commands)
        # Pushed without one: the manifest on the device still decides.
        code, text = push(device, "push-py", "ward", str(tool))
        assert code == 0 and "  rm /opt/nxapps/ward.py.nsmf" in text, text
        # With no manifest at all old code does no harm to the start.
        del device.files["/opt/nxapps/ward.py.nsmf"]
        code, text = push(device, "push-py", "ward", str(tool))
        assert code == 0 and "  rm /sandbox/ward/old.py" in text and "refused" not in text, text
        device.no_listing = True
        code, text = push(device, *signed)
        assert code == 0 and "could not be listed" in text, text
        manifest.write_bytes(b"no manifest")
        for bad in (("ward", str(tool / "nested"), None), ("ward", str(tool / "main.py"), None),
                    ("Ward", str(tool), None), ("ward", str(tool), str(manifest))):
            try:
                nxdev.py_app_plan(*bad)
            except nxdev.NxdevError:
                pass
            else:
                raise AssertionError(f"accepted {bad}")

        device = FakeDevice(nxdev)
        assert _invoke(nxdev, device, ["tool", "push", "demo", str(tool), "--run"]) == 0
        assert device.files["/sandbox/demo/main.py"] == b"print('hello')\n"
        assert "python run /sandbox/demo/main.py" in device.commands
        assert _invoke(nxdev, device, ["tool", "list"]) == 0

        wasm = root / "hello.wasm"
        wasm.write_bytes(b"\0asm\x01\0\0\0fixture")
        assert _invoke(
            nxdev,
            device,
            ["app", "push", "hello", str(wasm), "--run", "--", "--exit", "7"],
        ) == 7
        assert device.files["/opt/nxapps/hello.wasm"] == wasm.read_bytes()
        code, text = push(device, "push", "hello", str(wasm))
        assert (code, text) == (0, "")
        device.files["/opt/nxapps/hello.nsmf"] = b"of the version before"
        code, text = push(device, "push", "hello", str(wasm))
        assert code == 0 and "  rm /opt/nxapps/hello.nsmf" in text, text
        assert _invoke(nxdev, device, ["app", "run", "hello", "--", "--trap"]) == 1
        assert _invoke(nxdev, device, ["app", "run", "hello"]) == 0
        assert _invoke(nxdev, device, ["app", "list"]) == 0
        assert _invoke(nxdev, device, ["app", "info", "hello"]) == 0

        assert _invoke(nxdev, device, ["config", "set", "debug.level", "verbose"]) == 0
        assert device.config["debug.level"] == "verbose"
        assert _invoke(nxdev, device, ["config", "get", "debug.level"]) == 0
        assert _invoke(nxdev, device, ["config", "unset", "debug.level"]) == 0
        assert "debug.level" not in device.config
        assert _invoke(nxdev, device, ["status"]) == 0
        assert _invoke(nxdev, device, ["driver", "pnp"]) == 0
        assert _invoke(nxdev, device, ["driver", "pnp", "on"]) == 0
        assert _invoke(nxdev, device, ["driver", "pnp", "off"]) == 0
        assert device.commands[-3:] == [
            "driver pnp status",
            "driver pnp on",
            "driver pnp off",
        ]

        downloaded = root / "downloaded.py"
        assert _invoke(
            nxdev, device, ["pull", "/sandbox/demo/main.py", str(downloaded)]
        ) == 0
        assert downloaded.read_bytes() == b"print('hello')\n"

        before = list(device.commands)
        device.corrupt_reads = True
        # dispatch raises NxdevError; main converts it to exit 2. The important
        # safety property is that the failed verification never starts the app.
        try:
            _invoke(nxdev, device, ["tool", "push", "demo", str(tool), "--run"])
        except nxdev.NxdevError as error:
            assert "read-back verification failed" in str(error)
        else:
            raise AssertionError("corrupt read-back was accepted")
        assert list(device.commands) == before

    print("PASS: test_nxdev")


if __name__ == "__main__":
    main()
