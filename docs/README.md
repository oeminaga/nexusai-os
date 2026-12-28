# NexusAI OS documentation index

Start with the operator handbook ([../HANDBOOK.md](../HANDBOOK.md)) and the
release gate ([PRODUCTION_READINESS.md](PRODUCTION_READINESS.md)). Security
posture and known limitations: [../SECURITY.md](../SECURITY.md).

| Area | Where |
|---|---|
| Architecture (LLM runtime, PCI, CPU features, display, flashing) | [architecture/](architecture/) |
| Deployment (A/B layout, verified boot, flashing) | [deployment/](deployment/) |
| Development (app development, branching, releases) | [development/](development/) |
| Device management: signed profiles, lock, check-in | [development/mdm.md](development/mdm.md) |
| Apps that restart and keep their state | [development/app-profile.md](development/app-profile.md) |
| Medical listeners, hospital look-ups, sending results, app access | [medical-listeners](development/medical-listeners.md), [medical-remote](development/medical-remote.md), [medical-send](development/medical-send.md), [app-medical-access](development/app-medical-access.md) |
| Management API (OpenAPI, GraphQL, gRPC protos) | [api/](api/) and [MGMT_CHANNELS.md](MGMT_CHANNELS.md) |
| Feature inventory, build and run recipes, console reference | [REFERENCE.md](REFERENCE.md) |
| Device-side Python API | [python_api/README.md](python_api/README.md) |
| On-device handbook topics (compiled into the image) | [ondevice_handbook/](ondevice_handbook/) |
| Agent system-prompt resources (staged onto the device) | [agent-resources/](agent-resources/) |
| Compliance program (UCF is the source of truth) | [compliance/UCF.md](compliance/UCF.md) |
| Security tooling and gates | [security/](security/) |
| Design RFCs | [rfcs/](rfcs/) |
| NPU notes | [npu/](npu/) |
| GUI (NXUI language, fonts, readiness) | [gui/](gui/) |
| Board evidence and board gates | [evidence/board/](evidence/board/) |

Internal material that is not operator documentation and is excluded from
the documentation gates: `superpowers/` (implementation plans and specs)
and `OS_GAP_REVIEW_2026-09-29.md` / `OS_GAP_REVIEW_2026-10-10.md` (the gap
reviews these plans remediate).

Documentation is checked in CI by `tools/docs/doc_truth.py` (claims, make
targets, private paths, links, API paths, FFI names, `llm` verbs, SIEM
schema, version) and
`tools/compliance/ucf_export.py --check` (compliance corpus).
