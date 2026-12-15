"""The real `_gui` surface, parsed from the MicroPython C bindings.

`micropython_port/nexusai_mp.c` is the only source of truth for which `_gui`
functions exist and how many positional arguments each takes.  Parsing it here
means the harness predicts the exact `AttributeError` / `TypeError` a generated
script would raise on the board, instead of guessing from the prompt text.
"""

from __future__ import annotations

import os
import re

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
NEXUSAI_MP_C = os.path.join(REPO_ROOT, "micropython_port", "nexusai_mp.c")

_SRC = open(NEXUSAI_MP_C, encoding="utf-8", errors="replace").read()

# MP_DEFINE_CONST_FUN_OBJ_{0,1,2,3}(obj, fn) -> fixed arity
# MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(obj, lo, hi, fn) -> range
_OBJ_ARITY: dict[str, tuple[int, int]] = {}
for _m in re.finditer(
    r"MP_DEFINE_CONST_FUN_OBJ_([0-3]|VAR_BETWEEN)\(\s*(\w+)\s*(?:,\s*(\d+)\s*,\s*(\d+)\s*)?,",
    _SRC,
):
    _kind, _obj, _lo, _hi = _m.groups()
    _OBJ_ARITY[_obj] = (
        (int(_lo), int(_hi)) if _kind == "VAR_BETWEEN" else (int(_kind), int(_kind))
    )

# python name -> (min_args, max_args), from the _gui module globals table
NAME_ARITY: dict[str, tuple[int, int]] = {}
_table = re.search(r"gui_module_globals_table\[\]\s*=\s*\{(.*?)\n\};", _SRC, re.S)
if _table:
    for _m in re.finditer(
        r"MP_ROM_QSTR\(MP_QSTR_(\w+)\)\s*,\s*MP_ROM_PTR\(&(\w+)\)", _table.group(1)
    ):
        _name, _obj = _m.groups()
        if _obj in _OBJ_ARITY:
            NAME_ARITY[_name] = _OBJ_ARITY[_obj]

if not NAME_ARITY:  # pragma: no cover - structural change in the C port
    raise RuntimeError(
        f"could not parse the _gui module table from {NEXUSAI_MP_C}; "
        "the harness would silently stop checking call validity"
    )
