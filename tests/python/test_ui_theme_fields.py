"""NXUI renderers must name real theme fields (2026-11-03).

ui_engine.rs (native renderer) and micropython_port/ui.py (python renderer)
both call `wm::get_theme_color(field)` by number.  Their constants had
drifted from `wm::theme_field` (TEXT was 14 = BORDER_ACTIVE, HINT 13 =
BORDER, BG 0 = DESKTOP_TOP), so labels, headings and captions were painted
in near-background colours — invisible on screen while every behavioural
test passed.  This pins each renderer constant to the wm field it means.
"""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# renderer role -> wm::theme_field name
INTENT = {
    "BG": "CLIENT_BG",
    "ACCENT": "ACCENT",
    "BORDER": "BORDER",
    "INPUT": "CAPTION_BG",
    "HINT": "TEXT_SECONDARY",
    "TEXT": "TEXT",
}


def wm_fields():
    src = (ROOT / "src/kernel/wm.rs").read_text()
    block = src[src.index("pub mod theme_field"):]
    block = block[: block.index("}")]
    return {m[0]: int(m[1]) for m in re.findall(r"pub const (\w+): u32 = (\d+);", block)}


class ThemeFieldTests(unittest.TestCase):
    def test_native_renderer_constants(self):
        # Written as `theme_field::NAME`, so the ids cannot drift again.
        fields = wm_fields()
        src = (ROOT / "src/kernel/ui_engine.rs").read_text()
        got = dict(re.findall(r"const TH_(\w+): u32 = crate::kernel::wm::theme_field::(\w+);", src))
        names = {"WINDOW_BG": "BG", "ACCENT": "ACCENT", "BORDER": "BORDER",
                 "INPUT_BG": "INPUT", "HINT": "HINT", "TEXT": "TEXT"}
        for const, role in names.items():
            self.assertEqual(got.get(const), INTENT[role], f"TH_{const} != {INTENT[role]}")
            self.assertIn(got[const], fields)

    def test_python_renderer_constants(self):
        fields = wm_fields()
        src = (ROOT / "micropython_port/ui.py").read_text()
        got = {m[0]: int(m[1]) for m in re.findall(r"^_TH_(\w+) = (\d+)", src, re.M)}
        for role, name in INTENT.items():
            self.assertEqual(got[role], fields[name], f"_TH_{role} != {name}")


if __name__ == "__main__":
    unittest.main()
