"""Reconstruct the exact prompts the kernel builds for local synthesis.

The system instructions are READ from the agentic seed data
(`.agents/nexusai/prompts/synthesis/*.md`) — they moved out of cli.rs on
2026-10-19 per the repo's prompts-are-data rule.  The user-prompt fragments
and numeric limits are still PARSED OUT of cli.rs rather than retyped, so
this harness cannot silently drift from the kernel: edit a fragment and the
next run evaluates the edited text.

Kernel sources:
  * `prompts/synthesis/{system_plain,system_gui}.md`  -- the system instruction
    (loaded on-device via `kernel::prompts::get("synthesis.system_*")`)
  * `build_remote_python_synthesis_prompt`   -- the user prompt (local=true)
  * `run_local_python_synthesis_attempt`     -- the per-arch chat template
"""

from __future__ import annotations

import os
import re

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
CLI_RS = os.path.join(REPO_ROOT, "src", "kernel", "cli.rs")

_SRC = open(CLI_RS, encoding="utf-8").read()

_ESCAPES = {
    "n": "\n",
    "t": "\t",
    "r": "\r",
    '"': '"',
    "\\": "\\",
    "'": "'",
    "0": "\0",
}


def _unescape_rust(s: str) -> str:
    out, i = [], 0
    while i < len(s):
        if s[i] == "\\":
            out.append(_ESCAPES[s[i + 1]])
            i += 2
        else:
            out.append(s[i])
            i += 1
    return "".join(out)


def literal_starting(prefix: str) -> str:
    """Return the unescaped Rust string literal whose content starts with `prefix`."""
    idx = _SRC.index('"' + prefix)
    i = idx + 1
    buf = []
    while True:
        c = _SRC[i]
        if c == "\\":
            buf.append(_SRC[i : i + 2])
            i += 2
            continue
        if c == '"':
            break
        buf.append(c)
        i += 1
    return _unescape_rust("".join(buf))


# Literals that have DRIFTED out of cli.rs are recorded here instead of
# raising at import time.  A missing literal is itself a finding -- it means
# the harness and the kernel disagree about what the prompt says -- and
# `gate.selfcheck()` reports it as such.  Crashing on import instead would
# take every other check down with it, including ones that do not involve
# prompts at all.
DRIFT: list[str] = []


def _lit(prefix: str) -> str | None:
    try:
        return literal_starting(prefix)
    except ValueError:
        DRIFT.append(
            f"cli.rs no longer contains a string literal starting {prefix[:60]!r} -- "
            f"the prompt was edited without updating prompts.py (or vice versa)"
        )
        return None


def _require(value: str | None, name: str) -> str:
    if value is None:
        raise RuntimeError(
            f"{name} could not be parsed out of cli.rs; run "
            f"`python3 tools/local_synth_eval/run.py --selfcheck` for the details"
        )
    return value


# ── System instruction (both arms) ───────────────────────────────────────────
# Seed data, not cli.rs literals — see the module docstring.  A missing file
# is a DRIFT finding, same as a missing literal was.
SYNTH_DIR = os.path.join(REPO_ROOT, ".agents", "nexusai", "prompts", "synthesis")


def _seed_file(name: str) -> str | None:
    path = os.path.join(SYNTH_DIR, name)
    try:
        with open(path, encoding="utf-8") as fh:
            return fh.read()
    except OSError:
        DRIFT.append(
            f"prompts/synthesis/{name} is missing -- the kernel falls back to "
            f"an EMPTY system instruction for that arm"
        )
        return None


def _assemble_gui() -> str | None:
    """system_gui.md links {{gui_api}} / {{gui_templates}} / {{gui_example}}
    (fragment prompts); resolve them the way cli.rs does (trailing newline
    trimmed) so the harness judges the exact bytes the kernel sends."""
    head = _seed_file("system_gui.md")
    if head is None:
        return None
    for key in ("gui_api", "gui_templates", "gui_example"):
        frag = _seed_file(key + ".md")
        if frag is None:
            return None
        head = head.replace("{{" + key + "}}", frag.rstrip("\n"))
    return head


SYS_GUI = _assemble_gui()
SYS_PLAIN = _seed_file("system_plain.md")

# ── User prompt fragments (local = true) ─────────────────────────────────────
USER_BASE = _lit("Write a short complete Python script for this task.")
USER_GUI_LOCAL = _lit(" Write it as NXUI like the system instruction's example")
USER_OS_BRIDGE = _lit(" To operate the OS, a GUI may run any CLI command")
USER_NONGUI_SAFETY = _lit(" Non-GUI safety rules:")
USER_IP = _lit(" For device IP tasks, query live kernel network state")

# ── Repair-loop fragments ────────────────────────────────────────────────────
RETRY_GUI = _lit(" Keep the repair focused on the failure details below.")
RETRY_TAIL = _lit(
    " Previous attempt failed. Fix the script and regenerate from scratch."
)

# `CLI_REMOTE_RETRY_FEEDBACK_MAX_CHARS` in cli.rs -- feedback is cut here, from
# the END, which is why the kernel puts a captured traceback before boilerplate.
def _const(name: str, fallback: int) -> int:
    """Parse a `usize` constant out of cli.rs, recording drift rather than
    crashing -- same rationale as `_lit`."""
    m = re.search(rf"{name}: usize = (\d+)", _SRC)
    if m is None:
        DRIFT.append(
            f"cli.rs no longer defines `{name}` -- the harness is using its last "
            f"known value ({fallback}) and may not reflect the kernel's limits"
        )
        return fallback
    return int(m.group(1))


RETRY_FEEDBACK_MAX_CHARS = _const("CLI_REMOTE_RETRY_FEEDBACK_MAX_CHARS", 320)
SYNTH_MAX_TOKENS = _const("CLI_PYTHON_SYNTH_MAX_TOKENS", 1536)
MAX_ATTEMPTS = _const("CLI_LOCAL_PYTHON_SYNTH_MAX_ATTEMPTS", 3)


def system_instruction(gui: bool) -> str:
    return _require(SYS_GUI, "SYS_GUI") if gui else _require(SYS_PLAIN, "SYS_PLAIN")


def user_prompt(task: str, gui: bool, ip_task: bool = False, feedback: str | None = None) -> str:
    """Mirror `build_remote_python_synthesis_prompt(task, gui, None, feedback, true)`."""
    p = _require(USER_BASE, "USER_BASE") + task
    if gui:
        # 2026-11-03: local GUI requests carry only this one line; the OS
        # bridge moved into the cached GUI system prompt.
        p += _require(USER_GUI_LOCAL, "USER_GUI_LOCAL")
        if feedback:
            p += RETRY_GUI
    else:
        p += USER_NONGUI_SAFETY
        if ip_task:
            p += USER_IP
    if feedback:
        p += RETRY_TAIL + feedback[:RETRY_FEEDBACK_MAX_CHARS]
    return p


CUSTOMIZE_FRAME = _seed_file("customize.md")
CUSTOMIZE_RETRY = _lit("The previous attempt failed. Change the script above again")
TEMPLATE_DIR = os.path.join(REPO_ROOT, "assets", "gui_templates")


def render_template(name: str, slots: dict[str, str]) -> str:
    """A builtin template with its `{{slot}}`s filled, as `gui_templates::render`."""
    body = open(os.path.join(TEMPLATE_DIR, name + ".py"), encoding="utf-8").read()
    for key, value in slots.items():
        body = body.replace("{{" + key + "}}", value)
    if "{{" in body:
        raise SystemExit(f"local_synth_eval: template {name} has an unfilled slot")
    return body


def customize_prompt(task: str, script: str, feedback: str | None = None) -> str:
    """Mirror `build_customize_prompt(task, script, feedback)`."""
    p = (
        _require(CUSTOMIZE_FRAME, "CUSTOMIZE_FRAME")
        .rstrip("\n")
        .replace("{{task}}", task)
        .replace("{{script}}", script.rstrip("\n"))
    )
    if feedback:
        p += "\n" + _require(CUSTOMIZE_RETRY, "CUSTOMIZE_RETRY") + feedback[:RETRY_FEEDBACK_MAX_CHARS]
    return p


def chatml(system: str, user: str) -> str:
    """arch_kind == 4 branch of `run_local_python_synthesis_attempt` (qwen2)."""
    return (
        "<|im_start|>system\n"
        + system
        + "<|im_end|>\n<|im_start|>user\n"
        + user
        + "<|im_end|>\n<|im_start|>assistant\n"
    )


def strip_fences(body: str) -> str:
    """Mirror `strip_llm_code_fences`."""
    b = body.strip()
    if b.startswith("```"):
        b = b.split("\n", 1)[1] if "\n" in b else ""
        if "```" in b:
            b = b[: b.rindex("```")]
    return b.strip()


# ── Security scan (parsed, not retyped) ──────────────────────────────────────
# Both of these come straight out of cli.rs so the self-check below cannot
# drift from the kernel it is asserting about.

def security_rules() -> list[tuple[str, str, str]]:
    """Every (tag, pattern, reason) in `security_scan_generated_python`."""
    start = _SRC.index("fn security_scan_generated_python(")
    end = _SRC.index("\n}\n", start)
    body = _SRC[start:end]
    rules = []
    for m in re.finditer(
        r'tag:\s*"([^"]*)",\s*pattern:\s*b"((?:[^"\\]|\\.)*)",\s*reason:\s*"([^"]*)"',
        body,
    ):
        rules.append((m.group(1), _unescape_rust(m.group(2)), m.group(3)))
    if not rules:
        raise AssertionError("no security rules parsed out of cli.rs")
    return rules


def trusted_gui_template() -> str:
    """`CONSOLE_GUI_NATIVE_TEXT_APP` — the exemplar the prompt tells the
    model to imitate, and which bypasses the scanner as a trusted builtin."""
    idx = _SRC.index("const CONSOLE_GUI_NATIVE_TEXT_APP: &[u8] = b\"")
    i = _SRC.index('b"', idx) + 2
    buf = []
    while True:
        c = _SRC[i]
        if c == "\\":
            buf.append(_SRC[i : i + 2])
            i += 2
            continue
        if c == '"':
            break
        buf.append(c)
        i += 1
    return _unescape_rust("".join(buf))
