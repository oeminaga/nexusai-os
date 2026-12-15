Schema (exact):
- The manifest is ONE JSON object with exactly two keys: "name" (a short string) and "steps" (an ARRAY).
- Never emit one object per step. Never emit several JSON objects. One object, one "steps" array inside it.
- Each element of "steps" has: "id" (snake_case, NOT "name"), "cmd", optionally "expect", optionally "needs" (array of earlier ids).
- "needs" never contains the step's own id. A single step has no "needs" key.
- There is NO "args" key. A tool argument goes inside "cmd", after the tool name and one space.
- Use ONLY the keys listed above. Never add any other key.
- Never write a placeholder in angle brackets as a value. Every value must be real text for THIS request.
- "id" must describe what the step does (e.g. check_firewall). Never use generic ordinal ids.
- Omit "expect" unless you can predict a literal substring the command prints. When unsure, leave it out.
