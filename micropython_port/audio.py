"""High-level audio API wrapping the native ``_audio`` module.

Headphone playback on the board's codec (ES8316, or the Orange Pi 5B's
ES8388), microphone capture (5B ES8388 path board-unverified), and speech:

* :func:`say` - on-device neural text-to-speech to the headphone jack;
* :func:`listen` - on-device speech-to-text of a 16-bit PCM WAV file;
* :func:`talk` - speech to speech: listen, ask the local LLM, say the answer.

Spoken words may be patient information: ``listen``/``talk`` return the
text to the caller only; nothing is logged or audited, and ``talk`` refuses
to send the words to a remote LLM unless ``allow_remote=True``.

State codes returned by :func:`state` and the module-level ``STATE_*``
constants must stay in sync with ``drivers::audio_es8316::audio_state_code``.
"""

import _audio

STATE_UNINIT    = 0
STATE_READY     = 1
STATE_PLAYING   = 2
STATE_RECORDING = 3
STATE_ERROR     = 4

BITS_16 = 16
BITS_24 = 24


def probe():
    """Return True if the board's codec responds on I2C."""
    return _audio.probe()


def init(sample_rate=48000, channels=2, bits=BITS_16):
    """Initialise the codec at the given format. Raises OSError on failure."""
    _audio.init(sample_rate, channels, bits)
    return True


def state():
    """Return one of the STATE_* constants."""
    return _audio.state()


def record_start():
    """Start microphone capture.

    Raises ``OSError(EPERM)`` when the device microphone switch is off
    (operator: ``speech ambient on``), this app has no ``Microphone`` grant
    (signed manifest), or an agent-started script runs below autonomy Full.
    """
    _audio.record_start()


def record_stop():
    _audio.record_stop()


def read_samples(max_bytes=4096):
    """Drain captured PCM from the I2S RX FIFO.

    Returns a ``bytes`` object (possibly empty if no frames are ready yet).
    """
    return _audio.read_samples(max_bytes)


def play_start():
    _audio.play_start()


def play_stop():
    _audio.play_stop()


def write_samples(data):
    """Push PCM samples into the I2S TX FIFO. Returns frames written."""
    return _audio.write_samples(data)


def set_volume(level):
    """Set DAC volume. 0=0 dB (max), 192=-96 dB (min)."""
    _audio.set_volume(level)


def headphone_detected():
    return _audio.headphone_detected()


def say(text, wait=True):
    """Speak ``text`` on the headphone jack with the on-device voice.

    Loads the voice pack on first use. Raises RuntimeError when no voice
    pack is staged. With ``wait=True`` (default) the call returns when the
    audio has been played and gives the number of 48 kHz samples.

    ``wait=False`` queues the speech and returns at once, so the script can
    go on while it is heard (boards with live playback - the Orange Pi 5B;
    elsewhere it plays before returning). The voice renders about three
    seconds per call, so long text is spoken in short pieces. Call
    :func:`wait` to block until everything queued has been heard.
    """
    if wait:
        return _audio.say(text)
    for piece in _pieces(text):
        if not _audio.say_live(piece):
            _audio.say(piece)
    return 0


def wait():
    """Block until speech queued with ``say(..., wait=False)`` was heard."""
    _audio.wait()


def speaking():
    """True while queued speech is still being played (never blocks)."""
    return _audio.speaking()


def _pieces(text, max_words=6):
    """Split text into short pieces at punctuation or every few words."""
    out = []
    words = []
    for word in text.split():
        words.append(word)
        if len(words) >= max_words or word[-1] in ".!?,;:":
            out.append(" ".join(words))
            words = []
    if words:
        out.append(" ".join(words))
    return out


def answer(question, system=None, max_tokens=256, speak=True, tick=None):
    """Ask the on-device model and hear the answer as it is generated.

    Returns the answer text. The answer is spoken phrase by phrase while
    the model is still writing the rest; ``speak=False`` returns the text
    only. Local model only: RuntimeError when a remote LLM is active (the
    words would leave the device) or no local model is ready. Plain chat -
    nothing the model says is ever run as a command.

    ``tick`` is a function the device calls between two words of the
    answer, so a program can do something meanwhile (``voice.aio.ask`` passes
    ``asyncio._pump``). It must be short, and it may not start another
    answer or transcript (RuntimeError "busy"). What it raises stops the
    answer and comes out of this call.
    """
    return _audio.answer(system or TALK_SYSTEM, question, int(max_tokens), bool(speak), tick).strip()


def listen(source, rate=16000, channels=1, tick=None):
    """Transcribe speech and return the text.

    ``source`` is a WAV file path, or audio in memory - ``bytes`` /
    ``bytearray`` holding a whole WAV or raw 16-bit little-endian PCM at
    ``rate`` Hz with ``channels`` channels (live capture: nothing is written
    to storage). First 30 s are used.

    Needs the speech model (console ``listen load <lba>``). The result is ''
    when no speech was recognised. Raises OSError (missing file), ValueError
    (not a supported WAV), RuntimeError (no model, busy) or KeyboardInterrupt
    (Ctrl-C).
    """
    if isinstance(source, str):
        return _audio.listen(source)
    return _audio.listen(source, int(rate), int(channels), tick)


TALK_SYSTEM = ("You are a helpful assistant in a spoken conversation. "
               "Answer in one or two short spoken sentences.")


def talk(source, system=TALK_SYSTEM, max_tokens=96, speak=True, allow_remote=False,
         rate=16000, channels=1):
    """Speech to speech: transcribe ``source``, ask the LLM, say the answer.

    ``source`` is a WAV path or audio in memory (see :func:`listen`) - pass a
    captured ``bytearray`` for a live conversation that never touches storage.

    Returns ``(question, answer)``. ``answer`` is '' when nothing was heard.
    The question goes to the on-device model; when a remote LLM is active the
    call is refused unless ``allow_remote=True``, because the spoken words
    would leave the device. Set ``speak=False`` to get the text only.
    """
    import _llm
    # Checked before transcribing: refusing must not cost a transcription.
    if _llm.is_remote_active() and not allow_remote:
        raise RuntimeError("audio.talk: a remote LLM is active; spoken words would "
                           "leave the device (use `llm priority local-only` or allow_remote=True)")
    question = listen(source, rate, channels)
    if not question:
        return ("", "")
    answer = _llm.chat(system, question, int(max_tokens)).strip()
    if speak and answer:
        say(answer)
    return (question, answer)


class Endpointer:
    """End-of-speech detection on per-frame loudness (2026-12-02).

    Feed one RMS value per ``frame_ms`` frame; :meth:`feed` returns
    ``"wait"`` (no speech yet), ``"speech"`` or ``"done"``. The background
    level is learned while waiting, so a fan or a busy ward raises the bar.
    Speech must last ``min_speech_ms`` (a click is ignored); the turn ends
    after ``silence_ms`` of quiet or ``max_s`` of speech. Energy-based, not
    a neural VAD: loud non-speech (a door, an alarm tone) can still start a
    turn - the recogniser then returns little or nothing.
    """

    def __init__(self, frame_ms=20, silence_ms=700, min_speech_ms=200, max_s=30,
                 margin=3.0, floor=200):
        self.frame_ms = frame_ms
        self.silence_frames = max(1, silence_ms // frame_ms)
        self.min_frames = max(1, min_speech_ms // frame_ms)
        self.max_frames = max(1, int(max_s * 1000) // frame_ms)
        self.margin = margin
        self.floor = floor
        self.noise = None
        self.state = "wait"
        self.run = 0
        self.speech = 0
        self.quiet = 0
        # The first 200 ms only learn the room (a fan already running must
        # not read as speech before any noise estimate exists).
        self.calib = max(1, 200 // frame_ms)

    def threshold(self):
        noise = self.noise if self.noise is not None else self.floor
        return max(self.floor, noise * self.margin)

    def feed(self, rms):
        if self.state == "done":
            return "done"
        if self.calib > 0:
            self.calib -= 1
            self.noise = rms if self.noise is None else (self.noise + rms) / 2
            return "wait"
        loud = rms > self.threshold()
        if self.state == "wait":
            if loud:
                self.run += 1
                if self.run >= self.min_frames:
                    self.state = "speech"
                    self.speech = self.run
                    self.quiet = 0
            else:
                self.run = 0
                # Learn the room only from quiet frames.
                self.noise = rms if self.noise is None else self.noise * 0.95 + rms * 0.05
            return self.state
        self.speech += 1
        self.quiet = 0 if loud else self.quiet + 1
        if self.quiet >= self.silence_frames or self.speech >= self.max_frames:
            self.state = "done"
        return self.state


def record_utterance(rate=48000, timeout_s=10, silence_ms=700, max_s=30,
                     min_speech_ms=200, preroll_ms=300):
    """Record one spoken turn from the microphone into a ``bytearray``.

    Waits up to ``timeout_s`` for speech, keeps ``preroll_ms`` before the
    onset so the first word is not clipped, and stops after ``silence_ms`` of
    quiet. Returns raw 16-bit mono PCM at ``rate`` (empty when nobody
    spoke), ready for ``listen(pcm, rate)`` / ``talk(pcm, rate=rate)``.
    Audio stays in RAM: nothing is written to storage. 48 kHz by default:
    the Orange Pi 5B's ES8388 runs a fixed 48 kHz clock (the recogniser
    resamples to 16 kHz). Mono = average of the onboard mic's two inputs.
    """
    frame_ms = 20
    frame_bytes = rate * frame_ms // 1000 * 2
    ep = Endpointer(frame_ms, silence_ms, min_speech_ms, max_s)
    ring_max = (preroll_ms + min_speech_ms) // frame_ms
    ring = []
    out = bytearray()
    pending = bytearray()
    waited_ms = 0
    _audio.init(rate, 1, BITS_16)
    _audio.record_start()
    try:
        while True:
            chunk = _audio.read_samples(frame_bytes)
            if not chunk:
                # FIFO empty: on hardware, wait a little; count it as time.
                waited_ms += 5
                try:
                    import time
                    time.sleep_ms(5)
                except (ImportError, AttributeError):
                    pass
                if ep.state == "wait" and waited_ms >= timeout_s * 1000:
                    return bytearray()
                if waited_ms >= (timeout_s + max_s) * 1000:
                    return out
                continue
            pending.extend(chunk)
            while len(pending) >= frame_bytes:
                frame = bytes(pending[:frame_bytes])
                pending = pending[frame_bytes:]
                before = ep.state
                state = ep.feed(_audio.rms(frame))
                if before == "wait":
                    ring.append(frame)
                    if len(ring) > ring_max:
                        ring.pop(0)
                    if state == "speech":
                        for f in ring:
                            out.extend(f)
                        ring = []
                    else:
                        waited_ms += frame_ms
                        if waited_ms >= timeout_s * 1000:
                            return bytearray()
                else:
                    out.extend(frame)
                if state == "done":
                    return out
    finally:
        _audio.record_stop()


def converse(turns=1, rate=48000, **talk_kwargs):
    """Live speech to speech: record a turn, answer it aloud, repeat.

    Returns the list of ``(question, answer)`` pairs. Audio never leaves
    RAM; each turn's buffer is cleared after use.
    """
    history = []
    for _ in range(turns):
        pcm = record_utterance(rate=rate)
        if not pcm:
            break
        try:
            history.append(talk(pcm, rate=rate, channels=1, **talk_kwargs))
        finally:
            for i in range(len(pcm)):
                pcm[i] = 0
    return history
