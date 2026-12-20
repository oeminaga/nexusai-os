#!/usr/bin/env python3
"""Lint NXUI GUI documents on the host (2026-11-03).

NXUI is the indentation language for NexusAI GUIs (reference:
docs/gui/nxui.md).  The AUTHORITY is the kernel parser and validator in
src/kernel/ui_markup.rs; this file mirrors it check-for-check, in the same
order, so that the first error reported here is the first error the device
would report.  The parity gate is the shared corpus tests/fixtures/nxui/
(valid/ must pass; each invalid/ file names its expected `(line, code)` in a
`// expect:` header), run by tests/python/test_nxui_check.py here and by
`fixture_corpus_matches_expectations` in tests/nxui_tests.rs on the kernel
side.  Change both files and the corpus together.

Why a host mirror at all: GUI templates ship as data in the agentic seed
(.agents/nexusai/gui_templates/, phase 3 of
docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md), and a template
the device would reject must fail the image build, not the first boot.

All lengths are UTF-8 BYTE counts, as on the device.

Usage: nxui_check.py FILE...   exit 0 when every file is clean, 2 otherwise,
printing one `path: line N: code: detail` line per bad file.
Stdlib only.
"""
from __future__ import annotations

import sys

MAX_SOURCE_BYTES = 16384
MAX_LINE_BYTES = 512
MAX_NODES = 128
MAX_DEPTH = 8
MAX_TEXT_BYTES = 64
MAX_TEXTAREA_BYTES = 512
MAX_BARCODE_BYTES = 256

KINDS = (
    "window col row grid panel scroll label heading input textarea button toggle "
    "check select list progress gauge metric table clock timer spacer canvas barcode "
    "wave vital vital_group alarm_bar "
    "trend trend_table events case_timer nibp_cycle infusion fluid_balance bed_grid "
    "wave_stack twelve_lead strip spectrogram loop scatter histogram bar_range delta "
    "state results state_timeline timeline event_counter "
    "image cine mmode caliper annotate thumbs video mar_grid view3d camera"
).split()
CONTAINERS = {"window", "col", "row", "grid", "panel", "scroll"}
ID_KINDS = set(
    "input textarea button toggle check select list progress gauge metric table timer canvas "
    "barcode wave vital vital_group trend trend_table events case_timer nibp_cycle infusion "
    "fluid_balance bed_grid wave_stack twelve_lead strip spectrogram loop scatter histogram "
    "bar_range delta state results state_timeline timeline event_counter "
    "image cine mmode caliper annotate thumbs video mar_grid view3d camera".split()
)
SIGNAL_KINDS = {
    "wave", "vital", "vital_group", "trend", "trend_table", "infusion",
    "wave_stack", "twelve_lead", "strip", "spectrogram", "loop", "scatter",
    "histogram", "bar_range", "delta", "state", "results", "state_timeline",
    "image", "cine", "mmode", "caliper", "thumbs", "video",
}
MAX_SIGNAL_LIST = 6
# Phase 3: montage kinds take up to 12 signals (a 12-lead).
MAX_SIGNAL_LIST_WIDE = 12
TREND_WINDOWS = ("15m", "1h", "4h", "8h", "24h")
TREND_INTERVALS = ("1m", "5m", "15m")
DEFAULT_HANDLER_KINDS = {"button", "toggle", "check", "select"}

LOWER = set("abcdefghijklmnopqrstuvwxyz")
DIGITS = set("0123456789")
ALNUM = LOWER | DIGITS | set("ABCDEFGHIJKLMNOPQRSTUVWXYZ")
WORD = ALNUM | set("_.:/+-{}=")

SIZES = ("s", "m", "l")
ACCENTS = ("blue", "green", "red", "amber", "gray")
NUM = ("int", -99999, 99999)
WAVE_SPEEDS = ("50", "25", "12.5", "6.25")
WAVE_SCALES = ("auto", "5", "10", "20")
# Identical to `medical.colors` in tools/agentic_schema.json and ui_markup.rs.
CLINICAL_COLORS = ("ecg", "spo2", "art", "pap", "cvp", "co2", "resp", "temp", "eeg", "gray")

ALIGNS = ("left", "center", "right")
COMMON = {
    "size": ("enum", SIZES),
    "accent": ("enum", ACCENTS),
    "align": ("enum", ALIGNS),
    # Font library (2026-11-28): a family name, syntax only (ui_markup.rs
    # `valid_font_name`); an uninstalled family draws in the builtin font.
    "font": ("font",),
}
CONTAINER = {"gap": ("int", 0, 64)}

# kind -> (attrs, required); mirrors ui_markup::schema.
SCHEMA: dict[str, tuple[dict[str, tuple], tuple[str, ...]]] = {
    "input": (
        {
            "kind": ("enum", ("text", "number", "password")),
            "max": ("int", 1, 512),
            "value": ("text", MAX_TEXT_BYTES),
            "on": ("handler",),
        },
        (),
    ),
    "textarea": (
        {
            "max": ("int", 1, 512),
            "rows": ("int", 1, 20),
            "value": ("text", MAX_TEXTAREA_BYTES),
        },
        (),
    ),
    "button": ({"on": ("handler",)}, ()),
    "toggle": ({"on": ("handler",), "value": ("enum", ("on", "off"))}, ()),
    "check": ({"on": ("handler",), "value": ("enum", ("on", "off"))}, ()),
    "select": ({"options": ("list",), "value": ("option",), "on": ("handler",)}, ("options",)),
    "table": ({"cols": ("list",), "rows": ("int", 1, 20)}, ("cols",)),
    "list": ({"src": ("path",), "rows": ("int", 1, 20)}, ()),
    "progress": ({"value": ("int", 0, 100), "seconds": ("int", 1, 86400)}, ()),
    "gauge": ({"unit": ("text", 8), "min": NUM, "max": NUM, "warn": NUM, "value": NUM}, ()),
    "metric": ({"unit": ("text", 8), "min": NUM, "max": NUM, "warn": NUM, "value": NUM}, ()),
    "grid": ({"cols": ("int", 1, 8)}, ("cols",)),
    "clock": ({"interval": ("int", 100, 60000)}, ()),
    "timer": ({"seconds": ("int", 1, 86400), "mode": ("enum", ("down", "up")), "on": ("handler",)}, ()),
    "canvas": ({"h": ("int", 16, 1080), "on": ("pyhandler",)}, ("h",)),
    "barcode": (
        {
            "format": ("enum", ("qr", "code128", "ean13", "upca", "datamatrix")),
            "value": ("text", MAX_BARCODE_BYTES),
            "h": ("int", 32, 1080),
        },
        (),
    ),
    "wave": (
        {
            "src": ("signal",),
            "speed": ("enum", WAVE_SPEEDS),
            "scale": ("enum", WAVE_SCALES),
            "color": ("enum", CLINICAL_COLORS),
            "label": ("text", 16),
            "h": ("int", 32, 600),
        },
        ("src",),
    ),
    "vital": (
        {
            "src": ("signal",),
            "lo": NUM,
            "hi": NUM,
            "digits": ("int", 0, 1),
            "color": ("enum", CLINICAL_COLORS),
            "label": ("text", 16),
        },
        ("src",),
    ),
    "vital_group": (
        {
            "src": ("signal",),
            "layout": ("enum", ("bp", "pair", "triple")),
            "color": ("enum", CLINICAL_COLORS),
            "label": ("text", 16),
        },
        ("src",),
    ),
    "trend": (
        {
            "src": ("signal",),
            "window": ("enum", TREND_WINDOWS),
            "lo": NUM,
            "hi": NUM,
            "color": ("enum", CLINICAL_COLORS),
            "label": ("text", 16),
            "h": ("int", 48, 600),
        },
        ("src",),
    ),
    "trend_table": (
        {
            "src": ("signallist",),
            "interval": ("enum", TREND_INTERVALS),
            "rows": ("int", 1, 20),
        },
        ("src",),
    ),
    "events": ({"options": ("list",), "on": ("handler",)}, ("options",)),
    "case_timer": (
        {
            "kind": ("enum", ("case", "tourniquet", "redose")),
            "seconds": ("int", 60, 86400),
            "label": ("text", 16),
            "bed": ("int", 0, 8),
        },
        (),
    ),
    "nibp_cycle": ({"src": ("signal",), "bed": ("int", 0, 8)}, ()),
    "infusion": ({"src": ("signal",), "label": ("text", 24)}, ("src",)),
    "fluid_balance": ({"src": ("signallist",), "label": ("text", 16)}, ("src",)),
    "bed_grid": (
        {
            "beds": ("int", 1, 8),
            "cols": ("int", 1, 4),
            "mode": ("enum", ("vitals", "case")),
        },
        ("beds",),
    ),
    # Phase 3 (2026-11-05); mirrors ui_markup::schema.
    "wave_stack": (
        {
            "src": ("signallistwide",),
            "channels": ("list",),
            "speed": ("enum", WAVE_SPEEDS),
            "sensitivity": ("int", 1, 20),
            "color": ("enum", CLINICAL_COLORS),
            "label": ("text", 16),
            "h": ("int", 64, 600),
        },
        ("src",),
    ),
    "twelve_lead": (
        {
            "src": ("signallistwide",),
            "speed": ("enum", WAVE_SPEEDS),
            "scale": ("enum", WAVE_SCALES),
            "label": ("text", 16),
            "h": ("int", 64, 600),
        },
        ("src",),
    ),
    "strip": (
        {
            "src": ("signal",),
            "seconds": ("int", 1, 30),
            "color": ("enum", CLINICAL_COLORS),
            "label": ("text", 16),
            "h": ("int", 32, 600),
        },
        ("src",),
    ),
    "spectrogram": (
        {
            "src": ("signal",),
            "fmax": ("int", 4, 100),
            "palette": ("enum", ("gray", "heat")),
            "label": ("text", 16),
            "h": ("int", 48, 600),
        },
        ("src",),
    ),
    "loop": (
        {
            "src": ("signallistwide",),
            "xlabel": ("text", 8),
            "ylabel": ("text", 8),
            "label": ("text", 16),
            "h": ("int", 64, 600),
        },
        ("src",),
    ),
    "scatter": (
        {
            "x": ("signal",),
            "y": ("signal",),
            "window": ("enum", TREND_WINDOWS),
            "label": ("text", 16),
            "h": ("int", 48, 600),
        },
        ("x", "y"),
    ),
    "histogram": (
        {
            "src": ("signal",),
            "bins": ("int", 4, 20),
            "window": ("enum", TREND_WINDOWS),
            "label": ("text", 16),
            "h": ("int", 48, 600),
        },
        ("src",),
    ),
    "bar_range": (
        {
            "src": ("signal",),
            "lo": NUM,
            "hi": NUM,
            "target_lo": NUM,
            "target_hi": NUM,
            "color": ("enum", CLINICAL_COLORS),
            "label": ("text", 16),
        },
        ("src",),
    ),
    "delta": (
        {
            "src": ("signal",),
            "baseline": ("text", 8),
            "window": ("enum", TREND_WINDOWS),
            "color": ("enum", CLINICAL_COLORS),
            "label": ("text", 16),
        },
        ("src",),
    ),
    "state": ({"src": ("signal",), "label": ("text", 16)}, ("src",)),
    "results": (
        {"src": ("signal",), "rows": ("int", 1, 20), "label": ("text", 16)},
        ("src",),
    ),
    "state_timeline": (
        {
            "src": ("signal",),
            "window": ("enum", TREND_WINDOWS),
            "label": ("text", 16),
            "h": ("int", 32, 200),
        },
        ("src",),
    ),
    "timeline": ({"window": ("enum", TREND_WINDOWS), "h": ("int", 32, 200)}, ()),
    "event_counter": (
        {"options": ("list",), "window": ("enum", TREND_WINDOWS)},
        ("options",),
    ),
    # Phase 4 (2026-11-05); mirrors ui_markup::schema.
    "image": (
        {"src": ("signal",), "label": ("text", 16), "h": ("int", 64, 600), "palette": ("enum", ("gray", "gi", "uro", "gastro", "colon", "cysto", "turbt", "turp")), "ai": ("enum", ("off", "on"))},
        ("src",),
    ),
    "cine": (
        {"src": ("signal",), "fps": ("int", 1, 30), "label": ("text", 16), "h": ("int", 64, 600), "palette": ("enum", ("gray", "gi", "uro", "gastro", "colon", "cysto", "turbt", "turp")), "ai": ("enum", ("off", "on"))},
        ("src",),
    ),
    "mmode": (
        {
            "src": ("signal",),
            "line": ("int", 0, 100),
            "speed": ("enum", WAVE_SPEEDS),
            "label": ("text", 16),
            "h": ("int", 64, 600),
        },
        ("src",),
    ),
    "caliper": (
        {
            "src": ("signal",),
            "kind": ("enum", ("distance", "area", "ellipse")),
            "x1": ("int", 0, 100), "y1": ("int", 0, 100),
            "x2": ("int", 0, 100), "y2": ("int", 0, 100),
            "unit": ("text", 8), "label": ("text", 16), "h": ("int", 64, 600),
        },
        ("src",),
    ),
    "annotate": (
        {"target": ("text", 24), "note": ("text", 48)},
        ("target", "note"),
    ),
    "thumbs": (
        {"src": ("signal",), "cols": ("int", 2, 6), "label": ("text", 16), "h": ("int", 64, 600), "palette": ("enum", ("gray", "gi", "uro", "gastro", "colon", "cysto", "turbt", "turp")), "ai": ("enum", ("off", "on"))},
        ("src",),
    ),
    # AI layers (2026-12-09): mirrors ui_markup's Rule::Ai* checks.
    "video": (
        {"src": ("signal",), "fit": ("enum", ("contain", "cover")), "label": ("ailabel",), "h": ("int", 64, 600), "palette": ("enum", ("gray", "gi", "uro", "gastro", "colon", "cysto", "turbt", "turp")), "ai": ("aitasks",), "mask": ("aimask",), "text": ("aitext",), "classes": ("aiclasses",), "segclasses": ("aisegclasses",)},
        ("src",),
    ),
    "mar_grid": (
        {"options": ("list",), "hours": ("int", 1, 24)},
        ("options",),
    ),
    # 3D model view (2026-11-28); mirrors ui_markup's `Kind::View3d` schema.
    "view3d": (
        {
            "model": ("enum", ("cube", "pyramid", "sphere", "cylinder", "cone", "torus", "bladder", "colon")),
            "h": ("int", 64, 1080),
            "yaw": ("int", -360, 360),
            "pitch": ("int", -90, 90),
            "zoom": ("int", 25, 400),
            "spin": ("enum", ("on", "off")),
            "style": ("enum", ("solid", "wire")),
        },
        (),
    ),
    # Camera pixels (2026-11-30); mirrors ui_markup's `Kind::Camera` schema.
    "camera": (
        {
            "h": ("int", 64, 2160),
            "fit": ("enum", ("contain", "cover")),
            "mirror": ("enum", ("on", "off")),
            # 2026-12-18: the kernel shows the open camera itself.
            "src": ("enum", ("live", "hdmi")),
            # Length only, like the kernel parser; the engine checks shapes.
            "overlay": ("text", 1024),
            # The picture over the whole screen (ui_layout::full_camera).
            "full": ("enum", ("on", "off")),
        },
        (),
    ),
}


class NxuiError(Exception):
    def __init__(self, line: int, code: str, detail: str = "") -> None:
        super().__init__(f"line {line}: {code}: {detail}")
        self.line, self.code, self.detail = line, code, detail


def blen(s: str) -> int:
    return len(s.encode("utf-8"))


def valid_ident_id(s: str) -> bool:
    return 0 < len(s) <= 24 and s[0] in LOWER and all(c in LOWER or c in DIGITS or c == "_" for c in s)


def valid_py_ident(s: str) -> bool:
    return (
        0 < len(s) <= 24
        and (s[0] in LOWER or s[0] == "_")
        and all(c in LOWER or c in DIGITS or c == "_" for c in s)
    )


def valid_fs_path(p: str) -> bool:
    rooted = p.startswith("/var/") or p.startswith("/rec/") or p.startswith("/sandbox/")
    return (
        rooted
        and p.endswith(".txt")
        and 10 <= blen(p) <= 64
        and ".." not in p
        and all(ord(c) >= 0x20 and ord(c) != 0x7F for c in p)
    )


def list_items(v: str) -> list[str] | None:
    out: list[str] = []
    for item in v.split(","):
        item = item.strip(" ")
        if not item or blen(item) > 24 or len(out) == 8:
            return None
        out.append(item)
    return out


def valid_signal(s: str) -> bool:
    bed, dot, sig = s.partition(".")
    if dot:
        return valid_ident_id(bed) and valid_ident_id(sig)
    return valid_ident_id(s)


def slug(text: str) -> str:
    out = ""
    gap = False
    for b in text.encode("utf-8"):
        c = chr(b)
        if b < 0x80 and c in ALNUM:
            if gap and out:
                out += "_"
            gap = False
            out += c.lower()
        else:
            gap = True

    def fit(s: str) -> str:
        return s[:24].rstrip("_")

    out = fit(out)
    if out and out[0] in DIGITS:
        out = fit("n" + out)
    return out


def parse_int(v: str) -> int | None:
    digits = v[1:] if v.startswith("-") else v
    if not digits or len(digits) > 6 or not all(c in DIGITS for c in digits):
        return None
    return int(v)


# Kinds `ui_markup::is_medical_kind` classifies as NOT medical; any other
# kind makes the window medical (drawn in Edge Neo, no speech actions).
GENERIC_KINDS = frozenset((
    "window", "col", "row", "grid", "panel", "scroll", "label", "heading",
    "input", "textarea", "button", "toggle", "check", "select", "list",
    "progress", "gauge", "metric", "table", "clock", "timer", "spacer",
    "canvas", "barcode", "view3d", "camera",
))


def parse_handler(v: str) -> tuple[str, str]:
    """(kind, arg) or raise ValueError(code)."""
    for prefix, kind in (("save:", "save"), ("append:", "append")):
        if v.startswith(prefix):
            path = v[len(prefix):]
            if not valid_fs_path(path):
                raise ValueError("bad-path")
            return kind, path
    if v.startswith("set:"):
        target, sep, text = v[4:].partition(":")
        if not sep or not valid_ident_id(target) or not text:
            raise ValueError("bad-set")
        return "set", target + ":" + text
    if v.startswith("say:"):
        if len(v) == 4:
            raise ValueError("bad-say")
        return "say", v[4:]
    if v.startswith("listen:"):
        if not valid_ident_id(v[7:]):
            raise ValueError("bad-listen")
        return "listen", v[7:]
    if v in ("quit", "clear", "export", "medconfig", "medreset", "usbsignin", "usbstop"):
        return v, ""
    if valid_py_ident(v):
        return "python", v
    raise ValueError("bad-handler")


# ── tokenizer (mirrors ui_markup::tokenize) ────────────────────────────────


def _token_end(s: str, at: int) -> int:
    p = s.find(" ", at)
    return len(s) if p < 0 else p


def _read_string(s: str, at: int, line: int) -> tuple[str, int]:
    out = []
    i = at + 1
    while i < len(s):
        c = s[i]
        if c == '"':
            return "".join(out), i + 1
        if c == "\\":
            nxt = s[i + 1] if i + 1 < len(s) else ""
            if nxt in ('"', "\\") and nxt:
                out.append(nxt)
                i += 2
                continue
            raise NxuiError(line, "bad-escape", s[i:])
        out.append(c)
        i += 1
    raise NxuiError(line, "unterminated-string", s[at:])


def _tokenize(s: str, line: int) -> dict:
    end = _token_end(s, 0)
    kind = s[:end]
    if kind not in KINDS:
        raise NxuiError(line, "unknown-type", kind)
    tok = {"kind": kind, "id": "", "text": None, "attrs": []}
    stage = 0
    i = end
    while True:
        while i < len(s) and s[i] == " ":
            i += 1
        if i >= len(s):
            return tok
        if s[i] == "#" and stage == 0:
            end = _token_end(s, i)
            ident = s[i + 1:end]
            if not valid_ident_id(ident):
                raise NxuiError(line, "bad-id", s[i:end])
            tok["id"] = ident
            stage = 1
            i = end
        elif s[i] == '"':
            if stage > 1:
                raise NxuiError(line, "bad-token", s[i:])
            text, nxt = _read_string(s, i, line)
            if nxt < len(s) and s[nxt] != " ":
                raise NxuiError(line, "bad-token", s[i:])
            tok["text"] = text
            stage = 2
            i = nxt
        else:
            # Keys: lowercase letters, digits and `_` (phase 3, 2026-11-05).
            k = i
            while k < len(s) and s[k] in LOWER | DIGITS | {"_"}:
                k += 1
            if k == i or k >= len(s) or s[k] != "=":
                raise NxuiError(line, "bad-token", s[i:_token_end(s, i)])
            key = s[i:k]
            v = k + 1
            if v < len(s) and s[v] == '"':
                value, nxt = _read_string(s, v, line)
            else:
                n = v
                while n < len(s) and s[n] in WORD:
                    n += 1
                if n == v:
                    raise NxuiError(line, "bad-token", s[i:_token_end(s, i)])
                value, nxt = s[v:n], n
            if nxt < len(s) and s[nxt] != " ":
                raise NxuiError(line, "bad-token", s[i:_token_end(s, i)])
            tok["attrs"].append((key, value))
            stage = 2
            i = nxt


# ── document (mirrors ui_markup::parse + validate) ─────────────────────────


def _attr(node: dict, key: str) -> str | None:
    for k, v in node["attrs"]:
        if k == key:
            return v
    return None


def _rule_for(kind: str, key: str) -> tuple | None:
    if key in COMMON:
        return COMMON[key]
    if kind in CONTAINERS and key in CONTAINER:
        return CONTAINER[key]
    return SCHEMA.get(kind, ({}, ()))[0].get(key)


def valid_font_name(s: str) -> bool:
    """1..=23 bytes of [a-z0-9-] (ui_markup.rs `valid_font_name`)."""
    return 0 < len(s) <= 23 and all(c in "abcdefghijklmnopqrstuvwxyz0123456789-" for c in s)


AI_TEXT_POS = ("top-left", "top-right", "bottom-center")
AI_MAX_CLASSES = 8
AI_LABEL_FIELDS = ("class", "score", "age", "tile")


def ai_layers(v: str):
    """Set of det/seg/txt, or None (ai-task); mirrors ui_markup::ai_layers."""
    if v in ("off", "on"):
        return set()
    out = set()
    for t in v.split(","):
        if t not in ("det", "seg", "txt") or t in out:
            return None
        out.add(t)
    return out


def _node_ai(node: dict) -> set:
    return ai_layers(_attr(node, "ai") or "off") or set()


def parse_unit_x100(v: str):
    """`0`/`1` or `0.`/`1.` + 1-2 digits as hundredths; mirrors parse_unit_x100."""
    if "." in v:
        whole, frac = v.split(".", 1)
        if not frac or len(frac) > 2:
            return None
    else:
        whole, frac = v, ""
    if not all(c in "0123456789" for c in frac):
        return None
    if whole not in ("0", "1"):
        return None
    x = (100 if whole == "1" else 0) + sum(int(c) * (10 if i == 0 else 1) for i, c in enumerate(frac))
    return x if x <= 100 else None


def ai_class_entry(e: str):
    """One classes=/segclasses= entry -> (name, min x100) or None.
    classes= (det): entry i names class i.  segclasses= (seg): class 0 is
    background and entry i names class i+1."""
    parts = e.split(":")
    if len(parts) not in (2, 3):
        return None
    name, color = parts[0], parts[1]
    if not (0 < len(name) <= 16 and name[0] in "abcdefghijklmnopqrstuvwxyz"
            and all(c in "abcdefghijklmnopqrstuvwxyz0123456789_" for c in name)):
        return None
    if not color.startswith("#"):
        return None
    h = color[1:]
    if len(h) not in (3, 6) or not all(c in "0123456789abcdefABCDEF" for c in h):
        return None
    mn = 0
    if len(parts) == 3:
        mn = parse_unit_x100(parts[2])
        if mn is None:
            return None
    return name, mn


def _ai_classes_ok(v: str) -> bool:
    items = v.split(",")
    if len(items) > AI_MAX_CLASSES:
        return False
    names = []
    for e in items:
        r = ai_class_entry(e)
        if r is None or r[0] in names:
            return False
        names.append(r[0])
    return True


def _ai_label_ok(v: str) -> bool:
    seen = []
    for t in v.split(","):
        if t not in AI_LABEL_FIELDS or t in seen:
            return False
        seen.append(t)
    return True


def _check_value(node: dict, rule: tuple, value: str) -> str | None:
    """Error code, or None when the value is fine."""
    tag = rule[0]
    if tag == "aitasks":
        return None if ai_layers(value) is not None else "ai-task"
    if tag == "aimask":
        x = parse_unit_x100(value)
        return None if x is not None and x <= 80 and "seg" in _node_ai(node) else "ai-mask"
    if tag == "aitext":
        return None if value in AI_TEXT_POS and "txt" in _node_ai(node) else "ai-text"
    if tag == "aiclasses":
        layers = _node_ai(node)
        return None if "det" in layers and _ai_classes_ok(value) else "ai-class"
    if tag == "aisegclasses":
        return None if "seg" in _node_ai(node) and _ai_classes_ok(value) else "ai-class"
    if tag == "ailabel":
        if "det" in _node_ai(node):
            return None if _ai_label_ok(value) else "ai-label"
        tag, rule = "text", ("text", 16)
    if tag == "enum":
        ok = value in rule[1]
    elif tag == "int":
        n = parse_int(value)
        ok = n is not None and rule[1] <= n <= rule[2]
    elif tag == "text":
        if blen(value) > rule[1]:
            return "text-too-long"
        ok = bool(value)
    elif tag == "list":
        ok = list_items(value) is not None
    elif tag == "font":
        ok = valid_font_name(value)
    elif tag == "path":
        return None if valid_fs_path(value) else "bad-path"
    elif tag == "handler":
        try:
            parse_handler(value)
            return None
        except ValueError as e:
            return str(e)
    elif tag == "pyhandler":
        try:
            ok = parse_handler(value)[0] == "python"
        except ValueError:
            ok = False
        return None if ok else "bad-handler"
    elif tag == "signal":
        ok = valid_signal(value)
    elif tag == "signallist":
        parts = value.split(",")
        ok = len(parts) <= MAX_SIGNAL_LIST and all(valid_signal(p) for p in parts)
    elif tag == "signallistwide":
        parts = value.split(",")
        ok = len(parts) <= MAX_SIGNAL_LIST_WIDE and all(valid_signal(p) for p in parts)
    elif tag == "option":
        items = list_items(_attr(node, "options") or "")
        ok = items is not None and value in items
    else:  # pragma: no cover - table typo
        raise AssertionError(tag)
    return None if ok else "bad-value"


def _validate_node(nodes: list[dict], idx: int) -> None:
    node = nodes[idx]
    line = node["line"]
    if node["kind"] not in CONTAINERS and node["children"]:
        child = nodes[node["children"][0]]
        raise NxuiError(child["line"], "leaf-has-children", child["kind"])
    if blen(node["text"]) > MAX_TEXT_BYTES:
        raise NxuiError(line, "text-too-long", node["text"])
    for i, (key, value) in enumerate(node["attrs"]):
        rule = _rule_for(node["kind"], key)
        if rule is None:
            raise NxuiError(line, "unknown-attr", key)
        if any(k == key for k, _ in node["attrs"][:i]):
            raise NxuiError(line, "duplicate-attr", key)
        code = _check_value(node, rule, value)
        if code:
            raise NxuiError(line, code, f"{key}={value}")
    for req in SCHEMA.get(node["kind"], ({}, ()))[1]:
        if _attr(node, req) is None:
            raise NxuiError(line, "missing-attr", req)
    lo, hi = parse_int(_attr(node, "min") or ""), parse_int(_attr(node, "max") or "")
    if node["kind"] in ("gauge", "metric") and lo is not None and hi is not None and lo >= hi:
        raise NxuiError(line, "bad-value", "min must be below max")
    lo, hi = parse_int(_attr(node, "lo") or ""), parse_int(_attr(node, "hi") or "")
    if node["kind"] in ("vital", "trend", "bar_range") and lo is not None and hi is not None and lo >= hi:
        raise NxuiError(line, "bad-value", "lo must be below hi")
    tlo, thi = parse_int(_attr(node, "target_lo") or ""), parse_int(_attr(node, "target_hi") or "")
    if node["kind"] == "bar_range" and tlo is not None and thi is not None and tlo >= thi:
        raise NxuiError(line, "bad-value", "target_lo must be below target_hi")


# Singleton / kind-named fallbacks; mirrors ui_markup::kind_fallback_id.
def _kind_fallback_id(node: dict) -> str:
    k = node["kind"]
    if k in ("events", "bed_grid", "nibp_cycle", "fluid_balance", "timeline", "event_counter", "annotate", "mar_grid", "view3d", "camera"):
        return k
    if k == "case_timer":
        return _attr(node, "kind") or "case"
    return ""


def parse(src: str) -> list[dict]:
    """Parse and validate; raise NxuiError on the first problem."""
    if blen(src) > MAX_SOURCE_BYTES:
        raise NxuiError(0, "too-large")
    nodes: list[dict] = []
    stack: list[int] = []
    for n, raw in enumerate(src.split("\n")):
        line = n + 1
        text = raw[:-1] if raw.endswith("\r") else raw
        if blen(text) > MAX_LINE_BYTES:
            raise NxuiError(line, "line-too-long")
        indent = len(text) - len(text.lstrip(" "))
        if text[indent:indent + 1] == "\t":
            raise NxuiError(line, "tab-indent")
        bad = next((c for c in text if ord(c) < 0x20 or ord(c) == 0x7F), None)
        if bad is not None:
            raise NxuiError(line, "control-byte", f"0x{ord(bad):02x}")
        body = text[indent:].rstrip(" ")
        if not body or body.startswith("//"):
            continue
        if indent % 2:
            raise NxuiError(line, "odd-indent")
        at = body.find("{{")
        if at >= 0:
            raise NxuiError(line, "placeholder", body[at:])
        tok = _tokenize(body, line)
        depth = indent // 2
        if not nodes:
            if depth != 0:
                raise NxuiError(line, "indent-jump")
            if tok["kind"] != "window":
                raise NxuiError(line, "root-not-window", tok["kind"])
        else:
            if depth == 0:
                raise NxuiError(line, "multiple-roots", tok["kind"])
            if depth > len(stack):
                raise NxuiError(line, "indent-jump")
            if depth > MAX_DEPTH:
                raise NxuiError(line, "too-deep")
            if tok["kind"] == "window":
                raise NxuiError(line, "window-not-root")
        if len(nodes) >= MAX_NODES:
            raise NxuiError(line, "too-many-nodes")
        idx = len(nodes)
        del stack[depth:]
        if stack:
            nodes[stack[-1]]["children"].append(idx)
        stack.append(idx)
        nodes.append(
            {
                "kind": tok["kind"],
                "id": tok["id"],
                "text": tok["text"] or "",
                "attrs": tok["attrs"],
                "children": [],
                "line": line,
            }
        )
    if not nodes:
        raise NxuiError(0, "no-root")
    for idx, node in enumerate(nodes):
        _validate_node(nodes, idx)
        if not node["id"] and node["kind"] in ID_KINDS:
            node["id"] = slug(node["text"])
            if not node["id"] and node["kind"] in SIGNAL_KINDS:
                node["id"] = slug(_attr(node, "src") or _attr(node, "x") or "")
                suffix = {
                    "trend": "_trend", "trend_table": "_table",
                    "wave_stack": "_stack", "twelve_lead": "_12l",
                    "strip": "_strip", "spectrogram": "_spec", "loop": "_loop",
                    "scatter": "_scat", "histogram": "_hist", "bar_range": "_bar",
                    "delta": "_delta", "results": "_res", "state_timeline": "_stl",
                    "image": "_img", "cine": "_cine", "mmode": "_mm",
                    "caliper": "_cal", "thumbs": "_thumb", "video": "_vid",
                }.get(node["kind"], "")
                if node["id"] and suffix:
                    node["id"] = node["id"][: 24 - len(suffix)].rstrip("_") + suffix
            if not node["id"]:
                node["id"] = _kind_fallback_id(node)
            if not node["id"]:
                raise NxuiError(node["line"], "needs-id", node["kind"])
        if node["id"] and any(m["id"] == node["id"] for m in nodes[:idx]):
            raise NxuiError(node["line"], "duplicate-id", node["id"])
    # `on=set:` targets, once every id is known (mirrors ui_markup::validate).
    ids = {n["id"] for n in nodes if n["id"]}
    for node in nodes:
        on = dict(node["attrs"]).get("on")
        if on is None or not on.startswith("set:"):
            continue
        try:
            kind, arg = parse_handler(on)
        except ValueError:
            continue
        target, _, text = arg.partition(":")
        if node["kind"] == "events":
            raise NxuiError(node["line"], "bad-handler", "set:")
        tnode = next((n for n in nodes if n["id"] == target), None)
        if target == node["id"] or tnode is None or tnode["kind"] in CONTAINERS:
            raise NxuiError(node["line"], "set-target", target)
        no_value = node["kind"] == "button" or dict(node["attrs"]).get("kind") == "password"
        if no_value and "{value}" in text:
            raise NxuiError(node["line"], "set-value", text)
    # One live picture pane per window (2026-12-10; mirrors ui_markup::validate).
    live_seen = False
    for node in nodes:
        if node["kind"] == "video" and dict(node["attrs"]).get("src") == "live":
            if live_seen:
                raise NxuiError(node["line"], "live-twice", "live")
            live_seen = True
    # `on=say:` / `on=listen:` (2026-12-02; mirrors ui_markup::validate).
    medical = any(n["kind"] not in GENERIC_KINDS for n in nodes)
    for node in nodes:
        on = dict(node["attrs"]).get("on")
        if on is None or not (on.startswith("say:") or on.startswith("listen:")):
            continue
        try:
            kind, arg = parse_handler(on)
        except ValueError:
            continue
        if medical or node["kind"] == "events":
            raise NxuiError(node["line"], "speech-medical", node["kind"])
        if kind == "say":
            no_value = node["kind"] == "button" or dict(node["attrs"]).get("kind") == "password"
            if no_value and "{value}" in arg:
                raise NxuiError(node["line"], "say-value", arg)
        else:
            t = next((n for n in nodes if n["id"] == arg), None)
            if t is None or t["kind"] not in ("input", "textarea") or dict(t["attrs"]).get("kind") == "password":
                raise NxuiError(node["line"], "listen-target", arg)
    return nodes


def check(src: str) -> tuple[int, str, str] | None:
    """`(line, code, detail)` of the first error, or None when valid."""
    try:
        parse(src)
    except NxuiError as e:
        return e.line, e.code, e.detail
    return None


def main(argv: list[str]) -> int:
    if not argv:
        print("usage: nxui_check.py FILE...", file=sys.stderr)
        return 2
    failed = False
    for path in argv:
        with open(path, encoding="utf-8", newline="") as f:
            got = check(f.read())
        if got:
            failed = True
            line, code, detail = got
            print(f"{path}: line {line}: {code}" + (f": {detail}" if detail else ""))
    return 2 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
