"""Native OS-backed RAG demo for NexusAI OS.

Usage:
  import demo_native_rag
  demo_native_rag.run_demo()
"""

import agent_os


_POLICY_DOC = (
    "Firewall policy baseline for clinics and regulated workloads. "
    + ("alpha " * 48)
    + "Appendix covers retention windows, signed audit trails, and backup verification. "
    + ("beta " * 18)
)

_WIFI_DOC = "WiFi channel scan configuration and SSID inspection for guest access networks."


def _print_hits(title, hits):
    print(title)
    for idx, hit in enumerate(hits):
        print("  [%d] %s" % (idx + 1, hit.get("id", "?")))
        print("      %s" % hit.get("text", ""))


def run_demo():
    idx = agent_os.knowledge_index(auto_load=False)
    idx.clear()

    added_policy = idx.add_text("policy-demo", _POLICY_DOC)
    added_wifi = idx.add_text("wifi-demo", _WIFI_DOC)
    saved = idx.save()

    idx.clear()
    restored = idx.load()

    fuzzy_hits = idx.query("firewalls auditing baseline", k=2)
    graph_hits = idx.query_graph("firewalls auditing baseline", k=4)

    print("Native RAG demo")
    print("  added chunks: policy=%d wifi=%d" % (added_policy, added_wifi))
    print("  saved=%s restored=%s total_chunks=%d" % (str(saved), str(restored), idx.count()))
    _print_hits("Fuzzy query hits:", fuzzy_hits)
    _print_hits("Graph-expanded query hits:", graph_hits)

    return {
        "saved": saved,
        "restored": restored,
        "count": idx.count(),
        "fuzzy": fuzzy_hits,
        "graph": graph_hits,
    }


if __name__ == "__main__":
    run_demo()
