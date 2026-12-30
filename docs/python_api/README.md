# Device-Side Python API Reference

Comprehensive reference for the Python environment inside NexusAI OS: every
device-side library shim in `micropython_port/`, its public functions,
classes, constants, and the exact parameters each callable takes. Written for
two audiences:

- **Users** — developers writing sandboxed Python apps for the device.
- **Agents** — autonomous or LLM-driven coders generating device-side scripts
  that must call these modules correctly on the first try.

## How the Python environment works

The kernel hosts a sandboxed MicroPython VM (`micropython` feature; a minimal
fallback interpreter exists when compiled out). The modules documented here
are **frozen shims** bundled with the image. Each shim is a thin Python layer
over a native kernel FFI module (`import _wlan`, `import _gui`, `import
_fhir`, …) that bridges into the actual kernel services (drivers, network
stack, window manager, medical protocol engines).

Consequences that matter when writing code:

- **You import the shim, not the FFI module.** `import wlan`, then
  `wlan.WLAN()`. The `_<name>` modules are the private FFI back end.
- **Kernel policy applies.** Privileged calls are checked by the sandbox
  capability model (sandbox path, RBAC user, step-up MFA, peer binding) and
  fail closed — a denied call returns `-1` / `False` / `None` and is
  audit-logged, it does not raise a Python exception. Each module doc lists
  its error contract.
- **Feature gates are real.** Medical shims (`fhir`, `hl7`, `mllp`, `dicom`,
  `ieee11073`, `smart_auth`, `medimage`) only function on images built with
  the corresponding Cargo features (`medical-device` bundle and friends). On
  a gate-less image the FFI returns an error sentinel.
- **This is MicroPython, not CPython.** No `dataclasses` and no full standard
  library; [stdlib](stdlib.md) lists what is there. Shims that mimic CPython libraries (`numpy`,
  `pandas`, `requests`, `sklearn`, …) implement a deliberate subset; the docs
  flag the divergences and any **STUB** members that raise
  `NotImplementedError` or return placeholders.
- **Persistence caveat.** On default images the EFS2 volume uses a per-boot
  random key, so files written by Python (including `pip install`ed modules)
  do not survive reboot unless the provisioned-hmac persistence strategy is
  in use.

## Running Python on the device

```
python <code...>          # one-liner
python -c <code>          # explicit one-liner
python run <path>         # run a .py file from the kernel FS
python -m pip <args...>   # pip front-end (install from FS or HTTPS)
```

Sandbox apps live under `/sandbox/<app-id>/` with `main.py` as the entry
point. See `docs/development/APP_DEVELOPMENT.md` for the app model and
`docs/ondevice_handbook/python.md` for console operation.

## How to read the per-module docs

Each module file uses the same layout:

- Header — source path, import name, native FFI module, category.
- **Overview** — what it wraps and any feature/capability gates.
- **Constants and module variables** — names, values, meanings.
- **Functions** / **Classes** — for every public callable: exact signature,
  a parameter table (name, type, default, meaning), return value, error
  contract, and notes. Declaration order.
- **Example** — a short usage snippet.

## Module index

### OS control

| Module | Purpose |
|--------|---------|
| [agent_os](agent_os.md) | Autonomous tool-builder agent and knowledge index (RAG bridge) |
| [time](time.md) | Wall-clock time and monotonic ticks (`_time` FFI, UTC-only) |

### GUI

| Module | Purpose |
|--------|---------|
| [gui](gui.md) | Responsive widget toolkit and event-loop framework (App, widgets, windows, theming) |
| [barcode](barcode.md) | QR, Code 128, EAN-13, UPC-A and Data Matrix: encode, draw into a box, or show full screen |
| [ui](ui.md) | GUIs from NXUI documents run by the kernel engine; Python handlers, get/set, native or Python renderer |
| [gui_illustration](gui_illustration.md) | Dashboard demos, widget showcase, GUI self-test probes |

### Networking

| Module | Purpose |
|--------|---------|
| [wlan](wlan.md) | Wi-Fi interface for Orange Pi 5 / RK3588 (`_wlan` FFI) |
| [cellular](cellular.md) | Cellular modem (SIM / eSIM) control (its `_cellular` import is not registered in this image) — **not in the device image** (host-side shim; push the file and `pip install /path/<name>.py`) |
| [socket](socket.md) | AF_INET socket API over an in-process loopback registry |
| [requests](requests.md) | HTTP client API surface — offline/mocking stub |
| [server](server.md) | Minimal HTTP/1.0 server and response parser |
| [grpc](grpc.md) | gRPC client/server API shim (unary-unary live via kernel CLI bridge; server stubbed) |
| [webhook](webhook.md) | Signed webhook events: register an endpoint, send, sign |
| [sso](sso.md) | People sign in to an app with their organisation's account (OpenID Connect; QR code on the display) |
| [cloud](cloud.md) | Cloud storage (GCS / S3 / OneDrive) object bindings |
| [kubernetes](kubernetes.md) | Kubernetes API object model / manifest builder (no cluster connectivity) |
| [botocore](botocore.md) | Offline botocore/boto3 API-surface stub for AWS-style client code |

### Medical protocols (feature-gated)

| Module | Purpose |
|--------|---------|
| [fhir](fhir.md) | FHIR R4 resource builders, checks against the device's profile, read-only look-ups on a hospital's FHIR server |
| [hl7](hl7.md) | HL7 v2 message builder and parser, the listener's kept census, orders and results, patient look-ups on a hospital's HL7 server |
| [records](records.md) | A signed, approved app asks a hospital's records about one patient in plain words ([guide](../development/app-medical-access.md)) |
| [results](results.md) | A signed, approved app sends a device's readings to a patient's record in a hospital's EHR ([guide](../development/app-medical-access.md)) |
| [mllp](mllp.md) | MLLP framing + HL7 ACK construction |
| [dicom](dicom.md) | Stored DICOM objects: list, find, read, load the image; association and C-ECHO request builders |
| [ieee11073](ieee11073.md) | IEEE 11073-20601 PHD message builder (AARQ / PRST / RLRQ) |
| [smart_auth](smart_auth.md) | SMART on FHIR Backend Services authorization (JWT client assertions) |
| [medimage](medimage.md) | Medical image processing (grayscale, blur, Sobel edges, DICOM import) — **not in the device image** (host-side shim; push the file and `pip install /path/<name>.py`) |

### Agent & AI

| Module | Purpose |
|--------|---------|
| [langchain](langchain.md) | LangChain-style prompts, chains, memory, vector stores |
| [tokenizers](tokenizers.md) | HuggingFace-style tokenizer shim (BPE/WordPiece/WordLevel/Unigram) |

### Scientific & ML

| Module | Purpose |
|--------|---------|
| [numpy](numpy.md) | 1-D float32 array math, optional NEON/NPU acceleration |
| [scipy](scipy.md) | Stats, signal, optimize, linalg, interpolate, sparse subsets |
| [sklearn](sklearn.md) | Embedded classical ML estimators, preprocessing, pipelines, cross-validation/grid search, local model persistence and signed host-model inference (`_skaccel` FFI with pure-Python fallbacks) |
| [skimage](skimage.md) | Image processing filters, morphology, measure, segmentation — **not in the device image** (host-side shim; push the file and `pip install /path/<name>.py`) |
| [shapely](shapely.md) | 2D computational geometry |
| [nn](nn.md) | ONNX model inference with NPU precision control |

### Data

| Module | Purpose |
|--------|---------|
| [pandas](pandas.md) | Series / DataFrame data-frame library |
| [doc](doc.md) | Text, tables and pictures of HTML, Word (`.docx`) and PowerPoint (`.pptx`) files |
| [pdf](pdf.md) | Text, tables and figures of a PDF file, from a path or an `https://` address (no OCR) |
| [lxml](lxml.md) | XML element tree (CPython lxml subset) |

### Multimedia

| Module | Purpose |
|--------|---------|
| [camera](camera.md) | Camera capture and frame display (`_camera` FFI) |
| [cv2](cv2.md) | OpenCV-compatible video capture, display, writing |
| [display](display.md) | Screen size, mode changes, HDMI output modes (`_display` FFI) |
| [gl](gl.md) | OpenGL ES 2.0/3.x API (`gles_*` back end via FFI) |
| [audio](audio.md) | Headphone playback, microphone capture, speech-to-text, the on-device voice and spoken answers |
| [bluetooth](bluetooth.md) | Bluetooth Low Energy central: scan, connect, read, write, notifications ([step-by-step guide](../development/bluetooth-python.md)) |
| [voice](voice.md) | Speak, listen, ask and hold a spoken conversation in five calls (easy front of `audio`) |
| [elevenlabs](elevenlabs.md) | ElevenLabs TTS client stub (data structures + request builders) |

### System

| Module | Purpose |
|--------|---------|
| [machine](machine.md) | `I2C` / `SPI` on the Orange Pi 5B header buses (operator-enabled, tier-gated) |
| [stdlib](stdlib.md) | Built-in MicroPython modules: `array`, `binascii`, `collections`, `gc`, `io`, `json`, `math`, `random`, `re`, `struct`, `sys` |
| [hashlib](hashlib.md) | SHA-256, whole or piece by piece |
| [base64](base64.md) | base64 encode and decode |
| [audit](audit.md) | Audit log: count, export, agent actions |
| [os](os.md) | POSIX-style filesystem/environment shim |
| [utime](utime.md) | MicroPython-compatible time and ticks |
| [nexusdoc](nexusdoc.md) | On-device instructions: RAG-backed lookup of the compiled-in handbook (`help("wlan")`) |
| [app](app.md) | Keep an app's state over a crash or restart, and its sign of life ([guide](../development/app-profile.md)) |
| [asyncio](asyncio.md) | `async` / `await` and a cooperative task scheduler: run, tasks, sleep, gather, wait_for, Lock / Event / Queue (one thread, no sockets) |
| [pip](pip.md) | Package install/uninstall/query for the device VM |

### Examples

| Doc | Purpose |
|-----|---------|
| [examples_demos](examples_demos.md) | The ten bundled demo scripts (GUI apps, diagnostics, protocol builders): how to run each and what it exercises |

## Guidelines for agents writing device-side Python

1. **Import only documented modules.** The shims above plus the built-in
   modules in [stdlib](stdlib.md) are the full surface; anything else, such as
   `datetime` or `threading`, raises ImportError. Import the name without the
   underscore: `_os`, `_gui` and the like are the internal layer below the
   shims. On-device, `nexusdoc.help("<module>")` prints a shim's
   instructions; Tab completes names/attributes in the REPL.
2. **Check the STUB markers first.** Several shims (`requests`, `botocore`,
   `kubernetes`, `elevenlabs`, parts of `tokenizers`/`grpc`, the `asyncio` streams) are
   offline API-surface stubs — calling into them raises `NotImplementedError`.
   Read the target module's doc before emitting a call.
3. **Honor the error contract.** Kernel-gated calls return sentinels rather
   than raising; check return values instead of wrapping everything in
   `try/except`.
4. **Match MicroPython constraints.** No f-string internals beyond literal
   replacement in template shims, no `datetime` or `itertools`, small heap —
   build large GUI trees via the `prebuild()`/`run_prebuilt()` GC-lock
   pattern shown in `text_echo`/`text_save`.
5. **File paths are EFS2 paths** seen by the console too; sandbox apps are
   confined to `/sandbox/<app-id>/`. For file content, prefer the atomic
   `_os.read_text`/`_os.write_text`; a whole-file `open()` builtin
   (r/w/a/x, `b`/`+`, context-manager support) exists for
   library/portability code — see [os](os.md) `open()`.
6. **Never embed secrets** in scripts (API keys, JWT keys). Use runtime
   provisioning (`llm remote key`, SMART auth key injection) — see
   `SECURITY.md`.

## On-device quick reference

A curated ≤8 KiB digest of this reference is compiled into the kernel as the
`python-api` handbook topic — on the device console: `handbook show
python-api`, or `handbook search <terms>` to query it (plus
`docs/ondevice_handbook/python.md` for the VM/pip basics).

## Keeping this reference current

These docs are generated from the source shims in `micropython_port/`. When
you add or change a public function, class, constant, or parameter in a
shim, update the corresponding `docs/python_api/<module>.md` in the same
commit.
