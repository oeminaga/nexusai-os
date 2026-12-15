"""Host tests for audio.Endpointer / audio.record_utterance (2026-12-02).

The device module micropython_port/audio.py is imported under CPython with a
stub `_audio`, so the end-of-speech logic is checked without a board.
"""
import importlib
import pathlib
import struct
import sys
import types

ROOT = pathlib.Path(__file__).resolve().parents[2]


def load_audio(stub):
    sys.modules["_audio"] = stub
    sys.path.insert(0, str(ROOT / "micropython_port"))
    try:
        sys.modules.pop("audio", None)
        return importlib.import_module("audio")
    finally:
        sys.path.pop(0)


def frames(ep, levels):
    """Feed one rms per 20 ms frame; return the state after each."""
    return [ep.feed(v) for v in levels]


def test_waits_through_noise_then_ends_after_silence():
    audio = load_audio(types.SimpleNamespace())
    ep = audio.Endpointer(frame_ms=20, silence_ms=700, min_speech_ms=200)
    states = frames(ep, [100] * 50)              # 1 s background noise
    assert set(states) == {"wait"}
    states = frames(ep, [3000] * 60)              # 1.2 s speech
    assert states[-1] == "speech"
    states = frames(ep, [100] * 34)              # 680 ms quiet: not yet
    assert states[-1] == "speech"
    assert ep.feed(100) == "done"                 # 700 ms of silence


def test_short_click_is_not_speech():
    audio = load_audio(types.SimpleNamespace())
    ep = audio.Endpointer(frame_ms=20, min_speech_ms=200)
    frames(ep, [100] * 25)
    states = frames(ep, [5000] * 3 + [100] * 60)  # 60 ms click
    assert "speech" not in states and states[-1] == "wait"


def test_pause_inside_sentence_does_not_end_turn():
    audio = load_audio(types.SimpleNamespace())
    ep = audio.Endpointer(frame_ms=20, silence_ms=700)
    frames(ep, [100] * 25 + [3000] * 20)
    states = frames(ep, [100] * 15 + [3000] * 20)  # 300 ms pause
    assert states[-1] == "speech"


def test_max_length_ends_turn():
    audio = load_audio(types.SimpleNamespace())
    ep = audio.Endpointer(frame_ms=20, max_s=2)
    frames(ep, [100] * 25)
    states = frames(ep, [3000] * 101)
    assert states[-1] == "done"


def test_loud_room_raises_threshold():
    audio = load_audio(types.SimpleNamespace())
    ep = audio.Endpointer(frame_ms=20, min_speech_ms=200)
    frames(ep, [2000] * 50)                       # loud fan
    states = frames(ep, [2500] * 20)              # barely above it
    assert states[-1] == "wait"


class FakeMic:
    """_audio stub: plays back a fixed list of frame amplitudes."""

    def __init__(self, levels, rate=16000):
        self.levels = list(levels)
        self.frame_bytes = rate // 50 * 2
        self.calls = []

    def init(self, rate, ch, bits):
        self.calls.append(("init", rate, ch, bits))

    def record_start(self):
        self.calls.append("start")

    def record_stop(self):
        self.calls.append("stop")

    def read_samples(self, n):
        if not self.levels:
            return b""
        v = self.levels.pop(0)
        return struct.pack("<%dh" % (self.frame_bytes // 2), *([v] * (self.frame_bytes // 2)))

    def rms(self, buf):
        n = len(buf) // 2
        s = struct.unpack("<%dh" % n, bytes(buf[: n * 2]))
        return int((sum(x * x for x in s) / n) ** 0.5) if n else 0


def test_record_utterance_keeps_preroll_and_stops():
    mic = FakeMic([100] * 30 + [3000] * 40 + [100] * 40 + [3000] * 10)
    audio = load_audio(mic)
    pcm = audio.record_utterance(rate=16000, timeout_s=5)
    fb = 640
    assert mic.calls[:2] == [("init", 16000, 1, 16), "start"] and mic.calls[-1] == "stop"
    # 300 ms pre-roll + 40 speech frames + 35 silence frames (700 ms).
    assert len(pcm) == fb * (15 + 40 + 35)
    assert isinstance(pcm, bytearray)


def test_record_utterance_times_out_without_speech():
    mic = FakeMic([100] * 400)
    audio = load_audio(mic)
    assert audio.record_utterance(timeout_s=2) == bytearray()
    assert mic.calls[-1] == "stop"
