# Speech-to-text (STT) and voice loop - design

Date: 2026-12-01. Status: approved by owner (order: file STT first).

## Intent

Give NexusAI a voice path in both directions. TTS (`say`, Piper-style VITS,
`tts_engine.rs`/`tts_infer.rs`) exists but is board-unverified; nothing turns
speech into text. End goal: `talk` = mic -> STT -> local LLM -> `say`.

## Goals

1. `listen <file.wav>`: on-device Whisper-tiny (English, ~39M params) on CPU,
   prints the transcript. Testable on QEMU with a WAV in EFS2.
2. 5B microphone: ES8388 capture path (`record_start/stop/read_samples`, the
   ES8316 driver already has them), `audio rec <secs> <file.wav>`,
   `listen mic`. Board-only.
3. `talk`: chain step 2 -> LLM -> `say`.

## Non-goals / anti-goals

- No clinical dictation claim. Transcripts carry the existing local-answer
  notice (`answer_notice`); Whisper-tiny misrecognises medical vocabulary.
- No remote STT service (PHI leaving the device) in this work.
- No multilingual model in step 1.
- Audio is not retained by default; a saved WAV is an explicit operator act
  under the FS ACL (`/rec`), like `rec screen`.

## Approaches considered

- **Whisper-tiny, own no_std inference (chosen).** Same shape as the TTS
  engine: pure host-testable inference leaf + disk-blob pack + glue. Known
  quality, standard model, reuses the int8/SDOT matvec kernels.
- Vosk/Kaldi-style small models: smaller, but a large bespoke decoder graph
  and weaker accuracy; rejected.
- Remote STT (OpenAI-compatible `/audio/transcriptions`): easy, but sends
  voice (PHI) off-device; could be added later behind the same opt-in as
  `llm_remote`, not now.

## Design (step 1)

- `src/kernel/wav.rs` (pure): RIFF/PCM16 parser, mono mixdown, resample to
  16 kHz.
- `src/kernel/stt_mel.rs` (pure): 80-bin log-mel spectrogram (25 ms / 10 ms,
  30 s window) matching Whisper's reference to a stated tolerance.
- `src/kernel/stt_infer.rs` (pure): Whisper encoder + decoder, greedy decode,
  timestamp tokens suppressed, max 224 tokens; weights f16/Q8 from the pack.
- `src/kernel/stt_pack_header.rs` + `tools/pack_whisper.py`: `.nxstt` pack
  (weights + mel filters + BPE vocab) from the HF `openai/whisper-tiny.en`
  safetensors; disk-blob convention identical to the TTS pack.
- `src/kernel/stt_engine.rs` (glue): load pack, `listen <file>` console verb,
  audited like other AI verbs, Ctrl-C + watchdog pet between layers.
- Tests: host tests for wav/mel/infer against goldens from the reference
  Python implementation (`tests/fixtures/stt/`); `make test-stt` boots QEMU
  with a short known WAV and greps the transcript.

## Left to the builder

Quantisation of the pack (f16 vs Q8), exact module split, pack LBA placement
in the board image (must not overlap LLM/KV/EFS2 regions).
