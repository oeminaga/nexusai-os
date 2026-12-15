# STT step 1: `listen <file.wav>` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On-device Whisper-tiny.en transcription of a 16-bit PCM WAV file from EFS2, via console `listen <file.wav>`, QEMU-tested.

**Architecture:** Mirrors the TTS engine: pure host-testable leaves (`wav.rs`, `stt_mel.rs`, `stt_pack_header.rs`, `stt_tokenizer.rs`, `stt_infer.rs`) + one glue module (`stt_engine.rs`) that loads a `.nxstt` disk-blob pack and serves the CLI verb. A host packer converts HF safetensors to the pack and emits goldens from the reference implementation.

**Tech Stack:** Rust `no_std` + `alloc` (kernel), std host tests in a new `[[test]] stt_tests`, Python 3 (`numpy safetensors`, plus `torch transformers` only for golden generation in `.venv-ml`).

**Spec:** `docs/superpowers/specs/2026-12-01-speech-to-text-design.md`

## Global Constraints

- Model: `openai/whisper-tiny.en` (4 enc + 4 dec layers, d_model 384, 6 heads, n_mels 80, n_audio_ctx 1500, n_text_ctx 448, vocab 51864).
- Audio: 16 kHz mono, n_fft 400, hop 160, 30 s window = 480000 samples = 3000 frames; log-mel as Whisper: `log10(max(mel,1e-10))`, clamp to `max-8.0`, then `(x+4)/4`.
- Decode: greedy; prompt `<|startoftranscript|><|notimestamps|>` (tiny.en: no language/task tokens); stop at `<|endoftext|>` or 224 tokens; suppress timestamp tokens.
- Inputs > 30 s: transcribe the first 30 s and print `listen: input truncated to 30 s`.
- Pack weights f16 LE, 64-byte aligned (same convention as `.nxtts`); Q8 left to a later step.
- Transcript output is followed by the existing `answer_notice` line (`src/kernel/prompts.rs`).
- File reads go through `fs_acl::read_allowed`; the verb writes an `AI`-class audit row (path + token count, never the transcript text — PHI).
- No new crates in the kernel. `cargo fmt --check`, the AGENTS.md clippy line, and `cargo check --target aarch64-unknown-none --no-default-features` stay clean.
- New Cargo feature `stt` (default-off; added to `board-local-llm` only after board verification — NOT in this plan).

## Review Focus

1. Non-PCM16 WAV (float32, 8-bit, μ-law, WAVE_FORMAT_EXTENSIBLE): expect a clear refusal `listen: unsupported WAV format`, never garbage text. → Task 1 test `rejects_float32_and_extensible_nonpcm`.
2. Silence / empty file / <0.1 s: expect empty transcript `listen: (no speech)`, not a hallucinated sentence loop. → Task 5 test `silence_yields_no_repeat_loop` (repetition guard: stop when the same 4-token n-gram repeats 3×).
3. Sample rates other than 16 kHz (8k, 44.1k, 48k) and stereo: expect correct resampled transcript. → Task 1 test `resample_48k_stereo_to_16k_mono`.
4. Ctrl-C during a long decode: expect `listen: cancelled` within one decoder step and the console usable. → Task 6 QEMU scenario sends Ctrl-C.
5. Pack missing or wrong magic: `listen: no speech model loaded (stage one with make stage-stt-blob)`. → Task 6 scenario boots without the pack first.

---

### Task 1: WAV parsing + 16 kHz mono conversion

**Files:**
- Create: `src/kernel/wav.rs`
- Create: `tests/stt_tests.rs`; Modify: `Cargo.toml` (add `[[test]] name = "stt_tests"`, `required-features = ["host-unit-tests"]`, mount modules via `#[path]`), `src/kernel/mod.rs` (`pub mod wav;` under `feature = "stt"`), `Cargo.toml` features (`stt = []`).

**Interfaces:**
- Produces: `pub enum WavError { TooShort, NotRiff, UnsupportedFormat, BadChunk }`; `pub struct WavInfo { pub sample_rate: u32, pub channels: u16, pub data: core::ops::Range<usize> }`; `pub fn parse(bytes: &[u8]) -> Result<WavInfo, WavError>`; `pub fn to_mono_16k_f32(bytes: &[u8], info: &WavInfo, out: &mut alloc::vec::Vec<f32>, max_samples: usize) -> bool` (returns true if truncated; samples scaled to [-1,1); linear-interp resample is acceptable).

- [ ] Step 1: tests `parses_pcm16_mono_16k`, `skips_list_chunk_before_data`, `rejects_float32_and_extensible_nonpcm` (EXTENSIBLE with PCM subformat GUID is ACCEPTED), `resample_48k_stereo_to_16k_mono` (1 kHz sine 48k stereo → 16k: length within ±1 of n/3, dominant frequency 1 kHz by zero-crossing count ±2%), `truncates_at_max_samples`.
- [ ] Step 2: `cargo test --target host-tuple --features host-unit-tests --test stt_tests` → FAIL (unresolved module).
- [ ] Step 3: implement.
- [ ] Step 4: re-run → PASS.
- [ ] Step 5: commit `stt: WAV parser + 16 kHz mono conversion`.

### Task 2: Log-mel spectrogram

**Files:** Create `src/kernel/stt_mel.rs`; Create `tools/whisper_goldens.py` (writes `tests/fixtures/stt/jfk_2s.wav`, `mel_jfk_2s.f32`, using `whisper.audio.log_mel_spectrogram` equivalents in numpy — Hann window periodic, reflect padding n_fft/2, drop last frame, Slaney mel filters from `librosa.filters.mel(sr=16000,n_fft=400,n_mels=80)`); add tests to `tests/stt_tests.rs`.

**Interfaces:**
- Consumes: Task 1 output samples.
- Produces: `pub const N_MELS: usize = 80; pub const N_FRAMES: usize = 3000;` `pub fn log_mel(samples: &[f32], filters: &[f32] /* 80×201 */, out: &mut [f32] /* 80×3000, mel-major */)` — input zero-padded to 480000. The mel filter bank comes from the pack (Task 3), never a Rust literal table.

- [ ] Step 1: test `mel_matches_reference` — max abs diff vs fixture < 1e-3; `mel_of_silence_is_floor` — all values equal (−1.5 after normalisation... compute: floor `(-8+max+4)/4`, assert all equal).
- [ ] Step 2: run → FAIL. Step 3: implement (radix-2 not possible for 400: use a straightforward 400-point real DFT with precomputed twiddles; perf is fine at 3000 frames, optimise later only if measured). Step 4: PASS. Step 5: commit `stt: Whisper log-mel spectrogram`.

### Task 3: `.nxstt` pack format + packer

**Files:** Create `src/kernel/stt_pack_header.rs` (copy the `tts_pack_header.rs` layout and parser shape); Create `tools/pack_whisper.py`; tests in `tests/stt_tests.rs` and `tests/python/test_pack_whisper.py`.

**Interfaces:**
- Produces: magic `b"NXSTTPK1"`; header `[8..12) n_mels [12..16) d_model [16..20) n_enc_layers [20..24) n_dec_layers [24..28) n_heads [28..32) n_vocab [32..36) tensor_count [36..40) dir_offset [40..44) data_offset [44..48) vocab_offset [48..52) vocab_bytes`; HEADER_BYTES = 52; tensor directory identical to `.nxtts` (fnv1a name hash, 40-byte entries); tensors include `mel_filters` (80×201 f32-as-f16 is NOT ok — store `mel_filters` as f16 and widen; tolerance in Task 2 test uses the f16 values); vocab = byte-level BPE token strings, u16-length-prefixed, in id order.
- `pub fn parse_header(b: &[u8]) -> Result<SttPackHeader, SttPackError>`, `pub fn find_tensor(b: &[u8], h: &SttPackHeader, name: &str) -> Option<TensorEntry>`.

- [ ] Step 1: Rust tests `rejects_bad_magic`, `rejects_dir_out_of_bounds`, `finds_tensor_by_name` on a tiny synthetic pack written by `pack_whisper.py --synthetic`; Python test packs `--synthetic` and round-trips one tensor.
- [ ] Step 2–4: FAIL → implement → PASS.
- [ ] Step 5: Makefile targets `download-whisper-tiny` (HF `openai/whisper-tiny.en`, sha256-pinned in the recipe), `pack-whisper-tiny` → `.state/whisper-tiny-en.nxstt`, `stage-stt-blob` (same pattern as `stage-tts-blob`, blob magic `NXSTTPK1BLOB`, `NEXUSAI_STT_DISK_BLOB_LBA` default in `build.rs`; on QEMU use a second virtio-blk disk image as the TTS QEMU path does). Commit `stt: .nxstt pack format + packer`.

### Task 4: Tokenizer decode

**Files:** Create `src/kernel/stt_tokenizer.rs`; tests in `tests/stt_tests.rs`.

**Interfaces:** `pub struct SttVocab<'a>`; `pub fn from_pack(bytes: &'a [u8], h: &SttPackHeader) -> Result<Self, SttPackError>`; `pub fn decode(&self, ids: &[u32], out: &mut alloc::string::String)` (GPT-2 byte-level → UTF-8, specials ≥ 50256 skipped); consts `SOT=50257, EOT=50256, NO_TIMESTAMPS=50362, TIMESTAMP_BEGIN=50363`.

- [ ] Steps 1–5: test `decodes_reference_ids` (ids + text from `whisper_goldens.py`), `skips_specials`; FAIL → implement → PASS → commit `stt: tokenizer decode`.

### Task 5: Encoder + greedy decoder

**Files:** Create `src/kernel/stt_infer.rs`; goldens from `tools/whisper_goldens.py` (encoder output first 384 values of frame 0 and frame 99, final token ids for `jfk_2s.wav`); tests in `tests/stt_tests.rs` (needs `STT_PACK=<path>` env; skipped with a printed notice when unset, like `ANSWER_POLICY_VOCAB`).

**Interfaces:**
- Consumes: Tasks 2–4.
- Produces: `pub struct SttModel<'a>` (borrows pack bytes); `pub fn SttModel::load(pack: &'a [u8]) -> Result<Self, SttError>`; `pub struct SttWorkspace` (encoder activations 1500×384 f32, decoder KV cache 4 layers × 448 × 384 × 2, cross-attn K/V precomputed once); `pub fn transcribe(&self, ws: &mut SttWorkspace, mel: &[f32], cancel: &dyn Fn() -> bool, ids_out: &mut Vec<u32>) -> Result<(), SttError>`; `pub enum SttError { BadPack, Cancelled, Oom }`.
- Encoder: conv1(k3,p1)+GELU, conv2(k3,s2,p1)+GELU, + sinusoidal pos (tensor from pack), 4× pre-LN blocks, ln_post. Decoder: token emb + learned pos, 4× (self-attn causal, cross-attn, MLP), ln, logits = x·token_emb^T. GELU = erf form. f16 weights widened per row into f32 matvec; reuse the existing NEON f32 dot helper the TTS path uses (`tts_ops.rs`) — do not write a second one.
- Repetition guard per Review Focus #2; `cancel()` polled every decoder step and every encoder layer.

- [ ] Step 1: tests `encoder_matches_reference` (max abs diff < 2e-2), `transcribes_jfk_2s` (ids equal golden exactly), `silence_yields_no_repeat_loop` (≤ 8 tokens), `cancel_returns_cancelled`.
- [ ] Steps 2–4: FAIL → implement → PASS.
- [ ] Step 5: commit `stt: Whisper-tiny encoder + greedy decoder`.

### Task 6: Kernel glue, `listen` verb, QEMU test, docs

**Files:** Create `src/kernel/stt_engine.rs` (mirror `tts_engine.rs` `load_from_disk_blob` / global guard; boot autoload when the blob is present); Modify `src/kernel/cli.rs` (verb `listen` beside `say`, help text, Ctrl-C via the existing console cancel poll, `fs_acl::read_allowed`, audit row); `tools/qemu_harness` scenario `stt_listen`; Makefile `test-stt`; HANDBOOK.md pointer (one line, HANDBOOK is at the RAG chunk cap); AGENTS.md entry under AI.

**Interfaces:** `pub fn stt_engine::is_loaded() -> bool`; `pub fn stt_engine::listen_file(path: &str, out: &mut String) -> Result<ListenReport, ListenError>` where `ListenReport { tokens: u32, truncated: bool, ms: u64 }`.

- [ ] Step 1: write scenario: boot without pack → `listen /rec/jfk.wav` prints the no-model line (#5); boot with pack + WAV staged in EFS2 → output contains `fellow Americans` (case-insensitive) and the answer notice; `listen /rec/missing.wav` → `listen: cannot read`; long WAV + Ctrl-C → `listen: cancelled`, then `version` answers.
- [ ] Step 2: `make test-stt` → FAIL. Step 3: implement. Step 4: `make test-stt` PASS; `cargo test --target host-tuple --features host-unit-tests --test stt_tests` PASS; fmt/clippy/no-default-features check clean.
- [ ] Step 5: commit `stt: listen <file.wav> console verb + QEMU test`.
