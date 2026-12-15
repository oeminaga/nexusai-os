# Persistent KV-cache snapshot across reboots — design

Date: 2026-10-12
Status: approved in conversation, awaiting spec review

## 1. Problem

The on-device planner's KV-cache "warm prefix" snapshot (`src/kernel/kv_snapshot.rs`)
is RAM-only: `generate()` captures the stable prefix's K/V rows into a
hash-keyed `SnapshotStore` the first time they're forwarded, and later
turns that share the prefix memcpy them back (~50 ms) instead of
re-forwarding. This is fast for every turn *after* boot, but the very
first `agent plan warm` on every boot has nothing to hit: it must run a
full forward pass over the ~670-token stable prefix (`system.md` +
`schema.md` + `rules.md`), which at real board throughput (5–6 tok/s)
costs roughly two minutes — paid again on every reboot.

Persisting the snapshot to EFS2 removes that repeated cost: write it
once after `agent plan warm`, and load it back at the next boot instead
of recomputing.

## 2. Why this needs new validity work, not just a file write

KV cache content is deterministic given (weights + token ids + compute
backend), but the *existing* RAM-only cache key does not capture enough
of that triple to be safe across a reboot, where all three can change:

- The key is `model_card_hash` (a header field, not a hash of weight
  bytes) + `manifest_path` (a string, not content) + prefix token ids
  via a weak FNV-1a-64 mix. A rebuilt pack reusing the same
  `model_card_hash`, or an NPU/CPU backend-selection difference between
  boots (the NPU-OOM latch is per-residency), would hash-match a
  *different* K/V computation and restore wrong-but-plausible values
  into live decode state — silently, no crash.
- This is the same staleness class that burned `rag.rs`'s handbook
  persistence (2026-09-06 incident, documented at `HANDBOOK_PATH_PREFIX`
  in `handbook.rs`): a stale restore shadowed current content with no
  visible error. The project excluded handbook chunks from persistence
  for exactly this reason; this design closes the equivalent gap for KV
  instead of excluding KV from persistence.

## 3. Decisions made in brainstorming

| Question | Decision | Why |
|---|---|---|
| Hash weight bytes to validate the model? | No — too costly to hash a multi-MB/tens-of-MB pack at every boot. | Performance: the whole point is cutting boot-time cost, not adding a new one. |
| How to strengthen the token side of the key? | SHA-256 over the prefix token-ID bytes, replacing the weak FNV-1a-64 mix. | Cheap (670 tokens), collision-resistant, and the tokens are already materialized in RAM during the one-time boot tokenize. |
| Close the backend-mismatch gap? | Add a `backend_tag` (NPU int8 / CPU f32) to the key. | Directly closes the silent-corruption case the weight-hash option was trying to reach, with no build-tooling dependency. |
| Integrity of the on-disk blob? | CRC32C (`cpufeatures::crc32c`, hardware-accelerated), not SHA-256/HMAC. | This is cached math, not a security boundary (tamper-resistance adds nothing here); software SHA-256/HMAC over ~37 MB would itself eat into the saved time, while hardware CRC32C runs at multiple GB/s. |
| Lifecycle — write/read cadence? | Write once after `agent plan warm` completes; read once at boot before the first plan turn; any mismatch at load time discards and falls through to full recompute (identical to today's cold-boot path), never blocks boot. | Matches the one real use case; avoids extra disk writes on every incidental snapshot capture. |
| Avoid repeated tokenizer calls? | The persisted blob carries the token-ID array itself (mirroring today's RAM-only `PrefixSnapshot.tokens`). The only tokenizer call at boot is the ONE pass over the *current* stable-prefix text, needed to compute today's token hash for the validity comparison — not a call per restore or per turn. | Tokenizing the ~670-token prefix is cheap; the expensive thing being avoided is the forward pass, not tokenization. Storing tokens in the blob means a restore never re-tokenizes. |
| Where does the restored data live? | Straight into the existing in-RAM `SnapshotStore` / `kv_cached_tokens` — the same structures `generate()` populates on a RAM-only capture. | The disk read happens once, at boot; every plan turn after that hits RAM exactly as it does today. No hot-path disk I/O. |

## 4. Data format

New module `src/kernel/kv_snapshot_persist.rs` (leaf over `kv_snapshot`,
`cpufeatures::crc32c`, `kernel::fs`, `kernel::crypto::sha256`).

Path: `/etc/agentic/kv-snapshot.bin` (single slot — mirrors
`MAX_SNAPSHOTS` semantics loosely; only the warm-designated prefix is
persisted, not the full 2-entry RAM cache).

```
struct PersistedSnapshotHeader {
    magic: [u8; 4],          // "KVS1"
    model_card_hash: u32,
    backend_tag: u8,         // 0 = Cpu, 1 = Npu
    manifest_path_len: u16,
    manifest_path: [u8],     // UTF-8, manifest_path_len bytes
    token_count: u32,
    token_sha256: [u8; 32],
    kv_crc32c: u32,
}
tokens: [u32; token_count]
kv_blob: [f32]               // layout identical to the in-RAM K/V tensor:
                              // [layer][kv_head][prefix_len][head_size]
```

No trailer beyond `kv_crc32c` in the header — it covers `kv_blob` only;
`tokens` is covered implicitly by `token_sha256`, and the header fields
before `kv_crc32c` are small and format-checked (magic, lengths) rather
than hashed.

## 5. Write path

After `agent plan warm` finishes successfully (in `prewarm_plan_kv_inner`
or its caller), with the `PrefixSnapshot` the warm run produced:

1. Compute `token_sha256 = sha256(tokens as little-endian u32 bytes)`.
2. Compute `kv_crc32c = crc32c(kv_blob bytes)`.
3. Serialize the header + tokens + kv_blob into one buffer.
4. `kernel::fs::upsert_file_path("/etc/agentic/kv-snapshot.bin", &buf)`.

A write failure (disk full, FS error) is logged (`console: kv-snapshot persist failed: <reason>`)
and otherwise ignored — the RAM-only snapshot from this boot is still
valid and used normally; only the *next* boot's warm is unaffected by
this boot's save.

## 6. Read path

At boot, after the registry loads and before the first `agent plan warm`
or plan turn:

1. Read `/etc/agentic/kv-snapshot.bin`. Absent → no-op, fall through to
   full recompute (today's behavior).
2. Parse the header. Bad magic/truncated → discard, log, fall through.
3. Tokenize the CURRENT stable prefix (`system.md + schema.md + rules.md`
   via the normal `plan_prompt_warm_prefix` path) — this is the one
   tokenizer call this design adds, and it is unconditional (needed
   whether or not a persisted snapshot exists, to know what "current"
   looks like).
4. Compare: `model_card_hash` (current loaded model's card hash) == header's;
   `manifest_path` == header's; current `backend_tag` (whichever backend
   is actually active this boot) == header's; `sha256(current tokens)` ==
   header's `token_sha256`. ALL four must match exactly.
5. If all match: verify `crc32c(kv_blob) == header.kv_crc32c`. If that
   also matches, construct a `PrefixSnapshot` from the persisted tokens
   + kv_blob and insert it into the in-RAM `SnapshotStore` keyed exactly
   as a live capture would be (reusing `kv_snapshot`'s existing insert
   path, so later lookup code is unaware the data came from disk).
6. Any failure at any step (mismatch, bad CRC, parse error) → discard
   the persisted file's *data* (do not necessarily delete the file —
   simplest: leave it, it will be overwritten by the next successful
   `agent plan warm`), log one line explaining which check failed, and
   fall through to full recompute. Boot is never blocked and no partial/
   wrong K/V data ever reaches `SnapshotStore`.

`agent plan warm` with a hit: skips the forward pass entirely, prints
`console: plan prefix restored from disk (no forward pass)` instead of
the current prefill progress UI.

## 7. Error handling summary

| Condition | Behavior |
|---|---|
| File absent | No-op; normal cold-boot recompute. |
| File truncated / bad magic | Discard, log, normal recompute. |
| `model_card_hash`/`manifest_path`/`backend_tag`/`token_sha256` mismatch | Discard, log which field mismatched, normal recompute. |
| CRC32C mismatch (disk corruption) | Discard, log, normal recompute. |
| Write fails | Log, continue — does not affect current boot's RAM-only snapshot. |
| Model swapped mid-session, then `agent plan warm` re-run | New write overwrites the old persisted file (single slot) with the new model's data. |

In no case does a persisted snapshot that fails validation reach
`SnapshotStore` or influence decode output — the engine's behavior with
an absent or rejected persisted snapshot is byte-for-byte identical to
today's RAM-only design.

## 8. Testing

Host (`cargo test --locked --target host-tuple --test kernel_unit_tests`,
leaf-mounted `kv_snapshot_persist`):

- Round-trip: write then read a synthetic snapshot → identical tokens +
  kv_blob restored.
- Each of the four key fields individually mismatched → rejected, no
  restore (four separate tests).
- CRC32C corruption (flip one byte in kv_blob) → rejected.
- Truncated file, bad magic → rejected, no panic.
- Absent file → no-op path, returns cleanly.

QEMU / board: `agent plan warm` after a prior successful warm + reboot
shows the "restored from disk" message and skips the prefill UI; timing
comparison (cold warm vs. restored warm) recorded in
`docs/evidence/board/`.

## 9. Risks

- Single persisted slot means switching between two frequently-used
  prefixes (e.g. two different model configs) thrashes the file instead
  of caching both — acceptable, matches the one real use case (the
  designated warm prefix).
- `backend_tag` reflects the route active *when it is read*, not a value
  fixed at boot: `npu_staging_latched()` latches LAZILY, on the first NPU
  weight-staging miss that hits OOM during a forward pass — not upfront.
  So within one boot the latch can flip between a restore attempt and a
  later real `generate()` (e.g. the OOM is hit mid-warm), and a snapshot
  persisted afterwards carries the post-flip tag. The next boot (latch
  cleared) then computes a different tag, correctly rejects the file, and
  pays one wasted full-cost warm + rewrite. This is a known,
  low-frequency, self-correcting case — not silent corruption, since the
  key mismatch is exactly what rejects it. (Final review I4 also folds the
  persisted `llm quant` int4 mode and SmoothQuant setting into the tag;
  see `active_backend_tag()`.)
