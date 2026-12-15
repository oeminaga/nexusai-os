# voice

Speak, listen and hold a spoken conversation from device Python, in five
calls. `voice` is the easy front of [`audio`](audio.md): speech-to-text, the
language model and the voice all run on the device, nothing is saved and
nothing leaves it.

Status: the module, its text handling and its refusals are tested in QEMU
(`make test-voice-python`). Sound itself - the microphone, the voice and
live playback on the Orange Pi 5B - has not been verified on a board yet.

```python
import voice

voice.say("Hello")                       # speak
text = voice.listen()                    # one spoken turn from the microphone
reply = voice.ask("What is a normal resting heart rate?")
voice.chat()                             # talk until nobody speaks
```

## What the device needs

- A headphone on the jack; speech comes out there.
- The microphone switched on by the operator at the console:
  `speech ambient on` (off by default, saved across reboots).
- A local model selected and loaded (`llm status`). The answer comes from
  whichever model is selected; a remote model is refused because the spoken
  words would leave the device.
- For more than one microphone turn per key press: the app's signed
  `AmbientListen` grant. Without it `chat` ends after the first turn and
  says why. This is a privacy rule, not a fault.

## Functions

### `voice.say(text, wait=False)`

Speak `text`. Returns at once and the speech plays in the background, so the
script can go on; `wait=True` returns after the last word. On boards without
background playback the call returns when the audio has been played.

Raises `RuntimeError` when no voice pack is on the device.

### `voice.wait()`

Block until everything passed to `say` has been heard.

### `voice.listen(timeout_s=10)` -> `str`

Record one spoken turn and return it as text, `''` if nobody spoke within
`timeout_s`. Recording ends when the speaker stops. Any queued speech is
finished first, so the device never records its own voice.

Raises `voice.MicUnavailable` with the reason and the remedy when the
microphone may not be opened.

### `voice.ask(question, system=None, max_tokens=256, speak=True)` -> `str`

Ask the on-device model. The answer is spoken phrase by phrase while the
model is still writing the rest, and returned as text. `speak=False` gives
the text without sound. `system` replaces the default instruction
(`voice.SYSTEM`: answer in one or two short spoken sentences).

Raises `RuntimeError` when a remote model is active, no local model is
ready, or the model gave no answer.

### `voice.chat(turns=20, system=None, max_tokens=256, on_turn=None, remember=3, tools=None, confirm=True)` -> `list`

Listen, answer aloud, listen again. Ends after `turns`, when nobody speaks,
or on Ctrl-C. Returns the `(question, answer)` pairs.

- `on_turn(question, answer)` is called after each answer, for example to
  show the words in a window.
- The last `remember` exchanges are given back to the model so it can follow
  the conversation. They live in RAM only.
- `tools` lets the speaker make your app act (next section).

## Tools: a conversation that acts

Give `chat` the things your app can do. The key is what the speaker says,
the value is your function (or a `(description, function)` pair):

```python
import voice

def lights_on(line):
    set_lights(True)            # your code
    return "The lights are on."

def reading(line):
    return "The room is at %d degrees." % read_temperature()

voice.chat(tools={"lights on": lights_on, "temperature": reading})
```

- A spoken line that holds every word of a tool's name runs that tool
  ("turn the lights on, please" matches `"lights on"`). The longest name
  wins. A line that opens with why / how / explain / who / define is
  answered as a question.
- The function gets the spoken line and returns what to say (`None` is
  spoken as "Done."). An exception is spoken as "That did not work".
- `confirm=True` (default): the app asks "Shall I run lights on? Say yes or
  no." and runs the tool only after a spoken yes. Speech is mis-heard; keep
  the question for anything that changes something. `confirm=False` is for
  tools that only read.
- A tool is your own code: it can do what your app may do and nothing more.
  To run a device workflow, call it from your tool the way your app would.

`voice.pick_tool(text, tools)` and `voice.is_yes(text)` are the two text
rules, usable on their own (for example with typed text in a test).

## With asyncio: `voice.aio`

The same five calls as awaitables, for a program built from
[`asyncio`](asyncio.md) tasks:

```python
import asyncio, voice

async def main():
    asyncio.create_task(update_screen())          # keeps running
    reply = await voice.aio.ask("How long should I rest?")
    await voice.aio.wait()                        # until it was heard

asyncio.run(main())
```

| Call | Other tasks run... |
|---|---|
| `await voice.aio.ask(question, system=None, max_tokens=256, speak=True)` | between two words while the model writes the answer |
| `await voice.aio.listen(timeout_s=10)` | while the speech is recognised - **not while the microphone records** (the recording needs the processor) |
| `await voice.aio.say(text)` | between the pieces of the text |
| `await voice.aio.wait()` | all the time, until the speech was heard |
| `await voice.aio.chat(...)` | as above, turn by turn; same arguments as `voice.chat`, and `on_turn` and the tool functions may be `async def` |

- One voice call runs at a time. A second task that asks waits its turn.
- The plain calls (`voice.ask`, `voice.listen`) from a task that runs
  *during* another task's `voice.aio` call raise `RuntimeError: ... busy`.
  Use the `aio` forms inside tasks.
- Other tasks get short turns (about one per word), so keep each turn
  short: a task that works for a second delays the answer by a second.
- The same errors as the plain calls come out of the `await`.

At the console the same idea is built in: `listen talk` offers a spoken
request to the device's agent (its tools, skills and workflows), reads it
back and runs it after a spoken yes; `listen talk chat` only answers.

## Example: a talking window

```python
import ui, voice

app = ui.load('''
window "Assistant"
  label #q "Press Talk and speak"
  label #a ""
  button "Talk" on=talk
''')

@app.on('talk')
def talk(ev):
    question = voice.listen()
    if question:
        app.set('q', question)
        app.set('a', voice.ask(question))

app.run()
```

A button press is a key press, so each press allows one microphone turn and
the app needs only the `Microphone` grant.

## Limits

- The speech recogniser and the model are small on-device models and can be
  wrong. Not for clinical dictation, not a diagnosis.
- The voice renders about three seconds per piece, so text is spoken in
  short pieces (at punctuation, or every six words); a pause between pieces
  can be audible.
- English only.
- Nothing the model says is ever run as a command.

For raw audio (PCM capture and playback, the endpointer, transcribing a WAV
file) use [`audio`](audio.md).
