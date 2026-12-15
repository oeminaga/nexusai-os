# Agent: plans, skills, workflows

## How a console turn works

A request is routed to the plan author (planner slot when configured, else
the primary model; remote first when configured). The author replies PLAN
(JSON manifest of tool steps, max 6) or ANSWER (direct text). Plans are
validated (strict parse, step cap, tool allowlist) and executed; a written
summary of step results is produced automatically. A `need_tool:` step or
an unrouted tool gets one widened retry, then `no suitable tool`.

## Routing, tools and skills (data, no rebuild)

- Tools/skills are files under /etc/agentic seeded at boot; a BM25 router
  picks the top 8 the planner sees per request.
- `agent route "<request>"` - scored candidates and the routed set. Run it
  after `agent: no suitable tool among N considered`.
- `agent tool add|edit <name> <json>` / `rm` / `list` / `show`. Manifest:
  {"name":"heap","description":"Kernel heap status","cli_template":"free",
  "tier":"advisory","examples":["how much heap is free"]}; `parameters`
  is needed when cli_template has {arg}. Authorization applies to the
  RENDERED command at execution time.
- `agent skill add|edit|save <name> <path-to-SKILL.md>`, `run`, `list`,
  `show`, `rm`. SKILL.md = frontmatter (name, description, cost_tokens)
  plus one json taskgraph; plans call "cmd":"skill NAME". Seeded: 53
  (net-check, triage, system-health, ...).
- Edits are never overwritten at boot; a removed seeded tool returns.
- Built-in `handbook_search` lets plans consult this handbook.

## Planner prompt and bench

- `llm prompt set|reset planner.rules` (also system, schema, example,
  layout); bad templates are rejected at set time.
- `agent plan prompt <request>` - the exact planner prompt sent.
- `agent plan bench [normal|comprehensive]` - 10/30/100-request gate,
  nothing executes; 80% passes. `bench list|add|remove|load|reset` edits it.

## Internet search (web_search)

- The agent can call `web_search` (arg: query text) like any built-in tool
  when a question needs live internet facts rather than indexed docs
  (`rag_query`/`handbook_search` cover those).
- Prerequisites (see the network topic): `web-search configure <url>`,
  `server-pin add <host> <leaf-sha256>` on HIPAA images, and autonomy
  `agent autonomy full` — the tool is tier Full (outbound fetch).

## Configure the agent

- `agent enable` / `agent disable` — agent control plane on/off; enable
  starts in staged mode. Writes /etc/agentic/agent.conf (enabled=,
  autonomy=, planning_budget_ms=).
- `agent autonomy off|advisory|staged|full` — what the agent may do:
  advisory only recommends, staged queues actions for approval, full
  applies them directly. `agent status` / `agent dashboard` show the
  current mode.
- `agent budget <ms>` — planning time budget per decision.
- To configure which model authors plans and chat: `llm remote key
  <api_key> [model]` or a local model plus `llm priority`; `llm route`
  shows the live authors.
- agent.conf persists only on a persistent-FS image (blk-tf-sdmmc +
  provisioned-hmac); on default images it resets at reboot.

## Workflows and autonomy

- `agent status`, `agent workflows`, `agent workflow run scan` — threat scan,
  log review, triage, firewall audit run on schedules in autonomous mode.
- `autonomous status|enable|disable` — background OS-health agent (off by
  default).
