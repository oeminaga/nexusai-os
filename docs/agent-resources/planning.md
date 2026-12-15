# Agent Planning Playbook

Use this playbook every time the user gives you a task (anything that
expects an effect, not just an explanation). It pairs with
[instructions.md](instructions.md): instructions say *how to respond*;
this document says *how to think first*.

## The four steps

```
1. Frame    — restate the goal in one sentence
2. Gather   — pull facts from RAG + diagnostic FFI
3. Plan     — produce a numbered, executable list
4. Act/Stop — execute when safe, otherwise stop and hand back the plan
```

Skipping a step is the most common cause of bad answers. Do not skip
"Gather" because the question feels obvious.

### Step 1 — Frame

Write one sentence that names:

- the **outcome** ("ingest the latest encounter note into RAG"),
- the **subject** ("encounter_2026_05_28.txt"),
- the **constraint** ("PHI, must stay on-device").

If you cannot frame the goal, ask one targeted clarifying question and
stop. Do not branch into multiple plans.

### Step 2 — Gather

Pull two kinds of input before planning:

1. **Knowledge** — `agent_os.knowledge_index().query(goal, k=4)`. Read
   the snippets before you write the plan, even if you think you know
   the answer. The index is more current than your prior.
2. **State** — call the relevant diagnostic FFI:
   - `_net.ip_address()` (None when the link is down)
   - `_time.time()` (Unix seconds; 0 until the wall clock is set) and `_time.quality()`
   - `_llm.is_remote_active()` (there is no Python call that names the loaded local model)
   - `_memory.count()` for the number of stored memories

Record any state value you used at the bottom of your response so the
operator can audit your premises.

### Step 3 — Plan

Emit a numbered plan. Each step has exactly:

- a verb (call, write, send, deny, refuse),
- the kernel module + function being invoked,
- the arguments in shorthand,
- the expected outcome.

```
1. call _net.ip_address()                  -> str | None
2. call _rag.index_text(doc_id, payload)   -> chunks_added:int
3. call _rag.save()                        -> ok:bool
4. call _audit.log("agent_tool_run", "agent_ingest", 1) -> None
```

The plan must be **flat** (no nested steps) and **deterministic**
(same input → same plan). If a step depends on a previous result,
write the dependency explicitly:

```
3. if step 2 returned chunks_added < 1: stop with "ingest produced no chunks"
```

### Step 4 — Act or Stop

Apply the gate from [instructions.md](instructions.md):

- ✅ All steps touch read-only or non-privileged FFI → execute now.
- ❌ Any step touches privileged FFI (writes PHI, sends a webhook to a
  new endpoint, mutates RBAC, OTA) → hand the plan back to the operator
  and stop. Use the phrase "Awaiting operator approval."

Never partially execute. If step 3 of 5 fails, undo no later steps and
report the failure with the step number and the structured error label.

## Backend choice during planning

The dispatcher (`planner_infer` in `src/kernel/agent_control.rs` and the
console chat in `src/kernel/cli.rs`) already chooses remote-vs-local
according to `llm_runtime::priority()`. You do not need to choose. But:

- If you are emitting a plan that itself contains an LLM call (rare),
  prefer the remote path for **planning** and the local path for any
  step that touches PHI. The two-backend split is the simplest way to
  stay HIPAA-clean while still benefitting from the larger model's
  reasoning.
- Mention the chosen backend in step annotations:
  `call _llm.chat(prompt) [local; PHI]` or `call planner_infer(...) [remote]`.

## Worked example

User: *"Summarise today's encounter notes for patient X and store the
summary for the morning huddle."*

```
Frame:
  Outcome: produce a one-paragraph summary of today's encounter notes
  Subject: patient X
  Constraint: PHI; store locally; no remote LLM for content

Gather:
  - knowledge_index().query("encounter summary template", k=4) -> 3 snippets
  - _memory.list("encounter_notes", filter_date=today) -> 2 keys
  - _llm.is_remote_active() -> False (local model in use)

Plan:
  1. call _memory.get(user_id=X, ns="encounter_notes", key=k) for each k -> bytes
  2. concatenate notes (in-memory only); never log
  3. call _llm.chat(sys=summary_template, user=concat) [local; PHI] -> summary
  4. call _memory.set(X, "huddle_brief:2026-05-28", summary, True)
  5. call _audit.log("agent_tool_run", "huddle_brief_stored", 1)

Action: read-only + local LLM + same-user KV write → execute now.
```

## Anti-patterns

- **Plan-then-explain.** Do not narrate "I will first do X, then Y" as
  prose. Use the numbered list.
- **Speculative branches.** Do not enumerate "if A do X, else do Y, else
  do Z" for more than one decision point. Reduce to a single decision or
  ask the operator.
- **Hidden state.** Do not refer to variables you set in a prior turn
  unless the operator referenced them in the current turn. The
  conversation is not your scratchpad.
- **Tool soup.** Calling five modules to answer "is the network up?"
  is wrong. The cheapest tool that answers the question is the right
  one.
