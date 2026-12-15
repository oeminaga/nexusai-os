# Console and chat

## Commands vs chat

Short ASCII shell-shaped input runs as a command; sentence-like input goes to
the LLM as chat. A known command name still runs as a command; to ask ABOUT a
command, phrase it as a sentence ("what does llm route show?").

## Conversation memory

The console keeps the last 4 chat turns and replays them into each prompt so
the model has context. A bad or degenerate reply in that history gets parroted
by later turns — clear it without rebooting:

- `agent chat reset` — clear the conversation memory; next turn starts fresh.

The up-arrow command-line recall history is separate and never reaches the
model. Secret-bearing commands (e.g. `wifi configure`, `llm remote key`) are
excluded from it.

## Cancelling work

Ctrl-C (or Enter while the console is busy) cancels a running inference,
plan turn, or benchmark sweep.

## Pager

Long output is paged. Space/Enter advances, q quits.

## Getting help

- `handbook search <terms>` — find handbook passages.
- `handbook show <topic>` — print a full topic.
- `handbook ask <question>` — LLM answer grounded in the handbook.
- `help` — static command summary.

Usage questions typed as chat ("how do I verify a model pack?") are
answered directly from the built-in handbook when the console is on the
local route — the matching passages print instantly, no inference.  With a
remote endpoint configured, the same questions get a synthesized answer
with handbook context prepended (auto-RAG).
