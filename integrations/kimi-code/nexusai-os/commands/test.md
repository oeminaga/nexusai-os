---
description: Run the NexusAI tests that cover an OS or driver change
---

Read `.agents/skills/nexusai-os-dev/SKILL.md`. Select the narrowest real test
that covers this request, run it, and inspect the result. Use
`node tools/vscode-nexusai/src/cli.js test-drivers` or `make test-nxdrv` for
the driver host gate, and the documented QEMU target for an end-to-end
request. Do not substitute imports or compilation for behavioral tests.

Test request: $ARGUMENTS
