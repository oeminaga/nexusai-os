"""
test_langchain_native_rag.py - verify langchain prefers the native _rag backend
when it is available, while still shaping results like Document objects.
"""

import importlib
import sys
import types

_indexed = []


def _index_text(path, data):
    text = data.decode("utf-8") if isinstance(data, (bytes, bytearray)) else str(data)
    _indexed.append((path, text))
    return 1


def _query(text, k=4):
    if "firewall" not in text:
        return []
    return [
        ("policy", "Firewall policy audit workflow and network rules."),
        ("policy", "Firewall policy audit workflow and network rules."),
        ("wifi", "WiFi channel scan configuration and SSID inspection."),
    ][:k]


def _query_graph(text, k=4):
    if "firewall" not in text:
        return []
    return [
        ("policy", "Firewall policy audit workflow and network rules."),
        ("policy", "Firewall policy appendix and retention window."),
        ("wifi", "WiFi channel scan configuration and SSID inspection."),
    ][:k]


native = types.SimpleNamespace(
    index_text=_index_text,
    query=_query,
    query_graph=_query_graph,
    clear=lambda: _indexed.clear(),
    count=lambda: len(_indexed),
)
sys.modules["_rag"] = native
sys.modules.pop("langchain", None)

langchain = importlib.import_module("langchain")

Document = langchain.Document
DeterministicEmbeddings = langchain.DeterministicEmbeddings
InMemoryVectorStore = langchain.InMemoryVectorStore
InMemoryGraphVectorStore = langchain.InMemoryGraphVectorStore

embedder = DeterministicEmbeddings(dimensions=32)
docs = [
    Document("Firewall policy audit workflow and network rules.", metadata={"source": "policy.md"}),
    Document("WiFi channel scan configuration and SSID inspection.", metadata={"source": "wifi.md"}),
]

store = InMemoryVectorStore(embedding=embedder)
store.add_documents(docs, ids=["policy", "wifi"])
assert _indexed[0][0] == "policy"
assert _indexed[1][0] == "wifi"

ranked = store.similarity_search_with_score("firewall audit policy", k=2)
assert len(ranked) == 2
assert ranked[0][0].metadata["id"] == "policy"
assert ranked[0][1] >= ranked[1][1]

graph_store = InMemoryGraphVectorStore(embedding=embedder)
graph_store.add_documents(docs, ids=["policy", "wifi"])
graph_store.add_edge("policy", "wifi", "depends_on")

graph_hits = graph_store.similarity_search_with_graph("firewall audit policy", k=1, depth=1)
assert graph_hits[0].metadata["id"] == "policy"
assert any("appendix and retention window" in doc.page_content for doc in graph_hits)
assert any(doc.metadata["id"] == "wifi" for doc in graph_hits)

print("PASS: test_langchain_native_rag")
