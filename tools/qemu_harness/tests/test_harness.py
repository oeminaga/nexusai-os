"""Unit tests for tools/qemu_harness/harness.py (CI gap plan Task 15)."""
import os
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import harness  # noqa: E402

FAKE = os.path.join(HERE, "fake_console.py")


class HarnessTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.log = os.path.join(self.tmp.name, "serial.log")

    def tearDown(self):
        self.tmp.cleanup()

    def test_boot_run_and_ansi_stripped_transcript(self):
        with harness.QemuConsole([sys.executable, FAKE], self.log) as con:
            con.boot(timeout=10)
            out = con.run("storage list", timeout=10, expect=r"ok: storage list")
            self.assertIn("ok: storage list", out)
            con.assert_transcript(r"NexusAI OS: uart cli ready", "banner")
            con.assert_not_transcript(r"\x1b\[", "ANSI must be stripped")
        with open(self.log, "rb") as fh:
            self.assertIn(b"\x1b[36m", fh.read(), "raw log keeps the bytes exactly")

    def test_timeout_names_the_pattern_and_shows_the_tail(self):
        with harness.QemuConsole([sys.executable, FAKE], self.log) as con:
            con.boot(timeout=10)
            with self.assertRaises(harness.HarnessTimeout) as ctx:
                con.run("hang", timeout=1, expect=r"never-printed")
            self.assertIn("never-printed", str(ctx.exception))
            self.assertIn("hang", str(ctx.exception))

    def test_process_exit_is_reported_not_waited_out(self):
        with harness.QemuConsole([sys.executable, FAKE, "exit-early"], self.log) as con:
            con.boot(timeout=10)
            with self.assertRaises(harness.HarnessTimeout) as ctx:
                con.expect(r"never", timeout=30)
            self.assertIn("exited", str(ctx.exception))

    def test_close_reaps_child(self):
        con = harness.QemuConsole([sys.executable, FAKE], self.log).start()
        con.boot(timeout=10)
        pid = con.pid
        con.close()
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)

    def test_wait_exit(self):
        with harness.QemuConsole([sys.executable, FAKE], self.log) as con:
            con.boot(timeout=10)
            con.send_line("poweroff")
            self.assertEqual(con.wait_exit(timeout=10), 0)

    def test_wait_transcript_sees_output_before_the_cursor(self):
        with harness.QemuConsole([sys.executable, FAKE], self.log) as con:
            con.boot(timeout=10)
            con.wait_transcript(r"booting\.\.\.", timeout=1)

    def test_extra_boot_prompt_does_not_shift_command_output(self):
        # 2026-09-30 (Task 15 run): a second boot prompt left run() one command
        # behind, so the last command's output was never waited for.
        with harness.QemuConsole([sys.executable, FAKE, "double-prompt"], self.log) as con:
            con.boot(timeout=10)
            out = con.run("first", timeout=10)
            self.assertIn("ok: first", out)
            out = con.run("second", timeout=10)
            self.assertIn("ok: second", out)

    def test_qemu_virt_argv_shape(self):
        argv = harness.qemu_virt_argv("k.elf", extra=["-device", "virtio-gpu-pci"])
        self.assertEqual(argv[:3], ["qemu-system-aarch64", "-M", "virt"])
        self.assertIn("stdio", argv)
        self.assertEqual(argv[-2:], ["-kernel", "k.elf"])


if __name__ == "__main__":
    unittest.main()
