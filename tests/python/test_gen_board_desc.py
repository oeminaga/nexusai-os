"""Board table generator (tools/gen_board_desc.py, 2026-12-16).

Host-only pytest file.  The tool runs as a subprocess, against the committed
tree for the clean `--check` and against temp copies (`--root`) for every
tampering case, so the committed tree is never touched.
"""

from __future__ import annotations

import json
import pathlib
import shutil
import struct
import subprocess
import sys

import pytest

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "gen_board_desc.py"
sys.path.insert(0, str(REPO / "tools"))
import gen_board_desc as gbd  # noqa: E402


def run(*args):
    return subprocess.run(
        [sys.executable, str(TOOL), *map(str, args)],
        capture_output=True,
        text=True,
        cwd=REPO,
    )


@pytest.fixture
def tree(tmp_path):
    """Copy of assets/boards + src/boards (the tool's whole input/output)."""
    shutil.copytree(REPO / "assets" / "boards", tmp_path / "assets" / "boards")
    shutil.copytree(REPO / "src" / "boards", tmp_path / "src" / "boards")
    return tmp_path


def test_committed_tables_are_fresh():
    r = run("--check")
    assert r.returncode == 0, r.stderr
    assert "board tables match their DTBs" in r.stdout


def test_regeneration_is_byte_identical(tree):
    before = {p.name: p.read_bytes() for p in (tree / "src" / "boards").glob("*.rs")}
    r = run("--root", tree)
    assert r.returncode == 0, r.stderr
    after = {p.name: p.read_bytes() for p in (tree / "src" / "boards").glob("*.rs")}
    assert before == after


def test_hand_edit_of_a_generated_table_fails(tree):
    out = tree / "src" / "boards" / "orangepi_5b.rs"
    out.write_text(out.read_text().replace("addr: 0x10,", "addr: 0x11,"))
    r = run("--check", "--root", tree)
    assert r.returncode == 1
    assert "orangepi_5b.rs is stale" in r.stderr


def test_changed_dtb_fails(tree):
    dtb = tree / "assets" / "boards" / "rk3588-orangepi-5-plus.dtb"
    # Any byte change alters the sha256 the table header carries.
    dtb.write_bytes(dtb.read_bytes() + b"\0")
    r = run("--check", "--root", tree)
    assert r.returncode == 1
    assert "orangepi_5_plus.rs is stale" in r.stderr


def test_mod_rs_must_declare_generated_modules_unformatted(tree):
    mod = tree / "src" / "boards" / "mod.rs"
    mod.write_text(mod.read_text().replace("#[rustfmt::skip]\npub mod orangepi_5_ultra;", "pub mod orangepi_5_ultra;"))
    r = run("--check", "--root", tree)
    assert r.returncode == 1
    assert "orangepi_5_ultra" in r.stderr


def _supplement(tree, board, entry):
    path = tree / "assets" / "boards" / "supplements.json"
    data = json.loads(path.read_text())
    data.setdefault(board, []).append(entry)
    path.write_text(json.dumps(data))


def test_supplement_already_in_the_dtb_is_refused(tree):
    # pcie3x4's reset-gpios IS in the 5 Plus DTB (GPIO4_B6, ACTIVE_HIGH).
    _supplement(tree, "rk3588-orangepi-5-plus", {
        "node": "/pcie@fe150000", "property": "reset-gpios",
        "value": "gpio4 RK_PB6 GPIO_ACTIVE_HIGH", "source": "test"})
    r = run("--check", "--root", tree)
    assert r.returncode == 1
    assert "now in the DTB itself" in r.stderr


def test_supplement_contradicting_the_dtb_is_refused(tree):
    _supplement(tree, "rk3588-orangepi-5-plus", {
        "node": "/pcie@fe150000", "property": "reset-gpios",
        "value": "gpio4 RK_PB6 GPIO_ACTIVE_LOW", "source": "test"})
    r = run("--check", "--root", tree)
    assert r.returncode == 1
    assert "contradicts the DTB" in r.stderr


def test_supplement_without_source_is_refused(tree):
    _supplement(tree, "rk3588-orangepi-5-ultra", {
        "node": "/hdmi@fdea0000", "property": "frl-enable-gpios",
        "value": "gpio4 RK_PB2 GPIO_ACTIVE_LOW", "source": ""})
    r = run("--check", "--root", tree)
    assert r.returncode == 1
    assert "without 'source'" in r.stderr


def test_bad_fdt_is_refused():
    with pytest.raises(gbd.DtError):
        gbd.Fdt(b"\0" * 64)


def _mini_fdt():
    """A tiny FDT: one GPIO bank, an active-low regulator-fixed (no
    enable-active-high, specifier flag ACTIVE_HIGH) and an i2c device."""
    strings = bytearray()
    offs = {}

    def s(name):
        if name not in offs:
            offs[name] = len(strings)
            strings.extend(name.encode() + b"\0")
        return offs[name]

    st = bytearray()

    def tok(t, payload=b""):
        st.extend(struct.pack(">I", t) + payload)
        while len(st) % 4:
            st.append(0)

    def begin(name):
        tok(1, name.encode() + b"\0")

    def prop(name, value):
        st.extend(struct.pack(">III", 3, len(value), s(name)) + value)
        while len(st) % 4:
            st.append(0)

    def cells(*v):
        return struct.pack(f">{len(v)}I", *v)

    begin("")
    prop("#address-cells", cells(1))
    prop("#size-cells", cells(1))
    begin("aliases")
    prop("gpio3", b"/gpio@fec40000\0")
    prop("i2c6", b"/i2c@fec80000\0")
    tok(2)
    begin("gpio@fec40000")
    prop("reg", cells(0xFEC40000, 0x100))
    prop("gpio-controller", b"")
    prop("phandle", cells(7))
    tok(2)
    begin("reg-eth")
    prop("compatible", b"regulator-fixed\0")
    prop("gpios", cells(7, 12, 0))  # flag ACTIVE_HIGH, but no enable-active-high
    prop("regulator-name", b"vcc_test\0")
    prop("startup-delay-us", cells(1234))
    prop("phandle", cells(8))
    tok(2)
    begin("i2c@fec80000")
    prop("#address-cells", cells(1))
    prop("#size-cells", cells(0))
    prop("reg", cells(0xFEC80000, 0x1000))
    begin("dev@22")
    prop("reg", cells(0x22))
    prop("vbus-supply", cells(8))
    tok(2)
    tok(2)
    tok(2)
    tok(9)
    off_struct = 40
    off_strings = off_struct + len(st)
    total = off_strings + len(strings)
    hdr = struct.pack(">10I", 0xD00DFEED, total, off_struct, off_strings, 40, 17, 16, 0, len(strings), len(st))
    return hdr + bytes(st) + bytes(strings)


def test_regulator_polarity_follows_enable_active_high_only():
    fdt = gbd.Fdt(_mini_fdt())
    d = gbd.Desc(fdt, [], "mini.dtb")
    dev = fdt.by_path["/i2c@fec80000/dev@22"]
    r = d.regulator(dev, "vbus-supply")
    # Linux of_gpio_flags_quirks: no `enable-active-high` = active low,
    # whatever the specifier flag says.
    assert r["gpio"] == {"bank": 3, "pin": 12, "active_low": True, "note": None}
    assert (r["name"], r["startup_us"]) == ("vcc_test", 1234)
    assert d.i2c_dev(dev)["bus"] == 6 and d.i2c_dev(dev)["addr"] == 0x22
