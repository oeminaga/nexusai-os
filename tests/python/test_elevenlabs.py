"""
test_elevenlabs.py - NexusAI OS elevenlabs module tests
Tests VoiceSettings clamping, preset voice data, model constants,
and verifies that TTS calls raise NotImplementedError.
"""
import elevenlabs

# ── Model constants ───────────────────────────────────────────────────────────
assert elevenlabs.ELEVEN_MULTILINGUAL_V2 == 'eleven_multilingual_v2'
assert elevenlabs.ELEVEN_TURBO_V2        == 'eleven_turbo_v2'
assert elevenlabs.ELEVEN_FLASH_V2_5      == 'eleven_flash_v2_5'

# ── Output format constants ───────────────────────────────────────────────────
assert elevenlabs.MP3_44100_128 == 'mp3_44100_128'
assert elevenlabs.PCM_22050     == 'pcm_22050'
assert elevenlabs.ULAW_8000     == 'ulaw_8000'

# ── VoiceSettings clamping ────────────────────────────────────────────────────
vs = elevenlabs.VoiceSettings(stability=0.7, similarity_boost=0.8, style=0.3, speed=1.2)
assert vs.stability        == 0.7
assert vs.similarity_boost == 0.8
assert vs.style            == 0.3
assert vs.speed            == 1.2

# Clamp out-of-range values
vs_clamp = elevenlabs.VoiceSettings(stability=2.0, similarity_boost=-1.0,
                                     style=5.0, speed=0.0)
assert vs_clamp.stability        == 1.0    # clamped to max
assert vs_clamp.similarity_boost == 0.0   # clamped to min
assert vs_clamp.style            == 1.0   # clamped to max
assert vs_clamp.speed            == 0.1   # clamped to min

vs_dict = vs.to_dict()
assert 'stability'        in vs_dict
assert 'similarity_boost' in vs_dict
assert 'style'            in vs_dict
assert 'speed'            in vs_dict

# ── Voice presets ─────────────────────────────────────────────────────────────
voices = elevenlabs.Voices
assert hasattr(voices, 'RACHEL')
assert hasattr(voices, 'ADAM')
assert hasattr(voices, 'BELLA')

rachel = voices.RACHEL
assert hasattr(rachel, 'voice_id')
assert isinstance(rachel.voice_id, str)
assert len(rachel.voice_id) > 0
assert hasattr(rachel, 'name')
assert rachel.name == 'Rachel'

# ── ElevenLabs client — offline helpers ──────────────────────────────────────
client = elevenlabs.ElevenLabs(api_key='test-key')
assert client.api_key == 'test-key'

# build_request_body works without a network call
body = client.build_request_body(
    text="Hello world",
    voice_id=voices.RACHEL.voice_id,
    model_id=elevenlabs.ELEVEN_MULTILINGUAL_V2,
    voice_settings=vs,
)
assert body['text']                  == "Hello world"
assert body['model_id']              == elevenlabs.ELEVEN_MULTILINGUAL_V2
assert 'voice_settings' in body
assert body['voice_settings']['stability'] == 0.7

# estimate_tokens works offline
tokens = client.estimate_tokens("Hello world")
assert isinstance(tokens, int)
assert tokens > 0

# ── TTS calls raise NotImplementedError ──────────────────────────────────────
try:
    audio = client.generate(text="Test", voice=voices.RACHEL)
    assert False, "expected NotImplementedError"
except NotImplementedError:
    pass

try:
    client.text_to_speech.convert(
        voice_id=voices.RACHEL.voice_id,
        text="Test",
        model_id=elevenlabs.ELEVEN_TURBO_V2)
    assert False, "expected NotImplementedError"
except NotImplementedError:
    pass

print("PASS: test_elevenlabs")
