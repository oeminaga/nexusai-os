# RAG (retrieval-augmented generation)

## What it is

In-kernel RAG: a fixed-size chunk store (2048 chunks x 256 B) built from
files on the kernel filesystem. Retrieval is hybrid keyword + hashed-vector
scoring in pure integer arithmetic — no floats, no LLM at index or query
time — with same-document neighbour expansion during context assembly.

## Commands

- `rag status` — chunk count + index path.
- `rag build <path>` — index a file from the kernel FS (reads up to 10 KiB).
- `rag query <terms>` — print top-K matching excerpts.
- `rag answer <question>` — LLM answer grounded in the top-2 directly
  matching chunks (no neighbour expansion — the small local author grounds
  better on less context); needs a working LLM route (local model or
  `llm remote`). Same pipeline serves `handbook ask`. Two guards keep the
  answer honest: if the question shares no content word with the top chunk,
  the closest passages are printed with a low-confidence note instead of
  generating; and when the top hit is a handbook passage and no remote
  model is configured, the passages are printed verbatim — grounded
  synthesis is a remote-model capability, so the local model never
  paraphrases handbook text.
- `rag save` / `rag load` — persist/restore the index at
  `/etc/agentic/rag-index.bin`.
- `rag clear` — wipe the in-memory index.
- `rag graph [status|show <x>|mode [det|llm]|extract|save|load]` — knowledge
  graph over the indexed chunks (entity table + expansion mode).

## The handbook is always indexed

The compiled-in handbook — the `handbook list` topics AND the full operator
handbook (HANDBOOK.md, indexed as `/handbook/HANDBOOK.md`) — is indexed
automatically at boot when no handbook chunks are present, and again after
`rag clear`. Its chunks are ephemeral: excluded from `rag save`/`rag load`
on purpose, so the text served always comes from the RUNNING binary — a
saved index can never resurrect outdated handbook content.

## Chat integration

Plain chat (and `handbook ask`) forwards to the `rag answer`
pipeline, so `rag build`-ed docs ground answers without a manual query.

## Persistence caveat

On default images the FS key is random per boot, so a saved index does not
survive reboot — the handbook re-indexes itself; re-run `rag build` for
your own files (or use the provisioned-hmac persistence strategy).
