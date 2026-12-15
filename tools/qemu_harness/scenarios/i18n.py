"""test-i18n: UTF-8 end-to-end over the serial console (i18n plan W8.27, 2026-10-27).

Boots the kernel and proves the BMP multilingual path survives the full
console -> filesystem -> persisted-log round-trip:

  * `write /var/i18n.txt "<CJK + Arabic>"` then `cat` — the exact UTF-8
    string must come back on the serial transcript (line editor accepts
    >=0x80 bytes, the UART write path is byte-transparent),
  * after an idle flush window (+ `log show console`, which force-flushes
    the tee queue — same trick as test-log-storage) `cat
    /var/log/console.log` must contain the line UNMANGLED: the console tee
    decodes via `String::from_utf8_lossy` (LOG-001 W2 fix); the pre-fix
    Latin-1 widening produced mojibake like `æ—¥` for 日, which is asserted
    absent,
  * assertions run against the full transcript at the END, not per-command
    returns: the `cat` of the log embeds teed prompt lines, so anchoring on
    the command slice is brittle.

`console notices` gating is intentionally NOT exercised here (covered by
test-cli/test-log-storage); no gated `nexusai:` status line is asserted, so
the Make target does not need NEXUSAI_CONSOLE_NOTICES=1.
"""
import re
import time

from harness import BANNER, QemuConsole, qemu_virt_argv

TEXT = "日本語 test عربي"
# Latin-1 widening signature of the pre-W2 tee bug: 日 (E6 97 A5) pushed
# byte-wise as chars.  Must never appear in the transcript.
MOJIBAKE = "æ—¥"


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run(f'write /var/i18n.txt "{TEXT}"', timeout=120)
        con.run("cat /var/i18n.txt", timeout=120)
        # Idle window so the deferred console-tee queue drains, then a
        # force-flush (`log show` flushes before reading, see test-log-storage)
        # so the persisted readback below is timing-independent.
        time.sleep(3)
        con.run("log show console 5", timeout=120)
        con.run("cat /var/log/console.log", timeout=120)
    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_transcript(re.escape(TEXT), "UTF-8 write/cat round-trip did not survive the serial console")
    con.assert_transcript(
        r"cat /var/log/console\.log\s*\n[\s\S]*?" + re.escape(TEXT),
        "console.log readback missing the UTF-8 line (tee did not persist it unmangled)")
    con.assert_not_transcript(re.escape(MOJIBAKE), "Latin-1 widening mojibake: console tee UTF-8 regression")
