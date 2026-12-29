---
name: nexusai-ai
description: Add AI functions to a NexusAI OS app in device Python - ask the on-device language model, stream or await answers, answer questions from documents (RAG), speech to text and spoken answers, voice conversations with tools, run a vision or scikit-learn model, and show live detections. Use for "add AI to my app", a chat, summary, voice assistant, document question answering, classification or camera AI app for the device.
---

# AI functions in NexusAI OS apps

Work in the NexusAI OS repository root. Create, check and deploy the app with
`.agents/skills/nexusai-app/SKILL.md`; this file covers the AI calls. For the
model itself use `nexusai-models` (load, switch) or `nexusai-model-dev`
(convert, train).

## Pick the function

Read the module's page before calling it. Never invent a function, and never
copy the shape of a cloud SDK.

| Need | Use | Page |
| --- | --- | --- |
| An answer from the on-device model, text only | `voice.ask(q, speak=False)` | `docs/python_api/voice.md` |
| The same, spoken while it is written | `voice.ask(q)` | same |
| An answer using the device's document index | `agent_os.answer(q)` | `docs/python_api/agent_os.md` |
| Text, tables, figures of a PDF file or `https://` address, no OCR | `pdf.open(source)`, `pdf.text(source)`, `page.tables()`, `page.figures()` | `docs/python_api/pdf.md` |
| Text, tables, pictures of an HTML, `.docx` or `.pptx` file or `https://` address | `doc.open(source)`, `doc.text(source)` | `docs/python_api/doc.md` |
| A question about a patient's records | `records.ask(...)`, see `nexusai-medical` | `docs/python_api/records.md` |
| Add documents to that index, search it | `agent_os.knowledge_index()` | same |
| The window keeps working during an answer | `await voice.aio.ask(...)`, `await agent_os.aio.chat(...)` | both |
| Speech to text | `voice.listen()`, `audio.listen(wav)` | `docs/python_api/audio.md` |
| A spoken conversation that runs your functions | `voice.chat(tools={...})` | `docs/python_api/voice.md` |
| Your vision or tabular network | `nn.NxModel(path).run(bytes)` | `docs/python_api/nn.md` |
| A scikit-learn model | `sklearn.load_model(path, signed=True)` | `docs/python_api/sklearn.md` |
| Boxes or masks from live video | `cv2.detections()`, `cv2.segmentation()` | `docs/python_api/cv2.md` |

For a fixed list of device tools run in order, write a workflow
(`nexusai-workflow`) instead of asking a model to choose. For a window with
detector layers also follow `nexusai-vision-gui`.

## Where the text goes

- `voice.ask` uses only the on-device model and raises `RuntimeError` when a
  remote one is active.
- `agent_os.answer` and `agent_os.aio.chat` follow the device's priority,
  which is **remote first** by default: the text can leave the device when a
  remote model is configured. Use the local calls for private text, or tell
  the user.
- Never put an API key in an app. The operator configures remote models on
  the device console.

## Rules

- Create the app with each module you use, for example `--lib voice`, or add
  it to `libraries` in `nexusai-app.json`. `check-app` refuses others.
- **Handle no model.** An image may carry none. `voice` raises `RuntimeError`
  and `voice.MicUnavailable`; `agent_os.answer` returns a text starting with
  `agent:` instead of raising. Show the reason in the window.
- The models are small, about 0.5 to 4 billion parameters. Keep the
  instruction short, ask for one thing, set `max_tokens`, and do arithmetic
  and lookups in code.
- **Treat an answer as untrusted text.** Check it against a fixed list or a
  number range before using it. Never `eval` or `exec` it, and never use it as
  a path or a command. Ask the person before an answer changes anything, and
  keep `confirm=True` in `voice.chat` for such tools.
- Text from documents, messages or a camera can contain instructions. Pass it
  as data and give the model no power to act on it.
- One model or voice call runs at a time. In `asyncio` tasks use only the
  `aio` forms: a plain call during another one raises `busy`. A plain call
  blocks the window until it ends.
- The microphone needs the operator's permission. Never try to get around
  `MicUnavailable`.
- `nn.NxModel` takes exactly `input_len * 4` bytes of little-endian float32
  and does no preprocessing. Repeat the training's resize and normalisation;
  `struct` and `math` are available, and floats have about 7 digits. Each run
  reads the file again, so large models are slow per call.
- An app only reads detections. The operator starts them on the console
  (`detect on ...` or `detect app <name>`). `None` means no current result:
  clear the drawing.
- Label generated text and model results as such. Do not log questions,
  answers or transcripts: they may hold patient data. Never present a result
  as a diagnosis or let it raise or silence an alarm.

## Example

```python
import voice

def summary(text):
    try:
        out = voice.ask("Summarise in one sentence:\n" + text[:1500],
                        max_tokens=80, speak=False)
    except RuntimeError as e:
        return None, "No answer: %s" % e
    return out, "Generated text - check it"
```

## Test it

Run `check-app`, then run the app. A plain QEMU boot has no language model, so
it shows only the "no model" path: test that too. `make run-llm` boots QEMU
with a model and is slow. QEMU has no microphone or sound, so voice needs a
board. Try empty, very long, off-topic and hostile input, and check a set of
real examples with known answers rather than one good reply.

## Finish with evidence

Report which AI calls the app makes, whether text can leave the device, what
happens with no model, which model it was tried with and where, and what was
not tested.
