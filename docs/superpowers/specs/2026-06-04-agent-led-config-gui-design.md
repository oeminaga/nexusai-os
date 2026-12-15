# Agent-Led Interactive Configuration GUI (firewall first)

- **Date:** 2026-06-04
- **Status:** Approved design, pending implementation plan
- **Scope:** A request-driven GUI capability where the **agent** designs, builds, and stays in the loop interacting with the user — applying real configuration changes. Firewall is the first working subsystem; the session loop, the `agent_ui` expansion, and the apply-safety layer are general.
- **References (do not duplicate):**
  - `src/kernel/agent_ui.rs` — pure-Rust agent⟷user interaction surface (`ask_gui`, `show_text_panel`, `display_active`).
  - `src/kernel/cli.rs` — `GUI_LLM_ENFORCED` synthesis path, `handle_console_chat`, `gui_generated_script_is_compatible` (~10958), `build_remote_python_synthesis_prompt` (~12840), the `_gui` system instruction (~12811), `gui` verb dispatch (~18618), `start_gui_clarification`, `GUI_CLARIFY_REENTRANT`.
  - `src/kernel/firewall.rs` — backend + `*_live` setters (`add_rule_live`, `remove_rule_live`, `set_rule_enabled`, `set_default_policy_live`, `set_enabled_live`, `snapshot_rules`, `stats`, `parse_ipv4`/`parse_cidr`/`parse_port`).
  - Memory: MicroPython module 5-step registration pattern; HIPAA audit pattern (`AUDIT_LOG.log`, `data_hash` only — never PHI).

---

## 1. Goal & locked decisions

When the user requests a GUI in natural language (e.g. "firewall configuration"), the agent runs a single **agent-led build session**: it designs the interface, builds it, and remains the active party interacting with the user — gathering values, confirming, and applying live changes — rather than emitting a throwaway artifact and handing off.

**Locked decisions (from brainstorming):**
1. **Free-form scope.** The agent invents the GUI for any request; there is no rigid per-subsystem schema. *Live apply* is bounded by which subsystems have an apply-binding (firewall in v1); the *drawing/interaction* is free-form.
2. **Apply via the real backend.** The synthesized/driven GUI applies live changes through the firewall API (Approach A: mirror the CLI verb's authority, validated + capability-gated + audited; pure-Rust confirm modal for lockout-risky ops).
3. **Both build models, unified** under one agent-led session:
   - **Mode R** — agent drives pure-Rust `agent_ui` panels directly (structured config).
   - **Mode P** — agent synthesizes a native `_gui` Python app, runs it, and iterates with the user (custom/visual GUIs).
4. **Agent picks the mode; user can override** at the refine step.
5. **Two triggers, one path:** `gui <free-form request>` and natural-language chat both enter the session loop. Known `gui` subcommands are unchanged.
6. **Confirm policy:** the pure-Rust confirm modal fires only for **lockout-risky** mutations (default-policy→Drop, disable firewall, flush all rules) — not on every mutation. *(Stated for review; change here if you want confirm on every mutation or none.)*

## 2. The session loop (the "interact" backbone)

The agent drives the whole session through `agent_ui` (pure Rust: framebuffer + `virtio_input` — never MicroPython/`gui.py`, so it cannot hit the GC corruption that plagues the widget framework). All panels are modal with a safety timeout so a missing keyboard can never hang the OS.

```
request ─► PLAN   : agent designs (what fields / what kind of GUI) + picks build mode (§4)
        ─► BUILD  : render it via Mode R (§5) or Mode P (§6)
        ─► INTERACT: user supplies values; agent applies through the guarded layer (§7)
        ─► REFINE : agent_ui::select shows {keep, change, switch mode, done};
                    "change"/"switch" loops back to BUILD with the feedback folded in
        ─► CLOSE  : return to console
```

ESC / safety-timeout exits cleanly at any step (REFINE defaults to `done`; a destructive INTERACT defaults to *deny*).

## 3. `agent_ui` expansion

Add to `src/kernel/agent_ui.rs`, in the same pure-Rust style as the existing `ask_gui` (scancode keymap, `for_each_wrapped`, `draw_panel_frame`, idle-reset timeout). **Rendering and input-state logic are split** so the state machine is host-testable without a framebuffer:

- `confirm(title: &str, body: &str) -> bool` — ENTER = yes, ESC / timeout = no. Used for lockout-risky ops and the REFINE prompt.
- `select(title: &str, options: &[&str]) -> Option<usize>` — UP/DOWN to move, ENTER to pick, ESC/timeout → `None`. Used for enum fields (action Allow/Drop, protocol TCP/UDP/ICMP/Any), the build-mode override, and REFINE.
- `form(title: &str, fields: &[FieldSpec]) -> Option<Vec<String>>` — a multi-row entry panel (text rows + `select` rows) so "add a rule" is one screen; built by composing the `ask_gui`/`select` primitives. `None` on cancel/timeout.

`FieldSpec` carries `{ label, kind: Text | Choice(&[&str]), optional }`. Pure validation/transition helpers (cursor movement, field advance, commit) live in functions with no `vga`/`virtio_input` calls so unit tests can exercise them.

## 4. PLAN + mode selection

- The PLAN step classifies the request. If it targets a subsystem with a registered **apply-binding** (firewall in v1) → **Mode R**. Otherwise → **Mode P**.
- Mode P planning reuses the existing `GUI_LLM_ENFORCED` / `build_remote_python_*` machinery; if no LLM is configured it reports the requirement (current behavior — no deterministic GUI fallback).
- Mode R planning needs no LLM to render or apply; for a known subsystem it uses a fixed field set, so Mode R still works headless-of-LLM.
- The user overrides at REFINE via `agent_ui::select` ("make it a custom screen" → P; "just give me the form" → R).

## 5. Mode R — agent drives Rust panels (firewall v1)

The agent renders and drives a firewall config surface directly via `agent_ui`, with no Python involved:
- **Show** current state with `show_text_panel`: enabled flag, default policy, and the rule list from `firewall::snapshot_rules()` + `firewall::stats()`.
- **Edit** via `select`/`form`: toggle enabled, set default policy, add a rule (action, protocol, src, dst, port, comment), remove/enable a rule by id.
- **Apply** each change through the guarded layer (§7) — direct Rust calls to the `firewall::*_live` setters.
- **Refine** loop as in §2.

## 6. Mode P — agent synthesizes a `_gui` app, then iterates

- Reuses the existing synthesis path end-to-end (`handle_console_chat` → `GUI_LLM_ENFORCED` → native `_gui` script → `gui_generated_script_is_compatible` → foreground launcher).
- The synthesized script may apply firewall changes via the new `_firewall` MicroPython module (§7) when the request is firewall-related; otherwise it is draw/collect for subsystems without an apply-binding.
- After the app exits, the agent re-engages via `agent_ui::select` (keep / change / switch to Mode R / done). On "change", the feedback is folded into the prompt and re-synthesized — reusing the `GUI_CLARIFY_REENTRANT` re-dispatch mechanism so the refined request still routes through LLM synthesis without re-clarifying.

## 7. Apply-safety layer (shared by both modes)

One guarded path; **no mutation reaches `firewall` without passing all four gates:**
1. **Validate** — parse/normalize args with `firewall::parse_ipv4`/`parse_cidr`/`parse_port` and the action/protocol enum maps; reject malformed input *before* any `*_live` call (Mode P: raise Python `ValueError`; Mode R: re-ask the field).
2. **Capability gate** — the same authority check the `firewall` CLI verb performs. Generated/driven UI gets **no** new authority.
3. **Confirm** — for lockout-risky ops only (default→Drop, disable, flush): `agent_ui::confirm()`, drawn in pure Rust so generated Python cannot suppress it. No display active ⇒ returns `false` ⇒ op refused (headless cannot be tricked into a lockout).
4. **Audit** — every applied mutation logs to `AUDIT_LOG` with `data_hash` only, never PHI, matching the HIPAA pattern.

**`_firewall` MicroPython module** (Mode P), built with the documented 5-step registration (extern decls + `static` wrappers + `MP_DEFINE_CONST_FUN_OBJ_*` + globals table + `MP_REGISTER_MODULE` in `nexusai_mp.c`; `#[no_mangle] pub unsafe extern "C"` FFI in `python.rs`):
- Read: `is_enabled() -> bool`, `default_policy() -> int`, `rule_count() -> int`, `list_rules() -> list[tuple]`, `stats() -> tuple`.
- Mutate (each → guarded path above → `*_live`): `add_rule(action, proto, src, dst, port, comment) -> id`, `remove_rule(id)`, `enable_rule(id, on)`, `set_default_policy(p)`, `set_enabled(on)`, `flush()`.

## 8. Synthesis prompt + compatibility checker (Mode P)

- Extend the `_gui` system instruction (~`cli.rs:12811`) and `build_remote_python_synthesis_prompt` (~12840) to document `_firewall` (read current state first, draw it, apply on user action). Inject this block **only for firewall-related requests** to keep the prompt lean for other tasks.
- `gui_generated_script_is_compatible` (~10958) keeps requiring `import _gui`; it additionally **permits** `import _firewall` and rejects calls to non-existent `_firewall` methods (substring guard, same style as the existing `_gui` checks).

## 9. Triggers

- **`gui <free-form>`** (`cli.rs:18618`): if the argument after `gui` is **not** a known subcommand (`demo|widgets|text-echo|run|run-capture|interactive|illustration|python|desktop|clear|poll-background`) and is non-trivial, forward the remainder into the session loop (same entry the chat path uses, carrying the synthesis trigger). Known subcommands are untouched.
- **Chat** (`console_synthesis_intent`): GUI/config requests enter the same session loop.

## 10. Error handling

- Bad args → rejected at gate 1 before any `*_live` call (Mode P `ValueError` surfaces to the synthesis retry loop, which self-corrects; Mode R re-asks the field).
- `firewall::FirewallError` → mapped to a Python exception (Mode P) / on-screen message (Mode R) with the reason string.
- No display active → `confirm`/`select`/`form` return the safe default (deny / `None`); Mode R degrades to the console guided flow; destructive ops refused.
- No LLM configured → Mode P reports the requirement (no deterministic GUI fallback); Mode R unaffected.
- Re-entrancy: the existing `GUI_CLARIFY_REENTRANT` guard prevents the refine re-dispatch from looping into a second clarification.

## 11. Testing

- **Host (`cargo test-host`, reimplement-locally pattern):** arg validation (good/bad IPv4, CIDR, ports); destructive-op classifier (which ops require confirm); action/protocol/default-policy enum↔int maps; mode-selection logic (subsystem has apply-binding → R else P); `select`/`form` state-machine transitions (cursor move, field advance, commit, cancel) via the rendering-free helpers.
- **Manual boot checklist (QEMU/HW — modal + FFI are integration-only):**
  1. `gui firewall configuration` → agent enters session, Mode R, shows current rules.
  2. Add an Allow TCP rule → verify with the `firewall` CLI verb.
  3. Set default policy → Drop → **confirm modal fires**; ESC cancels, ENTER applies; check `AUDIT_LOG`.
  4. Chat "build me a custom firewall dashboard" → Mode P synthesizes a `_gui` app; refine → "switch to the form" → Mode R.
  5. Headless (no display): destructive op refused; guided console fallback.

## 12. Out of scope (v1)

- Apply-bindings for other subsystems (network, audit, themes) — Mode R falls back to Mode P until each gets a binding following the firewall template.
- Persisting a synthesized GUI as a reusable named app — each request re-synthesizes.
- The generic `_config` key/value bus (Approach B) and the staged-commit model (Approach C) — explicitly not chosen.
