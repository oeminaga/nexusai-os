# Welcome to NexusAI OS

NexusAI OS is a bare-metal single-binary OS for AArch64 edge devices with an
on-device LLM, an agent control plane, and a HIPAA-bound compliance posture.
Everything is operated from this serial console.

## First commands

- `help` — static list of the most common commands.
- `handbook list` — topics in this built-in handbook.
- `handbook search <terms>` — keyword search over the handbook (no LLM).
- `handbook ask <question>` — answer grounded in handbook content (uses the LLM).
- `status` — aggregate OS status (fs/security/npu/ota/llm/agent).
- `llm route` — which model serves chat, plans, and benchmarks right now.

## How the console works

Type a command (`llm status`) and it runs. Type a sentence — a question
or a request — and it is routed to the LLM as chat.  Questions
phrased like commands still reach the model. Ctrl-C or Enter cancels a
running inference.

## Where things live

- Handbook content: compiled into the kernel, auto-indexed at boot into the
  RAG store (`rag status` shows chunk count).
- Config: `/etc/nexusai.conf`, `/etc/agentic/`.
- Logs: `/var/log/` (e.g. `/var/log/rag-last-answer.txt`).
