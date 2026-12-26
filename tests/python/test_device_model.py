"""tools/device_model.py: rows, model and comparison (2026-12-26)."""

import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "tools"))

import device_model as dm  # noqa: E402

# The same line as `device_row_text_matches_the_host_reader` in
# tests/world_model_tests.rs.
KERNEL_ROW = ("D1 ms=3000 ev=change | peer(ieee11073).received=9 "
              "peer(ieee11073).state=connected sensor.state=none")


def row(ms, ev, sensor, gap=5, received=0):
    return (f"D1 ms={ms} ev={ev} | os.heap_used_mb=40 os.pump_gap_ms={gap} "
            f"peer(hl7).received={received} sensor.state={sensor}\n")


def write(tmp_path, name, *rows):
    p = tmp_path / name
    p.write_text("".join(rows))
    return str(p)


def test_reads_the_kernel_row():
    r = dm.parse_row(KERNEL_ROW)
    assert r["ms"] == 3000 and r["facts"]["peer(ieee11073).state"] == "connected"


def test_changes_durations_and_rates(tmp_path):
    log = write(tmp_path, "a.log", "console noise\n", row(0, "start", "confirmed"),
                row(10_000, "change", "silent", gap=80, received=5),
                row(14_000, "change", "confirmed"), row(74_000, "beat", "confirmed"))
    seqs, bad = dm.read_sequences([log])
    assert bad == 0 and len(seqs) == 1
    m = dm.build(seqs)
    t = {(x["from"], x["to"]): x for x in m["transitions"]}
    # Already confirmed at the first row: how long is not known.
    assert t[("confirmed", "silent")]["lasted_ms_p50"] is None
    assert t[("silent", "confirmed")]["lasted_ms_p50"] == 4_000
    # The interval's figures belong to the state it was spent in.
    c = {x["state"]: x for x in m["contexts"]}["sensor.state=confirmed"]
    assert c["gap_ms_max"] == 80
    assert c["items_per_min"] == round(5 * 60000 / 70000, 2)


def test_nothing_is_concluded_across_a_restart_or_a_damaged_row(tmp_path):
    a = write(tmp_path, "a.log", row(0, "start", "none"), row(5, "start", "confirmed"))
    b = write(tmp_path, "b.log", row(0, "start", "none"), "D1 ms=x ev=change | a=b\n",
              row(9, "change", "confirmed"))
    seqs, bad = dm.read_sequences([a, b])
    assert bad == 1 and dm.build(seqs)["transitions"] == []


def test_check_names_what_is_new(tmp_path):
    base = [row(i * 1000, "start" if i == 0 else "beat", "confirmed") for i in range(30)]
    m = dm.build(dm.read_sequences([write(tmp_path, "a.log", *base)])[0])
    assert dm.check(m, dm.read_sequences([write(tmp_path, "b.log", *base)])[0]) == []
    odd = write(tmp_path, "c.log", row(0, "start", "confirmed"),
                row(1000, "beat", "confirmed", gap=900), row(2000, "change", "silent"))
    found = dm.check(m, dm.read_sequences([odd])[0])
    assert any(f.startswith("new change: sensor.state: confirmed -> silent") for f in found)
    assert any(f.startswith("longer pause: 900 ms") for f in found)
