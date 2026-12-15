#!/usr/bin/env python3
import os
import re
import selectors
import shutil
import subprocess
import sys
import time
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
LOG_PATH = ROOT / ".state" / "tests" / "agent-workflow-generation.pipe.log"
TEST_DISK_PATH = ROOT / ".state" / "tests" / "agent-workflow-generation.img"
SOURCE_DISK_PATH = ROOT / ".state" / "llm-preloaded-encrypted.img"
# The console prompt is ANSI-coloured (root<ESC..>@<ESC..>host ...): skip SGR
# escapes between the tokens, or the prompt never matches.
PROMPT_RE = re.compile(rb"root(?:\x1b\[[0-9;]*m)*@.*? % ")
READ_SIZE = 4096


class GuestConsole:
    def __init__(self) -> None:
        qemu_cpu = os.environ.get("TEST_QEMU_CPU", "max")
        qemu_accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
        TEST_DISK_PATH.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(SOURCE_DISK_PATH, TEST_DISK_PATH)
        self.proc = subprocess.Popen(
            [
                "qemu-system-aarch64",
                "-M",
                "virt",
                "-cpu",
                qemu_cpu,
                "-accel",
                qemu_accel,
                "-smp",
                "1",
                "-m",
                "2048",
                "-display",
                "none",
                "-monitor",
                "none",
                "-drive",
                f"if=none,file={TEST_DISK_PATH},format=raw,id=vdisk0",
                "-device",
                "virtio-blk-pci,drive=vdisk0",
                "-device",
                "virtio-gpu-pci,xres=1280,yres=800",
                "-device",
                "virtio-net-pci,netdev=net0",
                "-netdev",
                "user,id=net0",
                "-serial",
                "stdio",
                "-kernel",
                ".state/llm-target-enc/aarch64-unknown-none/debug/nexusai",
            ],
            cwd=ROOT,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            bufsize=0,
        )
        if self.proc.stdout is None or self.proc.stdin is None:
            raise RuntimeError("failed to open QEMU pipes")
        self.selector = selectors.DefaultSelector()
        self.selector.register(self.proc.stdout, selectors.EVENT_READ)
        self.transcript = bytearray()

    def close(self) -> None:
        try:
            self.selector.close()
        except Exception:
            pass
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=3)

    def read_until_prompt(self, timeout: float, label: str) -> bytes:
        deadline = time.monotonic() + timeout
        window = bytearray()
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"QEMU exited during {label} with code {self.proc.returncode}")
            remaining = max(0.0, deadline - time.monotonic())
            events = self.selector.select(min(0.1, remaining))
            if not events:
                continue
            for key, _ in events:
                chunk = os.read(key.fd, READ_SIZE)
                if not chunk:
                    raise RuntimeError(f"QEMU console closed during {label}")
                self.transcript.extend(chunk)
                window.extend(chunk)
                if PROMPT_RE.search(window):
                    return bytes(window)
        tail = bytes(window[-1200:]).decode("utf-8", "replace")
        raise TimeoutError(f"timeout during {label}; recent output:\n{tail}")

    def settle_after_boot(self, quiet_secs: float = 3.0, timeout: float = 120.0) -> None:
        """Wait until the console has been silent for `quiet_secs`, then
        confirm with a no-op CR that a fresh prompt arrives.

        The first boot prompt appears BEFORE late background lines (net
        init, DHCP, sshd) finish printing; a command sent into that window
        gets chewed up by the line editor's reprint dance.  Quiescence +
        handshake makes the first real command deterministic."""
        deadline = time.monotonic() + timeout
        last_data = time.monotonic()
        while time.monotonic() < deadline:
            events = self.selector.select(0.2)
            if events:
                for key, _ in events:
                    chunk = os.read(key.fd, READ_SIZE)
                    if chunk:
                        self.transcript.extend(chunk)
                        last_data = time.monotonic()
            elif time.monotonic() - last_data >= quiet_secs:
                break
        else:
            raise TimeoutError("console never went quiet after boot")
        # Handshake: a bare CR must produce a fresh prompt.
        self.command("", 30, None)

    def command(self, command: str, timeout: float, expected: bytes | None = None) -> bytes:
        if self.proc.stdin is None:
            raise RuntimeError("QEMU stdin closed")
        self.proc.stdin.write(command.encode("utf-8") + b"\r")
        self.proc.stdin.flush()
        output = self.read_until_prompt(timeout, command)
        if expected is not None and expected not in output:
            decoded = output.decode("utf-8", "replace")
            raise AssertionError(f"missing expected output {expected!r} for {command!r}; output:\n{decoded}")
        return output

    def shutdown(self) -> None:
        if self.proc.poll() is not None or self.proc.stdin is None:
            return
        try:
            self.proc.stdin.write(b"shutdown\r")
            self.proc.stdin.flush()
        except BrokenPipeError:
            return
        try:
            self.proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.close()


def require(transcript: str, needle: str, message: str) -> None:
    if needle not in transcript:
        raise AssertionError(message)


def main() -> int:
    LOG_PATH.parent.mkdir(parents=True, exist_ok=True)
    workflow_name = f"generated-{int(time.time())}-{os.getpid()}"
    workflow_payload = (
        '{'
        f'"name":"{workflow_name}",'
        '"summary":"Generated workflow smoke test",'
        '"description":"Create, persist, show, and run a generated custom workflow.",'
        '"author":"python-pipe",'
        '"commands":["status","agent journal"]'
        '}'
    )

    guest = GuestConsole()
    try:
        guest.read_until_prompt(600, "boot")
        guest.settle_after_boot()
        guest.command("agent autonomy staged", 30, b"agent: autonomy mode updated")
        guest.command(
            f"agent workflow create --from-json {workflow_payload}",
            30,
            b"agent: workflow saved at",
        )
        guest.command("agent workflow list", 30, f"agent: custom workflow {workflow_name}".encode())
        guest.command(f"agent workflow show {workflow_name}", 30, b"agent: workflow yaml")
        guest.command(
            f"agent workflow run {workflow_name}",
            60,
            f"agent: running custom workflow yaml {workflow_name}".encode(),
        )
        guest.command("llm remote status", 30, b"llm remote: configure OpenAI key with")
        guest.command("llm remote list", 30, b"llm remote model gpt-5-mini")
        guest.command(
            "llm remote key test-openai-key",
            30,
            b"provider=openai",
        )
        guest.command(
            "llm remote configure unit.openai.azure.com gpt-4o-mini 2024-08-01-preview test-key",
            30,
            b"deployment=gpt-4o-mini",
        )
        guest.command(
            "llm remote select gpt-5-mini 2024-12-01-preview",
            30,
            b"deployment=gpt-5-mini",
        )
        guest.command("llm remote status", 30, b"api_version=2024-12-01-preview")
        guest.command("agent status", 30, b"AGENT available=1")

        evaluation_output = guest.command(
            "create a reusable workflow to check system status, agent status, agent journal, firewall status, and llm status",
            30,
            b"console: evaluation -> conduct=workflow",
        )
        match = re.search(rb"agent: workflow saved at /etc/agentic/clawflows/custom/([a-z0-9_-]+)\.yaml", evaluation_output)
        if not match:
            raise AssertionError("evaluation-created workflow path not found")
        evaluation_workflow_name = match.group(1).decode("ascii")
        guest.command(f"agent workflow show {evaluation_workflow_name}", 30, b"agent: workflow yaml")
        guest.command(
            f"agent workflow run {evaluation_workflow_name}",
            60,
            f"agent: running custom workflow yaml {evaluation_workflow_name}".encode(),
        )

        guest.command(
            "write a python script that prints ok",
            60,
            b"console: phase -> close [success]",
        )
    finally:
        guest.shutdown()
        LOG_PATH.write_bytes(guest.transcript)

    transcript = guest.transcript.decode("utf-8", "replace")
    workflow_path = f"/etc/agentic/clawflows/custom/{workflow_name}.yaml"
    require(transcript, f"agent: workflow saved at {workflow_path}", "missing workflow save confirmation")
    require(transcript, f"agent: custom workflow {workflow_name}", "missing generated workflow in list")
    require(transcript, f"name: {workflow_name}", "generated yaml missing name")
    require(transcript, 'summary: "Generated workflow smoke test"', "generated yaml missing summary")
    require(transcript, '  - "status"', "generated yaml missing status command")
    require(transcript, '  - "agent journal"', "generated yaml missing journal command")
    require(transcript, "agent: workflow command -> status", "generated status command did not execute")
    require(transcript, "agent: workflow command -> agent journal", "generated journal command did not execute")
    require(transcript, "llm remote model gpt-5-mini", "remote model suggestions missing gpt-5-mini")
    require(transcript, "provider=openai", "remote key-only command did not configure OpenAI provider")
    require(transcript, "llm remote: configured", "remote configure command did not succeed")
    require(transcript, "deployment=gpt-4o-mini", "remote configure did not persist initial deployment")
    require(transcript, "llm remote: selected", "remote select command did not succeed")
    require(transcript, "deployment=gpt-5-mini", "remote select did not switch deployment")
    require(transcript, "api_version=2024-12-01-preview", "remote select did not update api version")
    require(transcript, "console: evaluation -> conduct=workflow", "agent evaluation did not choose workflow creation")
    require(transcript, "reason=explicit-workflow-request", "evaluation did not report explicit workflow reason")
    require(transcript, "console: plan 1/1 -> create reusable agent workflow", "evaluation did not create workflow plan")
    require(transcript, 'summary: "Reusable security workflow generated by OS agent evaluation"', "evaluation workflow yaml missing summary")
    require(transcript, '  - "fw status"', "evaluation workflow missing firewall status command")
    require(transcript, '  - "fw list"', "evaluation workflow missing firewall list command")
    require(transcript, '  - "llm status"', "evaluation workflow missing llm status command")
    require(transcript, "console: evaluation -> conduct=script reason=python-script-request", "agent evaluation did not choose script creation")
    require(transcript, "console: plan 1/1 -> create generated script/app", "script evaluation did not create script plan")
    require(transcript, "console: phase -> adjust [deterministic synthesis]", "script evaluation did not use deterministic synthesis")
    require(transcript, "console: phase -> close [success]", "script evaluation did not complete successfully")
    require(transcript, "ok", "generated print script did not run")

    print(f"test-agent-workflow-generation: PASS name={workflow_name}")
    print(f"test-agent-workflow-generation: log={LOG_PATH.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as exc:
        print(f"test-agent-workflow-generation: FAIL: {exc}", file=sys.stderr)
        raise
