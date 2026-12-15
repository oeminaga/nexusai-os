"""
Basic regression checks for the local RAG pipeline.
"""

from pathlib import Path
import shutil
import sys

ROOT = Path(__file__).resolve().parents[2]
TOOLS_DIR = ROOT / "tools"
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import rag_system  # noqa: E402


def main() -> None:
    tmp_root = ROOT / ".state" / "tests" / "rag-mini"
    if tmp_root.exists():
        shutil.rmtree(tmp_root)
    tmp_root.mkdir(parents=True, exist_ok=True)

    docs = tmp_root / "docs"
    docs.mkdir(parents=True, exist_ok=True)
    architecture = docs / "architecture"
    architecture.mkdir(parents=True, exist_ok=True)
    src_kernel = tmp_root / "src" / "kernel"
    src_kernel.mkdir(parents=True, exist_ok=True)

    (docs / "network.md").write_text(
        """
NexusAI networking includes firewall policies and WiFi configuration.
Use firewall audit workflows to verify defaults.
""".strip(),
        encoding="utf-8",
    )
    (docs / "llm.md").write_text(
        """
The LLM runtime supports model register, model select, and llm infer commands.
Use llm status to check backend and error state.
""".strip(),
        encoding="utf-8",
    )
    (ROOT / ".state" / "tests" / "rag-mini" / "README.md").write_text(
        """
## Host-side RAG workflow

```bash
python3 tools/rag_system.py query --index .state/rag/index.json --question "How does llm fallback work?" --top-k 2
python3 tools/rag_system.py answer --index .state/rag/index.json --question "How does llm fallback work?" --offline
```
""".strip(),
        encoding="utf-8",
    )
    (architecture / "llm-runtime.md").write_text(
        """
When the LLM planner is unavailable, the agent uses a deterministic fallback path.
This fallback keeps policy decisions bounded and avoids unsafe free-form actions.
""".strip(),
        encoding="utf-8",
    )
    (src_kernel / "agent.rs").write_text(
        """
pub fn run_agent_workflow_scan() {
    // agent workflow scan kernel path
}
""".strip(),
        encoding="utf-8",
    )

    chunks = rag_system.collect_chunks(
        tmp_root,
        include_extensions=[".md"],
        excludes=[],
    )
    assert len(chunks) >= 2, "expected at least two chunks"

    index = rag_system.build_tfidf(chunks)
    assert int(index.get("chunk_count", 0)) >= 2, "expected indexed chunks"

    results = rag_system.query_index(index, "How do I check llm status?", top_k=2)
    assert results, "expected retrieval results"

    top = results[0][1]
    assert "llm" in str(top["text"]).lower(), "expected llm chunk to rank first"

    retrieval = rag_system.retrieval_results(index, "How do I check llm status?", top_k=2)
    assert retrieval[0]["score"] >= retrieval[0]["tfidf_score"], "expected hybrid score fields"

    context = rag_system.format_context(retrieval)
    assert "source:" in context, "expected source annotations"

    preset_chunks = rag_system.collect_chunks(
        tmp_root,
        include_extensions=[".rs"],
        excludes=[],
        include_prefixes=["src/kernel/"],
    )
    assert preset_chunks, "expected kernel-only preset filtering to keep kernel files"

    docs_chunks = rag_system.collect_chunks(
        tmp_root,
        include_extensions=[".md"],
        excludes=[],
        include_prefixes=["docs/", "README.md"],
    )
    docs_index = rag_system.build_tfidf(docs_chunks)
    docs_results = rag_system.retrieval_results(
        docs_index,
        "How does llm fallback work?",
        top_k=2,
        retrieval_mode="keyword",
        source_preset="docs-only",
    )
    assert docs_results, "expected docs retrieval results"
    top_path = str(docs_results[0]["chunk"]["path"])
    assert top_path.startswith("docs/architecture/"), "expected conceptual docs to outrank README command snippets"

    print("PASS: test_rag_system")


if __name__ == "__main__":
    main()
