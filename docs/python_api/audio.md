# `audio` — Headphone playback, microphone capture and speech

- **Source:** `micropython_port/audio.py`
- **Import:** `import audio`
- **Native FFI:** `_audio`
- **Category:** Multimedia

## Overview

Thin high-level wrapper over the native `_audio` module, exposing headphone
playback and microphone capture for the ES8316 audio codec on the RK3588 I2S1
bus. It bridges into the kernel audio drivers and is used by the ambient-AI
pipeline (mic capture → endpoint detection → on-device ASR) as well as by any
application needing simple audio I/O. The module-level `STATE_*` constants
must stay in sync with the kernel's `audio_state_code`; callers should
compare against these named constants rather than raw integers. The shim also
provides energy-based endpoint detection and RAM-only utterance capture.

## Constants and module variables

| Name | Value / Type | Meaning |
| --- | --- | --- |
| `STATE_UNINIT` | `0` (`int`) | Codec has not been initialised yet. |
| `STATE_READY` | `1` (`int`) | Codec initialised and idle. |
| `STATE_PLAYING` | `2` (`int`) | Playback (I2S TX) in progress. |
| `STATE_RECORDING` | `3` (`int`) | Capture (I2S RX) in progress. |
| `STATE_ERROR` | `4` (`int`) | Driver is in an error state. |
| `BITS_16` | `16` (`int`) | 16-bit sample width, for the `bits` argument of `init`. |
| `BITS_24` | `24` (`int`) | 24-bit sample width, for the `bits` argument of `init`. |

## Functions

### `probe()`

- **Signature:** `probe()`
- **Parameters:** none.
- **Returns:** `bool` — `True` if the ES8316 codec responds on the I2C bus.
- **Errors:** none raised by the shim; returns `False` when the codec does not respond.
- Capability check to call before `init` on boards where the codec may be absent.

### `init(sample_rate=48000, channels=2, bits=BITS_16)`

- **Signature:** `init(sample_rate=48000, channels=2, bits=BITS_16)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `sample_rate` | `int` | `48000` | PCM sample rate in Hz. |
| `channels` | `int` | `2` | Channel count (e.g. `1` mono, `2` stereo). |
| `bits` | `int` | `BITS_16` (`16`) | Sample width in bits; use `BITS_16` or `BITS_24`. |

- **Returns:** `True` on success.
- **Errors:** raises `OSError` on failure.
- FFI bridge straight into `_audio.init`; the `True` return is added by the shim.

### `state()`

- **Signature:** `state()`
- **Parameters:** none.
- **Returns:** `int` — one of the `STATE_*` module constants.
- **Errors:** none.
- Return value contract is pinned to the kernel `audio_state_code` enum.

### `record_start()`

- **Signature:** `record_start()`
- **Parameters:** none.
- **Returns:** none.
- **Errors:** propagated from `_audio` on failure.
- Starts microphone capture into the I2S RX FIFO.

### `record_stop()`

- **Signature:** `record_stop()`
- **Parameters:** none.
- **Returns:** none.
- **Errors:** propagated from `_audio` on failure.
- Stops microphone capture.

### `read_samples(max_bytes=4096)`

- **Signature:** `read_samples(max_bytes=4096)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `max_bytes` | `int` | `4096` | Maximum number of PCM bytes to drain from the I2S RX FIFO in one call. |

- **Returns:** `bytes` — captured PCM frames; possibly empty if no frames are ready yet.
- **Errors:** propagated from `_audio` on failure.
- Non-blocking drain of the RX FIFO — callers must tolerate empty reads and poll.

### `play_start()`

- **Signature:** `play_start()`
- **Parameters:** none.
- **Returns:** none.
- **Errors:** propagated from `_audio` on failure.
- Starts headphone playback from the I2S TX FIFO.

### `play_stop()`

- **Signature:** `play_stop()`
- **Parameters:** none.
- **Returns:** none.
- **Errors:** propagated from `_audio` on failure.
- Stops headphone playback.

### `write_samples(data)`

- **Signature:** `write_samples(data)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `data` | `bytes` | required | PCM samples to push into the I2S TX FIFO, in the format given to `init`. |

- **Returns:** `int` — number of frames written.
- **Errors:** propagated from `_audio` on failure.
- May write fewer frames than supplied if the TX FIFO has limited space.

### `set_volume(level)`

- **Signature:** `set_volume(level)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `level` | `int` | required | DAC volume step; `0` = 0 dB (maximum), `192` = −96 dB (minimum). |

- **Returns:** none.
- **Errors:** propagated from `_audio` on failure.
- Inverted scale: larger values are quieter.

### `headphone_detected()`

- **Signature:** `headphone_detected()`
- **Parameters:** none.
- **Returns:** `bool` — `True` if headphones are plugged into the jack.
- **Errors:** propagated from `_audio` on failure.

## Classes

### `Endpointer(frame_ms=20, silence_ms=700, min_speech_ms=200, max_s=30, margin=3.0, floor=200)`

Energy-based end-of-speech detector. `feed(rms)` consumes one RMS value per
frame and returns `"wait"`, `"speech"`, or `"done"`; `threshold()` returns
the current adaptive loudness threshold. This is not a neural voice-activity
detector, so loud non-speech can start a turn.

## Example

```python
import audio

if not audio.probe():
    raise RuntimeError("ES8316 codec not present")

audio.init(sample_rate=48000, channels=2, bits=audio.BITS_16)
audio.set_volume(32)

# Capture a chunk from the microphone.
audio.record_start()
pcm = audio.read_samples(4096)   # may be b"" if no frames ready yet
audio.record_stop()

# Play it back on the headphone jack.
audio.play_start()
audio.write_samples(pcm)
audio.play_stop()
```

## Speech (2026-12-02)

| Function | Returns | Notes |
|---|---|---|
| `say(text, wait=True)` | samples played (int); `0` with `wait=False` | On-device neural TTS to the headphone jack; loads the voice pack on first use. `RuntimeError` when no voice pack is staged, synthesis fails, or the utterance exceeds the one-shot limit. `wait=False` queues the speech in short pieces and returns at once on boards with live playback (the Orange Pi 5B; elsewhere it plays before returning). |
| `wait()` | `None` | Block until everything queued with `say(..., wait=False)` has been heard. |
| `answer(question, system=None, max_tokens=256, speak=True)` | answer text (str) | Ask the on-device model and hear the answer phrase by phrase while it is generated; `speak=False` returns the text only. Local model only: `RuntimeError` when a remote LLM is active or no local model is ready. Plain chat, nothing the model says is run as a command. |
| `listen(source, rate=16000, channels=1)` | text (str, `''` = no speech) | Speech-to-text of a WAV path, a whole WAV in `bytes`/`bytearray`, or raw 16-bit little-endian PCM in memory (8-192 kHz, 1-8 channels, first 30 s). Needs the speech model: the 5B LLM images lazy-load their staged pack on first use; other images use `listen load <lba>` at the console. The kernel must include `stt` (on by default). `OSError` missing file, `ValueError` unsupported audio, `RuntimeError` no model/busy, `KeyboardInterrupt` on Ctrl-C. |
| `talk(source, system=TALK_SYSTEM, max_tokens=96, speak=True, allow_remote=False, rate=16000, channels=1)` | `(question, answer)` | Speech to speech: `listen`, ask the LLM (`_llm.chat`), `say` the answer. Refused with `RuntimeError` while a remote LLM is active unless `allow_remote=True` (the spoken words would leave the device). |
| `record_utterance(rate=48000, timeout_s=10, silence_ms=700, max_s=30, min_speech_ms=200, preroll_ms=300)` | raw mono PCM (`bytearray`) | Record one endpointed microphone turn without writing a file; empty when no speech starts before the timeout. 48 kHz by default (the Orange Pi 5B's ES8388 runs a fixed 48 kHz clock); pass the same `rate` to `listen` / `talk`. |
| `converse(turns=1, rate=48000, **talk_kwargs)` | list of `(question, answer)` | Record and answer turns locally, clearing each captured PCM buffer after use. |

Spoken words may be patient information: the text is returned to the script
only, never logged or audited. Playback goes through the board's codec
(ES8316, or the Orange Pi 5B's ES8388). Capture (`record_*` /
`read_samples`) also goes through the board's codec; the 5B's ES8388 capture
path (fixed 48 kHz, mono = average of the two inputs) is board-unverified.
`state` and `headphone_detected` read the ES8316 only: on the 5B they
return `0` / `False`. Board untested.

## Live speech to speech, in RAM (2026-12-02)

| Function | Notes |
|---|---|
| `listen(data, rate=16000, channels=1)` / `talk(data, ...)` | `data` is `bytes`/`bytearray`: a whole WAV, or raw 16-bit LE PCM. Nothing is written to storage. |
| `record_utterance(rate=48000, timeout_s=10, silence_ms=700, max_s=30)` | Records one spoken turn from the microphone into a `bytearray`: keeps 300 ms before the onset, stops after `silence_ms` of quiet. Empty when nobody spoke. Needs a codec with capture (the Orange Pi 5B path is board-unverified). |
| `converse(turns=1, rate=48000, **talk_kwargs)` | `record_utterance` -> `talk` per turn; zeroes each turn's buffer after use. Returns `[(question, answer), ...]`. |
| `Endpointer(frame_ms=20, silence_ms=700, min_speech_ms=200, max_s=30, margin=3.0, floor=200)` | Energy-based end-of-speech detector: `feed(rms)` -> `"wait"` / `"speech"` / `"done"`; learns the room for 200 ms. Not a neural VAD. |
| `_audio.rms(buf)` | RMS of 16-bit PCM (native). |

The speech model and its ~46 MiB workspace live in the high MODEL_HEAP on
boards that have one (the low heap never frees); the workspace is reused
and wiped after every turn.

## Who may use the microphone (2026-12-02)

Capture (`record_start`, `record_utterance`, `converse`, NXUI `on=listen:`,
console `listen mic`) passes four checks, in this order:

1. **Device switch** `speech ambient on|off` - operator only (agent-origin
   requests are refused and audited), saved in `/etc/agentic/speech.conf`,
   audited as `speech/ambient`. With no saved choice the production build
   default applies: OFF unless the image was built with
   `NEXUSAI_SPEECH_AMBIENT_DEFAULT=1`.
2. **`Microphone` capability** - operator-run Python (the console script
   set) has it; any other app only through a signed manifest:
   `tools/sign_sandbox_manifest.py --caps microphone,...`.
3. **Agent rule** - a script the agent started records only under autonomy
   Full.
4. **Push-to-talk** - capture may start only within 5 s of a person's key
   press or screen tap. Continuous ("ambient") listening without that needs
   the separate signed `AmbientListen` grant
   (`sign_sandbox_manifest.py --caps microphone,ambient-listen,...`); it is
   never in the console script set.

A refusal raises `OSError(EPERM)` in Python and is audited as
`CapabilityDeny`. While capture runs a red **MIC** pill shows in the
taskbar and `speech: MIC ON` / `MIC OFF` always print on the console (not a
quiet status note). The persisted event log (`log show event`) records
`speech_ambient` (switch changes), `mic_on` (who, resource, push-to-talk or
ambient grant), `mic_off` (duration) and `mic_refused` (reason:
switch-off, no-microphone-grant, agent-below-full, no-ambient-grant) -
never audio or words.
