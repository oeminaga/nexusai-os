"""Voice in five calls: speak, listen, ask, and hold a conversation.

The easy front of the ``audio`` module. Everything runs on the device:
speech-to-text, the language model and the voice. Nothing is saved and
nothing leaves the device.

    import voice

    voice.say("Hello")              # speak
    text = voice.listen()           # one spoken turn from the microphone
    reply = voice.ask("What is a normal resting heart rate?")
    voice.chat()                    # talk until nobody speaks
    voice.chat(tools={"lights on": lights_on})   # ... and act when asked

With asyncio, the same calls under ``voice.aio`` let other tasks run while
the device thinks and speaks::

    reply = await voice.aio.ask("How long should I rest?")

What you need on the device:

* a headphone on the jack (speech comes out there);
* the microphone switched on by the operator: ``speech ambient on``;
* for more than one microphone turn per key press, the app's signed
  ``AmbientListen`` grant - without it ``chat`` ends after the first turn
  with a clear message (this is a privacy rule, not a fault).

The speech recogniser and the model are small on-device models and can be
wrong. Not for clinical dictation, not a diagnosis.
"""

import audio
import asyncio

class MicUnavailable(Exception):
    """The microphone may not be opened right now; the message says why."""


#: How the model is asked to answer. Pass ``system=`` to change it per call.
SYSTEM = audio.TALK_SYSTEM


def say(text, wait=False):
    """Speak ``text``. Returns at once; :func:`wait` blocks until it was heard.

    ``wait=True`` returns only after the last word.
    """
    audio.say(text, wait=False)
    if wait:
        audio.wait()


def wait():
    """Block until everything passed to :func:`say` has been heard."""
    audio.wait()


def listen(timeout_s=10):
    """Record one spoken turn and return it as text ('' if nobody spoke).

    Recording starts now and ends when the speaker stops. Raises
    ``voice.MicUnavailable`` with a plain reason when the microphone may not be
    opened (switch off, no grant, or a second turn without ``AmbientListen``).
    """
    audio.wait()  # never record our own voice
    try:
        pcm = audio.record_utterance(timeout_s=timeout_s)
    except OSError as e:
        raise MicUnavailable(_why_no_mic(e))
    if not pcm:
        return ""
    try:
        return audio.listen(pcm, rate=48000, channels=1).strip()
    finally:
        for i in range(len(pcm)):
            pcm[i] = 0


def ask(question, system=None, max_tokens=256, speak=True):
    """Ask the on-device model; hear the answer while it is being written.

    Returns the answer text. ``speak=False`` gives the text without sound.
    """
    return audio.answer(question, system=system or SYSTEM,
                        max_tokens=max_tokens, speak=speak)


def chat(turns=20, system=None, max_tokens=256, on_turn=None, remember=3,
         tools=None, confirm=True):
    """Hold a spoken conversation: listen, answer aloud, listen again.

    Ends after ``turns``, when nobody speaks, or on Ctrl-C. Returns the list
    of ``(question, answer)`` pairs. ``on_turn(question, answer)`` is called
    after each answer (show it in a GUI, for example). The last ``remember``
    exchanges are given back to the model so it can follow the conversation;
    they live in RAM only.

    ``tools`` lets the speaker make the app act. It maps what to say to
    what to run: ``{"lights on": fn}`` or ``{"pump": ("start or stop the
    pump", fn)}``. A spoken line that matches a tool calls ``fn(line)``;
    what it returns is spoken (``None`` is "Done."). With ``confirm=True``
    (the default) the app first asks "Shall I run <name>?" and runs it only
    after a spoken yes: speech is mis-heard. The functions are your own
    code and can do only what your app may do.
    """
    history = []
    for _ in range(turns):
        try:
            question = listen()
        except MicUnavailable as e:
            if history:
                # Push-to-talk without the AmbientListen grant: one turn per press.
                print("voice.chat: stopped -", e)
                break
            raise
        if not question:
            break
        name = pick_tool(question, tools) if tools else None
        if name is not None:
            try:
                answer = _run_tool(name, tools[name], question, confirm)
            except MicUnavailable as e:
                print("voice.chat: stopped -", e)
                break
            history.append((question, answer))
            if on_turn is not None:
                on_turn(question, answer)
            continue
        answer = ask(_with_history(history[-remember:], question),
                     system=system, max_tokens=max_tokens)
        history.append((question, answer))
        if on_turn is not None:
            on_turn(question, answer)
    audio.wait()
    return history


_YES = ("yes", "yeah", "yep", "yup", "ok", "okay", "sure", "confirm",
        "confirmed", "correct")
_NO = ("no", "nope", "cancel", "stop", "don't", "dont", "wrong", "never",
       "abort")
_EXPLAIN = ("why", "how", "explain", "who", "define")


def _words(text):
    out = []
    word = ""
    for ch in text.lower():
        if ch.isalpha() or ch.isdigit() or ch == "'":
            word += ch
        elif word:
            out.append(word)
            word = ""
    if word:
        out.append(word)
    return out


def is_yes(text):
    """True for a spoken yes, False for a no, None when it is neither.

    Strict on purpose: more than five words, or a no anywhere, is not a yes.
    """
    w = _words(text)
    if not w or len(w) > 5:
        return None
    for x in w:
        if x in _NO:
            return False
    if w[0] in _YES:
        return True
    if len(w) > 1 and (w[0], w[1]) in (("go", "ahead"), ("do", "it"),
                                       ("do", "that"), ("run", "it"),
                                       ("please", "do")):
        return True
    return None


def pick_tool(text, tools):
    """The name in ``tools`` this spoken line asks for, or None.

    Every word of the tool's name must be in the line (``"lights on"``
    matches "turn the lights on please"). Among several, the longest name
    wins. A line that opens with why / how / explain is a question.
    """
    said = _words(text)
    if not said or said[0] in _EXPLAIN:
        return None
    best = None
    best_n = 0
    for name in tools:
        need = _words(name)
        if need and all(w in said for w in need) and len(need) > best_n:
            best = name
            best_n = len(need)
    return best


def _run_tool(name, entry, line, confirm):
    fn = entry[1] if isinstance(entry, tuple) else entry
    if confirm:
        say("Shall I run %s? Say yes or no." % name, wait=True)
        if is_yes(listen()) is not True:
            say("Left as it is.")
            return "Left as it is."
    try:
        result = fn(line)
    except Exception as e:
        result = "That did not work: %s" % (e,)
    answer = "Done." if result is None else str(result)
    say(answer)
    return answer


def _with_history(pairs, question):
    if not pairs:
        return question
    lines = []
    for q, a in pairs:
        lines.append("User: " + q)
        lines.append("Assistant: " + a)
    lines.append(question)
    return "\n".join(lines)


def _why_no_mic(err):
    return ("the microphone was not opened (%s): the operator switches it on with "
            "`speech ambient on`; an app needs the signed Microphone grant, and "
            "AmbientListen for more than one turn per key press" % (err,))


class _Aio:
    """The voice calls for asyncio tasks: ``await voice.aio.ask(...)``.

    Other tasks get a turn between two words while the model answers,
    between steps while speech is recognised, and all the time while
    speech is being played. They do NOT run while the microphone records:
    the recording needs the processor. One voice call runs at a time; a
    second task that asks waits for the first.
    """

    def __init__(self):
        self._lock = asyncio._engine_lock

    @asyncio._coro
    def say(self, text):
        """Queue ``text`` to be spoken; other tasks run between the pieces."""
        for piece in audio._pieces(text):
            if not audio._audio.say_live(piece):
                audio._audio.say(piece)
            yield None

    @asyncio._coro
    def wait(self):
        """Wait, without blocking the other tasks, until speech was heard."""
        while audio.speaking():
            yield 20
        audio.wait()

    @asyncio._coro
    def ask(self, question, system=None, max_tokens=256, speak=True):
        """Like :func:`voice.ask`; other tasks run while the answer is written."""
        yield from self._lock.acquire()
        try:
            return audio.answer(question, system=system or SYSTEM,
                                max_tokens=max_tokens, speak=speak,
                                tick=asyncio._pump)
        finally:
            self._lock.release()

    @asyncio._coro
    def listen(self, timeout_s=10):
        """Like :func:`voice.listen`. Recording holds the other tasks; the
        recognition after it does not."""
        yield from self.wait()
        yield from self._lock.acquire()
        try:
            try:
                pcm = audio.record_utterance(timeout_s=timeout_s)
            except OSError as e:
                raise MicUnavailable(_why_no_mic(e))
            if not pcm:
                return ""
            try:
                return audio.listen(pcm, rate=48000, channels=1,
                                    tick=asyncio._pump).strip()
            finally:
                for i in range(len(pcm)):
                    pcm[i] = 0
        finally:
            self._lock.release()

    @asyncio._coro
    def chat(self, turns=20, system=None, max_tokens=256, on_turn=None,
             remember=3, tools=None, confirm=True):
        """Like :func:`voice.chat`. ``on_turn`` and the tool functions may be
        plain functions or ``async def``."""
        history = []
        for _ in range(turns):
            try:
                question = yield from self.listen()
            except MicUnavailable as e:
                if history:
                    print("voice.aio.chat: stopped -", e)
                    break
                raise
            if not question:
                break
            name = pick_tool(question, tools) if tools else None
            if name is not None:
                try:
                    answer = yield from self._run_tool(name, tools[name], question, confirm)
                except MicUnavailable as e:
                    print("voice.aio.chat: stopped -", e)
                    break
            else:
                answer = yield from self.ask(
                    _with_history(history[-remember:], question),
                    system=system, max_tokens=max_tokens)
            history.append((question, answer))
            if on_turn is not None:
                r = on_turn(question, answer)
                if asyncio._is_coro(r):
                    yield from r
        yield from self.wait()
        return history

    @asyncio._coro
    def _run_tool(self, name, entry, line, confirm):
        fn = entry[1] if isinstance(entry, tuple) else entry
        if confirm:
            yield from self.say("Shall I run %s? Say yes or no." % name)
            reply = yield from self.listen()
            if is_yes(reply) is not True:
                yield from self.say("Left as it is.")
                return "Left as it is."
        try:
            result = fn(line)
            if asyncio._is_coro(result):
                result = yield from result
        except Exception as e:
            result = "That did not work: %s" % (e,)
        answer = "Done." if result is None else str(result)
        yield from self.say(answer)
        return answer


#: The voice calls for asyncio tasks. See :class:`_Aio`.
aio = _Aio()
