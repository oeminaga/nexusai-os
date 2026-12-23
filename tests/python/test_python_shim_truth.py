#!/usr/bin/env python3
"""CPython checks that the cloud / pip shims fail loudly instead of calling
the nonexistent `_os.shell` (python-runtime-gui-v01, TRUTH 2026-09-29).

The fake `_os` mirrors os_module_globals_table in micropython_port/nexusai_mp.c:
listdir, read_text, write_text, rename, copy, stat, mkdir, remove, rmdir, run.
"""
import importlib.util
import sys
import types
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MP = ROOT / "micropython_port"
OS_EXPORTS = ("listdir", "read_text", "write_text", "rename", "copy",
              "stat", "mkdir", "remove", "rmdir", "run")


def load(name):
    fake_os = types.ModuleType("_os")
    for attr in OS_EXPORTS:
        setattr(fake_os, attr, lambda *a, **k: None)
    sys.modules["_os"] = fake_os
    spec = importlib.util.spec_from_file_location(f"shim_{name}", MP / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class CloudShim(unittest.TestCase):
    def test_mount_raises_not_implemented(self):
        cloud = load("cloud")
        with self.assertRaises(NotImplementedError):
            cloud.mount_s3("b", "bucket", "us-east-1", "AKID", "SECRET")

    def test_get_put_raise_not_implemented(self):
        cloud = load("cloud")
        with self.assertRaises(NotImplementedError):
            cloud.get("b", "k")
        with self.assertRaises(NotImplementedError):
            cloud.put("b", "k", b"x")


class PipShim(unittest.TestCase):
    def test_https_install_raises_not_implemented(self):
        pip = load("pip")
        with self.assertRaises(NotImplementedError):
            pip.install("https://example.org/mod.py")


class EmbeddedModuleTable(unittest.TestCase):
    """Every shim gen_headers.py embeds must be importable on device.

    MicroPython calls mp_import_stat() before mp_lexer_new_from_file(); both
    consult the VMODS table in nexusai_mp.c.  Until 2026-11-03 they were two
    hand-kept strcmp chains and `nexusdoc` / `agent_os` were missing from the
    stat half, so `import nexusdoc` (advertised by the REPL banner) raised
    "ImportError: module not found".
    """

    def test_every_generated_header_is_in_vmods(self):
        import re
        gen = (MP / "gen_headers.py").read_text()
        c_src = (MP / "nexusai_mp.c").read_text()
        embedded = set(re.findall(r"\('[\w.]+\.py',\s*'(\w+)'\)", gen))
        table = set(re.findall(r'VMOD(?:_FS_FIRST)?\("\w+",\s*(\w+)\)', c_src))
        self.assertTrue(embedded, "parsed no MODULES from gen_headers.py")
        self.assertEqual(embedded - table, set(),
                         "embedded but not importable (missing from VMODS)")
        self.assertEqual(table - embedded, set(),
                         "VMODS names a header gen_headers.py never emits")
        self.assertNotIn("MP_IMPORT_STAT_FILE;\n    if (strcmp(base", c_src,
                         "a second hand-kept strcmp chain is back")

    def test_no_stale_generated_header_in_source_dir(self):
        # `#include "x_src.h"` searches nexusai_mp.c's own directory before
        # the build dir, so a committed copy silently shadows the generated
        # one.  A May-2026 agent_os_src.h did exactly that until 2026-11-03:
        # every later agent_os.py edit never reached the device.
        self.assertEqual(sorted(p.name for p in MP.glob("*_src.h")), [])


if __name__ == "__main__":
    unittest.main()
