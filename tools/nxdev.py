#!/usr/bin/env python3
"""Push, run, debug, and configure apps on NexusAI OS over SSH/SFTP.

Only the Python standard library and the host's OpenSSH client are required.
Host-key verification and public-key authentication are mandatory unless the
explicit lab-only --insecure option is supplied.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import os
import pathlib
import re
import subprocess
import sys
import tempfile


APP_NAME = re.compile(r"[a-z0-9_-]{1,24}\Z")
CONFIG_KEY = re.compile(r"[A-Za-z0-9_.-]{1,128}\Z")
REMOTE_PATH = re.compile(r"/[A-Za-z0-9_.,@+=/-]*\Z")
USER_NAME = re.compile(r"[A-Za-z0-9_.-]+\Z")
HOST_NAME = re.compile(r"[A-Za-z0-9_.:-]+\Z")
WRITABLE_ROOTS = (
    "/sandbox",
    "/opt/nxapps",
    "/opt/nxdrivers",
    "/opt/nxskills",
    "/var",
    "/rec",
    "/videos",
)
WASM_MAX_BYTES = 16 * 1024 * 1024


class NxdevError(RuntimeError):
    pass


@dataclasses.dataclass(frozen=True)
class Target:
    host: str
    port: int
    user: str
    identity: str | None
    known_hosts: str | None
    insecure: bool
    connect_timeout: int

    def __post_init__(self) -> None:
        if not HOST_NAME.fullmatch(self.host) or self.host.startswith("-"):
            raise NxdevError("invalid host name")
        if not USER_NAME.fullmatch(self.user) or self.user.startswith("-"):
            raise NxdevError("invalid user name")
        if not 1 <= self.port <= 65535:
            raise NxdevError("port must be in 1..65535")
        if not 1 <= self.connect_timeout <= 3600:
            raise NxdevError("connect timeout must be in 1..3600 seconds")

    @property
    def destination(self) -> str:
        return f"{self.user}@{self.host}"

    def options(self, *, sftp: bool = False) -> list[str]:
        options = [
            "-P" if sftp else "-p",
            str(self.port),
            "-o",
            "BatchMode=yes",
            "-o",
            "PreferredAuthentications=publickey",
            "-o",
            f"ConnectTimeout={self.connect_timeout}",
            "-o",
            "LogLevel=ERROR",
        ]
        if self.identity:
            options.extend(["-i", self.identity, "-o", "IdentitiesOnly=yes"])
        if self.insecure:
            options.extend(
                ["-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null"]
            )
        else:
            options.extend(["-o", "StrictHostKeyChecking=yes"])
            if self.known_hosts:
                options.extend(["-o", f"UserKnownHostsFile={self.known_hosts}"])
        if os.environ.get("NXDEV_TRACE"):
            options[0:0] = ["-vvv"]
        return options


@dataclasses.dataclass(frozen=True)
class ProcessResult:
    returncode: int
    stdout: bytes = b""
    stderr: bytes = b""


@dataclasses.dataclass(frozen=True)
class Upload:
    local: pathlib.Path
    remote: str


@dataclasses.dataclass(frozen=True)
class TransferPlan:
    directories: tuple[str, ...]
    uploads: tuple[Upload, ...]

    @property
    def total_bytes(self) -> int:
        return sum(item.local.stat().st_size for item in self.uploads)


class SshClient:
    def __init__(self, target: Target, runner=None) -> None:
        self.target = target
        self.runner = runner or subprocess.run
        if target.insecure:
            print(
                "nxdev: WARNING: host-key verification is disabled; lab use only",
                file=sys.stderr,
            )

    def _run(self, argv: list[str], input_bytes: bytes | None = None) -> ProcessResult:
        try:
            if os.environ.get("NXDEV_TRACE") and self.runner is subprocess.run:
                result = subprocess.run(
                    argv,
                    input=input_bytes,
                    stdout=subprocess.PIPE,
                    stderr=None,
                    check=False,
                )
            else:
                result = self.runner(
                    argv,
                    input=input_bytes,
                    capture_output=True,
                    check=False,
                )
        except FileNotFoundError as error:
            raise NxdevError(
                f"required OpenSSH executable not found: {argv[0]}"
            ) from error
        except OSError as error:
            raise NxdevError(f"could not start {argv[0]}: {error}") from error
        stdout = result.stdout or b""
        stderr = result.stderr or b""
        if isinstance(stdout, str):
            stdout = stdout.encode()
        if isinstance(stderr, str):
            stderr = stderr.encode()
        return ProcessResult(result.returncode, stdout, stderr)

    @staticmethod
    def _print_result(result: ProcessResult) -> None:
        if result.stdout:
            sys.stdout.buffer.write(result.stdout)
            sys.stdout.buffer.flush()
        if result.stderr:
            sys.stderr.buffer.write(result.stderr)
            sys.stderr.buffer.flush()

    def exec(self, command: str) -> ProcessResult:
        validate_command(command)
        result = self._run(
            ["ssh", *self.target.options(), self.target.destination, command]
        )
        self._print_result(result)
        return result

    def shell(self) -> int:
        argv = [
            "ssh",
            "-tt",
            *self.target.options(),
            self.target.destination,
        ]
        try:
            return subprocess.call(argv)
        except FileNotFoundError as error:
            raise NxdevError("required OpenSSH executable not found: ssh") from error
        except OSError as error:
            raise NxdevError(f"could not start ssh: {error}") from error

    def sftp(self, commands: list[str]) -> ProcessResult:
        batch = ("\n".join(commands) + "\n").encode("utf-8")
        result = self._run(
            [
                "sftp",
                *self.target.options(sftp=True),
                "-b",
                "-",
                self.target.destination,
            ],
            batch,
        )
        if result.returncode != 0:
            self._print_result(result)
            raise NxdevError(f"SFTP transfer failed (exit {result.returncode})")
        return result


def validate_command(command: str) -> None:
    if not command.strip():
        raise NxdevError("remote command must not be empty")
    if any(ord(char) < 32 or ord(char) == 127 for char in command):
        raise NxdevError("remote command must not contain control characters")


def validate_app_name(name: str) -> str:
    if not APP_NAME.fullmatch(name):
        raise NxdevError(
            "app/tool name must match [a-z0-9_-]{1,24}"
        )
    return name


def validate_remote_path(path: str, *, writable: bool = False) -> str:
    if not REMOTE_PATH.fullmatch(path):
        raise NxdevError(
            f"unsafe remote path {path!r}: use an absolute ASCII path without spaces"
        )
    if path == "/" or "//" in path:
        raise NxdevError(f"invalid remote path: {path}")
    components = path.split("/")[1:]
    if any(component in ("", ".", "..") for component in components):
        raise NxdevError(f"invalid remote path: {path}")
    if writable and not any(
        path == root or path.startswith(root + "/") for root in WRITABLE_ROOTS
    ):
        raise NxdevError(
            f"refusing upload outside developer-writable roots: {path}; "
            f"allowed roots: {', '.join(WRITABLE_ROOTS)}"
        )
    return path


def remote_parent(path: str) -> str:
    parent = path.rsplit("/", 1)[0]
    return parent or "/"


def remote_parents(path: str) -> list[str]:
    parent = remote_parent(path)
    if parent == "/":
        return []
    parts = parent.split("/")[1:]
    return ["/" + "/".join(parts[:index]) for index in range(1, len(parts) + 1)]


def local_file(path: str) -> pathlib.Path:
    local = pathlib.Path(path).expanduser()
    if local.is_symlink() or not local.is_file():
        raise NxdevError(f"not a regular local file: {local}")
    return local


def file_plan(local_path: str, remote_path: str) -> TransferPlan:
    local = local_file(local_path)
    remote = validate_remote_path(remote_path, writable=True)
    return TransferPlan(tuple(remote_parents(remote)), (Upload(local, remote),))


def directory_plan(local_path: str, remote_root: str) -> TransferPlan:
    source = pathlib.Path(local_path).expanduser()
    if source.is_symlink() or not source.is_dir():
        raise NxdevError(f"not a regular local directory: {source}")
    remote_root = validate_remote_path(remote_root, writable=True)
    directories = set(remote_parents(remote_root + "/placeholder"))
    uploads: list[Upload] = []
    for root, dirnames, filenames in os.walk(source, followlinks=False):
        root_path = pathlib.Path(root)
        dirnames.sort()
        filenames.sort()
        for dirname in list(dirnames):
            candidate = root_path / dirname
            if candidate.is_symlink():
                raise NxdevError(f"symbolic links are not allowed in uploads: {candidate}")
            relative = candidate.relative_to(source).as_posix()
            remote = validate_remote_path(f"{remote_root}/{relative}", writable=True)
            directories.add(remote)
        for filename in filenames:
            candidate = root_path / filename
            if candidate.is_symlink() or not candidate.is_file():
                raise NxdevError(f"not a regular upload file: {candidate}")
            relative = candidate.relative_to(source).as_posix()
            remote = validate_remote_path(f"{remote_root}/{relative}", writable=True)
            uploads.append(Upload(candidate, remote))
    return TransferPlan(tuple(sorted(directories, key=lambda p: (p.count("/"), p))), tuple(uploads))


def sftp_quote(path: pathlib.Path | str) -> str:
    text = str(path)
    if "\n" in text or "\r" in text or "\0" in text:
        raise NxdevError("paths passed to SFTP must not contain control characters")
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def transfer_batch(plan: TransferPlan) -> list[str]:
    commands = [f"-mkdir {sftp_quote(path)}" for path in plan.directories]
    commands.extend(
        f"put {sftp_quote(item.local)} {sftp_quote(item.remote)}"
        for item in plan.uploads
    )
    return commands


def push_plan(client: SshClient, plan: TransferPlan, *, verify: bool = True) -> None:
    if not plan.uploads:
        raise NxdevError("upload contains no regular files")
    commands = transfer_batch(plan)
    if verify:
        with tempfile.TemporaryDirectory(prefix="nxdev-verify-") as temporary:
            root = pathlib.Path(temporary)
            downloaded: list[tuple[Upload, pathlib.Path]] = []
            for index, item in enumerate(plan.uploads):
                destination = root / f"{index:06d}"
                commands.append(
                    f"get {sftp_quote(item.remote)} {sftp_quote(destination)}"
                )
                downloaded.append((item, destination))
            # Keep upload and verification on one ordered SFTP channel so a
            # --run occurs only after every byte has been read back and compared.
            client.sftp(commands)
            for item, destination in downloaded:
                local_digest = hashlib.sha256(item.local.read_bytes()).digest()
                remote_digest = hashlib.sha256(destination.read_bytes()).digest()
                if local_digest != remote_digest:
                    raise NxdevError(
                        f"read-back verification failed for {item.remote}; "
                        "the uploaded app was not run"
                    )
    else:
        client.sftp(commands)
    message = f"nxdev: uploaded {len(plan.uploads)} file(s), {plan.total_bytes} byte(s)"
    if verify:
        message += "; read-back verification passed"
    print(message)


def pull_file(client: SshClient, remote_path: str, local_path: str) -> None:
    remote = validate_remote_path(remote_path)
    local = pathlib.Path(local_path).expanduser()
    if local.exists() and local.is_dir():
        local = local / remote.rsplit("/", 1)[-1]
    if local.parent and not local.parent.exists():
        local.parent.mkdir(parents=True, exist_ok=True)
    client.sftp([f"get {sftp_quote(remote)} {sftp_quote(local)}"])
    print(f"nxdev: downloaded {remote} to {local}")


def tool_plan(name: str, source_path: str) -> TransferPlan:
    validate_app_name(name)
    source = pathlib.Path(source_path).expanduser()
    root = f"/sandbox/{name}"
    if source.is_dir() and not source.is_symlink():
        if not (source / "main.py").is_file():
            raise NxdevError(f"Python tool directory must contain main.py: {source}")
        return directory_plan(str(source), root)
    source_file = local_file(str(source))
    if source_file.suffix != ".py":
        raise NxdevError("a single-file Python tool must have a .py extension")
    return file_plan(str(source_file), f"{root}/main.py")


def wasm_plan(name: str, module_path: str, manifest_path: str | None) -> TransferPlan:
    validate_app_name(name)
    module = local_file(module_path)
    size = module.stat().st_size
    if size > WASM_MAX_BYTES:
        raise NxdevError(f"Wasm module exceeds the device limit of {WASM_MAX_BYTES} bytes")
    with module.open("rb") as stream:
        if stream.read(4) != b"\0asm":
            raise NxdevError(f"not a WebAssembly module: {module}")
    plan = file_plan(str(module), f"/opt/nxapps/{name}.wasm")
    if not manifest_path:
        return plan
    manifest = local_file(manifest_path)
    manifest_plan = file_plan(str(manifest), f"/opt/nxapps/{name}.nsmf")
    return TransferPlan(
        tuple(sorted(set(plan.directories + manifest_plan.directories))),
        plan.uploads + manifest_plan.uploads,
    )


def py_app_plan(name: str, folder: str, manifest_path: str | None) -> TransferPlan:
    """A Python app: its folder, and with a manifest its own identity (2026-12-24)."""
    validate_app_name(name)
    source = pathlib.Path(folder).expanduser()
    if source.is_symlink() or not (source / "main.py").is_file():
        raise NxdevError(f"a Python app is a folder with main.py: {source}")
    plan = directory_plan(str(source), f"/sandbox/{name}")
    if not manifest_path:
        return plan
    manifest = local_file(manifest_path)
    with manifest.open("rb") as stream:
        if stream.read(4) != b"NSMF":
            raise NxdevError(f"not a signed manifest (tools/py_app.py sign): {manifest}")
    manifest_plan = file_plan(str(manifest), f"/opt/nxapps/{name}.py.nsmf")
    return TransferPlan(
        tuple(sorted(set(plan.directories + manifest_plan.directories))),
        plan.uploads + manifest_plan.uploads,
    )


def list_remote(client: SshClient, folders: list[str]) -> list[tuple[str, bool]]:
    """(path, is a folder) of every entry; a folder that is not there has none.
    Over SFTP: the console's `ls` stops after 16 entries."""
    batch = [f"-ls -lan {sftp_quote(folder)}" for folder in folders]
    text = client.sftp(batch).stdout.decode("utf-8", "replace")
    found = []
    for line in text.splitlines():
        for folder in folders:
            match = re.fullmatch(rf"([-d])[-rwx]{{9}} .*? {re.escape(folder)}/([^/]+)", line)
            if match and match.group(2) not in (".", ".."):
                found.append((f"{folder}/{match.group(2)}", match.group(1) == "d"))
                break
    return found


def warn_about_leftovers(client: SshClient, name: str, plan: TransferPlan) -> int:
    """Code of an older version stays on the device beside the new files, and a
    signed app with one file too many is refused (2026-12-24).  Said here with
    the command to remove it; never removed, it may be somebody's work."""
    root = f"/sandbox/{name}"
    pushed = {item.remote for item in plan.uploads}
    code: list[str] = []
    folders = [root]
    while folders:
        entries = list_remote(client, folders)
        folders = [path for path, is_folder in entries if is_folder]
        code += [path for path, is_folder in entries
                 if not is_folder and (path.endswith((".py", ".mpy")) or path == f"{root}/app.profile")]
    if f"{root}/main.py" not in code:
        print(f"nxdev: warning: {root} could not be listed; code of an older version may still be there",
              file=sys.stderr)
        return 0
    old = sorted(set(code) - pushed)
    if not old:
        return 0
    signed = f"/opt/nxapps/{name}.py.nsmf" in pushed
    print(f"nxdev: warning: {root} holds code that was not in this push"
          + ("; the signed app is refused until it is removed on the device:" if signed
             else ", probably of an older version. To remove it on the device:"),
          file=sys.stderr)
    for path in old:
        print(f"  rm {path}", file=sys.stderr)
    return 3 if signed else 0


def warn_about_manifest(client: SshClient, manifest: str, plan: TransferPlan) -> None:
    """A push without a manifest leaves an earlier one in force."""
    if manifest in {item.remote for item in plan.uploads}:
        return
    if (manifest, False) in list_remote(client, [manifest.rsplit("/", 1)[0]]):
        print("nxdev: warning: the device keeps an earlier manifest of this app; if the code is not what it"
              " was signed for, the app is refused. Push the new manifest, or on the device:\n"
              f"  rm {manifest}", file=sys.stderr)


def driver_plan(name: str, package_path: str, manifest_path: str) -> TransferPlan:
    validate_app_name(name)
    package = local_file(package_path)
    manifest = local_file(manifest_path)
    data = package.read_bytes()
    if len(data) < 68 or not data.startswith(b"\x7fELF") or data[-64:-56] != b"NXDRV001":
        raise NxdevError("driver package must be an ELF with an NXDRV001 trailer")
    if manifest.stat().st_size != 116:
        raise NxdevError("driver manifest must be a 116-byte NSMF v1 blob")
    package_plan = file_plan(str(package), f"/opt/nxdrivers/{name}.nxdrv")
    manifest_plan = file_plan(str(manifest), f"/opt/nxdrivers/{name}.nsmf")
    return TransferPlan(
        tuple(sorted(set(package_plan.directories + manifest_plan.directories))),
        package_plan.uploads + manifest_plan.uploads,
    )


def run_driver_probe(client: SshClient, name: str) -> int:
    validate_app_name(name)
    result = client.exec(f"driver run {name}")
    if result.returncode != 0:
        return result.returncode
    output = result.stdout.decode("utf-8", "replace")
    match = re.search(rf"driver: {re.escape(name)} pid=\d+ exited status=(-?\d+)", output)
    if not match:
        return 1
    status = int(match.group(1))
    return 0 if status == 0 else status if 1 <= status <= 255 else 1


def app_run_command(name: str, seconds: int, arguments: list[str]) -> str:
    validate_app_name(name)
    if not 1 <= seconds <= 3600:
        raise NxdevError("app time limit must be in 1..3600 seconds")
    if arguments and arguments[0] == "--":
        arguments = arguments[1:]
    suffix = " ".join(arguments)
    command = f"app run --time {seconds} {name}"
    if suffix:
        command += " " + suffix
    validate_command(command)
    return command


def run_app(client: SshClient, name: str, seconds: int, arguments: list[str]) -> int:
    result = client.exec(app_run_command(name, seconds, arguments))
    if result.returncode != 0:
        return result.returncode
    output = result.stdout.decode("utf-8", "replace")
    exited = re.search(rf"app: {re.escape(name)} exited (\d+)", output)
    if exited:
        code = int(exited.group(1))
        return 0 if code == 0 else code if 1 <= code <= 255 else 1
    if re.search(
        rf"app: {re.escape(name)} (trapped|interrupted|timed out|load failed|refused)",
        output,
    ):
        return 1
    print("nxdev: app ended without a recognized result line", file=sys.stderr)
    return 1


def run_tool(client: SshClient, name: str) -> int:
    validate_app_name(name)
    result = client.exec(f"python run /sandbox/{name}/main.py")
    if result.returncode != 0:
        return result.returncode
    output = result.stdout.decode("utf-8", "replace")
    failure_markers = (
        "Traceback (most recent call last)",
        "python: script execution failed",
        "python: runtime not initialised",
        "python: interpreter busy",
    )
    if any(marker in output for marker in failure_markers) or re.search(
        r"python run: (invalid path|failed|read failed|script too large|invalid utf8)",
        output,
    ):
        return 1
    return 0


def config_command(action: str, key: str | None, values: list[str]) -> str:
    if action in ("get", "unset"):
        if not key or not CONFIG_KEY.fullmatch(key):
            raise NxdevError("configuration key must match [A-Za-z0-9_.-]{1,128}")
        return f"nexusos-agent config {action} {key}"
    if action == "set":
        if not key or not CONFIG_KEY.fullmatch(key):
            raise NxdevError("configuration key must match [A-Za-z0-9_.-]{1,128}")
        value = " ".join(values).strip()
        if not value:
            raise NxdevError("configuration value must not be empty")
        command = f"nexusos-agent config set {key} {value}"
        validate_command(command)
        return command
    if action == "show":
        return "nexusos-agent config show"
    raise NxdevError(f"unsupported configuration action: {action}")


def run_config(
    client: SshClient, action: str, key: str | None, values: list[str]
) -> int:
    result = client.exec(config_command(action, key, values))
    if result.returncode != 0:
        return result.returncode
    output = result.stdout.decode("utf-8", "replace")
    expected = {
        "set": "nexusos-agent config set: stored",
        "unset": ("nexusos-agent config unset: removed", "nexusos-agent config unset: (not found)"),
    }
    if action in expected:
        markers = expected[action]
        if isinstance(markers, str):
            markers = (markers,)
        if not any(marker in output for marker in markers):
            return 1
    elif ": failed" in output or "usage nexusos-agent config" in output:
        return 1
    return 0


# ── Workflow files (nxworkflow/1), 2026-12-06 ──────────────────────────────
# One JSON or YAML file a developer writes; rules and conversion live in
# tools/nxworkflow.py (kept equal to the kernel parser by shared fixtures).
# Guide: docs/development/workflows.md.

WORKFLOW_INCOMING = "/var/nxworkflows/incoming"


def _nxworkflow():
    here = str(pathlib.Path(__file__).resolve().parent)
    if here not in sys.path:
        sys.path.insert(0, here)
    import nxworkflow

    return nxworkflow


def device_tool_names(client: SshClient) -> set[str]:
    """Tool names the device reports (`agent tool list`: `name — description [tier]`)."""
    result = client.exec("agent tool list")
    if result.returncode != 0:
        raise NxdevError("could not read the device tool list")
    names = set()
    for line in result.stdout.decode("utf-8", "replace").splitlines():
        head, separator, _ = line.strip().partition(" — ")
        if separator and APP_NAME.fullmatch(head):
            names.add(head)
    if not names:
        raise NxdevError("the device reported no tools (is the agent registry loaded?)")
    return names


def load_workflow(path_text: str, tools: set[str] | None) -> tuple[str, bytes]:
    """Read, validate and convert a workflow file; returns (name, canonical JSON)."""
    nxw = _nxworkflow()
    path = local_file(path_text)
    document = nxw.load(path)
    nxw.validate(document, stem=nxw.stem_of(path), tools=tools)
    return document["name"], nxw.canonical_json(document)


def run_workflow_command(args: argparse.Namespace, client: SshClient) -> int:
    nxw = _nxworkflow()
    repo = pathlib.Path(__file__).resolve().parent.parent
    action = args.workflow_command
    if action == "new":
        validate_app_name(args.name)
        suffix = ".workflow.yaml" if args.yaml else ".workflow.json"
        target = pathlib.Path(args.out).expanduser() / (args.name + suffix)
        if target.exists():
            raise NxdevError(f"refusing to overwrite {target}")
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(nxw.starter(args.name, args.yaml), encoding="utf-8")
        print(f"nxdev: wrote {target}")
        if args.assistant:
            # Instructions for the developer's AI assistant, as the sensor
            # kit's nxss_new.py writes them.  A file already there is the
            # developer's and is kept.
            templates = repo / "tools" / "vscode-nexusai" / "templates" / "workflow"
            for instructions in ("AGENTS.md", "CLAUDE.md"):
                destination = target.parent / instructions
                if destination.exists():
                    print(f"nxdev: kept the existing {destination}")
                    continue
                destination.write_text(
                    (templates / instructions).read_text(encoding="utf-8"), encoding="utf-8"
                )
                print(f"nxdev: wrote {destination}")
        return 0
    if action == "check":
        tools = device_tool_names(client) if args.device else nxw.seed_tools(repo)
        name, canonical = load_workflow(args.file, tools)
        if args.emit:
            sys.stdout.write(canonical.decode("utf-8"))
        print(
            f"nxdev: workflow {name} ok "
            f"(tools checked against {'the device' if args.device else 'the repository seed'})"
        )
        return 0
    if action == "push":
        # The device makes the authoritative tool check at install time; the
        # file rules are checked here first so a bad file is never uploaded.
        name, canonical = load_workflow(args.file, None)
        remote = f"{WORKFLOW_INCOMING}/{name}.json"
        with tempfile.TemporaryDirectory(prefix="nxdev-workflow-") as temporary:
            staged = pathlib.Path(temporary) / f"{name}.json"
            staged.write_bytes(canonical)
            push_plan(client, file_plan(str(staged), remote), verify=not args.no_verify)
        result = client.exec(f"agent workflow install {remote}")
        installed = (
            any(b"agent: workflow " + verb + b" " in result.stdout
                for verb in (b"installed", b"upgraded", b"downgraded", b"reinstalled"))
        )
        return 0 if result.returncode == 0 and installed else 1
    if action == "run":
        validate_app_name(args.name)
        line = " ".join(["agent workflow run", args.name, *args.params])
        result = client.exec(line)
        # The device's SSH exec always exits 0, and a run that was refused
        # (autonomy mode, missing input, a step that is not a tool) or not
        # found prints no common failure text.  So success is only the
        # executor's closing line with no failed and no skipped step.
        if result.returncode != 0:
            return result.returncode
        done = re.search(rb"^dag: done ok=\d+ failed=(\d+) skipped=(\d+)", result.stdout, re.M)
        if done is None:
            print("nxdev: the workflow did not run to its end (see the device's answer above)", file=sys.stderr)
            return 1
        if done.group(1) != b"0" or done.group(2) != b"0":
            print("nxdev: the workflow ran with failed or skipped steps", file=sys.stderr)
            return 1
        return 0
    if action == "remove":
        validate_app_name(args.name)
        result = client.exec(f"agent workflow remove {args.name}")
        return 0 if result.returncode == 0 and b"agent: workflow removed " in result.stdout else 1
    return client.exec("agent workflow list").returncode


# ── Agent packages (nxpackage/1), 2026-12-06 ───────────────────────────────
# One manifest with tools, skills, workflows, prompts, policies and agents.
# Rules: tools/nxpackage.py (kept equal to the kernel parser by shared
# fixtures).  Guide: docs/development/packages.md.

PACKAGE_INCOMING = "/var/nxpackages/incoming"


def _nxpackage():
    tools_dir = str(pathlib.Path(__file__).resolve().parent)
    if tools_dir not in sys.path:
        sys.path.insert(0, tools_dir)
    import nxpackage

    return nxpackage


def package_device_path(name: str) -> str:
    """Where a pushed manifest lands.  A signature is bound to this path."""
    return f"{PACKAGE_INCOMING}/{name}.json"


def device_skill_names(client: SshClient) -> set[str]:
    result = client.exec("agent skill list")
    names = set()
    for line in result.stdout.decode("utf-8", "replace").splitlines():
        head = line.strip().split(" ", 1)[0]
        if APP_NAME.fullmatch(head):
            names.add(head)
    return names


def load_package(path_text: str, tools, skills, libraries=None) -> tuple[dict, bytes]:
    """Read, validate and convert a package; returns (document, canonical JSON).
    `libraries`: playbook-library package files whose playbooks the agents
    may follow (checked as the device checks them at install)."""
    nxp = _nxpackage()
    path = local_file(path_text)
    document = nxp.load(path)
    playbooks = None
    if libraries:
        docs = []
        for lib in libraries:
            lib_path = local_file(lib)
            lib_doc = nxp.load(lib_path)
            nxp.validate(lib_doc, stem=nxp.stem_of(lib_path), tools=tools, skills=skills)
            docs.append(lib_doc)
        playbooks = nxp.library_playbooks(docs)
    nxp.validate(document, stem=nxp.stem_of(path), tools=tools, skills=skills,
                 playbooks=playbooks)
    return document, nxp.canonical_json(document)


def run_package_command(args: argparse.Namespace, client: SshClient) -> int:
    nxp = _nxpackage()
    repo = pathlib.Path(__file__).resolve().parent.parent
    action = args.package_command
    if action == "new":
        validate_app_name(args.name)
        suffix = ".nxpackage.yaml" if args.yaml else ".nxpackage.json"
        target = pathlib.Path(args.out).expanduser() / (args.name + suffix)
        if target.exists():
            raise NxdevError(f"refusing to overwrite {target}")
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(nxp.starter(args.name, args.yaml), encoding="utf-8")
        print(f"nxdev: wrote {target}")
        return 0
    if action == "check":
        if args.device:
            tools, skills = device_tool_names(client), device_skill_names(client)
        else:
            tools, skills = nxp.nxworkflow.seed_tools(repo), nxp.seed_skills(repo)
        document, canonical = load_package(args.file, tools, skills, args.library)
        if args.emit:
            sys.stdout.write(canonical.decode("utf-8"))
        print(
            f"nxdev: package {document['name']} ok "
            f"({'must be signed' if nxp.needs_signature(document) else 'may be installed unsigned'}; "
            f"names checked against {'the device' if args.device else 'the repository seed'})"
        )
        return 0
    if action == "sign":
        # The signature is the DEVICE's config-signing key (the operator's),
        # over the exact bytes `push` uploads, bound to the path they land
        # at.  The key file is only ever handed to tools/sign_config.py by
        # path; it is never read or printed here.
        document, canonical = load_package(args.file, None, None)
        name = document["name"]
        out_dir = pathlib.Path(args.out).expanduser()
        out_dir.mkdir(parents=True, exist_ok=True)
        staged = out_dir / f"{name}.json"
        staged.write_bytes(canonical)
        command = [sys.executable, str(repo / "tools" / "sign_config.py"), "sign",
                   "--key", str(local_file(args.key)), "--file", str(staged),
                   "--device-path", package_device_path(name), "--role", "config"]
        if args.mldsa_key:
            command += ["--mldsa-key", str(local_file(args.mldsa_key))]
        if args.allow_classical:
            command.append("--allow-classical")
        if args.counter is not None:
            command += ["--counter", str(args.counter)]
        signed = subprocess.run(command, check=False)
        if signed.returncode != 0:
            return signed.returncode
        print(f"nxdev: signed {staged} (+ .sig); push it with: nxdev package push {args.file} --signed {staged}")
        return 0
    if action == "push":
        document, canonical = load_package(args.file, None, None)
        name = document["name"]
        remote = package_device_path(name)
        signature = None
        if args.signed:
            signed_json = local_file(args.signed)
            signature = pathlib.Path(str(signed_json) + ".sig")
            if signed_json.read_bytes() != canonical:
                raise NxdevError(
                    f"{signed_json} is not what {args.file} converts to now: sign it again"
                )
            if not signature.is_file():
                raise NxdevError(f"missing signature {signature}")
        elif nxp.needs_signature(document):
            raise NxdevError(
                "this package adds tools, prompts, policies, agents or playbooks: "
                "sign it (nxdev package sign) and push with --signed"
            )
        with tempfile.TemporaryDirectory(prefix="nxdev-package-") as temporary:
            staged = pathlib.Path(temporary) / f"{name}.json"
            staged.write_bytes(canonical)
            push_plan(client, file_plan(str(staged), remote), verify=not args.no_verify)
            if signature is not None:
                push_plan(client, file_plan(str(signature), remote + ".sig"), verify=not args.no_verify)
        result = client.exec(f"agent package install {remote}")
        if b"agent: package installed " in result.stdout:
            return 0
        if b"agent: package not installed: repeat with" not in result.stdout:
            return 1
        # The device printed what the package would add and wants a person:
        # the word yes and an Admin's sign-in.  nxdev never asks for that
        # sign-in: a password in an `ssh host <line>` argument is readable in
        # this machine's process list.  It is typed on the device console or
        # in the interactive `nxdev shell`.
        print(
            "nxdev: uploaded, NOT installed. An Admin confirms on the device console "
            "or in `nxdev shell`:\n"
            f"  agent package install {remote} yes --by <admin> <password> <code>"
        )
        return 3
    if action == "remove":
        validate_app_name(args.name)
        result = client.exec(f"agent package remove {args.name}")
        if b"agent: package removed " in result.stdout:
            return 0
        if b"--by" in result.stdout:
            print(
                "nxdev: a signed package is removed by an Admin on the device console "
                "or in `nxdev shell`:\n"
                f"  agent package remove {args.name} --by <admin> <password> <code>"
            )
            return 3
        return 1
    if action == "models":
        return client.exec("agent package models").returncode
    return client.exec("agent package list").returncode


def positive_port(value: str) -> int:
    port = int(value)
    if not 1 <= port <= 65535:
        raise argparse.ArgumentTypeError("port must be in 1..65535")
    return port


def app_time(value: str) -> int:
    seconds = int(value)
    if not 1 <= seconds <= 3600:
        raise argparse.ArgumentTypeError("time limit must be in 1..3600 seconds")
    return seconds


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--host", default="127.0.0.1", help="device IP or DNS name")
    parser.add_argument("--port", type=positive_port, default=2222, help="device SSH port (QEMU default: 2222; board: 22)")
    parser.add_argument("--user", default="admin", help="SSH user (default: admin)")
    parser.add_argument("--identity", help="SSH private-key file")
    parser.add_argument("--known-hosts", help="known_hosts file containing the provisioned device host key")
    parser.add_argument("--connect-timeout", type=int, default=60, help="SSH connection timeout in seconds")
    parser.add_argument("--insecure", action="store_true", help="LAB ONLY: disable SSH host-key verification")
    commands = parser.add_subparsers(dest="command", required=True)

    commands.add_parser("status", help="show network and SSH status")
    commands.add_parser("shell", help="open an interactive debug console")

    execute = commands.add_parser("exec", help="run one device console command")
    execute.add_argument("line", nargs=argparse.REMAINDER, help="command line")

    push = commands.add_parser("push", help="upload and verify a file or directory")
    push.add_argument("local")
    push.add_argument("remote")
    push.add_argument("--no-verify", action="store_true", help="skip read-back verification (not recommended)")

    pull = commands.add_parser("pull", help="download a device file, for example a debug log")
    pull.add_argument("remote")
    pull.add_argument("local")

    tool = commands.add_parser("tool", help="manage a sandboxed MicroPython tool")
    tool_commands = tool.add_subparsers(dest="tool_command", required=True)
    tool_push = tool_commands.add_parser("push", help="upload main.py or a tool directory")
    tool_push.add_argument("name")
    tool_push.add_argument("source")
    tool_push.add_argument("--run", action="store_true", help="run after verified upload")
    tool_push.add_argument("--no-verify", action="store_true")
    tool_run = tool_commands.add_parser("run", help="run /sandbox/<name>/main.py")
    tool_run.add_argument("name")
    tool_commands.add_parser("list", help="list sandbox tool directories")

    app = commands.add_parser("app", help="manage sandboxed Wasm apps and Python app folders")
    app_commands = app.add_subparsers(dest="app_command", required=True)
    app_push = app_commands.add_parser("push", help="upload a .wasm and optional signed .nsmf manifest")
    app_push.add_argument("name")
    app_push.add_argument("module")
    app_push.add_argument("--manifest", help="signed NSMF manifest bound to these exact module bytes")
    app_push.add_argument("--run", action="store_true", help="run after verified upload")
    app_push.add_argument("--time", type=app_time, default=60, help="run time limit in seconds (default: 60)")
    app_push.add_argument("--no-verify", action="store_true")
    app_push.add_argument("arguments", nargs="*", help="app arguments; put them after --")
    app_push_py = app_commands.add_parser("push-py", help="upload a Python app folder and optional signed manifest")
    app_push_py.add_argument("name")
    app_push_py.add_argument("folder", help="folder with main.py")
    app_push_py.add_argument("--manifest", help="manifest of tools/py_app.py sign, made for this folder and name")
    app_push_py.add_argument("--no-verify", action="store_true")
    app_run = app_commands.add_parser("run", help="run an installed Wasm app")
    app_run.add_argument("name")
    app_run.add_argument("--time", type=app_time, default=60)
    app_run.add_argument("arguments", nargs="*")
    app_info = app_commands.add_parser("info", help="inspect an installed app and its imports")
    app_info.add_argument("name")
    app_commands.add_parser("list", help="list installed Wasm apps")

    driver = commands.add_parser("driver", help="manage signed EL0 driver modules")
    driver_commands = driver.add_subparsers(dest="driver_command", required=True)
    driver_push = driver_commands.add_parser("push", help="upload and install an NXDRV package and NSMF grant")
    driver_push.add_argument("name")
    driver_push.add_argument("package")
    driver_push.add_argument("--manifest", required=True)
    driver_push.add_argument("--run", action="store_true", help="probe after verified installation")
    driver_push.add_argument("--no-verify", action="store_true")
    driver_run = driver_commands.add_parser("run", help="probe an installed driver")
    driver_run.add_argument("name")
    driver_scan = driver_commands.add_parser("scan", help="scan a bus and probe matching drivers")
    driver_scan.add_argument("bus")
    driver_remove = driver_commands.add_parser("remove", help="remove an installed driver")
    driver_remove.add_argument("name")
    driver_commands.add_parser("list", help="list installed drivers")
    driver_pnp = driver_commands.add_parser("pnp", help="inspect or control signed-address PnP")
    driver_pnp.add_argument("action", nargs="?", choices=("status", "on", "off"), default="status")
    driver_commands.add_parser("restore", help="restore signed drivers from the device store")

    workflow = commands.add_parser("workflow", help="write, check and deploy a workflow file (JSON or YAML)")
    workflow_commands = workflow.add_subparsers(dest="workflow_command", required=True)
    workflow_new = workflow_commands.add_parser("new", help="write a starter workflow file")
    workflow_new.add_argument("name")
    workflow_new.add_argument("--yaml", action="store_true", help="write YAML instead of JSON")
    workflow_new.add_argument("--out", default=".", help="directory to write into")
    workflow_new.add_argument("--assistant", action="store_true", help="also write AGENTS.md and CLAUDE.md for an AI coding assistant")
    workflow_check = workflow_commands.add_parser("check", help="validate a workflow file with the device's rules")
    workflow_check.add_argument("file")
    workflow_check.add_argument("--device", action="store_true", help="check step tools against the connected device, not the repository seed")
    workflow_check.add_argument("--emit", action="store_true", help="print the JSON that would be pushed")
    workflow_push = workflow_commands.add_parser("push", help="check, upload and install a workflow file")
    workflow_push.add_argument("file")
    workflow_push.add_argument("--no-verify", action="store_true")
    workflow_run = workflow_commands.add_parser("run", help="run an installed workflow")
    workflow_run.add_argument("name")
    workflow_run.add_argument("params", nargs="*", help="inputs as key=value")
    workflow_remove = workflow_commands.add_parser("remove", help="remove an installed workflow")
    workflow_remove.add_argument("name")
    workflow_commands.add_parser("list", help="list workflows on the device")

    package = commands.add_parser("package", help="write, check, sign and deploy an agent package (JSON or YAML)")
    package_commands = package.add_subparsers(dest="package_command", required=True)
    package_new = package_commands.add_parser("new", help="write a starter package manifest")
    package_new.add_argument("name")
    package_new.add_argument("--yaml", action="store_true", help="write YAML instead of JSON")
    package_new.add_argument("--out", default=".", help="directory to write into")
    package_check = package_commands.add_parser("check", help="validate a package with the device's rules")
    package_check.add_argument("file")
    package_check.add_argument("--device", action="store_true", help="check names against the connected device, not the repository seed")
    package_check.add_argument("--emit", action="store_true", help="print the JSON that would be pushed")
    package_check.add_argument("--library", action="append", default=[],
                               help="a playbook-library package whose playbooks the agents follow "
                                    "(repeatable)")
    package_sign = package_commands.add_parser("sign", help="sign a package with the device's config-signing key")
    package_sign.add_argument("file")
    package_sign.add_argument("--key", required=True, help="path of the Ed25519 config-signing key (never printed)")
    package_sign.add_argument("--mldsa-key", help="path of the ML-DSA-65 component key")
    package_sign.add_argument("--allow-classical", action="store_true", help="Ed25519 only; for devices built with NEXUSAI_ALLOW_CLASSICAL=1")
    package_sign.add_argument("--counter", type=int, default=None)
    package_sign.add_argument("--out", default="dist/nxpackages", help="directory for <name>.json and <name>.json.sig")
    package_push = package_commands.add_parser("push", help="check, upload and install a package")
    package_push.add_argument("file")
    package_push.add_argument("--signed", help="the <name>.json written by `package sign` (its .sig is uploaded too)")
    package_push.add_argument("--no-verify", action="store_true")
    package_remove = package_commands.add_parser("remove", help="remove a package and everything it installed")
    package_remove.add_argument("name")
    package_commands.add_parser("list", help="list packages on the device")
    package_commands.add_parser("models", help="list the model roles the device supports")

    config = commands.add_parser("config", help="show or change persisted developer configuration")
    config_commands = config.add_subparsers(dest="config_command", required=True)
    config_commands.add_parser("show")
    for action in ("get", "unset"):
        subcommand = config_commands.add_parser(action)
        subcommand.add_argument("key")
    config_set = config_commands.add_parser("set")
    config_set.add_argument("key")
    config_set.add_argument("value", nargs="+")
    return parser


def dispatch(args: argparse.Namespace, client: SshClient) -> int:
    if args.command == "status":
        first = client.exec("sshd status")
        if first.returncode != 0:
            return first.returncode
        return client.exec("net status").returncode
    if args.command == "shell":
        return client.shell()
    if args.command == "exec":
        line = args.line[1:] if args.line and args.line[0] == "--" else args.line
        return client.exec(" ".join(line)).returncode
    if args.command == "push":
        source = pathlib.Path(args.local).expanduser()
        plan = (
            directory_plan(str(source), args.remote)
            if source.is_dir() and not source.is_symlink()
            else file_plan(str(source), args.remote)
        )
        push_plan(client, plan, verify=not args.no_verify)
        return 0
    if args.command == "pull":
        pull_file(client, args.remote, args.local)
        return 0
    if args.command == "tool":
        if args.tool_command == "push":
            push_plan(client, tool_plan(args.name, args.source), verify=not args.no_verify)
            return run_tool(client, args.name) if args.run else 0
        if args.tool_command == "run":
            return run_tool(client, args.name)
        return client.exec("ls /sandbox").returncode
    if args.command == "app":
        if args.app_command == "push":
            plan = wasm_plan(args.name, args.module, args.manifest)
            push_plan(client, plan, verify=not args.no_verify)
            warn_about_manifest(client, f"/opt/nxapps/{args.name}.nsmf", plan)
            return run_app(client, args.name, args.time, args.arguments) if args.run else 0
        if args.app_command == "push-py":
            plan = py_app_plan(args.name, args.folder, args.manifest)
            push_plan(client, plan, verify=not args.no_verify)
            warn_about_manifest(client, f"/opt/nxapps/{args.name}.py.nsmf", plan)
            return warn_about_leftovers(client, args.name, plan)
        if args.app_command == "run":
            return run_app(client, args.name, args.time, args.arguments)
        if args.app_command == "info":
            validate_app_name(args.name)
            return client.exec(f"app info {args.name}").returncode
        return client.exec("app list").returncode
    if args.command == "driver":
        if args.driver_command == "push":
            push_plan(
                client,
                driver_plan(args.name, args.package, args.manifest),
                verify=not args.no_verify,
            )
            result = client.exec(f"driver install {args.name}")
            if result.returncode != 0 or b"driver: installed " not in result.stdout:
                return 1
            return run_driver_probe(client, args.name) if args.run else 0
        if args.driver_command == "run":
            return run_driver_probe(client, args.name)
        if args.driver_command == "scan":
            return client.exec(f"driver scan {args.bus}").returncode
        if args.driver_command == "remove":
            result = client.exec(f"driver remove {args.name}")
            return 0 if result.returncode == 0 and b"driver: removed" in result.stdout else 1
        if args.driver_command == "pnp":
            return client.exec(f"driver pnp {args.action}").returncode
        if args.driver_command == "restore":
            return client.exec("driver restore").returncode
        return client.exec("driver list").returncode
    if args.command == "workflow":
        try:
            return run_workflow_command(args, client)
        except _nxworkflow().WorkflowError as error:
            # Same stable code the device prints (`WF01`..`WF12`).
            print(f"nxdev: {error.code} {error}", file=sys.stderr)
            return 2
        except NxdevError as error:
            print(f"nxdev: {error}", file=sys.stderr)
            return 2
    if args.command == "package":
        try:
            return run_package_command(args, client)
        except _nxpackage().PackageError as error:
            # Same stable code the device prints (`PK01`..`PK15`).
            print(f"nxdev: {error.code} {error}", file=sys.stderr)
            return 2
        except NxdevError as error:
            print(f"nxdev: {error}", file=sys.stderr)
            return 2
    if args.command == "config":
        values = args.value if args.config_command == "set" else []
        key = getattr(args, "key", None)
        return run_config(client, args.config_command, key, values)
    raise NxdevError(f"unsupported command: {args.command}")


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        target = Target(
            host=args.host,
            port=args.port,
            user=args.user,
            identity=os.path.expanduser(args.identity) if args.identity else None,
            known_hosts=os.path.expanduser(args.known_hosts) if args.known_hosts else None,
            insecure=args.insecure,
            connect_timeout=args.connect_timeout,
        )
        return dispatch(args, SshClient(target))
    except NxdevError as error:
        print(f"nxdev: {error}", file=sys.stderr)
        return 2
    except KeyboardInterrupt:
        print("nxdev: interrupted", file=sys.stderr)
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
