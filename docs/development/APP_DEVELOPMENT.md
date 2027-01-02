# Building Apps for NexusAI OS

There are two ways to add functionality to NexusAI OS:

| Path | Language | Trust level | Iteration speed | Right when… |
|------|----------|-------------|-----------------|-------------|
| **[Python sandbox app](#1-python-sandbox-apps)** | MicroPython | Sandboxed (capability-gated) | Fast — no kernel rebuild | App-level logic, agents, workflows, GUI screens |
| **[Rust kernel module](#2-rust-kernel-modules)** | Rust | Full kernel privilege | Slow — kernel rebuild + boot | New protocol, driver, scheduler hook, syscall |

Most apps want the Python path.  Use the Rust path only when you need
something the existing kernel doesn't expose — a new TLS protocol, a
new accelerator driver, a syscall.

This guide walks both paths end-to-end with runnable examples.

## Table of contents

- [1. Python sandbox apps](#1-python-sandbox-apps)
  - [1.1 Where apps live](#11-where-apps-live)
  - [1.2 Available modules](#12-available-modules)
  - [1.3 Capability model](#13-capability-model)
  - [1.4 Hello world](#14-hello-world)
  - [1.5 Realistic example: a clinical-note summariser](#15-realistic-example-a-clinical-note-summariser)
  - [1.6 Loading + running](#16-loading--running)
  - [1.7 Testing](#17-testing)
  - [1.8 Distribution](#18-distribution)
- [2. Rust kernel modules](#2-rust-kernel-modules)
  - [2.1 Where modules live](#21-where-modules-live)
  - [2.2 Hello world](#22-hello-world)
  - [2.3 Exposing the module to Python](#23-exposing-the-module-to-python)
  - [2.4 RBAC + audit hooks](#24-rbac--audit-hooks)
  - [2.5 Testing](#25-testing)
  - [2.6 Realistic example: a temperature-sensor driver](#26-realistic-example-a-temperature-sensor-driver)
- [3. Choosing between Python and Rust](#3-choosing-between-python-and-rust)
- [4. Reference: kernel FFI](#4-reference-kernel-ffi)

---

## 1. Python sandbox apps

### 1.1 Where apps live

Sandbox apps live under `/sandbox/<app-id>/` in the encrypted
filesystem.  The path is auto-enforced by `kernel::python::sandbox_path_allowed`
— a sandbox-bound process can only read/write paths inside its own
`<app-id>` subtree.  `<app-id>` is alphanumeric, `[A-Za-z0-9_-]{1,32}`.

```
/sandbox/
├── clinical-summariser/         ← one app
│   ├── main.py                  ← entry point (frozen-module discovered)
│   ├── prompts/
│   │   └── system.txt
│   └── data/
│       └── notes.json           ← app-private state
└── shared-tools/                ← another app
    └── main.py
```

The convention: every app has a `main.py` that loads at sandbox
activation; everything else under `/sandbox/<app-id>/` is the app's
private state.

### 1.2 Available modules

Import the names in this table. [`docs/python_api/`](../python_api/README.md)
has the full list and a page for each.

| Import | Purpose |
|--------|---------|
| `os`, `open()` | Files: read, write, list, stat, mkdir, rename, copy, remove |
| `time` | Wall-clock and monotonic time |
| `json`, `struct`, `math`, `re`, `random`, `collections`, `io`, `binascii`, `array`, `gc`, `sys` | [Built-in standard modules](../python_api/stdlib.md), smaller than in CPython |
| `hashlib`, `base64` | SHA-256; base64 text |
| `gui`, `ui`, `display`, `barcode` | Windows and widgets, screens, barcodes |
| `asyncio`, `app` | Tasks that take turns; what the device keeps for the app ([app.profile](app-profile.md)) |
| `camera`, `cv2` | Camera frames, image operations, detector results |
| `agent_os`, `voice`, `audio` | Ask the model, run the agent, build tools; speak and listen |
| `pdf`, `doc` | Text, tables and pictures of PDF, HTML, Word and PowerPoint files |
| `numpy`, `nn`, `sklearn` | Arrays; ONNX and NXGraph models; fitted scikit-learn models |
| `socket`, `requests`, `webhook` | Sockets (inside the device only), HTTP request objects (offline stub), signed webhooks |
| `bluetooth`, `wlan` | Bluetooth sensors ([guide](bluetooth-python.md)); Wi-Fi |
| `sso` | People sign in to the app with their organisation's account |
| `fhir`, `hl7`, `mllp`, `dicom`, `ieee11073`, `smart_auth`, `medimage` | Medical formats and protocols |
| `records`, `results` | Ask about a patient, send readings to an EHR: signed and approved apps only ([guide](app-medical-access.md)) |
| `audit` | Audit log: count, export, agent actions |

A signed app has exactly the rights in its manifest; the names are listed by
`python3 tools/py_app.py sign -h`. Bluetooth needs `bluetooth`
(`bluetooth-manage` to switch the radio and pair), Wi-Fi needs `wifi`, starting the
real-time detector with the app's own models (`cv2.detect_on`) needs `detect`.

#### Internal modules

A name that starts with `_` is the internal layer a module above is built on:
`_os` under `os`, `_gui` under `gui`, `_crypto` under `hashlib`. It can be
imported, but it often reports an error by its return value and may change
with the kernel. The underscore is not a permission: the kernel makes the same
checks either way. The exported names are listed in
[`docs/agent-resources/kernel-api.md`](../agent-resources/kernel-api.md).

The full FFI surface (492 `nexusai_*` entry points in `python.rs` as of
2026-12-13; it was 327 on 2026-05-09) is
documented in [§4](#4-reference-kernel-ffi).

### 1.3 Capability model

Every privileged FFI call passes through:

1. **Sandbox path check** — file ops are restricted to the app's
   subtree (`_os.read_file('/etc/something')` denies; `_os.read_file('/sandbox/<app-id>/data/x.json')` allows).
2. **RBAC user check** — the sandbox is bound to a `SessionToken` at
   `nexusai_authenticate` time; that token's user_id is queried for
   `Permission::ReadPatientData` / `WritePatientData` / etc.
3. **Step-up MFA gate** — operations marked `requires_step_up`
   (`DeletePatientData`, `ManageUsers`, `ManageEncryption`, etc.)
   demand a fresh step-up grant within `STEP_UP_TTL_S` seconds.
4. **Peer-binding verification** — every privileged FFI re-checks the
   session was bound to the local-syscall peer-binding sentinel.
   Defends against cross-origin token replay.

Apps don't see this complexity — they call the FFI; the kernel either
returns the result or returns `-1` / `False` and audit-logs a
`CapabilityDeny` entry.

### 1.4 Hello world

`/sandbox/hello/main.py`:

```python
# A minimal sandbox app.  Prints a greeting via the sandbox stdout
# (UART) and persists a counter to the app's private folder.
import json

STATE_PATH = "/sandbox/hello/state.json"

def load_count():
    try:
        with open(STATE_PATH) as f:
            return json.loads(f.read())["count"]
    except Exception:
        return 0

def save_count(n):
    with open(STATE_PATH, "w") as f:
        f.write(json.dumps({"count": n}))

def main():
    n = load_count() + 1
    save_count(n)
    print("Hello - invocation #" + str(n))

if __name__ == "__main__":
    main()
```

The apps under [`examples/nxtools/`](../../examples/nxtools/) are complete
programs written against the current API. For Bluetooth sensors, see
[Use Bluetooth from Python](bluetooth-python.md).

### 1.5 Realistic example: a clinical-note summariser

> **This listing is a design sketch, not runnable code.** Several calls in it
> do not exist in the current port: `_os` has
> `read_text` / `write_text` (not `read_file` / `write_file`), `_crypto` has
> only `sha256`, `sha256_new` and `random_bytes`, `_fhir` has `build_observation` / `build_bundle`, `_hl7` has
> `build_oru_r01`, and `_webhook` has `register` / `send` (no `deliver`). Take
> the real names and parameters from [`docs/python_api/`](../python_api/README.md).

`/sandbox/note-summariser/main.py`:

```python
"""
Summarises clinical notes via the remote LLM, persists the summary,
and emits an HL7 ORU^R01 to a downstream EHR webhook.

Design notes:
  * No PHI in audit entries — we only log the note's CRC32 fingerprint.
  * LLM gate: refuses when remote inference is unavailable AND the
    local model is too small for medical-grade summarisation.
  * Uses the FHIR helpers to build a DiagnosticReport for downstream
    consumers; HL7 is fallback for legacy EHR connectors.
"""

import _llm
import _audit
import _os
import _crypto
import _fhir
import _hl7
import _webhook
import binascii
import json
import time

NOTE_DIR    = "/sandbox/note-summariser/inbox"
RESULT_DIR  = "/sandbox/note-summariser/results"
EHR_WEBHOOK = "https://ehr.example.com/inbound/oru"

SYSTEM_PROMPT = (
    "You are a clinical-note summariser. Output a concise structured "
    "summary with sections: Chief Complaint, Findings, Assessment, Plan. "
    "Never speculate; if information is missing, say 'not documented'."
)


def summarise(note_text):
    fp = binascii.crc32(note_text.encode())
    _audit.log("note_summarise_request", "Success", fp)
    summary = _llm.chat(system=SYSTEM_PROMPT, user=note_text, max_tokens=512)
    if not summary:
        _audit.log("note_summarise_request", "Failure", fp)
        raise RuntimeError("LLM returned empty summary — check 'hipaa status' "
                           "and 'server-pin status'")
    return summary


def emit_to_ehr(patient_id, summary):
    fhir_report = _fhir.diagnostic_report(
        patient_id=patient_id,
        category="laboratory",
        code="11502-2",  # LOINC: Laboratory report
        text=summary,
        issued=time.time(),
    )
    hl7_msg = _hl7.oru_r01(
        sending_facility="NEXUSAI",
        patient_id=patient_id,
        observation_text=summary,
    )
    _webhook.deliver(EHR_WEBHOOK, payload={"fhir": fhir_report, "hl7": hl7_msg})


def main():
    _os.mkdir(RESULT_DIR)
    for fname in _os.listdir(NOTE_DIR):
        if not fname.endswith(".txt"):
            continue
        note = _os.read_file(f"{NOTE_DIR}/{fname}").decode()
        patient_id = fname.split(".")[0]  # filename convention: <pid>.txt
        try:
            summary = summarise(note)
        except Exception as e:
            print(f"{fname}: failed — {e}")
            continue
        out = f"{RESULT_DIR}/{patient_id}.summary.json"
        _os.write_file(out, json.dumps({
            "patient_id": patient_id,
            "summary": summary,
            "ts": time.time(),
        }).encode())
        emit_to_ehr(patient_id, summary)
        print(f"{fname}: ok ({len(summary)} chars)")


if __name__ == "__main__":
    main()
```

This app runs entirely inside the sandbox capability gate.  It cannot
access `/etc/`, cannot read another app's `/sandbox/X/data`, and every
LLM call goes through the HIPAA + server-pin gates.

### 1.6 Loading + running

#### Recommended: `nxdev` remote development CLI

With the device's SSH service running and its host key pinned on your host,
deploy and run a sandbox app in one command:

```sh
python3 tools/nxdev.py --host <device-ip> --port 22 --user admin \
  --identity ~/.ssh/nexusai_admin --known-hosts ~/.ssh/nexusai_known_hosts \
  tool push hello ./hello/ --run
```

The same CLI handles verified file transfer, Wasm app deployment, interactive
debug shells, log download, and configuration. See
[Remote development with `nxdev`](remote-developer-tool.md).

#### Option A — drop-in via SSH/SFTP

```sh
# From the developer host:
sftp root@device
sftp> put -r ./hello /sandbox/hello/
sftp> bye

# Back on the device console:
python run /sandbox/hello/main.py
```

#### Option B — frozen module (compile time)

For apps that ship as part of the OS image, drop the `.py` file into
[`micropython_port/`](../../micropython_port/) and rebuild:

```sh
cp ./hello.py micropython_port/hello.py
make build
```

The build pipeline runs `python3 micropython_port/gen_headers.py
../third_party/micropython_lib` to freeze every `.py` in that
directory into the kernel image.  Frozen modules are importable via
`import hello`.

#### Option C — runtime install via the agent

For apps the device generates itself (autonomous tool-builder pattern
— see [`agent_os.py`](../../micropython_port/agent_os.py)):

```python
import agent_os
agent_os.request("a tool that summarises clinical notes and emits to EHR")
# → kernel synthesises a tool, validates against the import allowlist,
# writes it to /tools/<name>.py, registers it.
```

Tools synthesised this way are bound by `MAX_TOOL_BYTES = 32 KiB` and
the `ALLOWED_IMPORTS` allowlist in `agent_os.py`.

#### Run an app at startup

One app can start by itself when the device has booted. It is run exactly as
if you had typed `app run <name>` at the first prompt, so a custom script is
simply an app: push it with `nxdev tool push <name> <dir>` first.

```
startup set stock-count --by <admin> <password> <code>   # run this app at every boot
startup status              # what is saved, what the image carries, what will run
startup off --by ...        # run nothing, even if the image names an app
startup clear --by ...      # forget the saved choice (the image default applies)
```

At boot the console prints `startup: running app <name> in 5 s - press any
key to cancel`. A key on the serial console or the keyboard skips the launch
for that boot. The app is not restarted when it ends.

The board images use a new filesystem key at every boot by default, so the
saved choice is lost at a reboot there. Bake the name into the image instead:

```bash
make flash STARTUP_APP=stock-count
```

A change needs an Admin sign-in (`--by`, see `user list`) on the device's own
console; an SSH session and a line run for the agent are refused, and each
change is an audit row (`startup`) under that user.

### 1.7 Testing

Apps test on the **host** target without booting the kernel — point
your test runner at stubs of the native modules the app imports
(`_os` here):

```python
# tests/python/test_hello.py
import unittest
import sys
import importlib

# Stub the kernel-only modules so the host imports succeed.
class StubOs:
    def __init__(self):
        self.files = {}
    def read_text(self, p):
        if p not in self.files:
            raise OSError(2, p)
        return self.files[p]
    def write_text(self, p, data):
        self.files[p] = data

sys.modules["_os"] = StubOs()

# Now the app imports.
sys.path.insert(0, "/sandbox/hello")
hello = importlib.import_module("main")

class HelloTests(unittest.TestCase):
    def test_first_run_starts_at_one(self):
        sys.modules["_os"].files = {}
        hello.main()
        # Counter persisted.
        self.assertEqual(sys.modules["_os"].files["/sandbox/hello/state.json"], "1")

if __name__ == "__main__":
    unittest.main()
```

Run with:

```sh
python3 tests/python/test_hello.py
```

The host-side test pattern matches the existing
[`tests/python/test_provision_device.py`](../../tests/python/test_provision_device.py)
and [`tests/python/test_audit_run_llm_azure.py`](../../tests/python/test_audit_run_llm_azure.py).

### 1.8 Distribution

Apps don't have a package format yet (no `.app` bundle — there are no
plans for one; the OS runs a controlled fleet, not a marketplace).
Distribution is one of:

- **Pre-shipped frozen module** in `micropython_port/` (compiled in).
- **Runtime upload** via SFTP to `/sandbox/<app-id>/`.
- **OTA delta** — extend `kernel::ota` to ship per-app blobs as
  signed-and-verified packs (existing OTA framework already handles
  signature + rollback).

For PHI-touching apps, the OTA path is the only operationally
acceptable distribution: every byte of the app is signed by the
manufacturer key and the boot-time loader rejects unsigned blobs.

---

## 2. Rust kernel modules

### 2.1 Where modules live

Kernel modules are Rust files under [`src/kernel/`](../../src/kernel).
They link into the same ELF as the rest of the kernel, run in TTBR1
context, and have full hardware access.

The module pattern (every existing one follows it):

```
src/kernel/
├── <module>.rs              ← code
├── mod.rs                   ← `pub mod <module>;` declaration
└── tests/                   ← (optional) integration tests
```

`#[cfg(test)]`-gated unit tests inline in the module are mirrored
from `tests/kernel_unit_tests.rs` via `#[path = "../src/kernel/<module>.rs"]`
includes, so the host-target test runner exercises them.

### 2.2 Hello world

`src/kernel/greeting.rs`:

```rust
//! Trivial example kernel module.  Persists a per-boot greeting count
//! and exposes a getter.  Mirrors the structure of every existing
//! kernel module — public API surface + private state + audit log on
//! every state change.

use core::sync::atomic::{AtomicU32, Ordering};

/// Count of greetings issued since boot.  AtomicU32 because callers
/// may race; no spinlock needed for a single counter.
static GREETING_COUNT: AtomicU32 = AtomicU32::new(0);

/// Increment the counter and return the new value.  Audit-logs every
/// call so SOC review can see how often the module was invoked.
pub fn say_hello() -> u32 {
    let n = GREETING_COUNT.fetch_add(1, Ordering::AcqRel) + 1;
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::DataRead,
        "greeting_module_say_hello",
        crate::kernel::audit::AuditResult::Success,
        n,
    );
    n
}

/// Read the count without incrementing.
pub fn count() -> u32 {
    GREETING_COUNT.load(Ordering::Acquire)
}
```

`src/kernel/mod.rs`:

```rust
pub mod greeting;
```

That's it for compile-in.  `cargo check` should now succeed.

### 2.3 Exposing the module to Python

To call `greeting::say_hello()` from Python apps, add an FFI wrapper
in [`src/kernel/python.rs`](../../src/kernel/python.rs) and a
MicroPython binding in [`micropython_port/nexusai_mp.c`](../../micropython_port/nexusai_mp.c).

#### Step 1 — Rust FFI

Append inside `mod mp_ffi { ... }` near other `nexusai_*` functions:

```rust
/// Increment the greeting counter; returns the new value.  No
/// arguments, returns u32 cast to i32 (FFI convention: negative means
/// error; here we always succeed so any non-negative is fine).
#[no_mangle]
pub unsafe extern "C" fn nexusai_greeting_say_hello() -> i32 {
    crate::kernel::greeting::say_hello() as i32
}

/// Read the greeting counter without mutating.
#[no_mangle]
pub unsafe extern "C" fn nexusai_greeting_count() -> i32 {
    crate::kernel::greeting::count() as i32
}
```

#### Step 2 — MicroPython binding

In `micropython_port/nexusai_mp.c`:

```c
extern int32_t nexusai_greeting_say_hello(void);
extern int32_t nexusai_greeting_count(void);

static mp_obj_t greeting_say_hello(void) {
    return mp_obj_new_int(nexusai_greeting_say_hello());
}
MP_DEFINE_CONST_FUN_OBJ_0(greeting_say_hello_obj, greeting_say_hello);

static mp_obj_t greeting_count_func(void) {
    return mp_obj_new_int(nexusai_greeting_count());
}
MP_DEFINE_CONST_FUN_OBJ_0(greeting_count_obj, greeting_count_func);

static const mp_rom_map_elem_t greeting_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__greeting) },
    { MP_ROM_QSTR(MP_QSTR_say_hello), MP_ROM_PTR(&greeting_say_hello_obj) },
    { MP_ROM_QSTR(MP_QSTR_count),     MP_ROM_PTR(&greeting_count_obj) },
};
static MP_DEFINE_CONST_DICT(greeting_module_globals,
                            greeting_module_globals_table);

const mp_obj_module_t mp_module__greeting = {
    .base = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&greeting_module_globals,
};

MP_REGISTER_MODULE(MP_QSTR__greeting, mp_module__greeting);
```

> **MicroPython 1.22+ note:** the `STATIC` macro was removed; use
> lowercase `static` (we already do).

#### Step 3 — Regenerate frozen-module headers and rebuild

```sh
cd micropython_port
python3 gen_headers.py ../third_party/micropython_lib
cd ..
make build
```

#### Step 4 — Use it from Python

```python
import _greeting

n = _greeting.say_hello()
print(f"hello #{n}")
print(f"count is now {_greeting.count()}")
```

Every call will land an audit entry tagged `greeting_module_say_hello`.

### 2.4 RBAC + audit hooks

If the operation is privileged, gate at the FFI layer:

```rust
#[no_mangle]
pub unsafe extern "C" fn nexusai_greeting_clear() -> i32 {
    // Admin-only — same pattern as nexusai_set_baa_signed et al.
    let admin_uid = match require_manage_users("greeting_clear_denied") {
        Some(u) => u,
        None => return -2,
    };
    crate::kernel::greeting::clear();
    crate::kernel::audit::audit_log(
        admin_uid,
        crate::kernel::audit::AuditAction::ConfigChange,
        "greeting_clear",
        crate::kernel::audit::AuditResult::Success,
        0,
    );
    0
}
```

Always:
- Audit-log on **both** success and denial paths.
- Use a static-string `resource` argument from a finite whitelist.
- Never put PHI bytes in `data_hash` — store a CRC32 fingerprint.
- Mirror the `nexusai_*_denied` resource-name convention so SOC tools
  can filter by `_denied$` for the deny stream.

### 2.5 Testing

#### Unit tests (host target)

In [`tests/kernel_unit_tests.rs`](../../tests/kernel_unit_tests.rs):

```rust
#[cfg(test)]
#[allow(dead_code)]
#[path = "../src/kernel/greeting.rs"]
mod kernel_greeting;

#[cfg(test)]
mod greeting_tests {
    use super::kernel_greeting::*;

    #[test]
    fn count_starts_at_zero() {
        // (Test runs on host — module statics start fresh per process.)
        assert_eq!(count(), 0);
    }

    #[test]
    fn say_hello_increments_and_returns_new_value() {
        let n_before = count();
        let n = say_hello();
        assert_eq!(n, n_before + 1);
        assert_eq!(count(), n);
    }
}
```

Run with:

```sh
cargo test-host greeting_tests
```

#### Integration test (boot in QEMU)

Drop a smoke-test command into the CLI handler chain
([`src/kernel/cli.rs`](../../src/kernel/cli.rs)):

```rust
} else if name == b"greeting" {
    let n = crate::kernel::greeting::say_hello();
    write_bytes(uart, b"greeting #");
    write_dec_u32(uart, n);
    uart.write_byte(b'\r');
    uart.write_byte(b'\n');
}
```

Then `make run`, type `greeting`, observe the response and the audit
entry in `/var/log/audit.log`.

### 2.6 Realistic example: a temperature-sensor driver

A common case is wiring a new I²C device.  Skeleton:

```rust
//! src/kernel/temp_sensor.rs — TMP102 I²C temperature driver.

use core::sync::atomic::{AtomicI32, Ordering};

/// Last-read temperature × 100 (e.g. 2375 = 23.75°C).  Atomic so the
/// poll routine and reader can race without a lock.
static LAST_READING_C100: AtomicI32 = AtomicI32::new(i32::MIN);

const TMP102_I2C_ADDR: u8 = 0x48;

/// Poll the sensor over I²C, update LAST_READING.  Called by the
/// supervisor at the configured cadence.
pub fn poll() -> Result<(), &'static str> {
    let mut buf = [0u8; 2];
    crate::drivers::i2c::read(TMP102_I2C_ADDR, 0x00, &mut buf)
        .map_err(|_| "i2c-read")?;
    // TMP102: 12-bit signed, MSB-first, in 0.0625°C increments.
    let raw = ((buf[0] as i16) << 4) | ((buf[1] as i16) >> 4);
    let signed = if raw & 0x800 != 0 { raw | (-1i16 ^ 0xFFF) } else { raw };
    let c100 = (signed as i32) * 6250 / 1000;  // 0.0625 → ×100
    LAST_READING_C100.store(c100, Ordering::Release);
    Ok(())
}

/// Most-recent reading × 100, or `None` if never polled.
pub fn last_c100() -> Option<i32> {
    let v = LAST_READING_C100.load(Ordering::Acquire);
    if v == i32::MIN { None } else { Some(v) }
}
```

Add `pub mod temp_sensor;` to `mod.rs`, register a poll callback in
the supervisor, expose `nexusai_temp_last_c100() -> i32` to Python,
and ship a `_temp` module with `read()` returning a float.  Apps:

```python
import _temp
print(f"{_temp.read():.2f}°C")
```

---

## 3. Choosing between Python and Rust

| Question | Python sandbox app | Rust kernel module |
|----------|-------------------|--------------------|
| Cross-app reuse of code? | Yes — frozen module or `_agent` registry | Yes — every kernel module is global |
| Iteration speed? | Edit + run; no rebuild needed for SFTP-uploaded apps | Edit + rebuild + reboot |
| Hardware access (I²C, SPI, GPIO)? | Only what the shims expose (`machine.I2C` / `machine.SPI` on operator-enabled header buses, `_camera`, `_npaccel`, …) | Full |
| Custom protocol over TLS? | Use `_net` or `_webhook` | Implement directly in `kernel::tls` or as new module |
| Custom syscall? | No | Yes, in [`src/kernel/syscall.rs`](../../src/kernel/syscall.rs) |
| RBAC-gated operation? | Capability layer enforces; you `import` and call | Implement gates inline (see [§2.4](#24-rbac--audit-hooks)) |
| OTA-distributable? | Yes — `kernel::ota` already handles signed packs | No — kernel is a single signed image |
| Memory limit? | `sandbox_set_memory_limit_bytes` — typically 64–256 MiB per app | None (kernel-wide) |
| Test on host without QEMU? | Yes (stub the FFI modules) | Yes (`#[path]` include + `cargo test-host`) |

Default to Python.  Drop down to Rust only when Python can't reach
what you need.

---

## 4. Reference: kernel FFI

The full set of kernel-side FFI entry points is defined in
[`src/kernel/python.rs`](../../src/kernel/python.rs) `mod mp_ffi`.
There are 492 entries as of 2026-12-13 (327 on 2026-05-09).  Search for `pub unsafe extern
"C" fn nexusai_` to enumerate.

### Key entry-point families

| Family | What it covers |
|--------|---------------|
| `nexusai_uart_*` | UART read/write |
| `nexusai_fs_*` | File I/O (path-validated, audit-logged) |
| `nexusai_alloc_*` / `nexusai_free` | Heap + page-frame allocation |
| `nexusai_audit_*` | Append to the audit log |
| `nexusai_authenticate` / `nexusai_check_permission` / `nexusai_set_*` | Auth + RBAC |
| `nexusai_peer_pin_*` | Inbound peer-pin registry (Admin) |
| `nexusai_server_pin_*` | Outbound TLS server-pin registry (Admin) |
| `nexusai_set_baa_signed` / `nexusai_set_hipaa_mode` / `nexusai_hipaa_status` | HIPAA bootstrap |
| `nexusai_onnx_*` / `nexusai_npu_*` / `nexusai_np_*` | Inference + NumPy accel |
| `nexusai_camera_*` | Frame capture |
| `nexusai_gui_*` | Window manager + widgets |
| `nexusai_llm_*` | Inference (local + remote) |
| `nexusai_webhook_*` | Outbound HMAC-signed webhooks |
| `nexusai_crypto_*` | AES, HMAC, PBKDF2, CSPRNG |
| `nexusai_fhir_*` / `nexusai_hl7_*` / `nexusai_dicom_*` / `nexusai_ieee11073_*` | Medical-protocol helpers |
| `nexusai_smart_auth_*` | SMART-on-FHIR OAuth2 client |

### Conventions

- **Return:** `i32` where negative is errno-like (`-1` bad input,
  `-2` capability denied, `-3..` resource-specific) and non-negative
  is success or a count.
- **Strings:** passed as `(ptr, len)` pairs, never NUL-terminated.
- **Buffers:** caller-allocated; the kernel copies into them.  Length
  is always validated.
- **Audit:** every state-mutating FFI emits a `ConfigChange` (success)
  or `CapabilityDeny` (denial) entry.  The resource string comes from
  a finite static-string whitelist.
- **Ownership:** memory returned by FFI either points into kernel-
  static data (no free needed) or is allocated via `nexusai_alloc` and
  must be released with `nexusai_free`.

For a worked example of a complex FFI module, read the bottom of
[`src/kernel/python.rs`](../../src/kernel/python.rs) — the
`peer_pin` and `server_pin` admin paths show RBAC gating, audit
logging, and parameter validation in their full shape.

---

## See also

- [HANDBOOK.md](../../HANDBOOK.md) — top-level operator handbook
- [docs/security/AUDIT_TOOLING.md](../security/AUDIT_TOOLING.md) — internal audit toolkit (run after any non-trivial change)
- [docs/security/PRODUCTION_GATE_CHECKLIST.md](../security/PRODUCTION_GATE_CHECKLIST.md) — production-deployment gates
- [docs/medical-protocols.md](../medical-protocols.md) — medical-protocol helper deep-dive
- [docs/MGMT_CHANNELS.md](../MGMT_CHANNELS.md) — management-channel reference
- [README.md](../../README.md) — project overview
