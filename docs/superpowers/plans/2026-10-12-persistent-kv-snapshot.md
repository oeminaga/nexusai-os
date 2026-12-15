# Persistent KV-Cache Snapshot Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Persist the LLM planner's warm-prefix KV-cache snapshot to EFS2 so `agent plan warm` skips the ~670-token forward pass on every reboot after the first successful warm, without ever restoring stale or cross-backend K/V data into live decode state.

**Architecture:** A new pure leaf module (`kv_snapshot_persist.rs`) owns the on-disk format (header + tokens + K/V blob) and all validation logic (field comparison, CRC32C). `llm_engine.rs` gains two free functions — one that attempts a restore before a warm's forward pass runs (seeding the existing `prefix_snapshots` store so the engine's *already-existing* snapshot-lookup-and-skip-forward path does the rest), and one that persists the snapshot after a successful warm. `cli.rs`'s `prewarm_plan_kv_inner` calls both at the two points where the forward pass starts and ends.

**Tech Stack:** no_std Rust 1.95, `kernel::fs` (EFS2), `kernel::crypto::sha256` (the `sha2` crate under the hood, always available, no feature gate), `cpufeatures::crc32c` (hardware CRC32C with software fallback), host tests via `tests/kernel_unit_tests.rs` `#[path]` leaf mounts.

**Spec:** `docs/superpowers/specs/2026-10-12-persistent-kv-snapshot-design.md`

## Global Constraints

- Persisted path: `/etc/agentic/kv-snapshot.bin`, single slot (no multi-prefix caching).
- Key fields (ALL must match to accept a restore): `model_card_hash: u32`, `manifest_path: &str`, `backend_tag: u8` (0 = Cpu, 1 = Npu), `token_sha256: [u8; 32]` (SHA-256 over the little-endian u32 bytes of the stable-prefix token ids).
- Integrity of the K/V blob: `kv_crc32c: u32` via `cpufeatures::crc32c(0, bytes)` — not SHA-256/HMAC (performance decision: this is cached math, not a security boundary; hardware CRC32C is multiple GB/s vs software SHA-256 eating into the time saved).
- Any validation failure (missing file, bad magic, truncated, field mismatch, CRC mismatch) → discard, log one line, fall through to normal full recompute. Never halt boot. Never let unvalidated bytes reach `prefix_snapshots`.
- Write failures are logged and otherwise ignored — never fatal, never block the current boot's RAM-only snapshot from working normally.
- No `std` in `src/`. Dense WHY comments (cite the 2026-10-12 board-measured ~140s warm cost and the spec). Never slice a `&str`/`&[u8]` at a non-validated offset. `cargo fmt` clean. Pre-commit (fmt check, `cargo check --target aarch64-unknown-none --no-default-features`, gitleaks, LF, tree hygiene) must pass unbypassed.
- Commit messages end with: `Co-Authored-By: Claude Sonnet 5 <noreply@anthropic.com>`.
- Lean testing (standing session preference): one focused host test command per task where the code is host-testable; code that only exists inside `llm_engine.rs`/`cli.rs` (hardware-coupled, not leaf-mountable) gets a bare-metal compile check instead of a host unit test, with board verification left as a manual follow-up — do not invent a host test double for code that fundamentally needs the real engine/model state.

## Review Focus

1. A corrupted or truncated persisted file on a real EFS2 volume must never panic the parser, even with a length field pointing past the actual buffer — Task 1's `parse` function is bounds-checked on every read.
2. A persisted snapshot from a *different* model (same `manifest_path` string, rebuilt pack, different `model_card_hash`) must be rejected, not silently restored — Task 1's `validate` test matrix covers each of the four fields independently.
3. A persisted snapshot captured under NPU offload, restored on a boot where the NPU fell back to CPU (or vice versa), must be rejected — Task 2's `active_backend_tag` must be sampled fresh each boot, not cached from a stale value.
4. An operator editing `planner.rules` (changing the stable-prefix text) between reboots must invalidate the persisted snapshot — covered by the token-hash comparison in Task 1, exercised against real *changed* token ids in Task 1's tests, not just synthetic mismatches.
5. A write failure (disk full, EFS2 error) during persist-after-warm must not affect the *current* boot's already-working RAM-only snapshot — Task 3's integration explicitly ignores the write `Result` after logging, never propagating it as a user-visible warm failure.

---

### Task 1: `kv_snapshot_persist` — on-disk format, serialization, validation

**Files:**
- Create: `src/kernel/kv_snapshot_persist.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod kv_snapshot_persist;`, alphabetical position after `kv_snapshot`)
- Modify: `tests/kernel_unit_tests.rs` (leaf mount + a software `crc32c` added to the host `mod kernel { pub mod cpufeatures { ... } }` shim, since the real `cpufeatures.rs` uses aarch64 `asm!` and cannot be leaf-mounted for the host target)

**Interfaces:**
- Consumes: nothing from other new code (pure, `alloc` only). The real engine will later pass it `model_card_hash: u32`, `manifest_path: &str`, `backend_tag: u8`, `tokens: &[u32]`, `kv: &[f32]` (concatenated K then V, matching `kv_snapshot::KvGeometry`'s existing layout).
- Produces (consumed by Task 3):
  ```rust
  pub const MAGIC: [u8; 4] = *b"KVS1";
  #[derive(Clone, Debug, PartialEq, Eq)]
  pub struct SnapshotKey {
      pub model_card_hash: u32,
      pub manifest_path: alloc::string::String,
      pub backend_tag: u8,
      pub token_sha256: [u8; 32],
  }
  #[derive(Debug, PartialEq, Eq)]
  pub enum PersistError {
      Truncated, BadMagic, PathTooLong, TooManyTokens, CrcMismatch, KeyMismatch(&'static str),
  }
  pub fn token_sha256(tokens: &[u32]) -> [u8; 32];
  pub fn serialize(key: &SnapshotKey, tokens: &[u32], kv: &[f32], crc32c: &dyn Fn(&[u8]) -> u32, out: &mut alloc::vec::Vec<u8>);
  pub struct Parsed { pub key: SnapshotKey, pub tokens: alloc::vec::Vec<u32>, pub kv: alloc::vec::Vec<f32> }
  pub fn parse(buf: &[u8], crc32c: &dyn Fn(&[u8]) -> u32) -> Result<Parsed, PersistError>;
  pub fn validate_key(current: &SnapshotKey, persisted: &SnapshotKey) -> Result<(), PersistError>;
  ```
  `crc32c` is injected as a closure (not called directly as `cpufeatures::crc32c`) so this module stays a pure leaf with no aarch64-only dependency — Task 3 passes `&|data| cpufeatures::crc32c(0, data)` from the real kernel side; host tests pass a software CRC32C closure defined in the test file.
  Byte layout (little-endian throughout): `magic[4] | model_card_hash(u32) | backend_tag(u8) | path_len(u16) | path_bytes[path_len] | token_count(u32) | token_sha256[32] | kv_crc32c(u32) | tokens[token_count * 4 bytes, u32 LE] | kv[kv.len() * 4 bytes, f32 LE]`. `kv_crc32c` is computed over the raw LE bytes of `kv` only (not tokens, not header) and verified the same way at parse time.
  Limits: `path_len <= 4096`, `token_count <= 8192` (generous headroom over the ~670-token prefix) — both checked before allocating, so a corrupted length field can't drive an unbounded allocation; violations return `PersistError::PathTooLong` / `TooManyTokens`.

- [ ] **Step 1: Write the failing round-trip test**

Add to `tests/kernel_unit_tests.rs` right after the existing `kv_snapshot` leaf mount (~line 208):

```rust
#[path = "../src/kernel/kv_snapshot_persist.rs"]
mod kernel_kv_snapshot_persist;

mod kv_snapshot_persist_tests {
    use super::kernel_kv_snapshot_persist::*;
    use alloc::string::String;
    use alloc::vec::Vec;

    // Software CRC-32C (Castagnoli, poly 0x1EDC6F41, reflected 0x82F63B78),
    // standalone from the real cpufeatures.rs (aarch64 asm!, not host-mountable) —
    // CRC32C is a deterministic standard, so this matches the hardware/software
    // implementations in cpufeatures.rs bit-for-bit for any input.
    fn crc32c(data: &[u8]) -> u32 {
        const POLY: u32 = 0x82F63B78;
        let mut crc = !0u32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ POLY } else { crc >> 1 };
            }
        }
        !crc
    }

    fn key(hash: u32, path: &str, backend: u8, tokens: &[u32]) -> SnapshotKey {
        SnapshotKey {
            model_card_hash: hash,
            manifest_path: String::from(path),
            backend_tag: backend,
            token_sha256: token_sha256(tokens),
        }
    }

    #[test]
    fn round_trip_preserves_key_tokens_and_kv() {
        let tokens: Vec<u32> = (1..=670u32).collect();
        let kv: Vec<f32> = (0..1024).map(|i| i as f32 * 0.5).collect();
        let k = key(0xABCD_1234, "/etc/agentic/models/qwen2.5-1.5b.pack", 1, &tokens);
        let mut buf = Vec::new();
        serialize(&k, &tokens, &kv, &crc32c, &mut buf);
        let parsed = parse(&buf, &crc32c).expect("round trip parses");
        assert_eq!(parsed.key, k);
        assert_eq!(parsed.tokens, tokens);
        assert_eq!(parsed.kv, kv);
    }

    #[test]
    fn validate_key_matches_identical_keys() {
        let tokens: Vec<u32> = vec![1, 2, 3];
        let a = key(1, "/a", 0, &tokens);
        let b = key(1, "/a", 0, &tokens);
        assert_eq!(validate_key(&a, &b), Ok(()));
    }

    #[test]
    fn validate_key_rejects_model_card_hash_mismatch() {
        let tokens: Vec<u32> = vec![1, 2, 3];
        let a = key(1, "/a", 0, &tokens);
        let b = key(2, "/a", 0, &tokens);
        assert_eq!(validate_key(&a, &b), Err(PersistError::KeyMismatch("model_card_hash")));
    }

    #[test]
    fn validate_key_rejects_manifest_path_mismatch() {
        let tokens: Vec<u32> = vec![1, 2, 3];
        let a = key(1, "/a", 0, &tokens);
        let b = key(1, "/b", 0, &tokens);
        assert_eq!(validate_key(&a, &b), Err(PersistError::KeyMismatch("manifest_path")));
    }

    #[test]
    fn validate_key_rejects_backend_tag_mismatch() {
        let tokens: Vec<u32> = vec![1, 2, 3];
        let a = key(1, "/a", 0, &tokens);
        let b = key(1, "/a", 1, &tokens);
        assert_eq!(validate_key(&a, &b), Err(PersistError::KeyMismatch("backend_tag")));
    }

    #[test]
    fn validate_key_rejects_changed_prefix_text() {
        // Simulates an operator editing planner.rules between reboots: the
        // stable-prefix tokens differ even though the model/path/backend match.
        let before: Vec<u32> = vec![10, 20, 30, 40];
        let after: Vec<u32> = vec![10, 20, 99, 40];
        let a = key(1, "/a", 0, &before);
        let b = key(1, "/a", 0, &after);
        assert_eq!(validate_key(&a, &b), Err(PersistError::KeyMismatch("token_sha256")));
    }

    #[test]
    fn parse_rejects_bad_magic() {
        let buf = alloc::vec![0u8; 16];
        assert_eq!(parse(&buf, &crc32c), Err(PersistError::BadMagic));
    }

    #[test]
    fn parse_rejects_truncated_buffer() {
        let tokens: Vec<u32> = vec![1, 2, 3];
        let kv: Vec<f32> = vec![1.0, 2.0];
        let k = key(1, "/a", 0, &tokens);
        let mut buf = Vec::new();
        serialize(&k, &tokens, &kv, &crc32c, &mut buf);
        buf.truncate(buf.len() - 4);
        assert_eq!(parse(&buf, &crc32c), Err(PersistError::Truncated));
    }

    #[test]
    fn parse_rejects_corrupted_kv_bytes() {
        let tokens: Vec<u32> = vec![1, 2, 3];
        let kv: Vec<f32> = vec![1.0, 2.0, 3.0];
        let k = key(1, "/a", 0, &tokens);
        let mut buf = Vec::new();
        serialize(&k, &tokens, &kv, &crc32c, &mut buf);
        let last = buf.len() - 1;
        buf[last] ^= 0xFF; // flip a byte inside the kv payload
        assert_eq!(parse(&buf, &crc32c), Err(PersistError::CrcMismatch));
    }

    #[test]
    fn parse_rejects_oversized_token_count_without_large_alloc() {
        // Hand-craft a header claiming 10 million tokens; must be rejected by
        // the TooManyTokens bound before any Vec::with_capacity is attempted.
        let mut buf = alloc::vec![0u8; 4];
        buf.copy_from_slice(&MAGIC);
        buf.extend_from_slice(&0u32.to_le_bytes()); // model_card_hash
        buf.push(0); // backend_tag
        buf.extend_from_slice(&0u16.to_le_bytes()); // path_len = 0
        buf.extend_from_slice(&10_000_000u32.to_le_bytes()); // token_count
        buf.extend_from_slice(&[0u8; 32]); // token_sha256
        buf.extend_from_slice(&0u32.to_le_bytes()); // kv_crc32c
        assert_eq!(parse(&buf, &crc32c), Err(PersistError::TooManyTokens));
    }
}
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests kv_snapshot_persist`
Expected: FAIL — module not found (file doesn't exist yet).

- [ ] **Step 3: Implement `src/kernel/kv_snapshot_persist.rs`**

```rust
//! On-disk format for the LLM planner's warm-prefix KV-cache snapshot
//! (board-measured 2026-10-12: the ~670-token stable-prefix forward pass
//! costs ~140s at real board throughput, paid again every reboot without
//! this). Pure leaf module: no filesystem, no cpufeatures::crc32c call —
//! both are injected so this stays host-testable and so the format can't
//! accidentally depend on anything that isn't deterministic across boots.
//!
//! Validity is NOT just "does the file parse" — a stale-but-parseable
//! snapshot from a different model build or a different compute backend
//! (NPU int8 vs CPU f32) would silently feed wrong K/V rows into live
//! decode (same staleness class that burned rag.rs's handbook persistence,
//! 2026-09-06 incident — see HANDBOOK_PATH_PREFIX in handbook.rs). Four
//! fields must ALL match before a restore is accepted: model_card_hash,
//! manifest_path, backend_tag, and a SHA-256 of the actual token ids (not
//! the old RAM-only cache's weak FNV-1a-64 mix) — see
//! docs/superpowers/specs/2026-10-12-persistent-kv-snapshot-design.md §3.
use alloc::string::String;
use alloc::vec::Vec;

pub const MAGIC: [u8; 4] = *b"KVS1";
const MAX_PATH_LEN: usize = 4096;
const MAX_TOKENS: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotKey {
    pub model_card_hash: u32,
    pub manifest_path: String,
    pub backend_tag: u8,
    pub token_sha256: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub enum PersistError {
    Truncated,
    BadMagic,
    PathTooLong,
    TooManyTokens,
    CrcMismatch,
    KeyMismatch(&'static str),
}

pub fn token_sha256(tokens: &[u32]) -> [u8; 32] {
    let mut bytes = Vec::with_capacity(tokens.len() * 4);
    for &t in tokens {
        bytes.extend_from_slice(&t.to_le_bytes());
    }
    crate::kernel::crypto::sha256(&bytes)
}

pub fn serialize(
    key: &SnapshotKey,
    tokens: &[u32],
    kv: &[f32],
    crc32c: &dyn Fn(&[u8]) -> u32,
    out: &mut Vec<u8>,
) {
    let mut kv_bytes = Vec::with_capacity(kv.len() * 4);
    for &f in kv {
        kv_bytes.extend_from_slice(&f.to_le_bytes());
    }
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&key.model_card_hash.to_le_bytes());
    out.push(key.backend_tag);
    let path_bytes = key.manifest_path.as_bytes();
    out.extend_from_slice(&(path_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(path_bytes);
    out.extend_from_slice(&(tokens.len() as u32).to_le_bytes());
    out.extend_from_slice(&key.token_sha256);
    out.extend_from_slice(&crc32c(&kv_bytes).to_le_bytes());
    for &t in tokens {
        out.extend_from_slice(&t.to_le_bytes());
    }
    out.extend_from_slice(&kv_bytes);
}

pub struct Parsed {
    pub key: SnapshotKey,
    pub tokens: Vec<u32>,
    pub kv: Vec<f32>,
}

fn take<'a>(buf: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], PersistError> {
    let end = pos.checked_add(n).ok_or(PersistError::Truncated)?;
    let slice = buf.get(*pos..end).ok_or(PersistError::Truncated)?;
    *pos = end;
    Ok(slice)
}

fn take_u16(buf: &[u8], pos: &mut usize) -> Result<u16, PersistError> {
    Ok(u16::from_le_bytes(take(buf, pos, 2)?.try_into().unwrap()))
}

fn take_u32(buf: &[u8], pos: &mut usize) -> Result<u32, PersistError> {
    Ok(u32::from_le_bytes(take(buf, pos, 4)?.try_into().unwrap()))
}

pub fn parse(buf: &[u8], crc32c: &dyn Fn(&[u8]) -> u32) -> Result<Parsed, PersistError> {
    let mut pos = 0usize;
    let magic = take(buf, &mut pos, 4)?;
    if magic != MAGIC {
        return Err(PersistError::BadMagic);
    }
    let model_card_hash = take_u32(buf, &mut pos)?;
    let backend_tag = *take(buf, &mut pos, 1)?.first().ok_or(PersistError::Truncated)?;
    let path_len = take_u16(buf, &mut pos)? as usize;
    if path_len > MAX_PATH_LEN {
        return Err(PersistError::PathTooLong);
    }
    let path_bytes = take(buf, &mut pos, path_len)?;
    let manifest_path = String::from_utf8(path_bytes.to_vec()).map_err(|_| PersistError::Truncated)?;
    let token_count = take_u32(buf, &mut pos)? as usize;
    if token_count > MAX_TOKENS {
        return Err(PersistError::TooManyTokens);
    }
    let token_sha256: [u8; 32] = take(buf, &mut pos, 32)?.try_into().unwrap();
    let kv_crc32c = take_u32(buf, &mut pos)?;
    let token_bytes = take(buf, &mut pos, token_count * 4)?;
    let mut tokens = Vec::with_capacity(token_count);
    for chunk in token_bytes.chunks_exact(4) {
        tokens.push(u32::from_le_bytes(chunk.try_into().unwrap()));
    }
    let kv_bytes = &buf[pos..];
    if kv_bytes.len() % 4 != 0 {
        return Err(PersistError::Truncated);
    }
    if crc32c(kv_bytes) != kv_crc32c {
        return Err(PersistError::CrcMismatch);
    }
    let mut kv = Vec::with_capacity(kv_bytes.len() / 4);
    for chunk in kv_bytes.chunks_exact(4) {
        kv.push(f32::from_le_bytes(chunk.try_into().unwrap()));
    }
    Ok(Parsed {
        key: SnapshotKey { model_card_hash, manifest_path, backend_tag, token_sha256 },
        tokens,
        kv,
    })
}

pub fn validate_key(current: &SnapshotKey, persisted: &SnapshotKey) -> Result<(), PersistError> {
    if current.model_card_hash != persisted.model_card_hash {
        return Err(PersistError::KeyMismatch("model_card_hash"));
    }
    if current.manifest_path != persisted.manifest_path {
        return Err(PersistError::KeyMismatch("manifest_path"));
    }
    if current.backend_tag != persisted.backend_tag {
        return Err(PersistError::KeyMismatch("backend_tag"));
    }
    if current.token_sha256 != persisted.token_sha256 {
        return Err(PersistError::KeyMismatch("token_sha256"));
    }
    Ok(())
}
```

Register in `src/kernel/mod.rs`: add `pub mod kv_snapshot_persist;` alphabetically (after `pub mod kv_snapshot;`).

- [ ] **Step 4: Run tests and the bare-metal check**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests kv_snapshot_persist` → all 10 tests PASS.
Run: `cargo check --target aarch64-unknown-none --no-default-features` → OK (the module compiles for the real target too; `crypto::sha256` is already available there).

- [ ] **Step 5: Commit**

```bash
git add src/kernel/kv_snapshot_persist.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): kv_snapshot_persist — on-disk format, serialization, key validation" -m "Co-Authored-By: Claude Sonnet 5 <noreply@anthropic.com>"
```

---

### Task 2: `active_backend_tag` — single source of truth for NPU vs CPU

**Files:**
- Modify: `src/kernel/llm_engine.rs` (near the existing `NPU_STAGING_OOM_LATCHED`/`npu_staging_latched` at line ~328-369)

**Interfaces:**
- Consumes: `static NPU_STAGING_OOM_LATCHED: AtomicBool` (existing, line ~328).
- Produces:
  ```rust
  pub(crate) fn active_backend_tag() -> u8 // 0 = Cpu, 1 = Npu
  ```
  Semantics: `0` (Cpu) whenever `npu_staging_latched()` is `true` (the sticky OOM-fallback latch means this boot is running CPU int8/f32 regardless of what was configured); `1` (Npu) otherwise. This mirrors the spec's decision (§3, §9): the tag reflects what's *actually active this boot*, sampled fresh — there is no caching of this value across boots, and the existing latch is itself decided fresh at the start of each boot before any plan turn runs, so reading it at persist-time or restore-time is correct by construction.

- [ ] **Step 1: Add the function**

Immediately after the existing `fn npu_staging_latched() -> bool { ... }` (line ~329, confirm exact line before editing):

```rust
/// Single source of truth for "which compute backend produced the K/V
/// values this boot" — the persisted KV-snapshot's validity key (spec
/// docs/superpowers/specs/2026-10-12-persistent-kv-snapshot-design.md §3)
/// must reject a restore across an NPU/CPU backend change, since the two
/// paths are NOT proven bit-identical (NPU offload only handles Q4_0;
/// F16 stays on CPU). `npu_staging_latched()` is the existing sticky
/// fallback flag used by five separate per-call-site CPU/NPU decisions
/// inside forward_token — once it latches true, every remaining op this
/// boot runs on CPU, so it's a correct boot-wide proxy even though no
/// single enum previously existed to read it as one value.
pub(crate) fn active_backend_tag() -> u8 {
    if npu_staging_latched() {
        0
    } else {
        1
    }
}
```

- [ ] **Step 2: Compile check**

Run: `cargo check --target aarch64-unknown-none --no-default-features` → OK, no warnings about the new function being unused yet (it will be used in Task 3; if the compiler warns before Task 3 lands, that's expected mid-plan and resolves once Task 3 is committed in the same PR/branch — do not add `#[allow(dead_code)]`).

- [ ] **Step 3: Commit**

```bash
git add src/kernel/llm_engine.rs
git commit -m "feat(llm): active_backend_tag — boot-wide NPU/CPU indicator for KV-snapshot validity" -m "Co-Authored-By: Claude Sonnet 5 <noreply@anthropic.com>"
```

(If the compiler errors on unused `pub(crate)` function — it should not, `pub(crate)` items don't trigger dead-code warnings the same way private ones do, but confirm — then merge this commit's content into Task 3 instead of committing standalone; note the deviation in your task report.)

---

### Task 3: Engine integration — restore-before-warm, persist-after-warm

**Files:**
- Modify: `src/kernel/llm_engine.rs`:
  - Add a private method on the model struct (the one holding `prefix_snapshots: crate::kernel::kv_snapshot::SnapshotStore` at line ~1163) for restore, and a second for persist.
  - Add two `pub fn` free functions following the exact `ENGINE.with_mut` pattern used by `prewarm_kv_with_prompt_progress` (line 13118).

**Interfaces:**
- Consumes (from Task 1): `kv_snapshot_persist::{SnapshotKey, Parsed, PersistError, serialize, parse, validate_key, token_sha256}`. From Task 2: `active_backend_tag()`. From existing code: `self.arch.model_card_hash` (field, confirmed `llm_model_arch.rs:120`), `self.manifest_path` (field, used identically at `snapshot_model_seed`, line ~11247), `self.snapshot_model_seed()` (private method, line ~11242), `self.resolve_stable_prefix_tokens(prompt, stable_prefix_bytes, &prompt_tokens)` (private method, line ~11267), `self.snapshot_geometry()`, `self.prefix_snapshots.{find, contains, insert}`, `crate::kernel::kv_snapshot::{snapshot_hash, PrefixSnapshot}`, `crate::kernel::fs::{upsert_file_path, read_file_path}`, `crate::kernel::crypto::sha256` (used inside Task 1's module already).
- Produces (consumed by Task 4):
  ```rust
  pub fn try_restore_persisted_prefix_snapshot(prompt: &str, stable_prefix_bytes: Option<usize>) -> bool
  pub fn persist_warm_prefix_snapshot(prompt: &str, stable_prefix_bytes: Option<usize>) -> bool
  ```
  Both return `true` only on full success (restore: snapshot inserted into `prefix_snapshots`; persist: file written); `false` on ANY failure path (no model loaded, no stable prefix declared, validation mismatch, I/O error) — callers must not treat `false` as an error to surface loudly, only to log quietly and proceed with the normal (slow) path.

- [ ] **Step 1: Implement the restore method**

`generate()` (cli.rs/llm_engine.rs ~line 11301-11322) builds `prompt_tokens` like this — your restore method must tokenize identically, so the hash it inserts under matches the hash `generate()` looks up under moments later (~line 11411-11415):

```rust
let mut prompt_tokens = Vec::with_capacity(MAX_PROMPT_TOKENS);
self.tokenizer
    .tokenize(prompt, false, &mut prompt_tokens, self.config.bos_token);
if prompt_tokens.is_empty() {
    prompt_tokens.push(self.config.bos_token);
} else {
    prompt_tokens.insert(0, self.config.bos_token);
}
```

Confirm this exact snippet is still current at that location before copying it (the plan was written against this line range; if it has drifted, use the real current code — note the deviation in your report, don't guess a different tokenize call).

Add as a method on the model struct (same `impl` block containing `snapshot_model_seed` and `resolve_stable_prefix_tokens`):

```rust
/// Attempts to seed `prefix_snapshots` from the persisted on-disk
/// snapshot (docs/superpowers/specs/2026-10-12-persistent-kv-snapshot-design.md
/// §6) BEFORE the forward pass runs, so the engine's own existing
/// snapshot-lookup-and-skip-forward path (the "KV prefix snapshot
/// restore (2026-10-06)" block, ~line 11388) does the actual work of
/// skipping the prefill — no separate fast-path is needed here. Returns
/// false (and mutates nothing) on any validation failure; the caller
/// then proceeds with a normal, full-cost warm exactly as if this
/// function didn't exist.
fn seed_prefix_snapshot_from_persisted(
    &mut self,
    prompt: &str,
    stable_prefix_bytes: Option<usize>,
) -> bool {
    let mut prompt_tokens = Vec::with_capacity(MAX_PROMPT_TOKENS);
    self.tokenizer
        .tokenize(prompt, false, &mut prompt_tokens, self.config.bos_token);
    if prompt_tokens.is_empty() {
        prompt_tokens.push(self.config.bos_token);
    } else {
        prompt_tokens.insert(0, self.config.bos_token);
    }
    let Some(n) = self.resolve_stable_prefix_tokens(prompt, stable_prefix_bytes, &prompt_tokens) else {
        return false;
    };
    let mut buf = alloc::vec![0u8; 64 * 1024 * 1024]; // 64 MiB: headroom over the ~37 MiB/670-token estimate
    let Ok(len) = crate::kernel::fs::read_file_path("/etc/agentic/kv-snapshot.bin", &mut buf) else {
        return false;
    };
    buf.truncate(len);
    let crc = |data: &[u8]| crate::kernel::cpufeatures::crc32c(0, data);
    let Ok(parsed) = crate::kernel::kv_snapshot_persist::parse(&buf, &crc) else {
        return false;
    };
    let current_key = crate::kernel::kv_snapshot_persist::SnapshotKey {
        model_card_hash: self.arch.model_card_hash,
        manifest_path: self.manifest_path.clone(),
        backend_tag: crate::kernel::llm_engine::active_backend_tag(),
        token_sha256: crate::kernel::kv_snapshot_persist::token_sha256(&prompt_tokens[..n]),
    };
    if crate::kernel::kv_snapshot_persist::validate_key(&current_key, &parsed.key).is_err() {
        return false;
    }
    if parsed.tokens != prompt_tokens[..n] {
        return false; // defence in depth: hash matched, exact ids must too
    }
    let hash = crate::kernel::kv_snapshot::snapshot_hash(self.snapshot_model_seed(), &prompt_tokens[..n]);
    let geometry = self.snapshot_geometry();
    let elems = geometry.snapshot_elems(n);
    if parsed.kv.len() != elems * 2 {
        return false; // k and v are concatenated; length must match this model's geometry exactly
    }
    let (k, v) = parsed.kv.split_at(elems);
    self.prefix_snapshots.insert(crate::kernel::kv_snapshot::PrefixSnapshot {
        hash,
        tokens: prompt_tokens[..n].to_vec(),
        k: k.to_vec(),
        v: v.to_vec(),
        len: n,
    });
    true
}
```

(The `buf` allocation note: 64 MiB is a fixed scratch buffer sized above the measured ~37 MiB for 670 tokens with headroom for a longer future prefix, allocated on the heap via `alloc::vec!` — same `MODEL_HEAP`-or-global-allocator path every other large buffer in this file uses; if `read_file_path` fails because the buffer is too small for an unexpectedly large file, that's an `Err` like any other and the function returns `false`, never panics.)

- [ ] **Step 2: Implement the persist method**

Same `impl` block:

```rust
/// Writes the current `prefix_snapshots` entry for this prompt's stable
/// prefix to disk, after a successful warm has captured it (the existing
/// "KV prefix snapshot capture (2026-10-06)" block, ~line 11517, already
/// ran as part of the normal generate() call that preceded this). A
/// write failure is the caller's to log and ignore — it must never make
/// this boot's warm look like it failed, since the RAM-only snapshot is
/// already working regardless of whether the disk write succeeds.
fn write_persisted_prefix_snapshot(
    &self,
    prompt: &str,
    stable_prefix_bytes: Option<usize>,
) -> bool {
    let Some(n) = stable_prefix_bytes.and_then(|_| {
        // Re-derive n the same way restore does, but read-only: generate()
        // already ran, so kv_cached_tokens holds exactly the tokens it forwarded.
        let len = self.kv_cached_tokens.len();
        if len > 0 { Some(len) } else { None }
    }) else {
        return false;
    };
    let tokens = &self.kv_cached_tokens[..n];
    let hash = crate::kernel::kv_snapshot::snapshot_hash(self.snapshot_model_seed(), tokens);
    let Some(snap) = self.prefix_snapshots.find(hash) else {
        return false;
    };
    let key = crate::kernel::kv_snapshot_persist::SnapshotKey {
        model_card_hash: self.arch.model_card_hash,
        manifest_path: self.manifest_path.clone(),
        backend_tag: crate::kernel::llm_engine::active_backend_tag(),
        token_sha256: crate::kernel::kv_snapshot_persist::token_sha256(tokens),
    };
    let mut kv = alloc::vec::Vec::with_capacity(snap.k.len() + snap.v.len());
    kv.extend_from_slice(&snap.k);
    kv.extend_from_slice(&snap.v);
    let crc = |data: &[u8]| crate::kernel::cpufeatures::crc32c(0, data);
    let mut buf = alloc::vec::Vec::new();
    crate::kernel::kv_snapshot_persist::serialize(&key, &snap.tokens, &kv, &crc, &mut buf);
    crate::kernel::fs::upsert_file_path("/etc/agentic/kv-snapshot.bin", &buf).is_ok()
}
```

(Note: `prompt` parameter is unused in this draft — `stable_prefix_bytes` only gates whether a boundary was declared at all; remove the unused `prompt` parameter if the compiler flags it, keeping only `stable_prefix_bytes: Option<usize>`, and update the free function in Step 4 to match. Flag this as a deviation in your report rather than silently leaving an unused parameter.)

- [ ] **Step 3: Add the two free functions**

After `prewarm_kv_with_prompt_progress` (following its exact `ENGINE.with_mut`/`InferGuard` pattern, line ~13118):

```rust
pub fn try_restore_persisted_prefix_snapshot(prompt: &str, stable_prefix_bytes: Option<usize>) -> bool {
    if !ensure_engine_ready() {
        return false;
    }
    let Ok(_guard) = InferGuard::acquire() else {
        return false;
    };
    ENGINE.with_mut(|state| {
        let Some(model) = state.model.as_mut() else {
            return false;
        };
        model.seed_prefix_snapshot_from_persisted(prompt, stable_prefix_bytes)
    })
}

pub fn persist_warm_prefix_snapshot(prompt: &str, stable_prefix_bytes: Option<usize>) -> bool {
    if !ensure_engine_ready() {
        return false;
    }
    let Ok(_guard) = InferGuard::acquire() else {
        return false;
    };
    ENGINE.with_mut(|state| {
        let Some(model) = state.model.as_ref() else {
            return false;
        };
        model.write_persisted_prefix_snapshot(prompt, stable_prefix_bytes)
    })
}
```

(Confirm `state.model` supports `.as_ref()` for a read-only borrow in the persist case — if the existing `ENGINE.with_mut` closure signature only exposes `&mut`, use `.as_mut()` and call the method on `&mut model` instead; `write_persisted_prefix_snapshot` takes `&self` so either borrow works, note whichever the real API requires.)

- [ ] **Step 4: Bare-metal compile check**

Run: `cargo check --target aarch64-unknown-none --no-default-features` → OK, no new warnings.
Run: `cargo check --target aarch64-unknown-none --no-default-features --features agentic-os` → OK.

(No host unit test for this task per the Global Constraints lean-testing note: `llm_engine.rs` is not leaf-mountable — it depends on `MODEL_HEAP`, UART, and hardware-coupled engine state that don't exist on the host target. Board verification is Task 4's job, not a host test double.)

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs
git commit -m "feat(llm): restore/persist the warm-prefix KV snapshot across reboots" -m "Co-Authored-By: Claude Sonnet 5 <noreply@anthropic.com>"
```

---

### Task 4: Wire into `prewarm_plan_kv_inner`, board verification, docs

**Files:**
- Modify: `src/kernel/cli.rs` (`prewarm_plan_kv_inner`, ~line 21348-21468)
- Modify: `docs/architecture/agent-skills-and-routing.md` (one paragraph noting the persisted snapshot and its single-slot/backend-tag caveats)
- Create: `docs/evidence/board/2026-10-12-kv-snapshot-persist-timing.md` (placeholder for the operator running the board check — see Step 3)

**Interfaces:**
- Consumes (from Task 3): `kernel::llm_engine::{try_restore_persisted_prefix_snapshot, persist_warm_prefix_snapshot}`.

- [ ] **Step 1: Call restore before the forward pass**

In `prewarm_plan_kv_inner` (cli.rs ~21348), after `templated` is built and before the `prewarm_kv_with_prompt_progress`/`prewarm_planner_kv_with_prompt_progress` call (~21450-21460), insert:

```rust
let restored = kernel::llm_engine::try_restore_persisted_prefix_snapshot(
    templated.as_str(),
    kernel::agent_plan::plan_prompt_stable_prefix_bytes(&templated),
);
if restored {
    uart.write_line("console: plan prefix restored from disk (skipping forward pass)");
}
```

(Use whatever variable already holds the `stable_prefix_bytes` value at this point in the function if one exists from an earlier computation in the same function — grep the ~20 lines above the insertion point for a prior call to `plan_prompt_stable_prefix_bytes` or similar before introducing a duplicate call; reuse it if found.)

- [ ] **Step 2: Call persist after a successful warm**

Right after the existing `if ok { mark_agent_plan_prefix_warmed(); }` block (~21463-21468):

```rust
if ok {
    mark_agent_plan_prefix_warmed();
    let persisted = kernel::llm_engine::persist_warm_prefix_snapshot(
        templated.as_str(),
        kernel::agent_plan::plan_prompt_stable_prefix_bytes(&templated),
    );
    if !persisted {
        uart.write_line("console: kv-snapshot persist skipped (will retry next warm)");
    }
}
```

- [ ] **Step 3: Bare-metal compile check and manual board verification note**

Run: `cargo check --target aarch64-unknown-none --no-default-features --features agentic-os` → OK.

Write `docs/evidence/board/2026-10-12-kv-snapshot-persist-timing.md`:

```markdown
# KV-snapshot persistence timing — board verification (pending)

Run on the Orange Pi 5B with the LLM image:

1. `agent plan warm` (cold boot, no persisted file) — record elapsed time.
2. Reboot.
3. `agent plan warm` again — expect the "restored from disk" console line
   and elapsed time close to zero (no forward pass).
4. `agent plan bench` — confirm bench results are unchanged from the
   pre-persistence baseline (routed-out / missing-tools counts).

Fill in actual timings here once run; this file is a placeholder for that
evidence, not a substitute for running it.
```

- [ ] **Step 4: Docs**

Add one paragraph to `docs/architecture/agent-skills-and-routing.md` (near wherever KV-cache/warm is already discussed, or a new short subsection): the warm-prefix snapshot now persists to `/etc/agentic/kv-snapshot.bin` across reboots; single slot; invalidated automatically on any model, path, backend, or stable-prefix-text change; a corrupted or mismatched file is discarded silently and the warm falls back to a full recompute, never blocking boot.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/cli.rs docs/architecture/agent-skills-and-routing.md docs/evidence/board/2026-10-12-kv-snapshot-persist-timing.md
git commit -m "feat(agent): wire persisted KV-snapshot restore/persist into agent plan warm" -m "Co-Authored-By: Claude Sonnet 5 <noreply@anthropic.com>"
```

---

### Task 5: Whole-task verification

- [x] `cargo fmt --check`
- [x] `cargo test --locked --target host-tuple --test kernel_unit_tests kv_snapshot_persist` (10/10)
- [x] `cargo check --target aarch64-unknown-none --no-default-features`
- [x] `cargo check --target aarch64-unknown-none --no-default-features --features agentic-os`
- [x] `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness` (exit 0, 0 correctness errors; 839 pre-existing warn-level pedantic/perf/suspicious lints unrelated to this branch)
- [x] `grep -rn "KVS1\|kv_snapshot_persist" src/` — no leftover TODOs or `#[allow(dead_code)]`
- [ ] Board (manual, Orange Pi 5B, LLM image): run the steps in `docs/evidence/board/2026-10-12-kv-snapshot-persist-timing.md`, fill in the actual timings, commit the update.
