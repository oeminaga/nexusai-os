---
description: Sign and deploy a NexusAI driver after explicit target confirmation
---

Read `.agents/skills/nexusai-os-dev/SKILL.md` and
`docs/development/remote-developer-tool.md`. Treat this command as the user's
explicit request to deploy only the package and target described below. If the
package, manifest version, signing-key path, host, port, identity, or
known_hosts path is missing or ambiguous, ask before changing a device. Keep
strict host-key checking. Never read or print private-key contents. Build and
sign with the shared CLI, then use `nxdev driver push` with read-back
verification. Repeat the full-kernel-privilege warning for native EL1.

Confirmed package and target: $ARGUMENTS
