# Agent Knowledge Resources

These documents are the baseline knowledge pack for autonomous agents running
inside NexusAI OS. They are intentionally short and chunk-friendly so that
the in-kernel hybrid vector/graph store (`src/kernel/rag.rs`) retrieves the
right context for an agent's question without flooding the LLM prompt.

| File | Purpose |
|------|---------|
| [instructions.md](instructions.md) | Canonical agent operating contract — identity, response shape, decision order. Loaded as the system prompt by `agent_os.answer`. |
| [planning.md](planning.md) | Four-step planning playbook (Frame → Gather → Plan → Act/Stop) with a worked PHI-safe example. |
| [kernel-api.md](kernel-api.md) | Catalogue of MicroPython modules the agent can import and call. |
| [policy.md](policy.md) | What an agent must (and must not) do under the HIPAA / FDA posture. |
| [recipes.md](recipes.md) | Common workflows wired up as concrete code snippets. |

`instructions.md` and `policy.md` are the load-bearing pair — every agent
session reads them. The other three are retrieved on demand by the RAG
index when the user's question matches.

## Ingesting at agent start

```python
import agent_os

kb = agent_os.knowledge_index(auto_load=True)
for path in (
    "/system/docs/agent-resources/instructions.md",
    "/system/docs/agent-resources/planning.md",
    "/system/docs/agent-resources/kernel-api.md",
    "/system/docs/agent-resources/policy.md",
    "/system/docs/agent-resources/recipes.md",
):
    kb.add_file(path)
kb.save()
```

Or, easier, use the bundled helper which runs the loop above and pins
the system prompt at the same time:

```python
import agent_os
agent_os.bootstrap_agent()
answer = agent_os.answer("Is NTP synced and what's the active LLM?")
print(answer)
```

The `/system/docs/...` prefix maps to the read-only system documentation
partition staged into the FS image. Operators who customise the image can
add their own clinical or site-specific documents to the same directory and
they will be picked up by the loop above without any code change.

## When to extend

Add a new file here when:

- A new MicroPython module is registered via `MP_REGISTER_MODULE` in
  `micropython_port/nexusai_mp.c` — document the surface in `kernel-api.md`.
- A new compliance constraint lands (e.g. a regional data-residency rule) —
  state the rule in `policy.md`.
- A new clinical workflow is supported end-to-end — add the recipe to
  `recipes.md`.

Keep each section under ~40 lines so RAG retrieval stays focused.
