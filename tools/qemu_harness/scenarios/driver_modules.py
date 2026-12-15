"""Signed EL0 driver modules deployed without rebuilding the running OS.

The scenario provisions a signing key on the bootstrap boot, then compiles,
signs and pushes C and Rust modules over nxdev on the next boot. A virtual I2C
device proves descriptor-scoped I/O, a second module is refused outside its
signed scope, and boot 3 restores the same signed packages from the device store.
"""

import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time

from harness import QemuConsole, free_tcp_port, qemu_virt_argv
from stage_file import stage


REPO = pathlib.Path(__file__).resolve().parents[3]
EXAMPLE = REPO / "examples" / "nxdrivers" / "virtual_probe"
NATIVE_EXAMPLE = REPO / "examples" / "nxdrivers" / "native_irq"
RUST_PROBE_EXAMPLE = REPO / "examples" / "nxdrivers" / "rust_probe"
RUST_NATIVE_EXAMPLE = REPO / "examples" / "nxdrivers" / "rust_native_irq"
NXDEV = REPO / "tools" / "nxdev.py"
SIGNER = REPO / "tools" / "sign_sandbox_manifest.py"


def invoke(base, arguments, expected=0, contains=()):
    try:
        result = subprocess.run(
            [*base, *arguments],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=20 if os.environ.get("NXDEV_TRACE") else 300,
        )
    except subprocess.TimeoutExpired as error:
        output = (error.stdout or b"") + (error.stderr or b"")
        raise AssertionError(
            f"nxdev {' '.join(arguments)} timed out\n{output.decode('utf-8', 'replace')}"
        ) from error
    text = (result.stdout + result.stderr).decode("utf-8", "replace")
    assert result.returncode == expected, (
        f"nxdev {' '.join(arguments)}: rc={result.returncode}, want {expected}\n{text}"
    )
    for marker in contains:
        assert marker in text, f"nxdev {' '.join(arguments)}: missing {marker!r}\n{text}"
    return text


def connection(root, port, admin_key, host_public_key):
    fields = host_public_key.read_text().split()
    known_hosts = root / f"known_hosts-{port}"
    known_hosts.write_text(f"[127.0.0.1]:{port} {fields[0]} {fields[1]}\n")
    return [
        sys.executable,
        str(NXDEV),
        "--host",
        "127.0.0.1",
        "--port",
        str(port),
        "--user",
        "admin",
        "--identity",
        str(admin_key),
        "--known-hosts",
        str(known_hosts),
    ]


def wait_listening(con, timeout=180):
    deadline = time.monotonic() + timeout
    while True:
        out = con.run("sshd status", expect=r"listening=(yes|no)", timeout=60)
        if re.search(r"listening=yes", out):
            return
        if time.monotonic() > deadline:
            raise AssertionError(f"sshd never started listening: {out[-500:]}")
        time.sleep(2)


def build_and_sign(name, script_id, version, build_dir, key, out_of_scope=False):
    variables = [
        f"BUILD_DIR={build_dir}",
        f"NAME={name}",
        f"SCRIPT_ID={script_id}",
        f"VERSION={version}",
    ]
    if out_of_scope:
        variables.append("CPPFLAGS=-DOUT_OF_SCOPE")
    subprocess.run(
        ["make", "-B", "-C", str(EXAMPLE), "package", *variables],
        cwd=REPO,
        check=True,
        capture_output=True,
        timeout=120,
    )
    subprocess.run(
        ["make", "-C", str(EXAMPLE), "sign", *variables, f"KEY={key}"],
        cwd=REPO,
        check=True,
        capture_output=True,
        timeout=120,
    )
    return build_dir / f"{name}.nxdrv", build_dir / f"{name}.nsmf"


def wait_native_irq(con, timeout=60):
    deadline = time.monotonic() + timeout
    while True:
        try:
            return con.run(
                "driver list",
                expect=r"native irq: calls=\d+ delivered=[1-9]\d* busy=\d+ inactive=\d+",
                timeout=5,
            )
        except AssertionError:
            if time.monotonic() > deadline:
                raise
            time.sleep(1)


def build_native(build_dir, key):
    variables = [f"BUILD_DIR={build_dir}", "NAME=native-irq", "SCRIPT_ID=45", "VERSION=1"]
    subprocess.run(
        ["make", "-B", "-C", str(NATIVE_EXAMPLE), "package", *variables],
        cwd=REPO,
        check=True,
        capture_output=True,
        timeout=120,
    )
    subprocess.run(
        ["make", "-C", str(NATIVE_EXAMPLE), "sign", *variables, f"KEY={key}"],
        cwd=REPO,
        check=True,
        capture_output=True,
        timeout=120,
    )
    return build_dir / "native-irq.nxdrv", build_dir / "native-irq.nsmf"


def build_rust(example, name, script_id, build_dir, key):
    variables = [
        f"BUILD_DIR={build_dir}",
        f"NAME={name}",
        f"SCRIPT_ID={script_id}",
        "VERSION=1",
    ]
    subprocess.run(
        ["make", "-B", "-C", str(example), "package", *variables],
        cwd=REPO,
        check=True,
        capture_output=True,
        timeout=120,
    )
    subprocess.run(
        ["make", "-C", str(example), "sign", *variables, f"KEY={key}"],
        cwd=REPO,
        check=True,
        capture_output=True,
        timeout=120,
    )
    return build_dir / f"{name}.nxdrv", build_dir / f"{name}.nsmf"


def run(kernel, log, cpu_args):
    state = REPO / os.environ.get("DRIVER_TEST_STATE_DIR", ".state")
    state.mkdir(parents=True, exist_ok=True)
    admin_key = state / "sshd_admin_ed25519"
    host_public_key = state / "sshd_host_ed25519.pub"
    assert admin_key.is_file() and host_public_key.is_file()
    with tempfile.TemporaryDirectory(prefix="driver-e2e-") as temporary:
        root = pathlib.Path(temporary)
        disk = root / "driver-test.img"
        key = root / "driver-signing.key"
        public = root / "driver-signing.pub"
        subprocess.run(
            [sys.executable, str(SIGNER), "keygen", "--priv-out", str(key), "--pub-out", str(public)],
            check=True,
            capture_output=True,
            timeout=60,
        )
        with boot(kernel, log + ".bootstrap", cpu_args, state, disk, fresh=True) as running:
            con, _ = running
            out = con.run("fs acl set rw /nexusai-ops", timeout=60)
            assert "fs acl: set" in out, out[-300:]
            con.run("mkdir /nexusai-ops", timeout=30)
            con.run("mkdir /nexusai-ops/keys", timeout=30)
            stage(con, "/nexusai-ops/keys/sandbox.pub.raw", public.read_bytes())

        with boot(kernel, log, cpu_args, state, disk) as running:
            con, base = running
            native_package, native_manifest = build_native(root / "native", key)
            invoke(
                base,
                ["driver", "push", "native-irq", str(native_package), "--manifest", str(native_manifest), "--run"],
                contains=("native: init PASS", "exited status=0"),
            )
            con.wait_transcript(r"native: resident poll PASS", timeout=60)
            wait_native_irq(con)

            good_package, good_manifest = build_and_sign(
                "virtual-probe", 40, 1, root / "good", key
            )
            bad_package, bad_manifest = build_and_sign(
                "bad-probe", 41, 1, root / "bad", key, out_of_scope=True
            )
            invoke(
                base,
                ["driver", "push", "virtual-probe", str(good_package), "--manifest", str(good_manifest)],
                contains=("driver: installed virtual-probe",),
            )
            con.wait_transcript(r"nexusai: driver pnp virtual-probe pid=\d+ address=0x48 exited status=0", timeout=15)
            con.run(
                "driver pnp status",
                expect=r"driver pnp: on tracked=1 present=1 .*launches=1",
            )
            con.run("driver scan virtual0", expect="nxdrv: virtual probe PASS")
            con.run("driver list", expect="virtual-probe")

            con.run("driver pnp off", expect="driver pnp: off")
            con.run("driver test unplug", expect="detached")
            con.run("driver test plug", expect="attached")
            time.sleep(3)
            con.run("driver pnp status", expect=r"driver pnp: off .*launches=1")
            con.run("driver pnp on", expect="driver pnp: on")
            time.sleep(3)
            con.run("driver pnp status", expect=r"driver pnp: on .*launches=2")
            con.run("driver test unplug", expect="detached")
            time.sleep(3)
            con.run("driver pnp status", expect=r"present=0 .*launches=2")
            con.run("driver test plug", expect="attached")
            time.sleep(3)
            con.run("driver pnp status", expect=r"present=1 .*launches=3")

            invoke(
                base,
                ["driver", "push", "bad-probe", str(bad_package), "--manifest", str(bad_manifest)],
                contains=("driver: installed bad-probe",),
            )
            con.wait_transcript(r"nexusai: driver pnp bad-probe pid=\d+ address=0x48 exited status=0", timeout=15)
            con.run("driver scan gic", expect="native-irq")
            con.run("driver remove native-irq", expect=r"native: deinit PASS[\s\S]*driver: removed")
            listing = con.run("driver list", expect="virtual-probe")
            assert "native-irq" not in listing, listing

            rust_package, rust_manifest = build_rust(
                RUST_PROBE_EXAMPLE, "rust-probe", 46, root / "rust-probe", key
            )
            invoke(
                base,
                ["driver", "push", "rust-probe", str(rust_package), "--manifest", str(rust_manifest)],
                contains=("driver: installed rust-probe",),
            )
            con.wait_transcript(r"nexusai: driver pnp rust-probe pid=\d+ address=0x48 exited status=0", timeout=15)

            rust_native_package, rust_native_manifest = build_rust(
                RUST_NATIVE_EXAMPLE, "rust-native-irq", 47, root / "rust-native", key
            )
            invoke(
                base,
                ["driver", "push", "rust-native-irq", str(rust_native_package), "--manifest", str(rust_native_manifest), "--run"],
                contains=("native-rust: init PASS", "exited status=0"),
            )
            con.wait_transcript(r"native-rust: resident poll PASS", timeout=60)
            wait_native_irq(con)
            con.run("driver remove rust-native-irq", expect=r"native-rust: deinit PASS[\s\S]*driver: removed")

            tamper_package, tamper_manifest = build_and_sign(
                "tamper-probe", 42, 1, root / "tamper", key
            )
            tampered = root / "tampered.nsmf"
            tampered.write_bytes(bytearray(tamper_manifest.read_bytes()[:-1]) + bytes([tamper_manifest.read_bytes()[-1] ^ 1]))
            invoke(
                base,
                ["driver", "push", "tamper-probe", str(tamper_package), "--manifest", str(tampered)],
                expected=1,
            )

        with boot(kernel, log + ".boot2", cpu_args, state, disk) as running:
            con, base = running
            invoke(base, ["driver", "list"], contains=("virtual-probe", "bad-probe", "native-irq", "rust-probe"))
            con.run(
                "driver pnp status",
                expect=r"driver pnp: on tracked=3 present=3 .*launches=3",
            )
            invoke(
                base,
                ["driver", "scan", "virtual0"],
                contains=("nxdrv: virtual probe PASS", "nxdrv: probe refused as expected"),
            )
            invoke(
                base,
                ["driver", "run", "rust-probe"],
                contains=("nxdrv: virtual probe PASS", "exited status=0"),
            )
            invoke(base, ["driver", "scan", "gic"], contains=("native-irq",))
            wait_native_irq(con)
            invoke(base, ["driver", "remove", "native-irq"], contains=("native: deinit PASS", "driver: removed"))
            invoke(base, ["driver", "remove", "bad-probe"], contains=("driver: removed",))
            listing = invoke(base, ["driver", "list"], contains=("virtual-probe",))
            assert "bad-probe" not in listing, listing


class boot:
    def __init__(self, kernel, log, cpu_args, state, disk, fresh=False):
        self.kernel = kernel
        self.log = log
        self.cpu_args = cpu_args
        self.state = state
        self.disk = disk
        self.fresh = fresh

    def __enter__(self):
        port = free_tcp_port()
        disk = self.disk
        if self.fresh:
            with disk.open("wb") as stream:
                stream.truncate(128 * 1024 * 1024)
        else:
            with disk.open("ab"):
                pass
        argv = qemu_virt_argv(
            self.kernel,
            cpu_args=self.cpu_args,
            mem="2048M",
            extra=[
                "-device", "virtio-gpu-pci",
                "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
                "-device", "virtio-blk-pci,drive=vdisk0",
                "-device", "virtio-net-pci,netdev=net0",
                "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
            ],
        )
        self.con = QemuConsole(argv, self.log)
        self.con.start()
        self.con.boot(timeout=300)
        self.con.run("sshd start", expect=r"sshd: (started|already running)", timeout=120)
        self.con.wait_transcript(r"dhcp lease acquired", timeout=180)
        wait_listening(self.con)
        root = pathlib.Path(tempfile.gettempdir())
        admin = self.state / "sshd_admin_ed25519"
        host_public = self.state / "sshd_host_ed25519.pub"
        fields = host_public.read_text().split()
        known = root / f"nxdev-driver-known-{port}"
        known.write_text(f"[127.0.0.1]:{port} {fields[0]} {fields[1]}\n")
        base = [
            sys.executable, str(NXDEV), "--host", "127.0.0.1", "--port", str(port),
            "--user", "admin", "--identity", str(admin), "--known-hosts", str(known),
        ]
        return self.con, base

    def __exit__(self, *args):
        self.con.close()
        return False
