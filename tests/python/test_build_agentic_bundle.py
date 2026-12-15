"""Tests for `tools/build_agentic_bundle.py` — the host-side packer that
produces the NXAS1 agentic seed archive `build.rs` embeds into the kernel
image (src/kernel/agentic_seed.rs).

Covers:
- Determinism: packing the fixture tree twice (and a copy of it) produces
  byte-identical archives, matching the committed
  `tests/fixtures/agentic/seed.bin`.
- The validator rejects a skill whose declared `cost_tokens` is too low for
  its body (mirrors src/kernel/agent_manifest.rs::parse_skill's
  `BodyOverCost` check) with exit code 2.
- Parity with the device loader (src/kernel/agent_manifest.rs,
  agent_registry.rs): a shell metacharacter in `cli_template`, a tool alias
  colliding with a skill name, a tool file not named `<name>.json`, and an
  over-long (file-backed) name all exit 2; so does a skill taskgraph the
  device's strict taskgraph.rs::parse_manifest would reject (unknown step
  key).
- Parity with plan_template.rs::validate: a planner layout without its
  `Tools:` line, or with a per-request placeholder above it, exits 2; so
  does a tree missing any of the five planner templates.

Host-only (HOST_ONLY_TESTS in tests/python/run_python_tests.sh): runs with
the host python3, not the on-device MicroPython shim suite.
"""
from __future__ import annotations

import pathlib
import shutil
import subprocess
import sys
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "build_agentic_bundle.py"
FIXTURE_TREE = REPO / "tests" / "fixtures" / "agentic" / "tree"
GOLDEN_SEED = REPO / "tests" / "fixtures" / "agentic" / "seed.bin"


def _run(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(TOOL), *args],
        capture_output=True, text=True, cwd=REPO,
    )


class BuildAgenticBundleTests(unittest.TestCase):
    def test_pack_is_byte_identical_to_golden_seed(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            out = pathlib.Path(td) / "seed.bin"
            r = _run("--source", str(FIXTURE_TREE), "--output", str(out))
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(out.read_bytes(), GOLDEN_SEED.read_bytes())

    def test_pack_is_deterministic_across_runs(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            out1 = pathlib.Path(td) / "a.bin"
            out2 = pathlib.Path(td) / "b.bin"
            r1 = _run("--source", str(FIXTURE_TREE), "--output", str(out1))
            r2 = _run("--source", str(FIXTURE_TREE), "--output", str(out2))
            self.assertEqual(r1.returncode, 0, r1.stderr)
            self.assertEqual(r2.returncode, 0, r2.stderr)
            self.assertEqual(out1.read_bytes(), out2.read_bytes())

    def test_check_flag_validates_without_writing(self) -> None:
        r = _run("--source", str(FIXTURE_TREE), "--check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("entries OK", r.stdout)

    def test_low_cost_tokens_exits_2(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            bad_tree = pathlib.Path(td) / "tree"
            shutil.copytree(FIXTURE_TREE, bad_tree)
            skill_md = bad_tree / "skills" / "net-check" / "SKILL.md"
            text = skill_md.read_text()
            self.assertIn("cost_tokens: 80", text)
            skill_md.write_text(text.replace("cost_tokens: 80", "cost_tokens: 1"))

            r = _run("--source", str(bad_tree), "--check")
            self.assertEqual(r.returncode, 2)
            self.assertIn("net-check", r.stderr)
            self.assertIn("cost_tokens", r.stderr)

    def test_skill_dag_unknown_step_key_exits_2(self) -> None:
        # Parity with taskgraph.rs::parse_manifest, the strict grammar the
        # device applies at registry load: a step key it does not know
        # (here `arg`) must fail the build, not the boot.
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            bad_tree = pathlib.Path(td) / "tree"
            shutil.copytree(FIXTURE_TREE, bad_tree)
            skill_md = bad_tree / "skills" / "net-check" / "SKILL.md"
            text = skill_md.read_text()
            needle = '{"id":"wifi","cmd":"wifi_status"}'
            self.assertIn(needle, text)
            skill_md.write_text(text.replace(needle, '{"id":"wifi","cmd":"wifi_status","arg":"x"}'))

            r = _run("--source", str(bad_tree), "--check")
            self.assertEqual(r.returncode, 2)
            self.assertIn("net-check", r.stderr)
            self.assertIn("unknown step key", r.stderr)

    def test_non_integer_router_field_exits_2(self) -> None:
        """Controller ruling (Task 7 review, fix 3): `k` mirrors a Rust
        `usize` on-device (agent_manifest.rs's `uint()` rejects a
        non-integral float) — a fractional value must fail here, in the
        build, not truncate silently on the device."""
        import json
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            bad_tree = pathlib.Path(td) / "tree"
            shutil.copytree(FIXTURE_TREE, bad_tree)
            router_json = bad_tree / "router.json"
            data = json.loads(router_json.read_text())
            data["k"] = 8.5
            router_json.write_text(json.dumps(data))

            r = _run("--source", str(bad_tree), "--check")
            self.assertEqual(r.returncode, 2)
            self.assertIn("router.json", r.stderr)
            self.assertIn("k", r.stderr)

    def _mutated_tool(self, td: str, mutate) -> subprocess.CompletedProcess:
        import json
        bad_tree = pathlib.Path(td) / "tree"
        shutil.copytree(FIXTURE_TREE, bad_tree)
        tool = bad_tree / "tools" / "agent_status.json"
        data = json.loads(tool.read_text())
        mutate(bad_tree, data)
        tool.write_text(json.dumps(data))
        return _run("--source", str(bad_tree), "--check")

    def test_cli_template_metacharacter_exits_2(self) -> None:
        """Controller ruling (Task 8 fix D): a tool template becomes a
        console command line; `;` (like `|`, `&`, `$`, backtick, CR, LF)
        would chain or expand a second command, so the build rejects it
        exactly like parse_tool's BadTemplate."""
        import tempfile
        def mutate(_tree, data):
            data["cli_template"] = "fw status; reboot"
        with tempfile.TemporaryDirectory() as td:
            r = self._mutated_tool(td, mutate)
        self.assertEqual(r.returncode, 2)
        self.assertIn("tools/agent_status.json", r.stderr)
        self.assertIn("cli_template", r.stderr)

    def test_alias_colliding_with_skill_name_exits_2(self) -> None:
        """Task 8 fix E: tool names, aliases and skill names share one
        namespace (agent_registry.rs collision rule), so an alias equal to
        a skill's name fails the build instead of the device boot."""
        import tempfile
        def mutate(_tree, data):
            data["aliases"] = ["net-check"]
        with tempfile.TemporaryDirectory() as td:
            r = self._mutated_tool(td, mutate)
        self.assertEqual(r.returncode, 2)
        self.assertIn("net-check", r.stderr)
        self.assertIn("collides", r.stderr)

    def test_tool_file_name_must_match_manifest_name_exits_2(self) -> None:
        """Task 8 fix E: `agent tool add` addresses a tool by its file
        name, so `tools/<file>.json` must hold the tool named `<file>`."""
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            bad_tree = pathlib.Path(td) / "tree"
            shutil.copytree(FIXTURE_TREE, bad_tree)
            (bad_tree / "tools" / "agent_status.json").rename(bad_tree / "tools" / "other.json")
            r = _run("--source", str(bad_tree), "--check")
        self.assertEqual(r.returncode, 2)
        self.assertIn("tools/other.json", r.stderr)

    def test_name_longer_than_24_exits_2(self) -> None:
        """Task 8 fix A2: `tools/<name>.json` must fit EFS2's 32-byte path
        component, so file-backed names stop at 24 characters."""
        import json
        import tempfile
        long_name = "a" * 25
        with tempfile.TemporaryDirectory() as td:
            bad_tree = pathlib.Path(td) / "tree"
            shutil.copytree(FIXTURE_TREE, bad_tree)
            src = bad_tree / "tools" / "agent_status.json"
            data = json.loads(src.read_text())
            data["name"] = long_name
            src.unlink()
            (bad_tree / "tools" / f"{long_name}.json").write_text(json.dumps(data))
            r = _run("--source", str(bad_tree), "--check")
        self.assertEqual(r.returncode, 2)
        self.assertIn("invalid name", r.stderr)

    def test_alias_with_trailing_newline_exits_2(self) -> None:
        """Task 8 review fix 6: `re.match` lets `$` match before a trailing
        newline, so "fw\\n" passed the build while the device's
        valid_alias rejects it — the packer must use `fullmatch`."""
        import tempfile
        def mutate(_tree, data):
            data["aliases"] = ["fw\n"]
        with tempfile.TemporaryDirectory() as td:
            r = self._mutated_tool(td, mutate)
        self.assertEqual(r.returncode, 2)
        self.assertIn("invalid alias", r.stderr)

    def test_oversized_router_json_exits_2(self) -> None:
        """Task 8 review fix 2: router.json over schema router.max_bytes
        (parse_router_config's TooLarge) fails the build, not the boot."""
        import json
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            bad_tree = pathlib.Path(td) / "tree"
            shutil.copytree(FIXTURE_TREE, bad_tree)
            router_json = bad_tree / "router.json"
            data = json.loads(router_json.read_text())
            data["stopwords"] = data["stopwords"] + ["pad%04d" % i for i in range(600)]
            router_json.write_text(json.dumps(data))
            self.assertGreater(len(router_json.read_bytes()), 4096)
            r = _run("--source", str(bad_tree), "--check")
        self.assertEqual(r.returncode, 2)
        self.assertIn("router.json too large", r.stderr)

    def _mutated_layout(self, td: str, text: str) -> subprocess.CompletedProcess:
        bad_tree = pathlib.Path(td) / "tree"
        shutil.copytree(FIXTURE_TREE, bad_tree)
        (bad_tree / "prompts" / "planner" / "layout.md").write_text(text)
        return _run("--source", str(bad_tree), "--check")

    def test_layout_without_tools_line_exits_2(self) -> None:
        """Task 9 ruling 1(c): the `Tools:` line anchors the stable prompt
        prefix (plan_template.rs::validate MissingRequired("Tools:")), so a
        layout without it fails the build, not the first plan turn."""
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            r = self._mutated_layout(td, "{{system}}\n{{tools}}\n\nRequest:\n{{request}}\n")
        self.assertEqual(r.returncode, 2)
        self.assertIn("prompts/planner/layout.md", r.stderr)
        self.assertIn("Tools:", r.stderr)

    def test_layout_example_above_tools_line_exits_2(self) -> None:
        """Task 9 ruling 1(a): the request-derived example must sit below
        `Tools:` or the KV-cached head would vary per request
        (plan_template.rs::validate Misplaced)."""
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            r = self._mutated_layout(
                td,
                "{{system}}\n\n{{example}}\n\nTools:\n{{tools}}\n\nRequest:\n{{request}}\n",
            )
        self.assertEqual(r.returncode, 2)
        self.assertIn("{{example}}", r.stderr)
        self.assertIn("below", r.stderr)

    def test_missing_planner_template_exits_2(self) -> None:
        """Task 9: prompts.rs serves the seed copy of each planner.*
        template when no override exists, so all five must ship."""
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            bad_tree = pathlib.Path(td) / "tree"
            shutil.copytree(FIXTURE_TREE, bad_tree)
            (bad_tree / "prompts" / "planner" / "example.md").unlink()
            r = _run("--source", str(bad_tree), "--check")
        self.assertEqual(r.returncode, 2)
        self.assertIn("prompts/planner/example.md", r.stderr)
        self.assertIn("missing planner template", r.stderr)


REAL_TREE = REPO / ".agents" / "nexusai"


class MedicalDirTests(unittest.TestCase):
    """Medical GUI phase 1 Task 1: `medical/` signal catalog, scenarios and
    presets are validated by the packer and ride the seed overlay onto
    /etc/agentic/medical/ (spec 2026-11-04-medical-gui-templates-design.md
    section 1)."""

    def _tree_with(self, td: str, files: dict) -> pathlib.Path:
        tree = pathlib.Path(td) / "tree"
        # Real tree, not FIXTURE_TREE: the fixture predates the synthesis
        # prompts and fails the packer for unrelated reasons.
        shutil.copytree(REAL_TREE, tree)
        shutil.rmtree(tree / "medical", ignore_errors=True)
        for rel, text in files.items():
            f = tree / rel
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text(text, encoding="utf-8")
        return tree

    @staticmethod
    def _sig(**kw) -> dict:
        d = {"id": "hr", "kind": "numeric", "unit": "bpm", "label": "HR",
             "color": "ecg", "digits": 0, "placeholder": True}
        d.update(kw)
        return d

    def _check(self, td: str, files: dict) -> subprocess.CompletedProcess:
        return _run("--source", str(self._tree_with(td, files)), "--check")

    def test_medical_signals_packed(self) -> None:
        import json
        import importlib.util
        spec = importlib.util.spec_from_file_location("bab", TOOL)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        entries = dict(mod.collect_entries(str(REAL_TREE), mod.load_schema()))
        self.assertIn("medical/signals.json", entries)
        doc = json.loads(entries["medical/signals.json"])
        self.assertTrue(doc["signals"])
        # Signed off 2026-11-06: every signal reviewed, under a named record.
        self.assertEqual(doc["signoff"]["signer"], "Okyaz Eminaga, MD")
        for s in doc["signals"]:
            self.assertIs(s.get("placeholder"), False, s["id"])
        self.assertIn("medical/scenarios/normal.json", entries)

    def test_medical_signoff_gate(self) -> None:
        import json, tempfile
        so = {"signer": "A B, MD", "date": "2026-11-06", "scope": "alarm limits"}
        cases = [
            # reviewed limits without a record fail closed
            ({"version": 1, "signals": [self._sig(placeholder=False)]}, 2, "signoff"),
            # with a record they pass; placeholder true stays valid
            ({"version": 1, "signoff": so, "signals": [self._sig(placeholder=False)]}, 0, ""),
            ({"version": 1, "signoff": so, "signals": [self._sig()]}, 0, ""),
            # malformed records
            ({"version": 1, "signoff": {**so, "date": "6 Nov"}, "signals": [self._sig(placeholder=False)]}, 2, "date"),
            ({"version": 1, "signoff": {**so, "signer": ""}, "signals": [self._sig(placeholder=False)]}, 2, "signer"),
            ({"version": 1, "signoff": {**so, "x": 1}, "signals": [self._sig(placeholder=False)]}, 2, "signoff"),
            # a non-boolean flag is still refused
            ({"version": 1, "signoff": so, "signals": [self._sig(placeholder="no")]}, 2, "placeholder"),
        ]
        for doc, rc, word in cases:
            with tempfile.TemporaryDirectory() as td:
                r = self._check(td, {"medical/signals.json": json.dumps(doc)})
            self.assertEqual(r.returncode, rc, (doc, r.stderr))
            if word:
                self.assertIn(word, r.stderr, doc)

    def test_medical_signal_bad_kind_rejected(self) -> None:
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig(kind="video")]}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc)})
        self.assertEqual(r.returncode, 2)
        self.assertIn("medical/signals.json", r.stderr)
        self.assertIn("kind", r.stderr)

    def test_medical_units_validated(self) -> None:
        """Settings Task 1: units.json + the signals' `quantity` tags."""
        import copy, json, tempfile
        alt = {"label": "kPa", "num": 133322, "den": 1000000, "add_x10": 0, "digits": 1}
        units = {"version": 1, "quantities": {"pressure": {"base": "mmHg", "alts": {"kpa": alt}}}}

        def sigs(**kw) -> str:
            return json.dumps({"version": 1, "signals": [self._sig(id="abp", unit="mmHg", **kw)]})

        def run(sig_text: str, units_doc) -> subprocess.CompletedProcess:
            files = {"medical/signals.json": sig_text}
            if units_doc is not None:
                files["medical/units.json"] = json.dumps(units_doc)
            with tempfile.TemporaryDirectory() as td:
                return self._check(td, files)

        ok = run(sigs(quantity="pressure"), units)
        self.assertEqual(ok.returncode, 0, ok.stderr)

        def mut(fn):
            d = copy.deepcopy(units)
            fn(d)
            return d

        cases = [
            ("den", sigs(quantity="pressure"), mut(lambda d: d["quantities"]["pressure"]["alts"]["kpa"].update(den=0))),
            ("unknown", sigs(quantity="pressure"), mut(lambda d: d["quantities"]["pressure"]["alts"]["kpa"].update(x=1))),
            ("label", sigs(quantity="pressure"), mut(lambda d: d["quantities"]["pressure"]["alts"]["kpa"].pop("label"))),
            ("digits", sigs(quantity="pressure"), mut(lambda d: d["quantities"]["pressure"]["alts"]["kpa"].update(digits=2))),
            ("quantity", sigs(quantity="weight"), units),
            ("base", json.dumps({"version": 1, "signals": [self._sig(id="abp", unit="bpm", quantity="pressure")]}), units),
            ("units.json", sigs(quantity="pressure"), None),
        ]
        for needle, sig_text, units_doc in cases:
            r = run(sig_text, units_doc)
            self.assertEqual(r.returncode, 2, f"{needle}: {r.stderr}")
            self.assertIn(needle, r.stderr, needle)
            self.assertNotIn("Traceback", r.stderr, needle)

    def test_medical_settings_schema_validated(self) -> None:
        """Settings Task 2: settings_schema.json, cross-checked with units.json."""
        import copy, json, tempfile
        alt = {"label": "kPa", "num": 133322, "den": 1000000, "add_x10": 0, "digits": 1}
        units = {"version": 1, "quantities": {"pressure": {"base": "mmHg", "alts": {"kpa": alt}}}}
        schema = {"version": 1, "keys": [
            {"key": "units.pressure", "kind": "enum", "values": ["mmhg", "kpa"], "default": "mmhg", "base": "mmhg"},
            {"key": "display.text", "kind": "enum", "values": ["normal", "large"], "default": "normal"},
            {"key": "sim.scenario", "kind": "scenario", "default": "normal"},
            {"key": "demo.scenario", "kind": "scenario_or_empty", "default": ""},
            {"key": "limit", "kind": "limit"}]}
        sigs = json.dumps({"version": 1, "signals": [self._sig(id="abp", unit="mmHg", quantity="pressure")]})
        scen = json.dumps({"name": "normal", "seed": 1, "signals": {}, "events": []})

        def run(doc) -> subprocess.CompletedProcess:
            files = {"medical/signals.json": sigs, "medical/units.json": json.dumps(units),
                     "medical/scenarios/normal.json": scen}
            if doc is not None:
                files["medical/settings_schema.json"] = json.dumps(doc)
            with tempfile.TemporaryDirectory() as td:
                return self._check(td, files)

        ok = run(schema)
        self.assertEqual(ok.returncode, 0, ok.stderr)

        def mut(fn):
            d = copy.deepcopy(schema)
            fn(d)
            return d

        cases = [
            ("kind", mut(lambda d: d["keys"][1].update(kind="blob"))),
            ("default", mut(lambda d: d["keys"][1].update(default="huge"))),
            ("duplicate", mut(lambda d: d["keys"].append(dict(d["keys"][1])))),
            ("alt", mut(lambda d: d["keys"][0].update(values=["mmhg", "psi"]))),
            ("quantity", mut(lambda d: d["keys"].append({"key": "units.weight", "kind": "enum", "values": ["kg", "lb"], "default": "kg", "base": "kg"}))),
            ("unknown", mut(lambda d: d["keys"][1].update(extra=1))),
            ("scenario", mut(lambda d: d["keys"][2].update(default="nosuch"))),
            ("base", mut(lambda d: d["keys"][0].pop("base"))),
        ]
        for needle, doc in cases:
            r = run(doc)
            self.assertEqual(r.returncode, 2, f"{needle}: {r.stderr}")
            self.assertIn("medical/settings_schema.json", r.stderr, needle)
            self.assertIn(needle, r.stderr, needle)
            self.assertNotIn("Traceback", r.stderr, needle)

    def test_medical_duplicate_signal_id_rejected(self) -> None:
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig(), self._sig()]}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc)})
        self.assertEqual(r.returncode, 2)
        self.assertIn("medical/signals.json", r.stderr)
        self.assertIn("duplicate", r.stderr)

    def test_medical_preset_name_too_long_rejected(self) -> None:
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig()]}
        name = "a" * 25
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {
                "medical/signals.json": json.dumps(doc),
                f"medical/presets/{name}.nxui": "window\n",
            })
        self.assertEqual(r.returncode, 2)
        self.assertIn(f"medical/presets/{name}.nxui", r.stderr)
        self.assertIn("24", r.stderr)

    def test_medical_wave_without_rate_rejected(self) -> None:
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig(kind="wave")]}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc)})
        self.assertEqual(r.returncode, 2)
        self.assertIn("rate_hz", r.stderr)

    def test_medical_scenario_unknown_signal_rejected(self) -> None:
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig()]}
        sc = {"name": "x", "seed": 1, "signals": {"nope": 1}, "events": []}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                 "medical/scenarios/x.json": json.dumps(sc)})
        self.assertEqual(r.returncode, 2)
        self.assertIn("nope", r.stderr)

    def test_medical_scenario_ramps_and_faults_validated(self) -> None:
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig()]}
        ok = {"name": "x", "seed": 1, "signals": {"hr": 72}, "events": [],
              "ramps": [{"id": "hr", "to": 50, "start_s": 1, "dur_s": 2}],
              "faults": [{"id": "hr", "quality": "lead_off", "start_s": 1, "dur_s": 2}]}
        bad = [
            (dict(ok, ramps=[{"id": "zzz", "to": 1, "start_s": 0, "dur_s": 1}]), "zzz"),
            (dict(ok, ramps=[{"id": "hr", "to": 1}]), "ramps entries need"),
            (dict(ok, faults=[{"id": "hr", "quality": "asleep", "start_s": 0, "dur_s": 1}]), "asleep"),
            (dict(ok, faults={"id": "hr"}), "faults must be a list"),
        ]
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                 "medical/scenarios/x.json": json.dumps(ok)})
        self.assertEqual(r.returncode, 0, r.stderr)
        for sc, needle in bad:
            with tempfile.TemporaryDirectory() as td:
                r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                     "medical/scenarios/x.json": json.dumps(sc)})
            self.assertEqual(r.returncode, 2, needle)
            self.assertIn(needle, r.stderr)

    def test_medical_scenario_events_validated(self) -> None:
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig(cycle_s=300)]}
        ok = {"name": "x", "seed": 1, "signals": {"hr": 72},
              "events": [{"label": "Induction", "at_s": 10}]}
        bad = [
            (dict(ok, events=[{"label": "A", "at_s": -1}]), "at_s"),
            (dict(ok, events=[{"label": "A", "at_s": 1, "x": 2}]), "exactly label and at_s"),
            (dict(ok, events=[{"label": "", "at_s": 1}]), "label"),
            (dict(ok, events="no"), "events must be a list"),
            (dict(ok, loop_s=30, events=[{"label": "A", "at_s": 30}]), "below loop_s"),
        ]
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                 "medical/scenarios/x.json": json.dumps(ok)})
        self.assertEqual(r.returncode, 0, r.stderr)
        for sc, needle in bad:
            with tempfile.TemporaryDirectory() as td:
                r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                     "medical/scenarios/x.json": json.dumps(sc)})
            self.assertEqual(r.returncode, 2, needle)
            self.assertIn(needle, r.stderr)
        # cycle_s: integer 1..86400, numeric/group only.
        for sig in (self._sig(cycle_s=0), self._sig(cycle_s=1.5), self._sig(kind="wave", rate_hz=100, cycle_s=5)):
            with tempfile.TemporaryDirectory() as td:
                r = self._check(td, {"medical/signals.json": json.dumps({"version": 1, "signals": [sig]})})
            self.assertEqual(r.returncode, 2, sig)
            self.assertIn("cycle_s", r.stderr)
            if sig["kind"] != "wave":
                self.assertIn("bad-cycle", r.stderr)

    def test_medical_preset_requires_known_signals_and_manifest(self) -> None:
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig()]}
        man = {"summary": "s", "keywords": ["k"], "family": "f", "required": ["zzz"]}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                 "medical/presets/p.nxui": "window\n",
                                 "medical/presets/p.json": json.dumps(man)})
        self.assertEqual(r.returncode, 2)
        self.assertIn("zzz", r.stderr)
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                 "medical/presets/p.nxui": "window\n"})
        self.assertEqual(r.returncode, 2)
        self.assertIn("manifest", r.stderr)

    def test_medical_preset_demo_beds_validated(self) -> None:
        """Phase 2a Task 7: demo_beds is a 1..8 list of existing scenarios."""
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig()]}
        sc = json.dumps({"name": "ok", "seed": 1, "signals": {}, "ramps": [], "faults": [], "events": []})
        for bad in (["nope"], [], "ok", ["ok"] * 9, [1]):
            man = {"summary": "s", "keywords": ["k"], "family": "f", "required": [], "demo_beds": bad}
            with tempfile.TemporaryDirectory() as td:
                r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                     "medical/scenarios/ok.json": sc,
                                     "medical/presets/p.nxui": "window\n",
                                     "medical/presets/p.json": json.dumps(man)})
            self.assertEqual(r.returncode, 2, bad)
            self.assertIn("demo_beds", r.stderr)
        man = {"summary": "s", "keywords": ["k"], "family": "f", "required": [], "demo_beds": ["ok", "ok"]}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                 "medical/scenarios/ok.json": sc,
                                 "medical/presets/p.nxui": "window\n",
                                 "medical/presets/p.json": json.dumps(man)})
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_medical_limits_that_never_display_rejected(self) -> None:
        """Final review I7 (2026-11-04): same codes as medical_catalog.rs."""
        import json, tempfile
        grp = dict(id="nibp", kind="group", parts=["sys", "dia", "map"], unit="mmHg",
                   label="NIBP", color="art", placeholder=True)
        wave = dict(id="ecg_ii", kind="wave", rate_hz=250, unit="mV", label="II",
                    color="ecg", placeholder=True)
        cases = [
            (dict(grp, limits=[{"lo": 90, "prio": "med"}]), "bad-part"),
            (dict(grp, limits=[{"lo": 90, "prio": "med", "part": "pulse"}]), "bad-part"),
            (dict(wave, limits=[{"hi": 2, "prio": "med"}]), "bad-limit"),
        ]
        for sig, needle in cases:
            with tempfile.TemporaryDirectory() as td:
                r = self._check(td, {"medical/signals.json": json.dumps({"version": 1, "signals": [sig]})})
            self.assertEqual(r.returncode, 2, sig)
            self.assertIn(needle, r.stderr)
        ok = dict(grp, limits=[{"lo": 90, "prio": "med", "part": "sys"}])
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps({"version": 1, "signals": [ok]})})
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_medical_digits_capped_at_one(self) -> None:
        """Final review E3: x10 fixed point holds one decimal."""
        import json, tempfile
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps({"version": 1, "signals": [self._sig(digits=2)]})})
        self.assertEqual(r.returncode, 2)
        self.assertIn("digits", r.stderr)

    def test_medical_scenario_group_arity_checked(self) -> None:
        """Final review I8: base and ramp `to` must match the catalog parts."""
        import json, tempfile
        grp = dict(id="nibp", kind="group", parts=["sys", "dia", "map"], unit="mmHg",
                   label="NIBP", color="art", placeholder=True)
        doc = {"version": 1, "signals": [self._sig(), grp]}
        ok = {"name": "x", "seed": 1, "signals": {"hr": 72, "nibp": [120, 80, 93]}, "events": [],
              "ramps": [{"id": "nibp", "to": [80, 44, 56], "start_s": 1, "dur_s": 2}]}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                 "medical/scenarios/x.json": json.dumps(ok)})
        self.assertEqual(r.returncode, 0, r.stderr)
        bad = [
            dict(ok, signals={"hr": 72, "nibp": [120, 80]}),
            dict(ok, signals={"hr": [72, 73], "nibp": [120, 80, 93]}),
            dict(ok, ramps=[{"id": "nibp", "to": [80, 44], "start_s": 1, "dur_s": 2}]),
        ]
        for sc in bad:
            with tempfile.TemporaryDirectory() as td:
                r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                     "medical/scenarios/x.json": json.dumps(sc)})
            self.assertEqual(r.returncode, 2, sc)
            self.assertIn("bad-scenario", r.stderr)

    def test_medical_loop_s_range_validated(self) -> None:
        """Task 10: loop_s is an int 30..3600 (mirrors Scenario::parse bad-loop)."""
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig()]}
        ok = {"name": "x", "seed": 1, "signals": {"hr": 72}, "events": [], "loop_s": 180}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                 "medical/scenarios/x.json": json.dumps(ok)})
        self.assertEqual(r.returncode, 0, r.stderr)
        for bad in (5, 3601, 60.5, "60", True):
            with tempfile.TemporaryDirectory() as td:
                r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                     "medical/scenarios/x.json": json.dumps(dict(ok, loop_s=bad))})
            self.assertEqual(r.returncode, 2, bad)
            self.assertIn("bad-loop", r.stderr)

    def test_medical_scenario_loop_nan_rejected(self) -> None:
        """Task 1 (phase 2a): loop_s NaN/Infinity is a ValidationError, not a traceback."""
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig()]}
        base = json.dumps({"name": "x", "seed": 1, "signals": {"hr": 72}, "events": []})
        for tok in ("NaN", "Infinity", "-Infinity"):
            sc = base[:-1] + ', "loop_s": ' + tok + "}"
            with tempfile.TemporaryDirectory() as td:
                r = self._check(td, {"medical/signals.json": json.dumps(doc),
                                     "medical/scenarios/x.json": sc})
            self.assertEqual(r.returncode, 2, tok)
            self.assertIn("loop_s", r.stderr)
            self.assertNotIn("Traceback", r.stderr)

    def test_medical_demo_scenario_must_exist(self) -> None:
        """Task 10: a manifest's demo_scenario names a shipped scenario."""
        import json, tempfile
        doc = {"version": 1, "signals": [self._sig()]}
        sc = {"name": "demo", "seed": 1, "signals": {"hr": 72}, "events": []}
        man = {"summary": "s", "keywords": ["k"], "family": "f", "required": ["hr"],
               "demo_scenario": "demo"}
        files = {"medical/signals.json": json.dumps(doc),
                 "medical/scenarios/demo.json": json.dumps(sc),
                 "medical/presets/p.nxui": "window\n"}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, dict(files, **{"medical/presets/p.json": json.dumps(man)}))
        self.assertEqual(r.returncode, 0, r.stderr)
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, dict(files, **{"medical/presets/p.json": json.dumps(dict(man, demo_scenario="nope"))}))
        self.assertEqual(r.returncode, 2)
        self.assertIn("demo_scenario", r.stderr)

    def test_no_medical_dir_adds_no_entries(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {})
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()

class MedicalLexiconTests(unittest.TestCase):
    """Phase 2b Task 3: the words→ops lexicon is data, pack-validated."""

    def _tree_with(self, td: str, files: dict) -> pathlib.Path:
        tree = pathlib.Path(td) / "tree"
        shutil.copytree(REAL_TREE, tree)
        # Replace the real medical data with the test's minimal catalog.
        shutil.rmtree(tree / "medical", ignore_errors=True)
        for rel, text in files.items():
            f = tree / rel
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text(text, encoding="utf-8")
        return tree

    def _check(self, td: str, files: dict) -> subprocess.CompletedProcess:
        return _run("--source", str(self._tree_with(td, files)), "--check")

    _SIG = {"version": 1, "signals": [
        {"id": "spo2", "kind": "numeric", "unit": "%", "label": "SpO2",
         "color": "spo2", "placeholder": True},
        {"id": "pleth", "kind": "wave", "rate_hz": 100, "unit": "",
         "label": "Pleth", "color": "spo2", "placeholder": True},
    ]}

    def test_medical_lexicon_packed(self) -> None:
        import importlib.util, json
        spec = importlib.util.spec_from_file_location("bab", TOOL)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        entries = dict(mod.collect_entries(str(REAL_TREE), mod.load_schema()))
        self.assertIn("medical/edit_lexicon.json", entries)
        lex = json.loads(entries["medical/edit_lexicon.json"])
        self.assertEqual(lex["version"], 1)
        self.assertIn("signals", lex)
        self.assertIn("verbs", lex)

    def test_medical_lexicon_unknown_signal_rejected(self) -> None:
        import json, tempfile
        lex = {"version": 1, "signals": {"flux": ["flux capacitor"]}}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {
                "medical/signals.json": json.dumps(self._SIG),
                "medical/edit_lexicon.json": json.dumps(lex),
            })
        self.assertEqual(r.returncode, 2)
        self.assertIn("edit_lexicon.json", r.stderr)
        self.assertIn("unknown signal", r.stderr)

    def test_medical_lexicon_wave_for_requires_wave(self) -> None:
        import json, tempfile
        lex = {"version": 1, "wave_for": {"spo2": "spo2"}}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {
                "medical/signals.json": json.dumps(self._SIG),
                "medical/edit_lexicon.json": json.dumps(lex),
            })
        self.assertEqual(r.returncode, 2)
        self.assertIn("not a wave", r.stderr)

    def test_medical_lexicon_ok(self) -> None:
        import json, tempfile
        lex = {"version": 1,
               "signals": {"spo2": ["sat"]},
               "ambiguous": {"saturation": "spo2"},
               "wave_for": {"spo2": "pleth"},
               "verbs": {"add": ["add"], "remove": ["drop"]},
               "generic": ["monitor"], "route_words": ["vitals"]}
        with tempfile.TemporaryDirectory() as td:
            r = self._check(td, {
                "medical/signals.json": json.dumps(self._SIG),
                "medical/edit_lexicon.json": json.dumps(lex),
            })
        self.assertEqual(r.returncode, 0, r.stderr)
