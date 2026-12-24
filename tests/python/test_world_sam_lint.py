"""SAM consistency lint (tools/world_sam_lint.py) on a hand-written log.

Host-only pytest file (agent world model, plan Task 7).
"""

from __future__ import annotations

import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))

import world_sam_lint as sam  # noqa: E402

FIX = ROOT / "tests" / "fixtures" / "world" / "sam"


def report():
    rows = sam.load_rows([str(FIX / "log.w1")])
    return sam.lint(rows, sam.load_manifests(str(FIX / "tools")), min_success=2)


def test_precondition_contradicted_by_a_success_is_wm07():
    errs = [e for e in report()["errors"] if e["tool"] == "t_needs_up"]
    assert errs == [{"code": "WM07", "tool": "t_needs_up", "kind": "precondition",
                     "decl": "net.link = up", "seen": "down", "ms": 2}]


def test_missing_now_effect_after_a_success_is_wm07():
    errs = [e for e in report()["errors"] if e["tool"] == "t_sets_down"]
    assert len(errs) == 1 and errs[0]["kind"] == "effect" and errs[0]["ms"] == 4


def test_eventual_effect_is_never_wm07():
    assert not [e for e in report()["errors"] if e["tool"] == "t_eventual"]


def test_hints_for_undeclared_precondition_and_effect():
    hints = {(h["tool"], h["kind"], h["suggest"]) for h in report()["hints"]}
    assert ("t_quiet", "precondition", "net.link = up") in hints  # refuted by the failure
    assert ("t_quiet", "effect", "set usb.share = serving") in hints
    # fs.mounted=true held in every success but never in a failure state that
    # differs: no evidence it matters, so no hint.
    assert ("t_quiet", "precondition", "fs.mounted = true") not in hints


def test_shipped_manifests_consistent_with_shipped_tools_dir():
    # Smoke: the real manifests load and an empty log yields nothing.
    rep = sam.lint([], sam.load_manifests(str(ROOT / ".agents" / "nexusai" / "tools")))
    assert rep == {"errors": [], "hints": [], "tools": {}}


def test_stated_effects_must_be_complete_wm08():
    row = {"pre": {"llm.selected": "false", "net.link": "up"}, "post": {"llm.selected": "true", "net.link": "down"}}
    # An empty list says "changes nothing tracked"; the cable is not the tool's doing.
    errs = sam.undeclared_changes("t", {"effects": []}, [row])
    assert errs == [{"code": "WM08", "tool": "t", "kind": "undeclared", "decl": "llm.selected", "seen": 1, "ms": 0}]
    assert not sam.undeclared_changes("t", {"effects": [{"do": "touch llm.selected"}]}, [row])
    assert not sam.undeclared_changes("t", {}, [row])
