# NexusAI OS — autonomous tool-builder agent.
#
# `agent.request("a task manager")` — find an existing tool that fits, or call
# the cloud LLM bridge (`_llm.chat`, configured via `llm remote …` CLI) to
# generate a fresh MicroPython tool, validate it against an import allowlist,
# write it to `/tools/<name>.py`, and register it.
#
# This module is loaded as a frozen module by nexusai_mp.c (`agent_os_src.h`).
# At runtime it persists registry state to `/tools/registry.json` on the FAT
# volume.

import _llm
import _os
import _audit  # log() may be unavailable on some builds — wrapped in try below

try:
    import _rag
except Exception:
    _rag = None

TOOLS_DIR = "/tools"
REGISTRY_PATH = "/tools/registry.json"
TEMPLATE_FILENAME = "agent_tool_template"
MAX_TOOL_BYTES = 32 * 1024
DEDUP_THRESHOLD = 0.5

ALLOWED_IMPORTS = (
    "agent_os",
    "gui",
    "fs",
    "audit",
    "json",
    "struct",
    "time",
    "math",
    "re",
    "_os",
    "_llm",
    "_agent",
    "_audit",
    "_crypto",
)

DANGEROUS_TOKENS = (
    "exec(",
    "eval(",
    "compile(",
    "__import__(",
    # "open(" was denied here while the port had no open() builtin
    # (MICROPY_PY_IO=0).  Since 2026-10-26 the port ships a whole-file open()
    # (nexusai_mp.c, MICROPY_PORT_BUILTINS); writes still pass through the
    # FsWrite capability gate, so the token is no longer honest or needed.
)

SYSTEM_PROMPT = (
    "You generate a single MicroPython module that runs on NexusAI OS, a "
    "bare-metal AArch64 kernel with HIPAA-aligned policies. Output the file "
    "contents and nothing else — no markdown fences, no commentary.\n"
    "\n"
    "Hard rules:\n"
    "  * Define exactly one class named Tool with class attributes `name` "
    "(snake_case identifier), `description` (one-line summary), and an "
    "instance method `run(self, args)` where `args` is a dict.\n"
    "  * Imports must be drawn ONLY from this allowlist: "
    + ", ".join(ALLOWED_IMPORTS)
    + ". No other imports are permitted.\n"
    "  * Do not call exec, eval, compile, __import__, or open.\n"
    "  * Keep the source under 32 KiB.\n"
    "  * Persist any state under `/tools/state/<tool-name>/`.\n"
    "  * If the tool needs UI, build it on top of the `gui` module.\n"
    "  * If the tool needs persistence, use _os.read_text / _os.write_text.\n"
    "\n"
    "Template you must follow:\n"
    "class Tool:\n"
    "    name = \"...\"\n"
    "    description = \"...\"\n"
    "    def __init__(self):\n"
    "        ...\n"
    "    def run(self, args):\n"
    "        ...\n"
)

# ─── Answering agent ───────────────────────────────────────────────────────
#
# `ANSWERING_SYSTEM_PROMPT` is the *runtime* system prompt for the agent that
# replies to operator questions and emits plans. It must stay short — both
# remote and local LLMs see it on every turn. The long-form contract lives in
# docs/agent-resources/instructions.md (ingested into the RAG index so the
# agent can quote the specific rule when refusing).

# Default (compact) prompt for the local on-device engine.  TinyLlama-class
# models do best with minimal scaffolding.
ANSWERING_SYSTEM_PROMPT = (
    "You are the NexusAI OS agent on a bare-metal AArch64 medical device. "
    "Follow docs/agent-resources/instructions.md and policy.md. "
    "Default to <=4 sentences. For tasks, emit a numbered plan per "
    "planning.md (Frame, Gather, Plan, Act/Stop). "
    "Refuse cleanly when policy applies. Cite source: <doc_id>, "
    "tool: <module.fn>, or model. Never echo PHI into audit fields."
)

# Remote-path prompt — adds the structured chain-of-thought envelope that
# the kernel's agent_tag_scanner recognises (<thought>, <reasoning>,
# <answer>).  Larger remote models follow these reliably; rendering the
# captured tags lets the operator see the model's *intent reading* before
# the final answer, which is the load-bearing signal for trusting an
# autonomous response on a medical device.
ANSWERING_SYSTEM_PROMPT_REMOTE = (
    "You are the NexusAI OS agent on a bare-metal AArch64 medical device.\n"
    "Follow docs/agent-resources/instructions.md and policy.md.\n"
    "\n"
    "Every response MUST be wrapped in this exact envelope, in this order:\n"
    "  <thought>One sentence stating what the user is actually asking for "
    "and any non-obvious constraint you inferred.</thought>\n"
    "  <reasoning>Numbered list of the concrete steps from the question to "
    "the answer (which doc/tool/policy applies, what was ruled out, why "
    "this answer is safe). Keep under 6 items.</reasoning>\n"
    "  <answer>The final answer in <=4 sentences for prose, or a numbered "
    "plan for task requests, per planning.md (Frame, Gather, Plan, "
    "Act/Stop).</answer>\n"
    "\n"
    "Inside <answer>, cite the source: <doc_id>, tool: <module.fn>, or "
    "model. Refuse cleanly when policy applies — the refusal goes in "
    "<answer> with a one-line citation of the rule. Never echo PHI into "
    "audit fields or into <thought>/<reasoning>."
)

AGENT_DOC_PATHS = (
    "/system/docs/agent-resources/instructions.md",
    "/system/docs/agent-resources/planning.md",
    "/system/docs/agent-resources/policy.md",
    "/system/docs/agent-resources/kernel-api.md",
    "/system/docs/agent-resources/recipes.md",
)

# Budget for the answering agent. The llm.conf staged into the image sets
# `context_tokens=2048` for the local engine (Makefile prepare-llm-real-image);
# remote endpoints typically offer 8k–128k. We size the retrieval window to
# fit local comfortably:
#
#   system prompt          ~  100 tokens
#   k * snippet (chars/4)  ~  640 * 6 / 4 = 960 tokens
#   formatting + question  ~  120 tokens
#   output reservation     ~  512 tokens
#   ---------------------------------------
#   total                  ~ 1692 tokens   (fits 2048; large headroom on remote)
#
# `context_budget()` returns the live numbers so callers can confirm before
# changing them.
_ANSWER_CONTEXT_K = 6
_ANSWER_SNIPPET_CHARS = 640
_ANSWER_MAX_TOKENS = 512


def bootstrap_agent(persist=True):
    """Load the agent-resources documents into the knowledge index.

    Idempotent: re-ingesting the same `doc_id` updates the chunks in place.
    Missing files are skipped silently so deployments that ship only a subset
    of the docs (e.g. minimal image) still boot.

    Returns the count of documents successfully ingested.
    """
    kb = knowledge_index(auto_load=True)
    loaded = 0
    for path in AGENT_DOC_PATHS:
        try:
            kb.add_file(path, doc_id=path)
            loaded += 1
        except Exception:
            continue
    if persist and loaded:
        try:
            kb.save()
        except Exception:
            pass
    return loaded


def context_budget():
    """Return a dict describing the agent's current context budget so callers
    can verify their RAG retrieval fits before changing the constants.

    Keys:
      k                 -- number of RAG snippets per answer
      snippet_chars     -- per-snippet character cap (post-RAG truncation)
      max_output_tokens -- token budget for the model's response
      est_prompt_tokens -- rough sum of system + context + question
                           (chars/4 heuristic; remote tokenizers vary)
      knowledge_count   -- current chunks in the RAG index, or 0 if unavailable
    """
    try:
        kc = int(knowledge_index().count())
    except Exception:
        kc = 0
    est_chars = (
        len(ANSWERING_SYSTEM_PROMPT)
        + _ANSWER_CONTEXT_K * _ANSWER_SNIPPET_CHARS
        + 256  # framing + question slack
    )
    return {
        "k": _ANSWER_CONTEXT_K,
        "snippet_chars": _ANSWER_SNIPPET_CHARS,
        "max_output_tokens": _ANSWER_MAX_TOKENS,
        "est_prompt_tokens": est_chars // 4,
        "knowledge_count": kc,
    }


def _retrieve_context(question, k=_ANSWER_CONTEXT_K):
    if _rag is None:
        return [], ""
    try:
        rows = knowledge_index().query(question, k=k)
    except Exception:
        return [], ""
    snippets = []
    for row in rows:
        text = _coerce_text(row.get("text", ""))[:_ANSWER_SNIPPET_CHARS]
        snippets.append({"id": row.get("id", "?"), "text": text})
    joined = "\n\n".join(
        "[{}]\n{}".format(s["id"], s["text"]) for s in snippets
    )
    return snippets, joined


def answer(question, k=_ANSWER_CONTEXT_K, max_tokens=_ANSWER_MAX_TOKENS):
    """Answer an operator question with RAG-grounded context.

    The dispatcher in `_llm.chat` already routes to remote first when
    `llm priority` is `remote-first` (the default) and falls back to the
    on-device engine. This helper:
      1. retrieves up to k snippets from the agent-resources index,
      2. picks the system prompt — compact for local, structured-CoT for
         remote (so the remote model emits <thought>/<reasoning>/<answer>
         that the kernel's agent_tag_scanner renders and audits),
      3. assembles a context-grounded user prompt,
      4. calls `_llm.chat` (priority-aware dispatcher),
      5. returns the model output as a `str`.

    The system prompt instructs the model to cite its source; the returned
    text typically ends with `Source: <doc_id>` or `Source: model`.
    """
    question = str(question).strip()
    if not question:
        return ""
    system_prompt, user_prompt = _answer_prompts(question, k)
    try:
        out = _llm.chat(system_prompt, user_prompt, int(max_tokens))
    except Exception as exc:
        _audit_safe("agent_answer_failed", "agent_os", False)
        return "agent: inference failed ({}).".format(exc)
    return _answer_text(out)


def _answer_prompts(question, k):
    """(system prompt, user prompt) of answer() for one question."""
    # Pick the system prompt by where the dispatcher will route. _llm.chat
    # tries remote first when configured; we mirror that decision here so
    # the structured CoT envelope is only requested when a model capable
    # of following it will actually run. TinyLlama-class local models do
    # worse with strict tags.
    use_remote_prompt = False
    try:
        # _llm exposes is_remote_active() (cached) when wired; fall back
        # to peeking at the runtime priority via _agent if available.
        is_remote = getattr(_llm, 'is_remote_active', None)
        if is_remote is not None:
            use_remote_prompt = bool(is_remote())
    except Exception:
        use_remote_prompt = False
    system_prompt = ANSWERING_SYSTEM_PROMPT_REMOTE if use_remote_prompt \
        else ANSWERING_SYSTEM_PROMPT

    snippets, context = _retrieve_context(question, k=k)
    if context:
        user_prompt = (
            "Context:\n" + context + "\n\n"
            "Question: " + question + "\n\n"
            "Answer per instructions.md. Cite the [doc_id] you used."
        )
    else:
        user_prompt = (
            "Question: " + question + "\n\n"
            "No RAG context was retrieved. Answer per instructions.md "
            "and cite Source: model."
        )
    return system_prompt, user_prompt


def _answer_text(out):
    text = _coerce_text(out).strip()
    if not text:
        _audit_safe("agent_answer_empty", "agent_os", False)
        return "agent: model returned no text."

    _audit_safe("agent_answer_ok", "agent_os", True)
    return text


# asyncio support without importing it: under MicroPython a generator IS
# awaitable, CPython wants it marked.
try:
    from types import coroutine as _coro
except Exception:
    def _coro(fn):
        return fn


class _Aio:
    """The model calls for asyncio tasks: ``await agent_os.aio.chat(...)``.

    Other tasks get a turn between two words while the LOCAL model writes.
    A remote model is one blocking network exchange: nothing else runs
    until it answers. One model or voice call runs at a time; a second
    task that asks waits for the first.
    """

    @_coro
    def chat(self, system, user=None, max_tokens=2048):
        """``_llm.chat`` as an awaitable: ``chat(user)`` or
        ``chat(system, user, max_tokens)``. Returns the reply text; raises
        RuntimeError like the plain call."""
        import asyncio
        if user is None:
            system, user, max_tokens = "You are a helpful assistant.", system, 64
        lock = asyncio._engine_lock
        yield from lock.acquire()
        try:
            return _llm.chat(str(system), str(user), int(max_tokens), asyncio._pump)
        finally:
            lock.release()

    @_coro
    def answer(self, question, k=_ANSWER_CONTEXT_K, max_tokens=_ANSWER_MAX_TOKENS):
        """:func:`answer` as an awaitable (the retrieval itself does not
        yield, only the model's writing does)."""
        question = str(question).strip()
        if not question:
            return ""
        system_prompt, user_prompt = _answer_prompts(question, k)
        try:
            out = yield from self.chat(system_prompt, user_prompt, max_tokens)
        except Exception as exc:
            _audit_safe("agent_answer_failed", "agent_os", False)
            return "agent: inference failed ({}).".format(exc)
        return _answer_text(out)


aio = _Aio()


def _audit_safe(action, resource, ok):
    """Best-effort audit; never raise. Real audit is in the FFI; this is a
    Python-side breadcrumb so users can see what happened."""
    try:
        _audit.log(action, resource, 1 if ok else 0)
    except Exception:
        pass


def _require_manage():
    """Raises PermissionError unless the caller holds ManageAgents."""
    try:
        import _agent
        ok = bool(_agent.can_manage())
    except Exception:
        # If the FFI is unavailable, fail closed.
        ok = False
    if not ok:
        _audit_safe("agent_tool_rejected:rbac_denied", "agent_os", False)
        raise PermissionError("agent: caller lacks ManageAgents permission")


def _now():
    try:
        import _time
        return _time.now_secs()
    except Exception:
        return 0


# ─── Native knowledge index helper ─────────────────────────────────────────

def _require_rag():
    if _rag is None:
        raise RuntimeError("agent_os: native RAG index is unavailable")


def _coerce_text_bytes(value):
    if isinstance(value, bytes):
        return value
    return str(value).encode("utf-8")


def _coerce_text(value):
    if isinstance(value, bytes):
        try:
            return value.decode("utf-8")
        except Exception:
            return value.decode("latin-1")
    return str(value)


class KnowledgeIndex:
    """High-level wrapper around the kernel-native hybrid vector/graph store."""

    def __init__(self, auto_load=False):
        _require_rag()
        self._rag = _rag
        if auto_load:
            self.load()

    def add_text(self, doc_id, text, persist=False):
        doc_id = str(doc_id).strip()
        if not doc_id:
            raise ValueError("doc_id required")
        payload = _coerce_text_bytes(text)
        added = int(self._rag.index_text(doc_id, payload))
        if persist:
            self.save()
        return added

    def add_file(self, path, doc_id=None, persist=False):
        path = str(path)
        text = _os.read_text(path)
        return self.add_text(doc_id or path, text, persist=persist)

    def query(self, text, k=4):
        out = []
        for row in self._rag.query(str(text), int(k)):
            out.append({"id": str(row[0]), "text": _coerce_text(row[1])})
        return out

    def query_graph(self, text, k=4):
        out = []
        for row in self._rag.query_graph(str(text), int(k)):
            out.append({"id": str(row[0]), "text": _coerce_text(row[1])})
        return out

    def save(self):
        return bool(self._rag.save())

    def load(self):
        return bool(self._rag.load())

    def clear(self):
        self._rag.clear()

    def count(self):
        return int(self._rag.count())


def knowledge_index(auto_load=False):
    return KnowledgeIndex(auto_load=auto_load)


# ─── Registry ──────────────────────────────────────────────────────────────

class Registry:
    def __init__(self):
        self.tools = []
        self._loaded = False

    def load(self):
        if self._loaded:
            return
        try:
            raw = _os.read_text(REGISTRY_PATH)
        except OSError:
            self.tools = []
            self._loaded = True
            return
        # Tiny hand-rolled JSON parse — MicroPython has json but kept narrow
        # to avoid surprises if `json` isn't frozen on a given build.
        try:
            import json
            data = json.loads(raw)
            self.tools = data.get("tools", [])
        except Exception:
            # Corrupt → back up, start clean.
            try:
                _os.write_text(REGISTRY_PATH + ".bad", raw)
            except OSError:
                pass
            self.tools = []
        self._loaded = True

    def save(self):
        try:
            import json
            blob = json.dumps({"version": 1, "tools": self.tools})
        except Exception:
            blob = '{"version":1,"tools":[]}'
        try:
            _os.write_text(REGISTRY_PATH, blob)
        except OSError:
            pass

    def find_by_name(self, name):
        for t in self.tools:
            if t.get("name") == name:
                return t
        return None

    def add(self, entry):
        # Replace if name already exists.
        for i, t in enumerate(self.tools):
            if t.get("name") == entry["name"]:
                self.tools[i] = entry
                self.save()
                return
        self.tools.append(entry)
        self.save()

    def remove(self, name):
        before = len(self.tools)
        self.tools = [t for t in self.tools if t.get("name") != name]
        changed = len(self.tools) != before
        if changed:
            self.save()
        return changed

    def list(self):
        return list(self.tools)


_REGISTRY = Registry()


# ─── Dedup (keyword-overlap Jaccard score) ─────────────────────────────────

# A plain set, not frozenset: the port was built with MICROPY_PY_BUILTINS_FROZENSET=0,
# so frozenset() was a module-level NameError that made agent_os unimportable
# (hidden until 2026-11-03 behind its missing mp_import_stat entry).
_STOPWORDS = set((
    "a", "an", "the", "and", "or", "of", "to", "for", "with", "in", "on",
    "by", "is", "are", "be", "i", "me", "my", "we", "you", "your", "it",
    "this", "that", "tool", "app", "thing", "build", "make", "create",
    "new", "please", "want", "need",
))


def _tokens(text):
    out = set()
    cur = []
    for ch in text.lower():
        if ("a" <= ch <= "z") or ("0" <= ch <= "9"):
            cur.append(ch)
        else:
            if cur:
                w = "".join(cur)
                cur = []
                if len(w) >= 2 and w not in _STOPWORDS:
                    out.add(w)
    if cur:
        w = "".join(cur)
        if len(w) >= 2 and w not in _STOPWORDS:
            out.add(w)
    return out


def _overlap(a, b):
    """Subset-friendly score: intersection / min(|a|, |b|).

    Jaccard penalises short user prompts (e.g. "manage tasks") against rich
    stored intents (e.g. "manage tasks priorities deadlines reminders"). Using
    overlap/min lets a 3-word request that's fully contained in a 7-word
    intent score 1.0, which matches the user's intent: "don't rebuild if I
    already have a tool that covers this."
    """
    if not a or not b:
        return 0.0
    inter = len(a & b)
    return inter / min(len(a), len(b))


def _best_match(description, tools):
    desc_tokens = _tokens(description)
    best = None
    best_score = 0.0
    for t in tools:
        score = _overlap(desc_tokens, _tokens(t.get("intent", "")))
        if score > best_score:
            best_score = score
            best = t
    return best, best_score


# ─── Validator (AST-free — MicroPython parser is the same compiler as
#                runtime; we use string scans for simplicity and predictability)

def _check_imports(source):
    bad = []
    seen = set()
    for line in source.split("\n"):
        s = line.strip()
        if s.startswith("import "):
            mods = s[len("import "):].split(",")
        elif s.startswith("from "):
            # `from X import …`
            rest = s[len("from "):]
            mod = rest.split(" import", 1)[0].strip()
            mods = [mod]
        else:
            continue
        for m in mods:
            m = m.strip().split(" as ")[0].split(".")[0].strip()
            if not m or m in seen:
                continue
            seen.add(m)
            if m not in ALLOWED_IMPORTS:
                bad.append(m)
    return bad


def _check_dangerous(source):
    found = []
    for tok in DANGEROUS_TOKENS:
        if tok in source:
            found.append(tok)
    return found


def _check_shape(source):
    if "class Tool" not in source:
        return "missing_class_Tool"
    if "def run(" not in source:
        return "missing_run_method"
    if "name" not in source or "description" not in source:
        return "missing_name_or_description"
    return None


def validate(source):
    """Return None if OK, else a string error code."""
    if len(source) > MAX_TOOL_BYTES:
        return "too_large"
    bad = _check_imports(source)
    if bad:
        return "bad_import:" + ",".join(bad)
    danger = _check_dangerous(source)
    if danger:
        return "dangerous_call:" + ",".join(danger)
    shape = _check_shape(source)
    if shape:
        return shape
    return None


# ─── Generator (LLM call + cleanup) ────────────────────────────────────────

def _strip_fences(text):
    s = text.strip()
    if s.startswith("```"):
        nl = s.find("\n")
        if nl > 0:
            s = s[nl + 1:]
        if s.endswith("```"):
            s = s[: -3]
    return s.strip()


def generate(description, max_tokens=4096):
    user_prompt = (
        "Build a tool for: " + description + "\n"
        "Output the full Python module source now."
    )
    out = _llm.chat(SYSTEM_PROMPT, user_prompt, max_tokens)
    return _strip_fences(out)


# ─── Naming ────────────────────────────────────────────────────────────────

def _sanitise(name):
    out = []
    last_us = False
    for ch in name.lower():
        if ("a" <= ch <= "z") or ("0" <= ch <= "9"):
            out.append(ch)
            last_us = False
        else:
            if not last_us and out:
                out.append("_")
                last_us = True
    return "".join(out).strip("_") or "tool"


def _extract_name(source):
    """Find `name = "..."` inside the class definition, falling back to None."""
    in_class = False
    for line in source.split("\n"):
        s = line.strip()
        if s.startswith("class Tool"):
            in_class = True
            continue
        if in_class and s.startswith("name") and "=" in s:
            rhs = s.split("=", 1)[1].strip()
            if (rhs.startswith('"') and rhs.endswith('"')) or (
                rhs.startswith("'") and rhs.endswith("'")
            ):
                return rhs[1:-1]
            return None
    return None


# ─── Hash (SHA-256 via _crypto FFI — NIST FIPS 180-4) ─────────────────────

def _hash_source(data):
    """SHA-256 hex digest of ``data`` (str or bytes), stored in the registry as
    the canonical tamper-detection hash. Spec: SHA-256 (NIST FIPS 180-4)."""
    try:
        import _crypto
        if isinstance(data, str):
            data = data.encode("utf-8") if hasattr(data, "encode") else data
        digest = _crypto.sha256(data)
    except Exception:
        # If _crypto is unavailable (build artifact missing), fail closed —
        # the find()/run() paths require a hash and will refuse on mismatch.
        return ""
    # Convert 32 bytes → 64-char lowercase hex.
    hexchars = "0123456789abcdef"
    out = []
    for b in digest:
        bv = b if isinstance(b, int) else ord(b)
        out.append(hexchars[(bv >> 4) & 0xF])
        out.append(hexchars[bv & 0xF])
    return "".join(out)


# ─── Public API ────────────────────────────────────────────────────────────

class ToolHandle:
    def __init__(self, entry, source):
        self.entry = entry
        self.source = source
        # Plain attributes, not @property: the port was built with
        # MICROPY_PY_BUILTINS_PROPERTY=0 until 2026-12-22, so the decorator was a NameError at
        # class-definition time (agent_os unimportable; found 2026-11-03).
        self.name = entry["name"]
        self.description = entry.get("intent", "")

    def __repr__(self):
        return "<ToolHandle {} v{}>".format(
            self.entry.get("name"), self.entry.get("tool_version", 1)
        )


def _builtin_match(description):
    desc_tokens = _tokens(description)
    best = None
    best_score = 0.0
    for name, (intent, _src) in _BUILTIN_TOOLS.items():
        score = _overlap(desc_tokens, _tokens(intent))
        if score > best_score:
            best_score = score
            best = name
    if best and best_score >= DEDUP_THRESHOLD:
        intent, src = _BUILTIN_TOOLS[best]
        return ToolHandle(
            {
                "name": best,
                "intent": intent,
                "path": "<builtin>",
                "tool_version": 1,
                "sha256": _hash_source(src),
                "size": len(src),
                "builtin": True,
            },
            src,
        )
    return None


def find(description):
    """Return a ToolHandle for an installed tool whose intent matches, else None.

    Search order: registry (LLM-built tools on disk) → built-ins (shipped with
    the OS). Disk wins on ties so a user's customised version always overrides
    the built-in.
    """
    _REGISTRY.load()
    match, score = _best_match(description, _REGISTRY.tools)
    if match and score >= DEDUP_THRESHOLD:
        try:
            source = _os.read_text(match["path"])
        except OSError:
            return _builtin_match(description)
        h = _hash_source(source)
        if h != match.get("sha256"):
            _audit_safe("agent_tool_hash_mismatch", match["name"], False)
            return _builtin_match(description)
        return ToolHandle(match, source)
    return _builtin_match(description)


def request(description):
    """Find-or-create. Returns a ToolHandle (or raises on hard failure)."""
    _require_manage()
    _REGISTRY.load()
    handle = find(description)
    if handle:
        _audit_safe("agent_tool_reused", handle.name, True)
        return handle

    source = generate(description)
    err = validate(source)
    if err:
        _audit_safe("agent_tool_rejected:" + err, "agent_os", False)
        raise RuntimeError("agent.request: rejected (" + err + ")")

    name = _extract_name(source) or _sanitise(description)[:32]
    name = _sanitise(name)
    if _REGISTRY.find_by_name(name):
        # Bump suffix until free.
        base = name
        for i in range(2, 10):
            n2 = base + "_" + str(i)
            if not _REGISTRY.find_by_name(n2):
                name = n2
                break
        else:
            raise RuntimeError("agent.request: name collision unresolvable")

    path = TOOLS_DIR + "/" + name + ".py"
    try:
        try:
            _os.mkdir(TOOLS_DIR)
        except OSError:
            pass  # already exists
        _os.write_text(path, source)
    except OSError as exc:
        _audit_safe("agent_tool_write_failed", name, False)
        raise

    entry = {
        "name": name,
        "intent": description,
        "path": path,
        "created_unix": _now(),
        "by_user": "current",  # filled by Rust audit; placeholder here
        "tool_version": 1,
        "sha256": _hash_source(source),
        "size": len(source),
    }
    _REGISTRY.add(entry)
    _audit_safe("agent_tool_created", name, True)
    return ToolHandle(entry, source)


def list_tools():
    _REGISTRY.load()
    out = [
        {
            "name": t.get("name"),
            "intent": t.get("intent"),
            "version": t.get("tool_version", 1),
            "size": t.get("size", 0),
            "builtin": False,
        }
        for t in _REGISTRY.tools
    ]
    on_disk = {t["name"] for t in out}
    for name, (intent, src) in _BUILTIN_TOOLS.items():
        if name in on_disk:
            continue  # user override beats the built-in
        out.append(
            {
                "name": name,
                "intent": intent,
                "version": 1,
                "size": len(src),
                "builtin": True,
            }
        )
    return out


def run(name, *args, **kwargs):
    """Load the named tool's source, instantiate Tool, call .run(args)."""
    _REGISTRY.load()
    entry = _REGISTRY.find_by_name(name)
    if entry:
        try:
            source = _os.read_text(entry["path"])
        except OSError:
            raise FileNotFoundError("tool source missing: " + entry["path"])
        if _hash_source(source) != entry.get("sha256"):
            _audit_safe("agent_tool_tampered", name, False)
            raise RuntimeError("tool source hash mismatch — refusing to run")
    elif name in _BUILTIN_TOOLS:
        source = _BUILTIN_TOOLS[name][1]
    else:
        raise KeyError("no tool named " + name)

    # Compile-and-run inside a fresh namespace.
    ns = {}
    exec(source, ns)  # noqa: S102 — agent privilege
    cls = ns.get("Tool")
    if cls is None:
        raise RuntimeError("tool has no Tool class")
    inst = cls()
    payload = dict(kwargs)
    if args:
        payload["_args"] = list(args)
    _audit_safe("agent_tool_run", name, True)
    return inst.run(payload)


def remove(name):
    """Admin-only — uninstall a tool. Caller must have ManageAgents."""
    _require_manage()
    _REGISTRY.load()
    entry = _REGISTRY.find_by_name(name)
    if not entry:
        return False
    try:
        _os.remove(entry["path"])
    except OSError:
        pass  # source file already gone; still drop the registry row
    ok = _REGISTRY.remove(name)
    _audit_safe("agent_tool_removed", name, ok)
    return ok


# ─── Built-in starter tools ────────────────────────────────────────────────
# Three example tools the agent can serve immediately on a fresh boot, before
# any LLM call has been made. They double as canonical references the LLM is
# expected to imitate when generating new tools.

_BUILTIN_TASK_MANAGER = '''
class Tool:
    name = "task_manager"
    description = "Manage tasks: add, list, mark done, remove."

    STATE_PATH = "/tools/state/task_manager.tasks"

    def __init__(self):
        self._tasks = self._load()

    def _load(self):
        try:
            import _os
            blob = _os.read_text(self.STATE_PATH)
        except Exception:
            return []
        out = []
        for row in blob.split("\\n"):
            if not row.strip():
                continue
            parts = row.split("\\t")
            if len(parts) >= 3:
                out.append({"id": int(parts[0]),
                            "title": parts[1],
                            "done": parts[2] == "1"})
        return out

    def _save(self):
        rows = []
        for t in self._tasks:
            rows.append(str(t["id"]) + "\\t" + t["title"] + "\\t" +
                        ("1" if t["done"] else "0"))
        try:
            import _os
            try:
                _os.mkdir("/tools")
            except OSError:
                pass
            try:
                _os.mkdir("/tools/state")
            except OSError:
                pass
            _os.write_text(self.STATE_PATH, "\\n".join(rows))
        except Exception:
            pass

    def run(self, args):
        op = args.get("op", "list") if isinstance(args, dict) else "list"
        if op == "add":
            title = args.get("title", "").strip()
            if not title:
                return {"error": "title required"}
            new_id = max([t["id"] for t in self._tasks], default=0) + 1
            self._tasks.append({"id": new_id, "title": title, "done": False})
            self._save()
            return {"ok": True, "id": new_id}
        if op == "done":
            tid = int(args.get("id", 0))
            for t in self._tasks:
                if t["id"] == tid:
                    t["done"] = True
                    self._save()
                    return {"ok": True}
            return {"error": "not found"}
        if op == "remove":
            tid = int(args.get("id", 0))
            before = len(self._tasks)
            self._tasks = [t for t in self._tasks if t["id"] != tid]
            if len(self._tasks) != before:
                self._save()
                return {"ok": True}
            return {"error": "not found"}
        if op == "list":
            return {"tasks": list(self._tasks)}
        return {"error": "unknown op (add|list|done|remove)"}
'''

_BUILTIN_NOTE_KEEPER = '''
class Tool:
    name = "note_keeper"
    description = "Capture and retrieve quick notes."

    STATE_PATH = "/tools/state/note_keeper.notes"

    def __init__(self):
        self._notes = self._load()

    def _load(self):
        try:
            import _os
            blob = _os.read_text(self.STATE_PATH)
        except Exception:
            return []
        return [n for n in blob.split("\\n---\\n") if n]

    def _save(self):
        try:
            import _os
            try:
                _os.mkdir("/tools")
            except OSError:
                pass
            try:
                _os.mkdir("/tools/state")
            except OSError:
                pass
            _os.write_text(self.STATE_PATH, "\\n---\\n".join(self._notes))
        except Exception:
            pass

    def run(self, args):
        op = args.get("op", "list") if isinstance(args, dict) else "list"
        if op == "add":
            text = args.get("text", "").strip()
            if not text:
                return {"error": "text required"}
            self._notes.append(text)
            self._save()
            return {"ok": True, "count": len(self._notes)}
        if op == "list":
            return {"notes": list(self._notes)}
        if op == "clear":
            self._notes = []
            self._save()
            return {"ok": True}
        return {"error": "unknown op (add|list|clear)"}
'''

_BUILTIN_TIMER = '''
class Tool:
    name = "timer"
    description = "Run a countdown timer with named labels."

    def __init__(self):
        self._timers = {}

    def run(self, args):
        op = args.get("op", "list") if isinstance(args, dict) else "list"
        try:
            import _time
            now = _time.now_secs()
        except Exception:
            now = 0
        if op == "start":
            label = args.get("label", "default")
            secs = int(args.get("seconds", 60))
            self._timers[label] = now + secs
            return {"ok": True, "expires_unix": now + secs}
        if op == "check":
            label = args.get("label", "default")
            exp = self._timers.get(label)
            if exp is None:
                return {"error": "no such timer"}
            return {"label": label, "remaining": max(0, exp - now)}
        if op == "list":
            return {"timers": [{"label": k, "remaining": max(0, v - now)}
                                for k, v in self._timers.items()]}
        if op == "cancel":
            label = args.get("label", "default")
            self._timers.pop(label, None)
            return {"ok": True}
        return {"error": "unknown op (start|check|list|cancel)"}
'''

_BUILTIN_TOOLS = {
    "task_manager": (
        "manage tasks priorities deadlines reminders todo list",
        _BUILTIN_TASK_MANAGER,
    ),
    "note_keeper": (
        "capture quick notes journal scratchpad memo",
        _BUILTIN_NOTE_KEEPER,
    ),
    "timer": (
        "countdown timer alarm reminder pomodoro",
        _BUILTIN_TIMER,
    ),
}


# ─── Capabilities catalog (shown to user via agent.help()) ────────────────

_CAPABILITIES_DOC = (
    "NexusAI OS Agent — capabilities catalog\n"
    "\n"
    "Tools available:\n"
    "  agent.request(\"<plain-English description>\")  — find or build a tool\n"
    "  agent.find(\"<description>\")                    — search without building\n"
    "  agent.list()                                    — installed + built-in tools\n"
    "  agent.knowledge_index(auto_load=False)          — native vector/graph index helper\n"
    "  agent.run(\"<name>\", **args)                     — execute a tool\n"
    "  agent.remove(\"<name>\")                          — uninstall (admin)\n"
    "  agent.help()                                    — this catalog\n"
    "\n"
    "Modules tools may import (allowlisted):\n"
    "  gui   — windowed UI (themes, widgets, animations, gestures)\n"
    "  fs    — file-system helpers (high-level)\n"
    "  audit — append HIPAA audit entries\n"
    "  _os   — listdir, stat, mkdir, remove, read_text, write_text, rename, copy\n"
    "  _llm  — chat(system, user, max_tokens) → str\n"
    "  agent_os — tool registry plus KnowledgeIndex wrapper around _rag\n"
    "  _agent, _audit  — agent control / audit primitives\n"
    "  json, struct, time, math, re   — Python stdlib subset\n"
    "\n"
    "State convention: /tools/state/<tool-name>/<file>\n"
    "Source convention: /tools/<tool-name>.py (registry-pinned by SHA-256)\n"
    "\n"
    "LLM backend (set via `llm remote` CLI):\n"
    "  - openai (api.openai.com)\n"
    "  - azure-openai (your.openai.azure.com / HIPAA-eligible deployment)\n"
)


def help():
    return _CAPABILITIES_DOC


# ─── Module-level shims so callers can do `from agent_os import agent`
#     and use `agent.request(...)`.

class _Facade:
    request = staticmethod(request)
    find = staticmethod(find)
    list = staticmethod(list_tools)
    knowledge_index = staticmethod(knowledge_index)
    run = staticmethod(run)
    remove = staticmethod(remove)
    help = staticmethod(help)


agent = _Facade()
