# NXUI for the On-Device LLM, with Cached Prompt Vectors — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax.

**Goal:** The local model writes GUIs as NXUI (`import ui` + a validated document) instead of hand-rolled `_gui` loops. The NXUI reference lives in the GUI system prompt, which ships as precomputed KV vectors. At boot the prompt's token ids are adopted from the stored snapshot rather than re-tokenized.

**Architecture:**
- **Pure leaf `nxui_script.rs`:** recognises an NXUI script, extracts its inline document and validates it with `ui_markup::parse`. Its line-numbered error becomes the repair feedback.
- **`cli.rs` acceptance path:** branches to it for `import ui` scripts.
- **Prompts:** become NXUI-first (data only).
- **Snapshot file:** gains a SHA-256 of the prefix text, so the token ids it already stores can stand in for tokenizing that text at boot.
- **KV seed:** re-baked, so the new prompt ships as vectors.

**Spec:** `docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md` §6 ("LLM path"). Operator, 2026-11-03: "ensure it is comprehensive while the tokens are cached for llm (no need to tokenizing during the process just add them to the prompts as vectors)". Scope chosen: all four parts; edit `cli.rs` on a branch and push.

## Global Constraints

- Branch `feat/nxui-llm` (worktree `/path/to/OS-nxui2`, from `origin/main` 0b9097a2).
- `cli.rs`: touch only `gui_generated_script_is_compatible`'s call site and feedback block, and the bundled-module lists. Before pushing, verify the hunks do not overlap the other session's uncommitted `cli.rs` diff in `/path/to/nexusai-os`.
- Never edit `tests/kernel_unit_tests.rs`. New tests go in `tests/nxui_tests.rs` or a new test crate.
- Prompts are data (`.agents/nexusai/prompts/synthesis/*.md`); no prompt text in Rust.
- After any prompt change the KV seed must be re-baked (`make gen-kv-seed-mac`). The image build refuses a stale seed.

## Review Focus

1. **Model writes `ui.load_file(...)` or a non-literal document.** The script is rejected with a fix-it message that asks for the inline `ui.load('''...''')` form, because only an inline document can be validated before it runs. *Test (T1):* `nxui_script_requires_inline_document`.
2. **Document in `"""` vs `'''`, or with a leading newline/indentation.** Both quote styles are accepted, and a common leading indent is stripped before parsing. *Test (T1):* `nxui_script_extracts_both_quote_styles_and_dedents`.
3. **A stale or foreign snapshot's ids adopted for a changed prompt.** Ids are adopted only when the stored text SHA-256 equals the current prefix text's SHA-256. A KVS1 file (no text hash) falls back to tokenizing. *Test (T3):* `adopt_requires_matching_text_hash`, `kvs1_has_no_text_hash`.
4. **Prompt length vs context window.** The NXUI-first GUI prompt must still fit, with room for the output. *Check (T2):* `tools/local_synth_eval/run.py --self-check` passes.

---

### Task 1: `nxui_script.rs` — recognise and validate NXUI scripts

**Files:**
- Create: `src/kernel/nxui_script.rs` (pure leaf; uses only `super::ui_markup`)
- Modify: `src/kernel/mod.rs`
- Modify: `tests/nxui_tests.rs` (mount it)

**Produces:**
- `pub fn is_nxui_script(body: &[u8]) -> bool`: a line that is exactly `import ui` (or `import ui as <name>`), after trimming.
- `pub fn nxui_script_problem(body: &[u8]) -> Option<String>`: `None` when acceptable. Otherwise one actionable sentence:
  - no `ui.load(` → "load the window with `app = ui.load('''<NXUI>''')`"
  - only `ui.load_file(` → ask for the inline form
  - no `.run()` → "call `app.run()`"
  - `gui.App(` etc. present → the existing framework ban
  - the document fails `ui_markup::parse` → `"NXUI document invalid: line N: code: detail"`, with N relative to the document
- `pub fn extract_document(body: &[u8]) -> Option<String>`: the first `'''…'''` or `"""…"""` literal after `ui.load(`, with the common leading indentation removed.

- [ ] **Step 1:** Write tests in `tests/nxui_tests.rs`:
  - `nxui_script_detects_import` (`import ui` yes; `import uix`, `# import ui` no)
  - `nxui_script_accepts_valid_app`
  - `nxui_script_requires_inline_document`
  - `nxui_script_extracts_both_quote_styles_and_dedents`
  - `nxui_script_reports_document_line_and_code` (a bad attr on doc line 3 → message contains `line 3: unknown-attr`)
  - `nxui_script_requires_run`
  - `nxui_script_never_panics` (fuzz prefixes)

  Expected: compile failure.
- [ ] **Step 2:** Implement; run; expect PASS.
- [ ] **Step 3:** Commit `feat(nxui): validate model-written NXUI scripts before they run`.

### Task 2: `cli.rs` acceptance path + NXUI-first prompts + host evaluation

**Files:**
- Modify `src/kernel/cli.rs`:
  - At the GUI review block (`compat_reason` / feedback): when `is_nxui_script`, use `nxui_script_problem` instead of `gui_generated_script_is_compatible`. Still run `first_unknown_gui_call` and `first_undefined_name_reason` (canvas handlers may call `_gui`), and give NXUI-specific feedback that restates the 3-part NXUI contract.
  - Add `"ui"` to the bundled-module lists.
  - Check `review_generated_python_body` does not reject an `import ui` script for lacking `_gui` parts; if it does, branch the same way.
- Modify the synthesis prompts: `.agents/nexusai/prompts/synthesis/gui_api.md` becomes an NXUI-first reference; `gui_example.md` becomes the notes app in NXUI; `system_gui.md` wording if needed.
  - `gui_api.md` covers:
    - the 3 required parts: `import ui`, `app = ui.load('''…''')`, `app.run()`
    - the grammar and widget/attr table (compact)
    - handlers and builtins
    - `app.on` / `get` / `set` / `rect`
    - a short `_gui` canvas-drawing appendix for drawings and games
- Modify `tools/local_synth_eval/gate.py` (and `prompts.py` if needed) to mirror the NXUI acceptance. Validate the document with `tools/nxui_check.py`.

- [ ] **Step 1:** Write a failing host check. In `tools/local_synth_eval`'s self-check, assert the GUI prompt's own example passes the gate's NXUI path. Run `python3 tools/local_synth_eval/run.py --self-check`; expect FAIL, because the old example is not NXUI.
- [ ] **Step 2:** Rewrite the prompts and the gate mirror. The self-check must PASS, including the prompt-fits-context check.
- [ ] **Step 3:** Implement the `cli.rs` branch. `cargo check` (both feature sets), and clippy shows no new warnings in touched code.
- [ ] **Step 4: Evidence that Qwen writes NXUI.**
  - Run `tools/local_synth_eval/run.py --model .state/models/qwen2.5-1.5b-instruct-q4_0.gguf` on its GUI task set, and record the pass rate and median output tokens.
  - For comparison, run the same harness on `origin/main`'s prompts with the old `_gui` gate.
  - Report both.
- [ ] **Step 5:** Commit `feat(nxui): the local model writes GUIs as NXUI documents`.

### Task 3: Adopt stored prompt token ids at boot (no BPE pass)

**Files:**
- Modify `src/kernel/kv_snapshot_persist.rs`: format `KVS2`, which adds `prefix_text_sha256: [u8; 32]` to the serialized snapshot. `parse` still accepts `KVS1`, returning `None` for that field.
- Modify `src/kernel/kv_snapshot.rs`: `PrefixSnapshot` carries `text_sha256: Option<[u8; 32]>`.
- Modify `src/kernel/llm_engine.rs`:
  - Persist the prefix text's SHA-256 when a snapshot is written.
  - In `pretokenize_prefix`: when a restored snapshot for that slot has `text_sha256 == sha256(prefix text)`, install a `PrefixTokenEntry` from its stored ids with the self-checks marked done, and skip `tokenize_prompt`.
  - Count adopted arms for the boot line.
- Modify `src/kernel/cli.rs` `pretokenize_boot`: the boot line reports `adopted N/M` arms.
- Create `tests/kv_prefix_ids.rs` (new `[[test]]`): mounts `kv_snapshot_persist.rs` (and the pure adopt rule if it is extracted as `fn adoptable(stored: Option<&[u8; 32]>, text: &str) -> bool`).

- [ ] **Step 1:** Write tests:
  - `kvs2_roundtrips_text_hash`
  - `kvs1_has_no_text_hash`
  - `adopt_requires_matching_text_hash`
  - `adopt_rejects_kvs1`

  Expected: compile failure.
- [ ] **Step 2:** Implement. Host tests PASS; `cargo check` and clippy on both feature sets are clean.
- [ ] **Step 3:** Commit `feat(llm): adopt stored prompt token ids at boot instead of re-tokenizing`.

### Task 4: Re-bake the KV seed (prompts ship as vectors) + push

- [ ] **Step 1:** `make gen-kv-seed-mac` (≈25 min; QEMU+HVF, both models). Expected: `.state/kv-region.bin` + `.meta.json` with the new prompt digest. The log shows the GUI arm's token count, and on the export kernel's own boot the new `adopted` line.
- [ ] **Step 2:** Boot a kernel with the seed, if the gen script verifies it. Otherwise record the gen script's own verification output.
- [ ] **Step 3:** Final whole-branch review (fresh reviewer). Fix Critical/Important findings with RED→GREEN tests.
- [ ] **Step 4:** Check `cli.rs` hunk overlap against the other session's diff, then `git push origin feat/nxui-llm:main` (fast-forward).
