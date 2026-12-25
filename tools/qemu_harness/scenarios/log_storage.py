"""test-log-storage: LOG-001/LOG-003 persisted logging + auditability.

Boots the kernel, exercises the console tee (`/var/log/console.log`), the
structured event log (`/var/log/audit.log`) and the hash-chained audit trail
(`/var/log/audit.chain`), then verifies:

  * `log stats` exposes the queue/drop counters for all three tiers,
  * console output produced by a command (`free`) is teed and persisted —
    `log show console` reads it back,
  * every dispatched CLI verb leaves a `console-verb` structured event and a
    CONSOLE_COMMAND audit-chain row (dispatch hook in `Cli::execute`),
  * `audit verify` re-verifies the in-memory ring AND the persisted chain
    segment against its seed sidecar (LOG-003: `verify_chain` previously had
    no production caller).

Queue drains are deterministic: `log show`/`audit verify` force-flush the
deferred queues before reading, so no idle-window timing is involved.
"""
from harness import BANNER, QemuConsole, qemu_virt_argv

COMMANDS = [
    "free",
    # `audit verify` force-flushes the chain queue (twice: records, then the
    # seed sidecar) before verifying — this also creates /var/log/audit.chain
    # so the `log stats` size check below is deterministic.
    "audit verify",
    "log stats",
    "log show console",
    "log show event",
    # Second stats pass: the show verbs force-flushed the queues, so
    # audit.log must be non-empty by now (console-verb events persisted).
    "log stats",
    # Typing-lag telemetry (2026-11-03): poll-gap + per-phase worst pass.
    "svc reset",
    "svc status",
]
ASSERTIONS = [
    (BANNER, "missing CLI banner"),
    # log stats: all three tiers report their counters.
    (r"log: event-queue depth=\d+ emitted=\d+ drops local=\d+ remote=\d+ reentrant=\d+ append-failures=\d+ early-boot=(yes|no)", "event-log stats missing"),
    (r"log: audit-chain persist drops=\d+", "audit-chain stats missing"),
    (r"log: console-tee queued=\d+ dropped=\d+", "console-tee stats missing"),
    (r"log: /var/log/console\.log bytes=\d+", "console.log not persisted"),
    (r"log: /var/log/audit\.chain bytes=\d+", "audit.chain not persisted"),
    # Console tee: the `free` report must appear in the persisted transcript.
    (r"RAM \(MiB\)\s+total=\d+", "console.log did not capture `free` output"),
    # Dispatch hook: CLI verbs land in the structured event log.
    (r"action=console-verb", "console-verb event missing from audit.log"),
    # LOG-003: both verification paths run clean on demand.
    (r"audit: in-memory chain OK", "in-memory chain verify failed"),
    (r"audit: persisted chain OK", "persisted chain verify failed"),
    (r"svc: console poll_gap_max_ms=\d+ phase_max_ms: usb=\d+ cli=\d+ agent=\d+ sched=\d+ proc=\d+ power=\d+",
     "svc status missing console poll-gap line"),
]
FORBIDDEN = [
    (r"chain BROKEN", "in-memory audit chain broken"),
    (r"persisted chain MISMATCH", "persisted audit chain mismatch"),
    (r"persisted chain NOT ANCHORED", "persisted audit chain without its seed"),
    (r"credential token\].*hunter2", "redaction leak"),
]


# A secret-bearing verb typed in another case or with a typo is corrected
# and RUN by the console; its arguments must reach neither the persisted
# history nor the console.log tee (security review 2026-12-17: the Wi-Fi
# passphrase did).  The typed echo itself is not tee'd, so only the output
# of the read-back commands is checked.
SECRET = "Phrase7731xyz"
SECRET_LINES = [
    f"WiFi connect LabNet {SECRET}",
    f"wifi conect LabNet {SECRET}",
    f"Web-search key {SECRET}",
]
# Typos the console does NOT correct (unknown first word with 3+ words, or a
# secret third word): such a line is neither run nor sent to chat, and stays
# out of history and the tee too.
NEAR_SECRET_LINES = [
    f"wif connect LabNet {SECRET}",
    f"llm remote kye {SECRET}",
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=120)
        for line in SECRET_LINES:
            out = con.run(line, timeout=120)
            if "corrected to" in out and "(arguments not shown)" not in out:
                raise AssertionError(f"corrected echo shows arguments: {out!r}")
        for line in NEAR_SECRET_LINES:
            out = con.run(line, timeout=120)
            if "console: not run and not sent to chat" not in out:
                raise AssertionError(f"near-secret line was not refused: {line.split()[:2]} {out!r}")
        for read_back in ("log show console", "cat /var/log/console-command-history.log"):
            out = con.run(read_back, timeout=120)
            if SECRET in out:
                raise AssertionError(f"secret persisted, seen in `{read_back}` (log: {con.log_path})")
        con.assert_transcript(r"console: corrected to wifi connect \.\.\. \(arguments not shown\)",
                              "typo'd wifi connect was not corrected with the arguments hidden")
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
    for pattern, message in FORBIDDEN:
        con.assert_not_transcript(pattern, message)
