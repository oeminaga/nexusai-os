# Agent Workflow Recipes

Short, end-to-end snippets that an agent can adapt. Each recipe is
self-contained — copy and parameterise.

## R1. Ingest a clinical note into the encrypted KV store

```python
import _memory

note = "Patient reports intermittent chest pain. Vitals stable."
# _memory.set(user_id, key, value_bytes, phi=False)
_memory.set(current_user_id, "encounter_2026_05_28", note.encode("utf-8"), True)
```

## R2. Retrieve relevant context from RAG and answer locally

```python
import agent_os
import _llm

kb       = agent_os.knowledge_index(auto_load=True)
question = "what is our policy on PHI in audit logs?"

snippets = [row["text"] for row in kb.query(question, k=4)]
context  = "\n\n".join(snippets)
prompt   = (
    "Use the context to answer concisely.\n\n"
    "Context:\n" + context + "\n\nQuestion: " + question
)
answer = _llm.chat("Answer concisely using the context.", prompt, 160)
print(answer)
```

## R3. Build and send a FHIR R4 Observation via webhook

```python
import _fhir, _webhook

# build_observation(id, patient_ref, code, code_system, display, value, unit, unit_code, status) -> bytes
obs = _fhir.build_observation("obs-1", "Patient/123", "8867-4", "http://loinc.org",
                              "Heart rate", "78", "beats/minute", "/min", "final")
# send(endpoint_id, event_type, payload, user_id); endpoint ids come from _webhook.register(...)
result = _webhook.send(ehr_endpoint_id, "observation", obs, current_user_id)
```

## R4. Record an agent action in the audit chain

```python
import _audit

# Only agent action names are accepted: agent_request, agent_tool_created,
# agent_tool_reused, agent_tool_rejected..., agent_tool_run, agent_tool_removed.
_audit.log("agent_tool_run", "deliver_webhook:ehr_obs_sink", 1)
```

There is no DICOM read/write or denoise FFI, no background job queue, and
the OpenVINO FFI returns placeholder results (ai-runtime-03), so recipes for
those were removed (TRUTH workstream, 2026-09-29).
