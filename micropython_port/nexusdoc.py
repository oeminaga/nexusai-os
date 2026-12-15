# nexusdoc.py — on-device instructions for the NexusAI OS Python shims.
#
# Bridges the compiled-in operator handbook (docs/ondevice_handbook/*.md,
# indexed into the kernel RAG store at boot) into the MicroPython sandbox,
# so signatures and usage notes are queryable WHILE writing scripts — in
# the REPL or from code — without a host connection.
#
# Usage (REPL or script):
#   import nexusdoc
#   nexusdoc.help()                 # usage pointer
#   nexusdoc.help("wlan")           # quick-reference chunks for a module
#   nexusdoc.help("connect wifi")   # natural-language terms work too
#   hits = nexusdoc.search("fhir observation", k=4)  # [(path, text), ...]
#
# Console equivalents: `handbook show python-api`, `handbook search <terms>`.

try:
    import _rag
except Exception:
    _rag = None

_HANDBOOK_PREFIX = "/handbook/"
_MIN_K = 1
_MAX_K = 12


def _text(value):
    if isinstance(value, (bytes, bytearray)):
        return bytes(value)
    return str(value)


def _require_rag():
    if _rag is None:
        raise RuntimeError(
            "nexusdoc: native _rag module unavailable in this build"
        )


def search(terms, k=6):
    """Query the compiled-in handbook.

    Returns a list of (path, text) tuples for handbook chunks that best
    match `terms` (lexical RAG ranking, no LLM). Only chunks under the
    /handbook/ path prefix are returned — user RAG content is excluded.
    Raises RuntimeError if the index is unavailable.
    """
    _require_rag()
    k = int(k)
    if k < _MIN_K:
        k = _MIN_K
    if k > _MAX_K:
        k = _MAX_K
    rows = _rag.query(_text(terms), k)
    out = []
    seen = []
    for row in rows:
        path = row[0]
        text = row[1]
        if path[: len(_HANDBOOK_PREFIX)] != _HANDBOOK_PREFIX:
            continue
        key = path + "\x00" + text
        if key in seen:
            continue
        seen.append(key)
        out.append((path, text))
    return out


def help(topic=None, k=8):
    """Print handbook instructions for a module or natural-language terms.

    help()            — usage pointer.
    help("wlan")      — quick-reference chunks for the wlan module.
    help("<terms>")   — any terms; best-matching handbook chunks print.
    """
    if topic is None:
        print("nexusdoc — on-device Python API instructions (RAG-backed)")
        print("  nexusdoc.help('<module>')  e.g. help('wlan'), help('gui'), help('fhir')")
        print("  nexusdoc.help('<terms>')   natural-language search works too")
        print("  nexusdoc.search('<terms>') -> [(path, text), ...] for use in code")
        print("full quick reference: console command 'handbook show python-api'")
        return
    try:
        hits = search(topic, k)
    except Exception as e:
        print("nexusdoc: lookup failed: " + str(e))
        print("nexusdoc: the RAG index may be empty — it rebuilds at boot")
        return
    if not hits:
        print("nexusdoc: no handbook hits for '" + _text(topic) + "'")
        print("nexusdoc: try broader terms, or console 'handbook search <terms>'")
        return
    print(
        "nexusdoc: '"
        + _text(topic)
        + "' — "
        + str(len(hits))
        + " handbook chunk(s):"
    )
    last_path = None
    for path, text in hits:
        if path != last_path:
            print("-- " + path)
            last_path = path
        print(text)
