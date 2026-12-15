"""Verify agent_os exposes a high-level native knowledge-index helper."""

import importlib
import sys
import types

files = {
    "/docs/clinic.txt": "Clinic firewall audit baseline and signed logs.",
}
persisted = []
active = []


def _index_text(doc_id, data):
    text = data.decode("utf-8") if isinstance(data, (bytes, bytearray)) else str(data)
    active.append((str(doc_id), text))
    return 1


def _query(text, k=4):
    if "firewall" not in text:
        return []
    rows = [(doc_id, payload) for doc_id, payload in active]
    return rows[:k]


def _query_graph(text, k=4):
    if "firewall" not in text:
        return []
    rows = [(doc_id, payload) for doc_id, payload in active]
    rows.append(("policy-appendix", "Appendix covers retention windows and backup verification."))
    return rows[:k]


def _save():
    persisted[:] = list(active)
    return True


def _load():
    active[:] = list(persisted)
    return True


def _clear():
    active[:] = []


native_rag = types.SimpleNamespace(
    index_text=_index_text,
    query=_query,
    query_graph=_query_graph,
    save=_save,
    load=_load,
    clear=_clear,
    count=lambda: len(active),
)

sys.modules["_rag"] = native_rag
sys.modules["_llm"] = types.SimpleNamespace(chat=lambda *args, **kwargs: "")
sys.modules["_audit"] = types.SimpleNamespace(log=lambda *args, **kwargs: None)
sys.modules["_os"] = types.SimpleNamespace(
    read_text=lambda path: files[path],
    write_text=lambda path, text: files.__setitem__(path, text),
    mkdir=lambda path: None,
)
sys.modules.pop("agent_os", None)

agent_os = importlib.import_module("agent_os")

idx = agent_os.knowledge_index(auto_load=False)
assert idx.add_text("policy-demo", "Firewall policy baseline for clinics.") == 1
assert idx.add_file("/docs/clinic.txt") == 1
assert idx.count() == 2
assert idx.save() is True

idx.clear()
assert idx.count() == 0
assert idx.load() is True
assert idx.count() == 2

hits = idx.query("firewall baseline", k=2)
assert hits[0]["id"] == "policy-demo"
assert "Firewall policy baseline" in hits[0]["text"]

graph_hits = idx.query_graph("firewall baseline", k=4)
assert any(hit["id"] == "policy-appendix" for hit in graph_hits)

facade_idx = agent_os.agent.knowledge_index(auto_load=True)
assert facade_idx.count() == 2
assert "knowledge_index" in agent_os.help()

print("PASS: test_agent_os_knowledge_index")
