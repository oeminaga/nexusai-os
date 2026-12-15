---
description: Build the NexusAI kernel or an existing driver package locally
---

Read `.agents/skills/nexusai-os-dev/SKILL.md`. For a kernel request use
`node tools/vscode-nexusai/src/cli.js build-kernel`; for a named driver use
`node tools/vscode-nexusai/src/cli.js build-driver --name <name>`. Run the real
command and report its exit status and artifact. Do not sign or deploy.

Build request: $ARGUMENTS
