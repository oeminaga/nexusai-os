---
description: Create an EL0 I2C or native EL1 NexusAI driver without deploying it
---

Read `.agents/skills/nexusai-os-dev/SKILL.md`, then follow
`.agents/skills/nexusai-driver/SKILL.md`. Parse the driver requirements below,
then use `node tools/vscode-nexusai/src/cli.js new-driver` with explicit
validated arguments. Do not hand-author an NXDRV trailer and do not deploy.
For native EL1, state the full-kernel-privilege risk and require --resident,
--irq, or both. Open the generated driver.c or driver.rs and summarize the next edit.

Driver requirements: $ARGUMENTS
