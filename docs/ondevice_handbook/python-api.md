# Python API quick reference

On-device digest of the frozen shims; the full per-module reference is
host-side at `docs/python_api/`.

## Import model

- Import the shim, never the native module: `import wlan`, then
  `wlan.WLAN()`. The `_<name>` modules (`_wlan`, `_gui`, `_fhir`, …) are the
  private FFI back end into kernel services.
- Kernel-gated calls fail closed: a denied or unavailable call returns
  `-1` / `False` / `None` and is audit-logged — it does not raise. Check
  return values; don't rely on `try/except` for policy errors.
- Medical shims need the matching Cargo feature in the image
  (`medical-device` bundle and friends); without it the FFI returns an
  error sentinel.
- MicroPython, not CPython: no `property`, `dataclasses`. Core modules:
  `gc sys json struct array io`; no `re math random hashlib base64`.
- Files are EFS2 paths (same tree the console sees). Sandbox apps are
  confined to `/sandbox/<app-id>/`.

## Module map

- OS control: `agent_os` (agent control plane, RAG), `time` (wall clock)
- GUI: `gui` (widgets + App loop), `gui_illustration`, `ui` (NXUI), `barcode`
- Networking: `wlan`, `socket`, `server`, `cloud`, `grpc`,
  `requests`, `kubernetes`, `botocore` (stubs)
- Medical (feature-gated): `fhir`, `hl7`, `mllp`, `dicom`, `ieee11073`,
  `smart_auth`, `medimage`, `medchan`
- Agent & AI: `langchain`, `tokenizers`
- Scientific: `numpy`, `scipy`, `sklearn`, `skimage`, `shapely`, `nn`
  (ONNX/NPU inference)
- Data: `pandas`, `lxml`
- Multimedia: `camera`, `cv2`, `gl` (GLES), `audio`, `voice`, `elevenlabs` (stub)
- System: `os`, `utime`, `machine`, `asyncio` (sync-only surface), `pip`

**Stubbed offline surfaces (raise `NotImplementedError`):** all of
`requests`/`botocore`/`kubernetes`/`elevenlabs` send paths, `grpc` server
and streaming RPCs, `asyncio` coroutine driving (use the `_nowait`/polling
members), `signal.butter/sosfilt/spectrogram/welch`,
`interpolate.griddata`, `tokenizers` save/load/train, `medimage.encrypt`/
`get_hash`. Read the repo doc before calling an unfamiliar member.

## In the REPL

- Tab completes keywords, module names, and attributes of imported modules
  (`import wlan`, then `wlan.W<Tab>` → `wlan.WLAN`).
- `import nexusdoc; nexusdoc.help("wlan")` prints handbook instructions for
  a module; `nexusdoc.help("connect wifi")` takes natural-language terms.

## Core signatures

Console: `python <code>` / `python -c <code>` / `python run <path>` /
`python -m pip <args>`.

### os (EFS2 filesystem)

`getenv(key, default=None)`, `putenv(key, value)`, `stat(path)`,
`listdir(path='.')`, `getcwd()`, `chdir(path)`, `mkdir(path, mode=0o777)`,
`makedirs(name, mode=0o777, exist_ok=False)`, `rename(src, dst)`,
`remove(p)`, `rmdir(p)`, `copy(src, dst)`, `os.path` (`.exists/.isdir/
.isfile/.join/.basename/.dirname/.split/.splitext/.isabs/.abspath`). Note: `urandom(n)`
is a placeholder (fixed bytes) — use `_crypto` for real randomness.

### time / utime

`time.time()` (UTC seconds, 0 if unsynced), `time.localtime([secs])`,
`time.ticks_ms()`, `time.ticks_diff(a, b)` (wrap-safe).

### pip

`pip.install(source, name=None)` (FS path or HTTPS), `pip.uninstall(name)`,
`pip.show(name)`, `pip.list()`, `pip.installed_path(name)`.

### wlan (Orange Pi 5 / RK3588)

`w = wlan.WLAN(mode=wlan.IF_STA)`; `w.active([bool])`, `w.scan()`,
`w.connect(ssid, password=None)` (initiates; poll `isconnected()`),
`w.disconnect()`, `w.isconnected()`, `w.status()` (see `STAT_*`),
`w.ipconfig(key='all')`, `w.mac()`, `w.config(param=None)` (read-only:
`'ssid'`/`'mac'`/`'channel'`/`'rssi'`). Constants: `IF_STA/IF_AP`,
`SEC_*`, `STAT_*`.

### cellular (not in the image)

`m = cellular.CellularModem()`; `m.init()`, `m.connect()`,
`m.disconnect()`, `m.is_connected()`, `m.status()` / `m.status_name()`
(see `STAT_*`), `m.sim_type()` / `m.sim_type_name()`, `m.signal()`,
`m.ip()`, `m.network_config()`, `m.imei()`, `m.iccid()`, `m.chipset()`,
`m.set_apn(apn)`, `m.enter_pin(pin)`, `m.send_sms(number, message)`,
`m.esim_count()`, `m.esim_activate(index)`, `m.print_status()`.

### camera / cv2

`camera.VideoCapture(index=0, width=640, height=480, fps=30)`;
`.open()`, `.isOpened()`, `.read() -> (ok, frame)`, `.get(prop)`,
`.release()`. `camera.imshow(title, frame, width, height)`,
`camera.stream_mjpeg(data)`, `camera.open_hdmi(width=1920, height=1080,
fps=30)`. `cv2.VideoCapture(source, width=640, height=480, fps=30)`,
`cv2.VideoWriter(filename, fourcc, fps, frameSize, isColor=True)`,
`cv2.cvtColor(src, code)`.

### socket / server (loopback HTTP)

`socket.create_connection((host, port), timeout=None)`,
`sock.send/sendall/recv/close/bind/listen/accept/connect`, `sock.makefile()`.
`server.HTTPServer((host, port), HandlerClass)` with a
`BaseHTTPRequestHandler` subclass implementing `do_GET()`/`do_POST()`;
`server.parse_response(raw)`.

### cloud (object storage)

`cloud.mount_gcs(name, bucket, access_key)`,
`cloud.mount_s3(name, bucket, region, access_key, secret_key)`,
`cloud.mount_onedrive(name, token)`,
`cloud.get(mount, key, max_bytes=65536)`, `cloud.put(mount, key, data)`,
`cloud.unmount(name)`, `cloud.save()`, `cloud.load()`.

### agent_os (agent control plane + RAG)

`agent_os.answer(question)` (never raises; error strings on failure),
`agent_os.run(name, *args, **kwargs)`, `agent_os.list_tools()`,
`agent_os.help()`, `agent_os.generate(description)`, `agent_os.find(desc)`,
`agent_os.request(desc)`, `agent_os.bootstrap_agent(persist=True)`,
`agent_os.context_budget()`. Knowledge index:
`ki = agent_os.knowledge_index(auto_load=False)`;
`ki.add_text(doc_id, text, persist=False)`, `ki.add_file(path, doc_id=None,
persist=False)`, `ki.query(text, k=4)`, `ki.query_graph(text, k=4)`,
`ki.save()`, `ki.load()`, `ki.clear()`, `ki.count()`.

### gui (widget toolkit)

Widgets are positioned: every widget takes `x, y` first. App shell:
`app = gui.App(title='NexusAI OS App')`, `app.add(widget)` (chainable),
`app.run()`, `app.stop()`, `app.add_timer(timer)`,
`app.add_shortcut(code, callback, ctrl=False)`.
Widgets: `gui.Label(x, y, text)`, `gui.Button(x, y, w, h, label,
callback=None)`, `gui.InputField(x, y, w, text='', placeholder='')`
(callbacks `on_change`/`on_enter`), `gui.TextBox(x, y, w, text='')`,
`gui.Panel(x, y, w, h, style='raised')` (`.add(child)`), `gui.CheckBox(x, y,
label, checked=False)`, `gui.Slider(x, y, w, min_val=0.0, max_val=100.0,
value=0.0, callback=None)`, `gui.ProgressBar(x, y, w, value=0)`,
`gui.Canvas(x, y, w, h, on_paint=None)`, `gui.VideoPlayer(...)`,
containers `gui.HBox(...)`/`gui.VBox(...)`, chrome `Window/Dialog/
MessageBox/StatusBar/Toast`, `gui.Timer(interval_ms, callback,
repeat=True)`, `gui.screen_size()`, `gui.set_theme(index)`.
Large trees: build under a GC lock (see `text_echo`).

### Medical builders (feature-gated)

`fhir.build_observation(obs_id, patient_ref, code, display, value, unit,
code_system="http://loinc.org", unit_code=None, status="final")`,
`fhir.build_bundle(bundle_id, entries)`.
`hl7.build_oru_r01(sending_app, sending_facility, receiving_app,
recv_facility, msg_control_id, patient_id, patient_last, patient_first, dob,
placer_id, obs_id, obs_name, observations)`.
`mllp.wrap(hl7_payload)`, `mllp.build_ack(sending_app, sending_facility,
receiving_app, recv_facility, msg_control_id, orig_control_id,
ack_code=mllp.ACK_ACCEPT, text="")`.
`dicom.build_associate_rq(calling_ae, called_ae, ...)`,
`dicom.build_cecho_rq(message_id=1)`.
`ieee11073.build_aarq(system_id, specialization=ieee11073.PULSE_OXIMETER,
config_id=0)`, `build_pulse_oximeter_prst(spo2_percent, pulse_rate_bpm=None,
invoke_id=1)`, `build_rlrq(reason=0)`.
`smart_auth.build_jwt_assertion(iss, sub, aud, jti, exp,
private_key_bytes)`, `build_token_request_body(assertion, scope)`.

## Rules for agents generating device scripts

1. Import only modules listed above; check the exact signature first
   (`nexusdoc.help("<module>")` works on-device).
2. Treat STUB surfaces as unavailable — never emit calls into them.
3. Never embed secrets (API keys, JWT keys) in scripts; use runtime
   provisioning.
4. Check sentinel returns (`None`/`False`/`-1`) instead of blanket
   `try/except`.
5. Keep heap small: no big allocations in loops; reuse buffers.
