# Feature usage guide

This guide shows how to use the feature-page additions: signed loadable
drivers and PnP, EL0 RTOS processes, speech-to-text, NXUI 3D views, and
scikit-learn models. Commands run from the repository root unless stated
otherwise. QEMU examples use test devices; physical-board verification is
pending for loadable drivers and several hardware-backed features.

## Driver quick start

The C and `no_std` Rust flows differ only in source language and build tools.
Both produce a static AArch64 ELF, an `NXDRV001` descriptor, and an NSMF signed
manifest. There is no separate Rust driver ABI.

### 1. Prepare tools, device access, and keys

Install the repository prerequisites: the pinned Rust target and `rust-lld`,
Clang (also used for the Rust EL0 startup assembly), Python `cryptography`,
and the authenticated `nxdev` SSH identity and known-hosts entry. Do not
disable SSH host-key verification.

Provision the device's sandbox **public** key as
`/nexusai-ops/keys/sandbox.pub.raw` and keep the matching operator private key
outside the device and repository. For a disposable QEMU lab key pair only:

```bash
python3 tools/sign_sandbox_manifest.py keygen \
  --priv-out .state/operator-ed25519.pem \
  --pub-out .state/sandbox.pub.raw
```

The current `nxdrv.py` signer emits legacy NSMF v1 manifests. A hybrid-only
kernel refuses them unless it was deliberately built as an N-1 migration image
with `NEXUSAI_ALLOW_CLASSICAL=1`. Set that option when building the **OS**, not
the driver, and never use it to bypass production policy. `make
test-driver-e2e` applies it only to its test fixture.

Set up the deployment command with host verification enabled:

```bash
NXDEV=(python3 tools/nxdev.py --host 127.0.0.1 --port 2222 --user admin \
  --identity "$HOME/.ssh/nexusai_admin" \
  --known-hosts "$HOME/.ssh/nexusai_known_hosts")
```

For a board, replace the host with its IP address and normally use port `22`.
Use `virtual0` only for the QEMU virtual I²C fixture. For a real header device,
first run the operator command `bus enable i2c1` (or the correct enabled bus)
and use the device's real 7-bit address. Header pin mappings remain
board-verification-pending.

### 2. Generate an EL0 I²C driver

Choose Rust with `--lang rust`; omit it for C. Script IDs must be unique in
`32..63` and must match the package and manifest.

```bash
nexusai-os new-driver --name my-probe --kind el0-i2c \
  --bus virtual0 --address 0x48 --script-id 40 --lang rust
```

This creates `examples/nxdrivers/my_probe/` without signing or deploying
anything. Edit `driver.rs` (or `driver.c`) and keep the bus/address in
`nexusai-driver.json` synchronized. Set `WHO_AM_I_REGISTER` and `EXPECTED_ID`
for the real device; the defaults identify only the QEMU fixture. An I²C ACK
proves only that something answered, not that it is the expected device.

The VS Code **NexusAI OS: New Driver Project** command provides the same
choices interactively.

### 3. Build and sign

```bash
make -C examples/nxdrivers/my_probe package
make -C examples/nxdrivers/my_probe sign KEY=.state/operator-ed25519.pem
```

The artifacts are:

```text
target/nxdrivers/my_probe/my-probe.nxdrv
target/nxdrivers/my_probe/my-probe.nsmf
```

Sign the exact package after every rebuild or descriptor change and increase
`VERSION` for an upgrade. Never copy the private signing key to the device.

### 4. Deploy and use PnP

```bash
"${NXDEV[@]}" driver push my-probe \
  target/nxdrivers/my_probe/my-probe.nxdrv \
  --manifest target/nxdrivers/my_probe/my-probe.nsmf
"${NXDEV[@]}" driver list
"${NXDEV[@]}" driver pnp status
```

`push` uploads and read-back-verifies both files before installation. PnP then
probes the signed bus/address automatically; `--run` is not required. A present
device launches once per connection, not continuously. Disconnecting and
reconnecting rearms one launch. Installed drivers restore from
`/opt/nxdrivers` after reboot.

Useful device operations through `nxdev` are:

```bash
"${NXDEV[@]}" driver run my-probe       # explicit run with module output
"${NXDEV[@]}" driver scan virtual0      # scan signed candidates on this bus
"${NXDEV[@]}" driver pnp off            # RAM-only opt-out
"${NXDEV[@]}" driver pnp on             # rediscover
"${NXDEV[@]}" driver remove my-probe
```

For an upgrade, keep the name and script ID, increase `VERSION`, sign, and push
again. Installation rearms discovery for the new package.

### 5. Native EL1 resident/IRQ modules

Generate a native module only when its code has been reviewed for full kernel
privilege. Rust does not make native EL1 safer than C.

```bash
nexusai-os new-driver --name my-native --kind native-el1 \
  --bus gic --address 27 --script-id 45 --resident --irq --lang rust
make -C examples/nxdrivers/my_native package
make -C examples/nxdrivers/my_native sign KEY=.state/operator-ed25519.pem
"${NXDEV[@]}" driver push my-native \
  target/nxdrivers/my_native/my-native.nxdrv \
  --manifest target/nxdrivers/my_native/my-native.nsmf --run
"${NXDEV[@]}" driver list
"${NXDEV[@]}" driver remove my-native
```

IRQ 27 is the QEMU virtual-timer fixture, not a default for real hardware.
Use the device's actual reviewed IRQ binding. Only one native module may be
live: remove the current module before installing another version. The ISR
queues the signed IRQ and the service pump calls the module with interrupts
masked; repeated ticks can coalesce. Native init/poll/IRQ starts at install,
not through EL0 I²C hotplug discovery.

See [the complete NXDRV/NSMF protocol and troubleshooting guide](loadable-drivers.md)
for descriptor layouts, ELF requirements, ABI limits, error meanings, and
publisher review. PnP does not download code and does not provide universal
USB/PCI/HDMI/storage matching; those retain their existing enumeration flows.

## EL0 RTOS processes

Check the target and run its self-test, then launch a static AArch64 ELF from
an operator-writable path:

```text
rtos status
rtos selftest
rtos exec /opt/nxapps/hello.elf argument-one
```

`rtos exec` supplies `argc`/`argv`, a separate address space, and a 64 KiB NX
user stack. It prints the exit status and returns to the console. The maximum
ELF size is 4 MiB. Use the C declarations in `include/nexusai_rtos.h` and the
[RTOS API guide](rtos-api.md) for tasks, queues, mutexes, semaphores, timers,
and `nx_waitpid`. Board verification is pending.

## Speech-to-text and voice turns

Check model availability, then transcribe a 16-bit PCM WAV (the first 30
seconds are processed):

```text
listen status
listen /rec/question.wav
```

The 5B LLM images lazy-load their staged English Whisper pack on first use
(tiny.en, or the base.en pack when one was built: `STT_IMAGE_PACK`). Other images require `listen load <lba>` with a valid `.nxstt` pack.
`make download-whisper-tiny pack-whisper-tiny test-stt` covers the host/QEMU
model workflow.

From MicroPython:

```python
import audio
question = audio.listen('/rec/question.wav')
print(question)
question, answer = audio.talk('/rec/question.wav')
print(answer)
```

`audio.listen` also accepts in-memory WAV or raw little-endian PCM.
`audio.talk` runs listen → local LLM → speech and needs a staged TTS voice
pack. It refuses a remote LLM unless `allow_remote=True`; enabling that can
send spoken patient information off-device. Microphone capture on the 5B
(ES8388 onboard microphone, console check `listen mic`, behind `speech
ambient on`) is in the tree but board-unverified: a board run on 2026-12-13
captured 0 samples and the fixes made since are not yet checked. See the
[audio API and hardware limits](../python_api/audio.md).

## NXUI 3D views

Run a model directly from MicroPython:

```python
import ui
app = ui.load('''window "Part preview" accent=blue
  view3d #part model=torus h=320 spin=on accent=green
''')
app.run()
```

Arrow keys rotate, `+`/`-` zoom, SPACE or ENTER toggles rotation, and a mouse
or touch drag turns the model. Scripts can use `app.set('part', 'wire')`,
`'solid'`, `'left'`, `'right'`, `'in'`, `'out'`, `'spin'`, `'stop'`, or
`'reset'`. `app.get('part')` returns `yaw,pitch,zoom`.

Use `app.mesh('part', vertices, faces)` for Python mesh lists or
`app.set('part', 'obj:' + obj_text)` for an OBJ subset. Meshes are bounded to
2048 vertices, 4096 triangles, and 32 KiB of OBJ text. The `viewer3d` and
`form3d` GUI templates provide complete windows. See the
[NXUI 3D reference](../gui/nxui.md#3d-view-2026-11-28).

## scikit-learn models

Train and persist a small pipeline with plain lists:

```python
import sklearn
from sklearn.pipeline import make_pipeline
from sklearn.preprocessing import StandardScaler
from sklearn.linear_model import LogisticRegression

model = make_pipeline(StandardScaler(), LogisticRegression())
model.fit([[0.0, 0.0], [1.0, 1.0], [0.0, 1.0], [1.0, 0.0]], [0, 1, 1, 0])
print(model.predict([[0.2, 0.1]]))
model.save('/opt/nxmodels/example.nxsk.json')
restored = sklearn.load_model('/opt/nxmodels/example.nxsk.json')
print(restored.predict([[0.2, 0.1]]))
```

Local unsigned NXSK persistence is experimental and is not a production trust
boundary. For host-exported models, use the exporter's numerical parity check,
sign with the offline ConfigVerify key, and load with `signed=True`:

```bash
.venv-wm/bin/python tools/sklearn_export.py \
  --model .state/model.joblib \
  --out .state/model.nxsk.json \
  --check-input .state/check-rows.json
.venv/bin/python tools/sign_config.py sign \
  --key /secure/config-signing.pem \
  --mldsa-key /secure/config-signing-mldsa65.pem \
  --file .state/model.nxsk.json \
  --device-path /opt/nxmodels/model.nxsk.json \
  --role config
```

Signing is hybrid (Ed25519 + ML-DSA-65) by default; without `--mldsa-key`
the tool refuses unless `--allow-classical` is given for an N-1 migration
image. Deploy the JSON and its `.sig`, then:

```python
model = sklearn.load_model('/opt/nxmodels/model.nxsk.json', signed=True)
prediction = model.predict(raw_rows)
```

Only open joblib/pickle files from your own trusted training process; they can
execute code. Signed host models are prediction-only. See the full
[scikit-learn and signed-model API](../python_api/sklearn.md#persistence-and-signed-host-models).

## Operating guidelines

- Keep private driver and model-signing keys off-device and out of the
  repository, logs, command history, and images.
- Use distinct script IDs and signed bus/address scopes. A signature grants
  only the declared access; it does not open a disabled or kernel-owned bus.
- Verify device identity in the probe before exchanging operational data.
- Review every native EL1 module: it can read/write kernel memory and hang or
  corrupt the system.
- Keep SSH host verification enabled and use explicit operator confirmation
  for deployment and sensor connection flows.
- Treat audio, model inputs, and exported records as potentially sensitive.
  Do not enable remote speech processing without an explicit privacy decision.
- Use the QEMU fixtures to validate packages and lifecycle first. Do not infer
  physical-board support or production readiness from a QEMU pass.

## Text, tables and figures of a PDF file

Copy the file to the device (`sftp`, for example into `/var/docs/`), then:

```text
pdf info  /var/docs/RK3588 Brief Datasheet.pdf
pdf text  /var/docs/RK3588 Brief Datasheet.pdf 2 layout
pdf save  /var/docs/RK3588 Brief Datasheet.pdf /var/docs/rk3588.txt
pdf index /var/docs/RK3588 Brief Datasheet.pdf
pdf tables  /var/docs/paper.pdf 7-9 to /var/docs/tables.csv
pdf figures /var/docs/RK3588 Brief Datasheet.pdf 2 to /var/docs/figures
pdf fetch https://docs.example.org/paper.pdf /var/docs/paper.pdf
```

- Pages: one number or a range (`2`, `3-7`); none = the whole file.
- `pdf tables` prints each table with its caption, or writes all of them to one
  CSV file. Tables with lines between the columns are read by them. In other
  tables the columns are **a guess** from the position of the words, and the
  output says so: check it. In the CSV a cell that a spreadsheet would run as a
  formula gets a `'` in front.
- `pdf figures` lists the figures, or writes them as `p<page>-<number>.png`; a
  figure that is one photo is written unchanged as `.jpg`. Letters in drawn
  figures have the font of the device. Color shadings and pictures in JPEG 2000,
  JBIG2 or fax format are not drawn; the output counts them.
- **Addresses:** every command takes an `https://` address in place of the file.
  Limits: 16 MiB, no redirects. The server must be trusted (`server-pin add
  <host> <sha256>`) and, on a default image, offer post-quantum TLS 1.3 with an
  ML-DSA-65 certificate. Most public servers, Rockchip's included, do not:
  download the file on another computer and copy it over. An image built with
  `NEXUSAI_ALLOW_CLASSICAL=1` also takes today's usual certificates.
- An address in a line you type is allowed while the device works on that line, also
  for the agent and scripts. They reach other addresses only on servers of the
  outbound allow-list.
- `layout` places text by its position on the page. Use it for diagrams;
  without it the text comes in the order the file draws it, which
  suits running text and columns.
- `pdf index` puts the text into the `rag` store (`rag query`, `rag answer`;
  `rag save` keeps it). The store has 2048 chunks of 256 bytes, half of them
  used by the handbook, so index only the pages you need.
- From Python: `import pdf; pdf.text('/var/docs/sheet.pdf')`, or page by page
  with `pdf.open()`, `page.tables()` and `page.figures()` ([reference](../python_api/pdf.md)).
- **Words inside pictures are not read** (there is no OCR). A page with
  pictures and hardly any text is named in the output. Page 1 of the RK3588
  brief datasheet is such a page: its feature list is 130 small pictures.
- Refused: encrypted files, files over 32 MiB. A symbol whose font names no
  character is shown as U+FFFD and counted.
- Printed text goes to the console log, as with `cat`.

## Ask about a document

Name the file in a sentence, for a PDF, HTML, `.docx` or `.pptx` file:

```text
summarize the document /var/docs/training.pptx
what does /var/docs/pump manual.pdf say about calibration
find the battery in /var/docs/pump manual.pdf
show the tables in /var/docs/Pump report.docx
```

- The device picks the command from your words and uses the file name as you typed
  it. The command and its output are printed. For a question the local model then
  adds a short answer, marked as model-written: **check it against the output**.
- `doc find <file> <words>` prints the five passages that fit best. It looks for the
  words, not for their meaning. When none of them is in the text it says so, and no
  model is asked.
- The model reads the first 1536 bytes of the output. A summary of a long file is
  therefore a summary of its beginning, and the console says so. While a remote
  model is enabled it is 256 bytes.
- The agent may read documents at every autonomy level (`doc info|text|find|tables`
  and the same `pdf` commands), as it may use `cat`. A folder closed with `fs acl`
  stays closed. Writing files and the `rag` store need autonomy `full` or your own
  command.
- **Addresses** work too: `summarize https://docs.example.org/page.html`, for a web page
  or a file. An address you type is open to the agent while the device works on that
  line, also to a Python script it writes or runs for it, and only that exact address.
  Any other address needs its server on the outbound allow-list. The server must be
  trusted in both cases (see above). An address over about 110 characters is too long
  for a sentence: type `doc text <address>`.
- From Python: `import doc; doc.text('https://docs.example.org/page.html')`.
- Skills: `document-summary`, `document-answer`, `document-figures` and
  `document-to-rag` (`agent skill run document-answer file=<file> words=<words>`;
  the command `agent skill run` itself needs autonomy `full`).

## HTML pages on the display

Tested in QEMU, not on a board. A Python app shows a page with `gui.Browser`:

```python
import gui
app = gui.App('Help')
b = gui.Browser(0, 0, 1000, 700, url='/sandbox/myapp/help/index.html')
app.add(b)
app.set_focus(b)
app.run()
```

It draws text, links, lists, tables, PNG and JPEG pictures and simple CSS. It has
no JavaScript and no forms. Pages come from files, from the app itself
(`b.show(html)`) or from an `https://` server that an Admin has set up on the
device. [gui.md](../python_api/gui.md) ("Browser") has the functions, the keys and
the steps for a server; `examples/nxtools/help-browser` is a complete app.

## Text, tables and pictures of HTML, Word and PowerPoint files

The verb `doc` takes `.html`, `.docx` and `.pptx` files, and works like `pdf`:

```text
doc info     /var/docs/Pump report.docx
doc text     /var/docs/training.pptx 3-5
doc find     /var/docs/training.pptx red light
doc tables   /var/docs/Pump report.docx to /var/docs/tables.csv
doc pictures /var/docs/training.pptx to /var/docs/pictures
doc save     /var/docs/page.html /var/docs/page.txt
doc index    /var/docs/training.pptx
doc fetch    https://docs.example.org/page.html /var/docs/page.html
```

- A number or range chooses **slides**. A Word file holds no page numbers, so it
  is read as a whole, like an HTML page.
- Slides come in the order they are shown, with their speaker notes. A slide the
  presentation skips is marked `(hidden)`.
- In the text a table row is one line, `HR | 50 | 120`. Columns come from the file,
  they are not a guess. A table with one column is only in the text, and so is an
  HTML table that surrounds another one.
- Word: tracked insertions are read; deleted, moved-away and hidden text is not.
  Foot notes and end notes follow the text, marked `[2]` and `[e2]` (numbers of the
  file, they can differ from the printed ones). Every list item gets a `-`: the
  printed numbers are not in the text. Headers, footers and comments are not read.
- HTML: scripts are not run and nothing is loaded, so a page that builds its text
  with scripts gives little. Text hidden by a style sheet is read.
- `doc pictures` writes the picture files of a `.docx` or `.pptx` unchanged, all of
  them. **Charts, diagrams and embedded objects are not read**; the output counts them.
- Refused: old `.doc` / `.ppt` files and files with a password (save them again
  as `.docx` / `.pptx`), files over 32 MiB, Excel files.
- Addresses, the agent, scripts and `index`: the rules of `pdf` above.
- From Python: `import doc; doc.text('/var/docs/plan.docx')`
  ([reference](../python_api/doc.md)).

## Workflow files

Deploy a multi-step agent task as one JSON or YAML file, without rebuilding
the OS. QEMU-tested; board verification is pending.

```bash
python3 tools/nxdev.py workflow new my-check --yaml
python3 tools/nxdev.py workflow check my-check.workflow.yaml
python3 tools/nxdev.py workflow push my-check.workflow.yaml
python3 tools/nxdev.py workflow run my-check
```

On the device, set `agent autonomy full` before `agent workflow run`; a
lower mode refuses the run. See [the workflow file guide](workflows.md) for
every key, the refusal codes and the device commands.
