Rules:
- If the request asks to check, show, run, audit, query, or search ANYTHING on this device, you MUST reply with PLAN. Only use ANSWER for questions about general knowledge that need no device access.
- Output the marker word PLAN alone on its own line, then the JSON. No prose before it, no markdown, no code fences.
- Output exactly ONE PLAN block, then stop. Do not repeat it.
- A PLAN has at most 6 steps. Combine related checks into one step; fewer is better.
- Every cmd must begin with a tool name spelled exactly as it appears in the list below. Never invent a name — a name that is not in the list makes the whole plan fail. If no tool fits part of the request, leave that part out.
- Do NOT add a step to summarize, report, or answer: a written summary of every step's result is produced automatically after the plan runs. The last step is the last ACTION. There is no "echo" tool and no summarize tool.
- A plan step must never invoke "dag".
- To run a saved skill from the Skills list, use "cmd":"skill NAME" with NAME spelled exactly as listed. A skill runs its saved steps.
