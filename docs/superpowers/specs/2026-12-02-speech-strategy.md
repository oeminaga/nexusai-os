# Speech strategy: TTS, STT and speech to speech (STS)

Date: 2026-12-02. Status: strategy, owner-requested. Builds on
`2026-12-01-speech-to-text-design.md`.

## 1. Where it stands

| Piece | State |
|---|---|
| TTS (`say`, Piper voice) | Code complete; never heard on the Orange Pi 5B; voice pack builds (`tools/vits_to_nxtts.py`), not staged |
| STT (`listen`, Whisper-tiny.en) | QEMU-green, token-exact vs Hugging Face; 160 s for 11 s audio under TCG; board speed unmeasured |
| STS (`audio.talk` / `converse`) | QEMU-green from RAM, with energy-based end-of-speech detection |
| 5B microphone (ES8388) | Driver written (`audio_es8388.rs` capture), board-unverified |
| Surfaces | Console (`say`, `listen`, `listen mic`) and Python (`import audio`) only |

The engine exists; it is not yet a platform service. Strategy: **prove it on
the board, make it fast, make it a service, put it where people already
work.**

## 2. Principles (non-negotiable on a medical device)

1. **Assistive, never authoritative.** Speech never announces or silences
   alarms (the safety MCU owns alarms, `crates/nxsafe-core`), never enters
   data into a record without an on-screen confirm, and every transcript
   carries the "can be wrong" notice.
2. **Audio stays on the device and in RAM.** No recordings persisted by
   default; buffers wiped per turn; no remote LLM unless the operator opts in
   (`allow_remote`); transcripts never in logs or the audit chain.
3. **Push-to-talk first.** Recording starts only on a deliberate act (button,
   key, command). Always-listening wake words are out of scope until a
   privacy/consent design exists.
4. **One engine, many surfaces.** Every consumer calls the same kernel
   service (`stt_engine`, `tts_engine`); no surface grows its own speech
   code.

## 3. Phases

### Phase 0 - prove it on the 5B (one board session)

Card layout: voice pack at LBA 2490368, Whisper pack at LBA 2621440 (inside
the free gap between the primary pack end, 2442184, and the coder pack,
3145728). Image built with `LLM_BOARD_FEATURE=...,stt`.

Console sequence: `say tone` -> `say hello` -> `listen load 2621440` ->
`listen mic 5` -> `python -c "import audio; print(audio.converse(1))"`.

Measure: STT real-time factor, TTS time to first audio, MODEL_HEAP use.

**Gate G-STS1:** intelligible speech out, correct transcript in, one full
turn under ~5 s for a short question. Evidence in
`docs/evidence/board/2026-12-xx-sts-g1.md`.

### Phase 1 - make it feel live

- Whisper encoder on the NPU through the existing int8 path
  (`nxgraph_npu`, W8A8); the encoder is ~90 % of STT time.
- Decoder matvecs on the `llm_workers` pool.
- Overlap: warm the LLM prompt prefix while the user speaks; speak the
  first sentence of the reply while the rest decodes (sentence-streamed
  `say`).
- **Target:** reply audible within 2 s of the end of speech.

### Phase 2 - platform service, four entry points

1. **Python** (done): `audio.say/listen/talk/converse`; add
   `listen_async(callback)` so apps do not block.
2. **NXUI:** a `mic` widget (tap to talk; transcript fills a field or fires
   a handler) and a `say:<text>` action alongside `set:`. Every template and
   screen gets voice with no Python. Prompt/template text stays data under
   `.agents/nexusai/` / `assets/gui_templates`.
3. **Agent tools:** `say` and `listen` as manifests under
   `.agents/nexusai/tools/` (data, not Rust), gated by the existing autonomy
   and RBAC checks; re-bake the KV seed after.
4. **Network:** a local mTLS endpoint (`/v1/speech/transcribe`,
   `/v1/speech/say`) for a tablet or nurse station, following the
   FHIR/MLLP listener pattern; off by default.

### Phase 3 - use cases, by value and risk

| # | Use case | Uses | Risk |
|---|---|---|---|
| 1 | Spoken device Q&A ("what's the IP", "is the model loaded") during service | STS | Low |
| 2 | Accessibility: read screen, form, barcode result aloud | TTS | Low |
| 3 | Voice-filled forms (badge, intake, visitor templates): speak, confirm on screen, save | STT + NXUI `mic` | Medium (confirm required) |
| 4 | Monitor read-out on request ("read current vitals"); sensor-origin values spoken as unverified | TTS + `vitals_bus` | Medium; never alarms |
| 5 | Operator voice commands ("start recording", "share USB") through the agent router | STT + agent | Medium |
| 6 | Dictation to notes / HL7 / FHIR, draft only, clinician sign-off | STT | High; needs a medical-vocabulary model and validation |

### Phase 4 - quality

- Medical-vocabulary STT (Whisper base/small `.en` or a fine-tune) when the
  NPU or a 16 GB board allows.
- Neural VAD if the energy `audio.Endpointer` misfires on a ward.
- Per-word confidence, reusing the `answer_policy` LOW CONFIDENCE pattern.
- More languages and voices on demand.

## 4. Guardrails built alongside

- UCF / risk register entry for speech (misrecognition, PHI in audio,
  speech during alarms); IEC 62304 and ISO 14971 traceability.
- Settings: `speech enable|disable` per role, volume cap, automatic quiet
  while an alarm is active.
- Board gates G-STS1..3 in `docs/evidence/board/`.
- Tests: keep `make test-stt`; add a host word-error-rate set with noisy
  speech; never a real patient voice in fixtures.

## 5. Metrics

STT real-time factor and WER on the set; TTS time to first audio; STS
end-to-end latency; MODEL_HEAP footprint; confirm/correct rate on
voice-filled forms (the measure of whether voice saves time).

## 6. Next three actions

1. Phase 0 board session (needs the SD card).
2. NXUI `mic` widget + `say:` action.
3. Whisper encoder on the NPU.
