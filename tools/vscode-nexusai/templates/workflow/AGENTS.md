# NexusAI workflow project

This directory holds NexusAI OS workflow files (`<name>.workflow.json` or
`<name>.workflow.yaml`, format `nxworkflow/1`). The on-device agent runs a
workflow by name; each step calls a tool that already exists on the device.

Instructions for an AI coding assistant working here:

- The reference is `docs/development/workflows.md` in the NexusAI OS
  repository. Use only the keys it documents; unknown keys are refused.
- After every edit, check the file from the NexusAI OS repository:

  ```bash
  python3 tools/nxdev.py workflow check <path to the file>
  ```

  A refusal prints a code `WFnn` and the reason. Fix it and check again.
- Never invent tool names. Use tools from the repository seed, or check
  against a device with `workflow check --device`.
- The file name must equal the `name` key plus `.workflow.json` or
  `.workflow.yaml`.
- A workflow has no loops, conditions, schedules, scripts or own tools.
- `publisher` is a label. The device shows it as unverified. Do not call a
  workflow signed, verified or certified.
- `python3 tools/nxdev.py workflow push <file>` installs on a device. Run it
  only after the user confirmed the target host and the file. Never use
  `--insecure` unless the user asks for it on an isolated lab device, and
  never read or print private-key contents.
- Report what was checked and what was deployed. A host or QEMU result is
  not a physical-board result.
