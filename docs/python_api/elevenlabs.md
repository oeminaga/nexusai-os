# `elevenlabs` — ElevenLabs TTS client stub (data structures + request builders, no network)

- **Source:** `micropython_port/elevenlabs.py`
- **Import:** `import elevenlabs`
- **Native FFI:** none — pure Python
- **Category:** Multimedia

## Overview

Lightweight, pure-Python stand-in for the ElevenLabs TTS SDK, shaped for the
MicroPython bare-metal VM. It provides the full ElevenLabs surface at the
*data-structure* level — model/output-format identifiers, `VoiceSettings`,
`Voice` presets, `Model` metadata, and JSON request-body builders — so TTS
pipelines can be assembled and tested on-device. Every function that would
require network access or file/audio I/O raises `NotImplementedError`, by
design: the file header states "All network operations raise
NotImplementedError on bare-metal NexusAI OS." Constraints noted in the file:
no `@property`, no `set()`, no `collections`, no networking. Useful for
building TTS pipelines, testing voice-parameter data structures, and
constructing requests without sending them. On-device audio output should go
through the kernel `tts_*` services instead.

## Constants and module variables

Model identifiers (all `str`):

| Name | Value | Meaning |
|---|---|---|
| `ELEVEN_MULTILINGUAL_V2` | `'eleven_multilingual_v2'` | Default multilingual model |
| `ELEVEN_MULTILINGUAL_V1` | `'eleven_multilingual_v1'` | Older multilingual model |
| `ELEVEN_MONOLINGUAL_V1` | `'eleven_monolingual_v1'` | English-only v1 model |
| `ELEVEN_TURBO_V2` | `'eleven_turbo_v2'` | Turbo v2 model |
| `ELEVEN_TURBO_V2_5` | `'eleven_turbo_v2_5'` | Turbo v2.5 model |
| `ELEVEN_FLASH_V2` | `'eleven_flash_v2'` | Flash v2 model |
| `ELEVEN_FLASH_V2_5` | `'eleven_flash_v2_5'` | Flash v2.5 model |

Output-format identifiers (all `str`):

| Name | Value | Meaning |
|---|---|---|
| `MP3_44100_128` | `'mp3_44100_128'` | MP3 @ 44.1 kHz, 128 kbps (default) |
| `MP3_44100_192` | `'mp3_44100_192'` | MP3 @ 44.1 kHz, 192 kbps |
| `MP3_44100_64` | `'mp3_44100_64'` | MP3 @ 44.1 kHz, 64 kbps |
| `PCM_16000` | `'pcm_16000'` | Raw PCM @ 16 kHz |
| `PCM_22050` | `'pcm_22050'` | Raw PCM @ 22.05 kHz |
| `PCM_24000` | `'pcm_24000'` | Raw PCM @ 24 kHz |
| `PCM_44100` | `'pcm_44100'` | Raw PCM @ 44.1 kHz |
| `ULAW_8000` | `'ulaw_8000'` | μ-law @ 8 kHz |

Module-private: `_api_key` (empty `str` backing store for `set_api_key()`;
never actually used by any request path since all of them are stubs).

## Functions

### `set_api_key(key)`
- **Signature:** `set_api_key(key)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `key` | str | — | API key to store in the module-global `_api_key` |

- **Returns:** `None`
- **Errors:** none
- Note: storage-only; the stored key is never read by any working code path in this stub.

### `generate(text, voice=None, model=ELEVEN_MULTILINGUAL_V2, api_key=None, voice_settings=None, stream=False, output_format=MP3_44100_128, optimize_streaming_latency=0)`
- **Signature:** `generate(text, voice=None, model='eleven_multilingual_v2', api_key=None, voice_settings=None, stream=False, output_format='mp3_44100_128', optimize_streaming_latency=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | str | — | Text to synthesize |
  | `voice` | Voice / str | `None` | Voice preset or voice ID |
  | `model` | str | `ELEVEN_MULTILINGUAL_V2` | Model identifier (see constants) |
  | `api_key` | str | `None` | Per-call API key override |
  | `voice_settings` | VoiceSettings | `None` | Voice tuning parameters |
  | `stream` | bool | `False` | Request streamed audio |
  | `output_format` | str | `MP3_44100_128` | Output format (see constants) |
  | `optimize_streaming_latency` | int | `0` | Latency-optimization level |

- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("ElevenLabs TTS requires network access unavailable on bare-metal NexusAI OS.")

### `stream(audio_stream)`
- **Signature:** `stream(audio_stream)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `audio_stream` | iterable | — | Audio chunk stream to play |

- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("Audio streaming unavailable on bare-metal NexusAI OS.")

### `play(audio, notebook=False, use_ffmpeg=True)`
- **Signature:** `play(audio, notebook=False, use_ffmpeg=True)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `audio` | bytes / iterable | — | Audio data to play |
  | `notebook` | bool | `False` | Notebook-style playback flag (CPython SDK compat) |
  | `use_ffmpeg` | bool | `True` | Decode via ffmpeg (CPython SDK compat) |

- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("Audio playback unavailable on bare-metal NexusAI OS.")

### `save(audio, filename)`
- **Signature:** `save(audio, filename)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `audio` | bytes / iterable | — | Audio data to persist |
  | `filename` | str | — | Destination path |

- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("File I/O unavailable on bare-metal NexusAI OS.").

### `voices()`
- **Signature:** `voices()`
- **Parameters:** none
- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("ElevenLabs API requires network access unavailable on bare-metal NexusAI OS.").

### `models()`
- **Signature:** `models()`
- **Parameters:** none
- **Returns:** `list[Model]` — a fresh `ElevenLabs().get_models()` result (works without network; see `ElevenLabs.get_models`).
- **Errors:** none
- Note: one of only two "live" module-level functions; returns documentation-level `Model` stubs.

### `build_request_body(text, voice_id, model_id=ELEVEN_MULTILINGUAL_V2, voice_settings=None, output_format=MP3_44100_128)`
- **Signature:** `build_request_body(text, voice_id, model_id='eleven_multilingual_v2', voice_settings=None, output_format='mp3_44100_128')`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | str | — | Text to synthesize |
  | `voice_id` | str | — | Target voice ID |
  | `model_id` | str | `ELEVEN_MULTILINGUAL_V2` | Model identifier |
  | `voice_settings` | VoiceSettings | `None` | If it has `to_dict()`, its dict is used; otherwise a default `VoiceSettings()` dict |
  | `output_format` | str | `MP3_44100_128` | Output format |

- **Returns:** `dict` with keys `'text'`, `'model_id'`, `'voice_settings'`, `'output_format'` — the JSON body for a TTS request, built without any network call.
- **Errors:** none
- Note: pure request constructor; the primary intended on-device use of this module.

### `estimate_tokens(text)`
- **Signature:** `estimate_tokens(text)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | str | — | Text to measure |

- **Returns:** `int` — rough token estimate, `(len(text) + 3) // 4` (1 token ≈ 4 chars).
- **Errors:** none

## Classes

### `VoiceSettings`
Voice tuning parameters with constructor-time range clamping.

#### `VoiceSettings(stability=0.5, similarity_boost=0.75, style=0.0, use_speaker_boost=True, speed=1.0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `stability` | float | `0.5` | Clamped to `[0.0, 1.0]` |
  | `similarity_boost` | float | `0.75` | Clamped to `[0.0, 1.0]` |
  | `style` | float | `0.0` | Clamped to `[0.0, 1.0]` |
  | `use_speaker_boost` | bool | `True` | Coerced with `bool()` |
  | `speed` | float | `1.0` | Clamped to `[0.1, 4.0]` |

- **Returns:** new `VoiceSettings` instance with the clamped values stored as plain attributes (`self.stability`, `self.similarity_boost`, `self.style`, `self.use_speaker_boost`, `self.speed`).
- **Errors:** none

#### `to_dict()`
- **Signature:** `to_dict()`
- **Parameters:** none
- **Returns:** `dict` with keys `'stability'`, `'similarity_boost'`, `'style'`, `'use_speaker_boost'`, `'speed'`.
- **Errors:** none

#### `__repr__()`
- **Signature:** `__repr__()`
- **Returns:** `str` — `VoiceSettings(stability=…, similarity_boost=…, style=…)` with two-decimal formatting. Note: omits `use_speaker_boost` and `speed` by design (matches the file's format string).

### `Voice`
A voice descriptor; defaults construct an empty voice with default settings.

#### `Voice(voice_id='', name='', category='premade', description='', labels=None, settings=None, high_quality_base_model_ids=None, fine_tuning=None, samples=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `voice_id` | str | `''` | ElevenLabs voice ID (coerced to `str`) |
  | `name` | str | `''` | Display name (coerced to `str`) |
  | `category` | str | `'premade'` | Voice category |
  | `description` | str | `''` | Free-text description |
  | `labels` | dict | `None` | Label map; `None` → `{}` |
  | `settings` | VoiceSettings | `None` | `None` → fresh `VoiceSettings()` |
  | `high_quality_base_model_ids` | list | `None` | Base model IDs; `None` → `[]` |
  | `fine_tuning` | dict | `None` | Fine-tuning metadata; `None` → `{}` |
  | `samples` | list | `None` | Sample audio list; `None` → `[]` |

- **Returns:** new `Voice` instance.
- **Errors:** none

#### `to_dict()`
- **Signature:** `to_dict()`
- **Parameters:** none
- **Returns:** `dict` with keys `'voice_id'`, `'name'`, `'category'`, `'description'`, `'labels'`, `'settings'` (nested `VoiceSettings.to_dict()` result). Note: `high_quality_base_model_ids`, `fine_tuning`, and `samples` are stored on the instance but not included in the dict.
- **Errors:** none

#### `__repr__()`
- **Signature:** `__repr__()`
- **Returns:** `str` — `Voice(id="…", name="…")`.

### `Voices`
Container class holding the built-in ElevenLabs premade voices as **class attributes** — no methods, no instantiation needed. 40 `Voice` instances are defined: `Adam`, `Antoni`, `Arnold`, `Bella`, `Callum`, `Charlie`, `Charlotte`, `Clyde`, `Daniel`, `Dave`, `Domi`, `Dorothy`, `Drew`, `Elli`, `Emily`, `Ethan`, `Fin`, `Freya`, `Gigi`, `Giovanni`, `Glinda`, `Grace`, `Harry`, `James`, `Jeremy`, `Josh`, `Liam`, `Matilda`, `Matthew`, `Michael`, `Mimi`, `Nicole`, `Patrick`, `Paul`, `Rachel`, `Ryan`, `Sam`, `Sarah`, `Serena`, `Thomas`, plus `Fin2` (alias of the same ID as `Fin`). Each is constructed as `Voice(<voice_id>, <name>, 'premade')`. Uppercase aliases (`ADAM`, `ANTONI`, … `THOMAS`) are provided for API compatibility for every name except `Fin2`.

### `Model`
Model metadata record.

#### `Model(model_id='', name='', can_be_finetuned=False, can_do_text_to_speech=True, can_do_voice_conversion=False, languages=None, description='', token_cost_factor=1.0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `model_id` | str | `''` | Model identifier (coerced to `str`) |
  | `name` | str | `''` | Display name (coerced to `str`) |
  | `can_be_finetuned` | bool | `False` | Fine-tuning support flag |
  | `can_do_text_to_speech` | bool | `True` | TTS capability flag |
  | `can_do_voice_conversion` | bool | `False` | Voice-conversion capability flag |
  | `languages` | list | `None` | Supported languages; `None` → `[]` |
  | `description` | str | `''` | Free-text description |
  | `token_cost_factor` | float | `1.0` | Relative cost multiplier |

- **Returns:** new `Model` instance.
- **Errors:** none

#### `__repr__()`
- **Signature:** `__repr__()`
- **Returns:** `str` — `Model(id="…", name="…")`. Note: no `to_dict()` on this class.

### `ElevenLabs`
Client object mirroring the CPython SDK's `ElevenLabs` class.

#### `ElevenLabs(api_key=None, base_url=None, timeout=None, httpx_client=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `api_key` | str | `None` | Stored as `str(api_key or '')` |
  | `base_url` | str | `None` | `None` → `'https://api.elevenlabs.io'` |
  | `timeout` | any | `None` | Stored as-is; unused (no network path) |
  | `httpx_client` | any | `None` | Accepted for CPython API compatibility; ignored |

- **Returns:** new `ElevenLabs` instance with attributes `api_key`, `base_url`, `timeout`, and `text_to_speech` (a private `_TextToSpeech` namespace instance exposing only `convert()`, which itself raises `NotImplementedError` — see below).
- **Errors:** none

#### `generate(text, voice=None, model=ELEVEN_MULTILINGUAL_V2, voice_settings=None, stream=False, output_format=MP3_44100_128, optimize_streaming_latency=0, pronunciation_dictionary_locators=None)`
- **Parameters:** same as module-level `generate`, plus `pronunciation_dictionary_locators` (list, default `None`) — pronunciation dictionary references.
- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("ElevenLabs TTS requires network access unavailable on bare-metal NexusAI OS.")

#### `text_to_speech_as_stream(text, voice_id='', **kwargs)`
- **Parameters:** `text` (str), `voice_id` (str, default `''`), plus ignored kwargs.
- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("ElevenLabs TTS stream requires network access unavailable on bare-metal NexusAI OS.")

#### `get_voices()`
- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("ElevenLabs API requires network access unavailable on bare-metal NexusAI OS.")

#### `get_voice(voice_id)`
- **Parameters:** `voice_id` (str) — voice to fetch.
- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` (same message).

#### `clone_voice(name, files, description='', labels=None)`
- **Parameters:** `name` (str), `files` (list of audio samples), `description` (str, default `''`), `labels` (dict, default `None`).
- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("Voice cloning requires network access unavailable on bare-metal NexusAI OS.")

#### `delete_voice(voice_id)`
- **Parameters:** `voice_id` (str).
- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("ElevenLabs API requires network access unavailable on bare-metal NexusAI OS.")

#### `get_models()`
- **Parameters:** none
- **Returns:** `list[Model]` — five hard-coded, documentation-level model records (no network): `ELEVEN_MULTILINGUAL_V2` ("Eleven Multilingual v2", `can_be_finetuned=True`), `ELEVEN_TURBO_V2` ("Eleven Turbo v2"), `ELEVEN_MONOLINGUAL_V1` ("Eleven Monolingual v1", `can_be_finetuned=True`), `ELEVEN_FLASH_V2` ("Eleven Flash v2"), `ELEVEN_FLASH_V2_5` ("Eleven Flash v2.5"). All other `Model` fields keep their defaults.
- **Errors:** none
- Note: deliberately a partial list; `ELEVEN_MULTILINGUAL_V1` and `ELEVEN_TURBO_V2_5` constants exist but are not returned here.

#### `get_user()`
- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` ("ElevenLabs API requires network access unavailable on bare-metal NexusAI OS.")

#### `get_subscription()`
- **Returns:** never returns
- **Errors:** **STUB** — always raises `NotImplementedError` (same message).

#### `__repr__()`
- **Returns:** `str` — `ElevenLabs(api_key="<first-4-chars>****")`; masks the key by showing only `api_key[:4]`.

#### `build_request_body(text, voice_id, model_id=None, voice_settings=None, output_format=None)`
- **Parameters:** `text` (str), `voice_id` (str), `model_id` (str, default `None` → `ELEVEN_MULTILINGUAL_V2`), `voice_settings` (VoiceSettings, default `None`), `output_format` (str, default `None` → `MP3_44100_128`).
- **Returns:** `dict` — delegates to the module-level `build_request_body()` with the defaults substituted.
- **Errors:** none

#### `estimate_tokens(text)`
- **Parameters:** `text` (str).
- **Returns:** `int` — delegates to the module-level `estimate_tokens()`.
- **Errors:** none

#### `_TextToSpeech` namespace
`ElevenLabs().text_to_speech` is a private `_TextToSpeech` instance exposing a single method, `convert(voice_id='', text='', model_id=ELEVEN_MULTILINGUAL_V2, voice_settings=None, output_format=MP3_44100_128, **kwargs)`. It is **STUB** — always raises `NotImplementedError` ("ElevenLabs TTS requires network access unavailable on bare-metal NexusAI OS."). Documented here because it is reachable through the public `text_to_speech` attribute.

## Example

Based on the file's stated purpose (build and inspect TTS requests without sending them):

```python
import elevenlabs
from elevenlabs import VoiceSettings, Voices, ElevenLabs

# Tune voice parameters (values are clamped to valid ranges)
vs = VoiceSettings(stability=0.6, speed=1.2)

# Build a TTS request body entirely on-device — no network
body = elevenlabs.build_request_body(
    "Hello from NexusAI OS",
    Voices.Adam.voice_id,
    model=elevenlabs.ELEVEN_MULTILINGUAL_V2,
    voice_settings=vs,
)
print(body)                      # {'text': ..., 'model_id': ..., ...}
print(elevenlabs.estimate_tokens(body['text']))

# Inspect available model stubs
for m in ElevenLabs().get_models():
    print(m)

# These all raise NotImplementedError on bare-metal NexusAI OS:
# elevenlabs.generate("Hello")           # network required
# elevenlabs.play(b"audio")              # playback unavailable
# elevenlabs.save(b"audio", "out.mp3")   # file I/O unavailable
```
