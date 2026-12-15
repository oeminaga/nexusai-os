"""test-fw: firewall CLI surface (was a sleep-driven Makefile recipe whose
`( … &) ; qpid=$$!` left QEMU running)."""
from harness import QemuConsole, qemu_virt_argv

COMMANDS = [
    "fw status", "fw list", "fw on", "fw off", "fw on",
    "fw add tcp * * dport 22 drop comment ssh-block",
    "fw add tcp * * dport 80 allow comment http",
    "fw add udp * * dport 53 allow comment dns",
    "fw list", "fw stats", "fw disable 1", "fw list", "fw enable 1", "fw del 2", "fw list",
    "fw flush", "fw list", "fw policy drop", "fw status", "fw policy allow", "fw status",
    "fw add tcp * 10.0.0.0/8 dport 443 allow", "fw list", "fw stats reset", "fw stats",
    "fw save", "fw load", "fw list",
]
ASSERTIONS = [
    (r"fw enabled: (yes|no)", "fw status not printed"),
    (r"fw list: no rules", "initial rule list not empty"),
    (r"fw: enabled", "fw on command"),
    (r"fw: disabled", "fw off command"),
    (r"fw add: rule id=[0-9]+", "rule add"),
    (r"action=drop", "drop rule not in list"),
    (r"action=allow", "allow rule not in list"),
    (r"fw packets", "stats not printed"),
    (r"\[disabled\]", "disable rule"),
    (r"fw del: ok", "rule delete"),
    (r"fw flush: ok", "flush"),
    (r"fw default-policy: drop", "policy drop"),
    (r"fw default-policy: allow", "policy allow"),
    (r"fw stats: reset", "stats reset"),
    (r"fw save: ok", "save"),
    (r"fw load: ok", "load"),
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=60)
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
