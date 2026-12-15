# Dedicated Planner Slot Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Qwen2.5-0.5B-Instruct resident alongside the primary Qwen2.5-1.5B in a second engine slot, authoring the ≤6-step plan-DAG manifests and plan-report synthesis; primary keeps chat/RAG/`llm infer`. Per the spec.

**Architecture:** M0 assets (int8 geometries + v3 pack) make 0.5B a normal catalog model with zero kernel changes; M1 re-enables the high-DRAM MODEL_HEAP (mapped + sweep-validated) and moves resident packs there so two int8 staging caches fit in the u32-addressable low heap; M2 generalizes `llm_engine` from a singleton `LoadedModel` to primary+planner slots behind slot-explicit APIs (existing APIs keep primary semantics — zero-regression refactor); M3 points the plan glue at the planner slot with a measured quality gate before it becomes the default author.

**Tech Stack:** Rust no_std + alloc; RKNPU2 mode-2 int8 regcmd blobs (`tools/rknpu_int8_gen`); pack v3 (`tools/gguf_to_nxllm.py`); existing residency/verify/budget machinery.

**Spec:** `docs/superpowers/specs/2026-08-23-planner-slot-design.md`

## Global Constraints

- NPU int8 staging caches and every DMA-visible buffer stay in the u32-addressable low heap. MODEL_HEAP is CPU-only (Normal-WB, execute-never), packs and large CPU-only buffers only.
- Clamp high DRAM to the real trained DDR size (user board = 8 GB → [4 GiB, 8 GiB)); never assume 16 GB. Sweep-validate before first allocation (2026-07-04 regression: allocating from UNMAPPED high DRAM corrupts).
- Existing `llm_engine` public APIs keep primary-slot semantics unchanged; planner is reachable only through new slot-explicit entry points. Golden CRC 0x6C600A1B and 6.83 tok/s (±5%) on the primary must survive every task.
- Engine lock serializes all inference; no concurrent decode work in this sub-project.
- Journaling: counts + static labels only. Autonomy tiers unchanged; the planner slot changes WHO authors a plan, never what may execute.
- Host tests filter: `cargo test-host --quiet planslot_` (new), plus existing `agentv2_`/`llm_quant` suites stay green. Kernel gate `cargo check --target aarch64-unknown-none` clean after every task; full suite green before merge.
- Worktree env: reset to local main HEAD, copy `assets/video_raw.bin`, symlink `third_party/micropython{,_lib}`.
- Task 5 (plan glue) is executed IN THE MAIN CHECKOUT after merge of Tasks 1–4: it layers on the uncommitted no-fallback cli.rs work (`console_plan_local_ready`, `PlanInferOutcome`) that the worktree does not carry.
- Commits end with `Co-Authored-By: Claude Fable 5 <noreply@anthropic.com>`.

---

### Task 1: int8 geometries + blobs for qwen2.5-0.5b (M0a)

**Files:**
- Modify: `tools/rknpu_int8_geometries.json`, regenerate `assets/rknpu_matvec/` via `make gen-rknpu-int8-blobs`
- Verify: `build.rs` coverage report prints the new model as INT8-ready (extend its model table only if scoring doesn't pick the entries up automatically)

**Shape set** (hidden 896, heads 14/kv 2 head_dim 64, ffn 4864, vocab 151936; mirror the qwen2.5-1.5b naming/`model` field, mode 2, `row_bytes = cols`):
- (896, 896) q_proj/o_proj; (128, 896) k/v single; (1152, 896) fused QKV (896+128+128 — same fusion the 1.5B set encodes as (2048, 1536))
- (4864, 896) gate/up; (896, 4864) down
- (8192, 896) + (4480, 896) classifier chunks — 151936 = 18×8192 + 4480, identical split arithmetic `npu::int8_split_rows_for_dispatch` already computes for the 1.5B classifier (verify it returns (147456, 4480) for rows=151936, cols=896 via host test if the fn is host-mountable; otherwise assert the chunk table math in a pure test)
- NO 3-core slice shapes for 0.5B (896 and 4864 rows are not 3-divisible into 32-aligned slices; the model is small enough that slice gains are noise — document this in the JSON `_doc`)

- [ ] **Step 1:** add the seven entries to `tools/rknpu_int8_geometries.json` with `"model": "qwen2.5-0.5b"`; note the no-3-core decision in `_doc`.
- [ ] **Step 2:** `make gen-rknpu-int8-blobs`; confirm new `assets/rknpu_matvec/*x896*_m2.rknnblob|.offsets` files exist and are non-empty.
- [ ] **Step 3:** host test `planslot_geometry_set_covers_qwen05b` — parse the JSON (std test, `serde` not available: reuse whatever parsing the existing geometry-related tests use, or assert via string scan) proving all seven (rows, cols) pairs are present and every rows ≤ 8192, rows % 32 == 0.
- [ ] **Step 4:** clean `cargo check --target aarch64-unknown-none`; build.rs report shows qwen2.5-0.5b INT8 line; commit.

### Task 2: pack + catalog registration (M0b)

**Files:**
- Modify: `Makefile` (pack target for `qwen25_05b.nxllm`, parallel to the existing qwen25 flow), `state/flash/flash-manifest.json` (stage the new pack), docs note in the spec's M0 section if flow details drift
- No kernel changes.

- [ ] **Step 1:** fetch `Qwen2.5-0.5B-Instruct` q4_0 GGUF (official Qwen GGUF repo). If the sandbox blocks the ~350 MB download, emit the exact `curl -L` command into the ledger as an operator step and continue with the Makefile/manifest work so the pack drops in later.
- [ ] **Step 2:** pack via `tools/gguf_to_nxllm.py` → v3 card name must come out `qwen2.5-0.5b-instruct-q4` (from GGUF `general.name` normalization). Record pack size + crc32 in the ledger.
- [ ] **Step 3:** Makefile target + flash-manifest entry so `make flash` stages it; registry slot documented (4 slots, 2 in use — the pack registers via the existing model-catalog path on boot; verify by reading that path, do not invent a new one).
- [ ] **Step 4:** board-verify checklist appended to ledger (operator): `llm model select <n>` → `llm open selected` → `llm verify` (record golden CRC) → templated `llm infer` → tok/s; plus free-heap headroom reading after the 1.5B load (spec M0 measurement).
- [ ] **Step 5:** gates; commit.

### Task 3: high-DRAM MODEL_HEAP enabler (M1)

**Files:**
- Modify: `src/kernel/memory.rs` (clamp + region derivation), `src/main.rs` (re-enable the 2026-07-04-disabled seeding of `allocator::MODEL_HEAP`, now gated on the sweep), `src/kernel/vm.rs` or wherever `bootstrap_identity_map` lives (map [4 GiB, ram_end) as 1-GiB Normal-WB XN blocks on rk3588), `src/kernel/llm_engine.rs` (resident-pack allocation prefers MODEL_HEAP when available, low heap otherwise — NPU staging untouched)
- Test: `tests/kernel_unit_tests.rs` (`planslot_` pure tests for range clamp/derivation)

- [ ] **Step 1:** read the 2026-07-04 disable note in `main.rs` and the existing `RK3588_HIGH_DRAM_BASE`/`MODEL_HEAP` plumbing end-to-end BEFORE writing code; ledger a one-paragraph map of what exists vs what's missing (mapping? seeding? both?).
- [ ] **Step 2:** failing host tests: `planslot_high_dram_range_clamps_to_ram_end` (8 GB board → [0x1_0000_0000, 0x2_0000_0000); 16 GB → [4 GiB, 16 GiB); ≤4 GB → empty), `planslot_high_dram_never_overlaps_low_heap_or_mmio`.
- [ ] **Step 3:** MMU mapping + boot-time sweep validation (strided write/readback pattern across the window, ~1 MiB stride + both edges; failure → loud UART line + MODEL_HEAP stays disabled, boot continues on low heap only).
- [ ] **Step 4:** route resident-pack allocations: `llm_engine` residency buffer tries MODEL_HEAP first, falls back to low heap; everything DMA-visible keeps its existing allocator. Loud one-line print of which heap served the pack.
- [ ] **Step 5:** gates; board checklist to ledger (1.5B reload: CRC 0x6C600A1B, tok/s unchanged, `llm status` unchanged except heap provenance line); commit.

### Task 4: engine planner slot (M2)

**Files:**
- Modify: `src/kernel/llm_engine.rs` (slot enum + second `LoadedModel`; slot-explicit load/infer/status/unload entry points; per-slot int8 staging + KV — verify staging tables and NPU-side cache registration are per-`LoadedModel` already, refactor if global), `src/kernel/llm_runtime.rs` (`planner=<slot>` persisted in llm.conf; NO raise-only boot seeding for planner — explicit operator choice), `src/kernel/cli.rs` (new `llm planner select <n>|open|status|unload` verbs; `llm status` shows both slots)
- Test: `tests/kernel_unit_tests.rs` (`planslot_` runtime-config round-trip: planner= parse/persist/absent; slot-selection edge cases via host-mounted llm_runtime)

**Interfaces:**
- `EngineSlot { Primary, Planner }` (Copy/Eq/Debug); `load_planner_model(now) -> Result<(), EngineErrorCode>`; `infer_planner_with_progress_control(...)` mirroring the primary signature; `planner_status() -> EngineStatus`; `unload_planner()`. Existing fns untouched in name and behavior.

- [ ] **Step 1:** discovery ledger note: enumerate every `EngineState` field and every site assuming a single model (staging tables, KV, tokenizer, arch kind accessors, `residency_current`, verify) — classify per-slot vs shared BEFORE refactoring.
- [ ] **Step 2:** failing host tests for llm_runtime `planner=` persistence + `has_planner_model()`.
- [ ] **Step 3:** engine refactor per the discovery map; `REQUIRE_RESIDENT_WEIGHTS` applies to the planner slot too (a paged planner would be slower than the 1.5B — refuse, loud).
- [ ] **Step 4:** CLI verbs + both-slot `llm status`; journal static labels (`planner-open`, `planner-unload`).
- [ ] **Step 5:** gates (full host suite + kernel check); commit.

### Task 5: plan glue + quality gate (M3 — IN MAIN CHECKOUT, after merge)

**Files:**
- Modify: `src/kernel/cli.rs` (`console_plan_local_ready`/`console_plan_infer_local` prefer the planner slot when open — lazy-load planner if `planner=` configured, else primary path unchanged; synthesis leg identical), new `agent plan bench` verb (validate-only: author + parse + ≤6-cap + tools-allowed, never execute; prints per-prompt pass/fail + total)
- Test: host `planslot_bench_corpus_shape` (corpus is a const table of 10 canned action requests; test asserts count + non-empty + each is plan-DAG-candidate per `console_plan_dag_candidate` if host-mountable)

- [ ] **Step 1:** glue: planner-slot preference in `console_plan_local_ready` + both infer legs; no-fallback semantics and Ctrl-C behavior identical regardless of authoring slot.
- [ ] **Step 2:** `agent plan bench` (Staged tier, ai-family precedent) over the 10-prompt corpus.
- [ ] **Step 3:** gates; board A/B checklist to ledger: bench with 1.5B author vs 0.5B author (pass counts + latency for the firewall+rag sentence). Quality gate: 0.5B ≥8/10 → planner default when open; below → planner stays opt-in, result journaled + documented in spec.
- [ ] **Step 4:** memory + docs updates; commit.
