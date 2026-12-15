# Agent world model: design

Status: draft, 2026-12-02. Plan: `docs/superpowers/plans/2026-12-01-agent-world-model.md`.

## Problem

The planner writes plans without knowing the device's current state. A plan can ask for `ntp sync` while the link is down, open a model that is already loaded, or start USB sharing while a sensor owns the port. Today such a step fails only when it runs, and the plan bench scores coverage, not feasibility.

## Decision

The world model is a hybrid of a symbolic layer and a learned layer. This is the standard model-based-agent split, as in Dyna or a PDDL planner with learned action models.

1. **Symbolic layer (hard knowledge).** This layer works in the STRIPS/PDDL style:
   - The device state is a bounded set of typed facts.
   - Each tool declares its preconditions and effects as manifest data.
   - A plan is validated by simulation before it runs, as `VAL` validates PDDL plans.
   - It gives explainable refusals and needs no data, so it ships first.
2. **Learned layer (soft knowledge).** This is a learned transition model `p(s' | s, a)`. It is trained on the transitions that the symbolic layer logs. It predicts what the manifests cannot state:
   - the probability that a step succeeds;
   - its duration;
   - in a later slice, telemetry such as SoC temperature, throttling and decode tok/s. Free RAM is never learned; it comes from the `llm_budget` arithmetic.

   The learned layer **ranks and asks; it never refuses.** Only a symbolic `Fail` can block a plan, so every refusal stays explainable.
3. **LLM as predictor (optional).** The planner model is asked to state the expected outcome of each step, from the world prompt slot. This is measured against the observed outcomes as a third, untrained baseline.

Why the learned layer comes second: it needs data, and the symbolic layer's transition log is that data. The symbolic layer builds the dataset; the learned layer then fits it.

## Learned layer (revised 2026-12-02 after research)

Source: `reports/Edge-device-world-models.md`.

- **v1 is calibrated counts, not a neural network.** For each (tool, arg class), the layer keeps Beta-smoothed counts of success, transient failure and timeout, plus the median and p90 duration.
  - A conformal threshold (KnowNo / Learn-then-Test) decides between "act" and "ask the operator".
  - The threshold is calibrated on the host and shipped as signed data. It changes only through OTA.
  - On the device the counts may move at most ×2 away from the shipped prior.
  - The reason is regulatory: no continuously learning medical device has been authorized, so what the device learns stays bounded and reviewable, the same idea as a PCCP.
- **The learned layer ranks and asks; it never blocks.** Research shows that a learned veto refuses too many correct actions (DyMo). Only a symbolic `Fail` blocks a plan.
- **Learned scoring looks one step ahead only.** Longer rollouts pile up error (MBPO, WebDreamer).
- **Free RAM is never learned.** No peer-reviewed learned out-of-memory predictor exists, and the `llm_budget` arithmetic is exact.
- **The annotations stay human-written.** SAM (Safe Action Model learning) runs offline on the host over the exported logs as a consistency lint (`WM07`) and never rewrites a manifest.
- **The LLM as predictor is a measurement only.** Untrained models of this size add nothing. A fine-tuned 1.5B one-step predictor is a later slice, shipped frozen by OTA.
- **Telemetry dynamics model (temperature, throttling, tok/s) is a later slice.** A linear/ARX model and a small ensemble must be benchmarked before any MLP. Latency must be measured on the board.

## Facts

- The vocabulary lives in `.agents/nexusai/world/facts.json`. Each entry has a key pattern, a type (`bool`, `enum{a|b|..}`, `count` or `text`) and a description.
- A key is dotted and may carry one parameter: `net.link`, `llm.slot(primary).loaded`, `vitals.source(bed1,spo2)`.
- Every fact may be `unknown`. A fact is `unknown` when its status source is behind a busy lock, when the feature is compiled out, or when the snapshot hit its bound.
- Bounds: at most 256 facts, keys up to 48 bytes, values up to 32 bytes. Truncation sets `world.truncated=true`.
- The canonical form is one `key=value` per line, sorted by key. The same text is used in the prompt and in `agent world show`. Audit rows hold only its hash.

### First vocabulary (Task 1)

| Fact | Type | Source |
|---|---|---|
| `net.link` | enum{up\|down\|none} | net status |
| `net.addr` | enum{dhcp\|static\|none} | net status |
| `net.time_synced` | bool | ntp |
| `fs.mounted` | bool | fs |
| `fs.free_mb` | count | fs |
| `llm.slot(primary\|planner\|coder\|moe).loaded` | bool | llm_engine |
| `llm.remote.active` | bool | llm_remote |
| `usb.share` | enum{off\|ready\|serving} | usb_export |
| `bus(<name>).enabled` | bool | hw_bus |
| `sensor.source` | enum{none\|pending\|confirmed\|silent} | sensor_svc |
| `vitals.source(<bed>,<signal>)` | enum{none\|sim\|device\|sensor-unverified} | vitals_bus origin |
| `safety.link` | enum{up\|down\|absent} | safety_link_svc |
| `camera.capturing` | bool | camera |
| `agent.autonomy` | enum{off\|advisory\|staged\|full} | agent_control |
| `firewall.lockdown` | bool | firewall |

Adding a fact is a change to the data plus one builder function in `world_state.rs`. A vocabulary entry with no builder reads `unknown`, and `make lint-agentic` warns about it.

## Tool models

These are optional fields in a tool manifest:

```json
"preconditions": ["net.link = up", "fs.free_mb >= 16"],
"effects": [{"set": "net.time_synced = true", "when": "eventually"}]
```

- The operators are `=`, `!=` and `>=` (`>=` only on `count`). Effects are `set`, `clear` or `incr`, and `when` is `now` (the default) or `eventually`.
- A parameter can come from a step argument, as in `bus({{bus}}).enabled = true`. The parameter is substituted after `sanitize_arg`.
- A key or value that is not in the vocabulary is rejected at load with codes `WM01`..`WM06`, and the tool stays unregistered.

## Semantics

- Steps are simulated in `taskgraph` order. Each step gets exactly one verdict:
  - `Ok`: every precondition holds.
  - `Fail`: a precondition is false on a known fact.
  - `Unchecked`: a precondition reads an `unknown` fact.
  - `NoModel`: the tool declares nothing.
- An `eventually` effect counts as true for later steps in the simulation. After the run, it is checked within a window (10 s by default, set in `facts.json`).
- A drift is a predicted `now` effect that is absent right after its step, or an `eventually` effect that is absent when the window ends. A drift is journaled and counted in the bench. It never rolls anything back.
- Enforcement is controlled by `agent world enforce on|off`, RAM-only and off by default. With it on, a plan that has any `Fail` is refused before it runs, with the message `world: step N needs <cond> (now <value>)`. `Unchecked` and `NoModel` never block a plan.

## Prompting (Task 10)

- The planner layout gets a `{{world}}` slot. It holds only the facts named in the preconditions of the tools the router picked, at most 24 lines, so the prompt does not grow with the device.
- `rules.md` gets one line telling the planner not to plan steps whose preconditions are false in WORLD.
- The slot changes the prompt digest, so the KV seed must be re-baked.
- The slot ships only if `agent plan bench 10 run` with it on scores at least as well as with it off.

## Safety and privacy

- **No PHI.** Vitals appear only as source facts, never values. File names, user names and transcripts are never facts. A host test rejects any digit in a `vitals.` value.
- **Outside the alarm path.** Nothing in `nxsafe-core`, `vitals_bus::violation_from` or the alarm bar reads the world model.
- **Read-only and non-blocking.** The snapshot is built with `try_lock` only, has no FS I/O and touches no hardware. It is safe from the console while the LLM is busy.
- **Audited.** Manifest changes keep their `agentic/*` CONFIG_CHANGE rows. A check writes one audit row with the plan id, the verdict per step and the snapshot hash.

## Out of scope

- On-device training.
- Latent world models over camera or video, JEPA-style. These are a separate track.
- Using the simulation in `autonomous.rs` remediation.
- Facts for NXUI and Wasm apps.
- Multi-device state.
- Any board claim: the 5B status sources are silicon-unverified.

## Open questions

1. Should `NoModel` steps be counted in the bench as a coverage gap, to push tool annotation? Proposed: report them, don't score them.
2. Should the `eventually` window be per effect instead of global? Proposed: global first, and per effect only if the bench shows false drifts.
