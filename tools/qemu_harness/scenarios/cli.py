"""test-cli: CLI + storage lifecycle (was a sleep-driven Makefile recipe), plus
the CI gap plan additions: generated demo clip in /assets (Task 2), the
pinned MicroPython evaluating code (Task 3) and the RAM report (Task 11)."""
from harness import BANNER, QemuConsole, qemu_virt_argv

COMMANDS = [
    "keyroles", "help", "status", "ls /",
    "storage attach usb0 2048", "storage mount usb0", "storage list",
    "storage events", "storage events clear", "storage events",
    "storage unmount usb0", "storage detach usb0", "storage list",
    "ls /assets", "python -c print(6*7)", "free",
    # `mem` verb (2026-10-24): RAM occupation + resident processes/services.
    "mem",
    # `iommu status` (2026-11-01, SBX-002): QEMU has no NPU IOMMU, so the
    # activation policy must report the fail-open bypass, not isolation.
    "iommu status",
    # `htop` (2026-10-24): Unix-style meter bars + task table, key=value tail.
    "htop",
    # Script-exec shorthand (2026-10-10): `./name` and bare `name.sh`
    # rewrite to `script run <name>`.  2026-10-20 write policy: root is
    # read-only for console verbs, so the script lives in /var and the
    # shorthand runs from there (cwd-relative resolution is the point of
    # the test).
    'write /var/hello.sh "echo shorthand-ok"', "cd /var", "./hello.sh", "hello.sh", "cd /",
    # 2026-11-04 board: a sentence starting "write a ..." ran the `write` file
    # command with path `a` and died on the FS ACL instead of reaching the agent.
    "write a console where console takes inputs text and print on the screen. save inputs in the text file",
]
ASSERTIONS = [
    (BANNER, "missing CLI banner"),
    # KEYS (2026-09-29): fail-closed TLS identity + locked key-role registry.
    (r"tls-identity: not-provisioned", "missing fail-closed tls-identity line"),
    (r"key-role ota-verify slot=0xd604 alg=ed25519 provisioned=no", "keyroles output missing"),
    (r"key-registry locked=yes", "key registry not locked"),
    (r"key-role ssh-policy-hmac slot=0xa510 alg=hmac-sha256 provisioned=yes",
     "seed-derived ssh policy key missing"),
    (r"storage name=usb0 attached=1 mounted=1 removable=1 kind=simulated transport=virtual capacity_kb=2048",
     "storage mount state missing"),
    (r"seq=.* attached usb0", "missing attached event"),
    (r"seq=.* mounted usb0", "missing mounted event"),
    (r"storage events: none", "missing no-events state"),
    (r"storage: no devices", "storage detach state missing"),
    (r"video_raw\.bin", "generated demo clip not seeded into /assets"),
    (r"(?m)^42\s*$", "MicroPython did not evaluate 6*7"),
    # 2026-10-02 board reboot loop: SError stays masked unless the image is
    # built with `serror-fatal` (see src/kernel/fault.rs serror_init).
    (r"nexusai: serror: left masked", "SError must stay masked in a default build"),
    # 2026-10-02: the hardware watchdog is opt-in (`hw-watchdog`) until the
    # FAULT board batch has passed on the Orange Pi 5B.
    (r"nexusai: watchdog: not armed", "hardware watchdog must be off in a default build"),
    (r"mode=bypass reason=NoHardware", "iommu status must report bypass/NoHardware on QEMU"),
    # `mem` verb (2026-10-24, bar redesign same day): RAM meter bar, then
    # free/avail/contig counters, then the per-heap bars.
    (r"RAM   \[\|*\s*\] \d+/\d+ MiB \(\d+%\)", "mem RAM meter line missing"),
    (r"free=\d+ avail=\d+ contig=\d+ committed=\d+ headroom=\d+ pressure=\d+%",
     "mem counters line missing"),
    (r"heap  \[\|*\s*\] main \d+/\d+ MiB \(\d+%\) free=\d+ largest=\d+", "mem heap meter missing"),
    (r"pages \[\|*\s*\] \d+/\d+ MiB \(\d+%\) fixed pool for Python", "mem page-frame meter missing"),
    (r"proc: none \(process table empty\)|proc pid state mem_kib", "mem process block missing"),
    (r"svc core-scheduler \w+ \d+", "mem service rows missing"),
    (r"llm_workers assigned=\d+ total=\d+", "mem llm worker line missing"),
    # `htop` (2026-10-24): Unix-style header + task table up top …
    (r"CPU\[\|*\s*\] +\d+%   Tasks: \d+, \d+ running", "htop CPU meter line missing"),
    (r"Mem\[\|*\s*\] [\d.]+[GMK]/[\d.]+[GMK]   Uptime: ", "htop Mem meter line missing"),
    (r"   ID STATE    CPU%   MEM      MEM% RESTARTS COMMAND", "htop task table header missing"),
    # CPU split line (2026-10-27): phase attribution closing the
    # "bar 32 %, rows 2 %" gap — parts + other/irq residual ≈ bar.
    (r"CPU split: services \d+\.\d%( \+ \w+ \d+\.\d%)* \+ other/irq \d+\.\d% ≈ bar \d+%",
     "htop CPU split line missing"),
    # Per-service CPU%/MEM come from the scheduler dispatch ledger and the
    # allocator owner ledger (2026-10-24) — a real row must show both.
    (r"\d+ +running +\d+\.\d% +[\d.]+[BKMG] +\d+% +\d+ core-scheduler",
     "htop service row with CPU%/MEM missing"),
    # … and the greppable key=value contract preserved below it.
    (r"htop svc core state=\w+ restarts=\d+ cpu_ticks=\d+ mem_bytes=\d+",
     "htop key=value svc line missing"),
    # Both shorthand forms must execute the same file; the marker appears
    # once per invocation (./hello.sh and hello.sh).
    (r"(shorthand-ok[\s\S]*){2}", "script-exec shorthand did not run twice"),
]
FORBIDDEN = [
    (r"storage (attach|mount|unmount|detach): failed", "storage operation failed"),
    (r"write: denied by write policy", "a `write a ...` sentence ran the write file command"),
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=120)
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
    for pattern, message in FORBIDDEN:
        con.assert_not_transcript(pattern, message)
