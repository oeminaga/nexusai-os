"""Safety-link signal table generator (tools/gen_safety_signal_table.py).

Host-only pytest file (see HOST_ONLY_TESTS in run_python_tests.sh).  The tool
is run as a subprocess against temp copies of the catalog, so the committed
tree is never touched.
"""

from __future__ import annotations

import json
import pathlib
import re
import shutil
import subprocess
import sys

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "gen_safety_signal_table.py"
CATALOG = REPO / ".agents" / "nexusai" / "medical" / "signals.json"
UNITS = REPO / ".agents" / "nexusai" / "medical" / "units.json"
LIST = REPO / "crates" / "nxsafe-link" / "safety_signals.json"
OUT = REPO / "crates" / "nxsafe-link" / "src" / "generated.rs"


def run(*args, cwd=None):
    return subprocess.run(
        [sys.executable, str(TOOL), *map(str, args)],
        capture_output=True,
        text=True,
        cwd=cwd or REPO,
    )


def sandbox(tmp_path):
    """Temp copies of the three inputs plus the committed output."""
    paths = {}
    for name, src in (("catalog", CATALOG), ("units", UNITS), ("list", LIST), ("out", OUT)):
        tmp_path.mkdir(parents=True, exist_ok=True)
        dst = tmp_path / src.name
        shutil.copy(src, dst)
        paths[name] = dst
    return paths


def args(p):
    return ["--catalog", p["catalog"], "--units", p["units"], "--list", p["list"], "--out", p["out"]]


def edit_json(path, fn):
    data = json.loads(path.read_text(encoding="utf-8"))
    fn(data)
    path.write_text(json.dumps(data, ensure_ascii=False, indent=1), encoding="utf-8")


def signal(data, sid):
    return next(s for s in data["signals"] if s["id"] == sid)


def digest(path):
    return re.search(r"CATALOG_DIGEST: \[u8; 32\] = \[([^\]]*)\]", path.read_text(encoding="utf-8")).group(1)


def test_check_passes_on_committed_tree():
    r = run("--check")
    assert r.returncode == 0, r.stdout + r.stderr


def test_regenerating_is_stable(tmp_path):
    p = sandbox(tmp_path)
    before = p["out"].read_text(encoding="utf-8")
    assert run(*args(p)).returncode == 0
    assert p["out"].read_text(encoding="utf-8") == before


def test_check_fails_when_catalog_limit_changes(tmp_path):
    p = sandbox(tmp_path)
    old = digest(p["out"])
    edit_json(p["catalog"], lambda d: signal(d, "hr")["limits"][0].update(hi=130))
    r = run("--check", *args(p))
    assert r.returncode == 1
    assert "stale" in (r.stdout + r.stderr)
    assert run(*args(p)).returncode == 0
    assert digest(p["out"]) != old
    assert "hi_x10: Some(1300)" in p["out"].read_text(encoding="utf-8")


def test_reorder_refused_without_version_bump(tmp_path):
    p = sandbox(tmp_path)

    def swap(d):
        d["signals"][0], d["signals"][1] = d["signals"][1], d["signals"][0]

    edit_json(p["list"], swap)
    r = run(*args(p))
    assert r.returncode != 0
    assert "table_version" in (r.stdout + r.stderr)
    # Raising table_version is the explicit, wire-visible way to renumber.
    edit_json(p["list"], lambda d: d.update(table_version=2))
    r = run(*args(p))
    assert r.returncode == 0, r.stdout + r.stderr
    assert "pub const TABLE_VERSION: u32 = 2;" in p["out"].read_text(encoding="utf-8")


def test_removal_refused_without_version_bump(tmp_path):
    p = sandbox(tmp_path)
    edit_json(p["list"], lambda d: d["signals"].pop())
    r = run(*args(p))
    assert r.returncode != 0
    assert "table_version" in (r.stdout + r.stderr)


def test_table_version_cannot_go_down(tmp_path):
    p = sandbox(tmp_path)
    edit_json(p["list"], lambda d: d.update(table_version=0))
    assert run(*args(p)).returncode != 0


def test_append_allowed(tmp_path):
    p = sandbox(tmp_path)
    old = json.loads(p["list"].read_text(encoding="utf-8"))["signals"]
    edit_json(p["list"], lambda d: d["signals"].append("temp_skin"))
    r = run(*args(p))
    assert r.returncode == 0, r.stdout + r.stderr
    text = p["out"].read_text(encoding="utf-8")
    assert "// signals: " + ",".join(old + ["temp_skin"]) in text
    assert "pub static SIGNALS: [SignalDef; 17]" in text


def test_unknown_and_placeholder_ids_rejected(tmp_path):
    p = sandbox(tmp_path)
    edit_json(p["list"], lambda d: d["signals"].append("no_such_signal"))
    r = run(*args(p))
    assert r.returncode != 0 and "no_such_signal" in (r.stdout + r.stderr)

    p = sandbox(tmp_path)
    edit_json(p["catalog"], lambda d: signal(d, "hr").update(placeholder=True))
    r = run(*args(p))
    assert r.returncode != 0 and "placeholder" in (r.stdout + r.stderr)


def test_too_many_numeric_values_rejected(tmp_path):
    p = sandbox(tmp_path)
    data = json.loads(p["catalog"].read_text(encoding="utf-8"))
    listed = set(json.loads(p["list"].read_text(encoding="utf-8"))["signals"])
    extra = [s["id"] for s in data["signals"] if s["kind"] == "numeric" and not s["placeholder"] and s["id"] not in listed][:8]
    assert len(extra) == 8
    edit_json(p["list"], lambda d: d["signals"].extend(extra))
    r = run(*args(p))
    assert r.returncode != 0 and "16" in (r.stdout + r.stderr)


def test_hard_bounds_read_when_present(tmp_path):
    p = sandbox(tmp_path)
    hard = {"lo_min": 30, "lo_max": 60.5, "hi_min": 100, "hi_max": 180, "can_disable": True}
    edit_json(p["catalog"], lambda d: signal(d, "hr")["limits"][0].update(hard=hard))
    assert run(*args(p)).returncode == 0
    text = p["out"].read_text(encoding="utf-8")
    assert "lo_min_x10: 300, lo_max_x10: 605, hi_min_x10: 1000, hi_max_x10: 1800, can_disable: true" in text


def test_hard_bounds_must_contain_the_default(tmp_path):
    p = sandbox(tmp_path)
    hard = {"lo_min": 60, "lo_max": 70, "hi_min": 100, "hi_max": 180, "can_disable": False}
    edit_json(p["catalog"], lambda d: signal(d, "hr")["limits"][0].update(hard=hard))
    r = run(*args(p))  # default lo 50 is outside 60..70
    assert r.returncode != 0 and "hard" in (r.stdout + r.stderr)


# Final review I-3: the digest must cover what the table contains, not only the
# catalog text, or two builds could agree on the digest and disagree on the wire.
def test_digest_covers_emitted_order_of_unit_alternatives(tmp_path):
    p = sandbox(tmp_path)
    kelvin = {"label": "K", "num": 1, "den": 1, "add_x10": 2732, "digits": 1}

    def add(d):
        d["quantities"]["temperature"]["alts"]["k"] = kelvin

    edit_json(p["units"], add)
    assert run(*args(p)).returncode == 0
    first = digest(p["out"])

    def swap(d):
        alts = d["quantities"]["temperature"]["alts"]
        d["quantities"]["temperature"]["alts"] = dict(reversed(list(alts.items())))

    edit_json(p["units"], swap)
    assert run(*args(p)).returncode != 0  # a renumbering: refused as it stands
    # Regenerated from scratch (as a second, independent build would be), the
    # same catalog text in the other order must not produce the same digest.
    p["out"].unlink()
    assert run(*args(p)).returncode == 0
    assert digest(p["out"]) != first  # alt index 1 now means something else


def test_bad_unit_conversion_rejected(tmp_path):
    for field, value in (("den", 0), ("den", -5), ("num", 1.5)):
        p = sandbox(tmp_path)

        def bad(d, field=field, value=value):
            d["quantities"]["temperature"]["alts"]["f"][field] = value

        edit_json(p["units"], bad)
        r = run(*args(p))
        assert r.returncode != 0 and field in (r.stdout + r.stderr), (field, value)


def test_unit_too_long_for_the_wire_rejected(tmp_path):
    p = sandbox(tmp_path)
    edit_json(p["catalog"], lambda d: signal(d, "hr").update(unit="beats/min"))  # 9 bytes
    r = run(*args(p))
    assert r.returncode != 0 and "beats/min" in (r.stdout + r.stderr)

    p = sandbox(tmp_path)

    def long_alt(d):
        d["quantities"]["temperature"]["alts"]["f"]["label"] = "Fahrenheit"

    edit_json(p["units"], long_alt)
    r = run(*args(p))
    assert r.returncode != 0 and "Fahrenheit" in (r.stdout + r.stderr)


# Final review I-5: the append-only rule must hold in CI and at commit time,
# not only when someone regenerates locally.  `--against <git ref>` compares
# with the table committed at that ref.


def git(repo, *argv):
    r = subprocess.run(
        ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.invalid", *argv],
        capture_output=True,
        text=True,
    )
    assert r.returncode == 0, r.stderr
    return r.stdout


def committed_sandbox(tmp_path):
    """A sandbox that is its own git repository with the table committed."""
    p = sandbox(tmp_path)
    git(tmp_path, "init", "-q")
    git(tmp_path, "add", "-A")
    git(tmp_path, "commit", "-q", "-m", "base")
    return p


def test_against_ref_passes_on_the_committed_tree():
    r = run("--check", "--against", "HEAD")
    assert r.returncode == 0, r.stdout + r.stderr


def test_against_ref_catches_reorder_hidden_by_deleting_the_output(tmp_path):
    p = committed_sandbox(tmp_path)

    def swap(d):
        d["signals"][0], d["signals"][1] = d["signals"][1], d["signals"][0]

    edit_json(p["list"], swap)
    p["out"].unlink()  # no local file, so plain regeneration has nothing to compare with
    assert run(*args(p)).returncode == 0
    assert run("--check", *args(p)).returncode == 0  # fresh and self-consistent
    r = run("--check", "--against", "HEAD", *args(p))
    assert r.returncode != 0
    assert "append-only" in (r.stdout + r.stderr)


def test_against_ref_allows_append_and_value_changes(tmp_path):
    p = committed_sandbox(tmp_path)
    edit_json(p["list"], lambda d: d["signals"].append("temp_skin"))
    edit_json(p["catalog"], lambda d: signal(d, "hr")["limits"][0].update(hi=130))
    assert run(*args(p)).returncode == 0
    r = run("--check", "--against", "HEAD", *args(p))
    assert r.returncode == 0, r.stdout + r.stderr


def test_against_ref_allows_renumber_with_version_bump(tmp_path):
    p = committed_sandbox(tmp_path)

    def swap_and_bump(d):
        d["signals"][0], d["signals"][1] = d["signals"][1], d["signals"][0]
        d["table_version"] = 2

    edit_json(p["list"], swap_and_bump)
    assert run(*args(p)).returncode == 0
    r = run("--check", "--against", "HEAD", *args(p))
    assert r.returncode == 0, r.stdout + r.stderr


def test_part_order_is_protected(tmp_path):
    # NumericEntry.part and a limit's part are indices into this list.
    p = committed_sandbox(tmp_path)
    edit_json(p["catalog"], lambda d: signal(d, "nibp").update(parts=["dia", "sys", "map"]))
    r = run(*args(p))
    assert r.returncode != 0
    assert "nibp" in (r.stdout + r.stderr)
    p["out"].unlink()
    assert run(*args(p)).returncode == 0
    assert run("--check", "--against", "HEAD", *args(p)).returncode != 0


def test_unit_alternative_and_quantity_order_is_protected(tmp_path):
    # A SETTING_UNIT entry names a quantity and an alternative by index.
    p = sandbox(tmp_path)
    kelvin = {"label": "K", "num": 1, "den": 1, "add_x10": 2732, "digits": 1}

    def add(d):
        d["quantities"]["temperature"]["alts"]["k"] = kelvin

    edit_json(p["units"], add)
    assert run(*args(p)).returncode == 0
    git(tmp_path, "init", "-q")
    git(tmp_path, "add", "-A")
    git(tmp_path, "commit", "-q", "-m", "base")

    def swap(d):
        alts = d["quantities"]["temperature"]["alts"]
        d["quantities"]["temperature"]["alts"] = dict(reversed(list(alts.items())))

    edit_json(p["units"], swap)
    r = run(*args(p))
    assert r.returncode != 0 and "temperature" in (r.stdout + r.stderr)

    # Quantity order follows first use in the signal list: appending is fine.
    p2 = committed_sandbox(tmp_path / "q")
    edit_json(p2["list"], lambda d: d["signals"].append("temp_skin"))
    assert run(*args(p2)).returncode == 0
    assert run("--check", "--against", "HEAD", *args(p2)).returncode == 0


def test_against_ref_without_a_table_there_is_fine(tmp_path):
    p = sandbox(tmp_path)
    out = p["out"].read_text(encoding="utf-8")
    p["out"].unlink()
    git(tmp_path, "init", "-q")
    git(tmp_path, "add", "-A")
    git(tmp_path, "commit", "-q", "-m", "before the table existed")
    p["out"].write_text(out, encoding="utf-8")
    r = run("--check", "--against", "HEAD", *args(p))
    assert r.returncode == 0, r.stdout + r.stderr


def test_against_unknown_ref_is_an_error(tmp_path):
    p = committed_sandbox(tmp_path)
    r = run("--check", "--against", "no-such-ref", *args(p))
    assert r.returncode != 0
    assert "no-such-ref" in (r.stdout + r.stderr)


# Alarm core (2026-11-17): the clinical block.


def clinical(d):
    return d["clinical"]


def test_clinical_block_is_emitted_unsigned():
    text = OUT.read_text(encoding="utf-8")
    assert "pub const CLINICAL_SIGNOFF: bool = false;" in text
    assert "asystole_ms: 4000" in text
    assert "pub static TABLE: Table" in text


def test_clinical_signoff_must_be_null_or_complete(tmp_path):
    p = sandbox(tmp_path)
    edit_json(p["list"], lambda d: clinical(d).update(signoff=True))
    assert run(*args(p)).returncode != 0

    p = sandbox(tmp_path)
    edit_json(p["list"], lambda d: clinical(d).update(signoff={"signer": "A. Clinician, MD"}))
    assert run(*args(p)).returncode != 0  # no date

    p = sandbox(tmp_path)
    edit_json(p["list"], lambda d: clinical(d).update(signoff={"signer": "A. Clinician, MD", "date": "2026-12-01"}))
    assert run(*args(p)).returncode == 0
    assert "pub const CLINICAL_SIGNOFF: bool = true;" in p["out"].read_text(encoding="utf-8")


def test_clinical_block_is_validated(tmp_path):
    def bad(change):
        p = sandbox(tmp_path)
        edit_json(p["list"], change)
        r = run(*args(p))
        assert r.returncode != 0, r.stdout
        return r.stdout + r.stderr

    assert "tech" in bad(lambda d: clinical(d)["tech"].pop())  # a code is missing
    assert "tech" in bad(lambda d: clinical(d)["tech"].append(dict(clinical(d)["tech"][0])))  # a code twice
    assert "beat_source" in bad(lambda d: clinical(d).update(beat_source="no_such"))
    assert "required_numerics" in bad(lambda d: clinical(d).update(required_numerics=["hr", "pleth"]))  # a wave
    assert "asystole_ms" in bad(lambda d: clinical(d).update(asystole_ms=0))
    assert "asystole_ms" in bad(lambda d: clinical(d).pop("asystole_ms"))
    assert "text" in bad(lambda d: clinical(d)["apnea"].update(text="A" * 33))
    assert "prio" in bad(lambda d: clinical(d)["apnea"].update(prio="urgent"))
    assert "clinical" in bad(lambda d: d.pop("clinical"))


def test_clinical_values_are_in_the_digest(tmp_path):
    p = sandbox(tmp_path)
    first = digest(p["out"])
    edit_json(p["list"], lambda d: clinical(d).update(asystole_ms=5000))
    assert run(*args(p)).returncode == 0
    assert digest(p["out"]) != first


# Final review: the alarm core has fixed capacities; a table beyond them would
# have limits that are never evaluated.
def test_table_must_fit_the_alarm_core(tmp_path):
    p = sandbox(tmp_path)
    many = [{"lo": 10 + i, "hi": 500 + i, "prio": "med"} for i in range(40)]
    edit_json(p["catalog"], lambda d: signal(d, "hr").update(limits=many))
    r = run(*args(p))
    assert r.returncode != 0 and "32" in (r.stdout + r.stderr)

    p = sandbox(tmp_path)
    edit_json(p["catalog"], lambda d: signal(d, "nibp").update(parts=["sys", "dia", "map", "pp"]))
    r = run("--check", *args(p))
    assert r.returncode != 0 and "parts" in (r.stdout + r.stderr)
