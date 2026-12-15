# Branding completion — wire the OS through `branding::*` (Nabd OS / DigiCyst)

**Date:** 2026-06-06
**Status:** Design — pending implementation plan
**Supersedes:** the earlier "greenfield rename to Nabd" framing in this file. A
codebase review (2026-06-06) found a **working branding subsystem already exists**;
this spec corrects scope to *finish wiring it* plus a small internal rename.

## Summary

The OS already has a **build-time branding subsystem** that is already configured
for the product **DigiCyst**:

- [branding.yaml](../../../branding.yaml) (product config) →
  [build.rs::generate_branding()](../../../build.rs) (serde_yaml) →
  `$OUT_DIR/branding_generated.rs` → [src/kernel/branding.rs](../../../src/kernel/branding.rs)
  (`include!`). Constants: `DEVICE_NAME`, `DISPLAY_NAME`, `VERSION`,
  `BOOT_WORDMARK`, `BOOT_COMPANY`, `LOG_PREFIX`, `SSH_BANNER`, `HTTP_SERVER_ID`,
  `MANUFACTURER`, `MODEL`, `DEVICE_ID`, `SERIAL_NUMBER`, `FIRMWARE_VERSION`, …

So the work is **not** a greenfield rename. It is three things:

1. **Close the gaps** — route the ~31 display strings, the GL strings, the 299
   `"nexusai:"` console-log prefixes, and the external device-identity strings
   (FHIR/HL7/uname/Python HTTP) that still **hardcode** the old brand through the
   existing `branding::*` constants.
2. **Add a two-level identity** — introduce one new branding field
   `os_name = "Nabd OS"` so the *platform* (Nabd OS) is distinct from the
   *product/device* (DigiCyst). OS-level strings use `OS_NAME`; product/medical
   identity uses the existing DigiCyst fields.
3. **Rename internal names in lockstep** — crate/binary `nexusai`→`nabd` and the
   FDE env vars `NEXUSAI_FS_*`→`NABD_FS_*`, atomically.

## Goals

1. No user-visible or externally-reported string hardcodes "NexusAI" — every
   such string reads from `branding::*`.
2. Platform vs product identity is explicit and consistent (Nabd OS runs DigiCyst).
3. Internal rename is complete and atomic (no FDE KDF drift, no link errors).
4. The build/test pipeline stays green; nothing in state/ABI/wire-protocol breaks.

## Decisions (settled with the user, 2026-06-06)

- **Two-level:** add `os_name = "Nabd OS"`. OS-level → `OS_NAME`; product/medical
  → DigiCyst fields.
- **Internal rename in lockstep:** binary `nexusai`→`nabd` **and** env vars
  `NEXUSAI_FS_*`→`NABD_FS_*`. FFI symbol prefix `nexusai_*` is **kept** (separate
  optional pass).

## Part 1 — Add the platform identity field

- `branding.yaml`: add `os_name: "Nabd OS"` (with a short `os_short: "Nabd"` if
  needed for compact surfaces).
- `build.rs`: add `os_name` (and optional `os_short`) to the `Branding` struct
  and emit `pub const OS_NAME: &str` / `OS_SHORT` in `branding_generated.rs`.
- Consume via `crate::kernel::branding::OS_NAME`.

## Part 2 — Close the hardcoded-brand gaps

Routing rule:

- **OS-level / platform strings → `branding::OS_NAME`** ("Nabd OS"):
  boot CLI banner [cli.rs:31054](../../../src/kernel/cli.rs#L31054), framebuffer
  title [agent_ui.rs:621](../../../src/kernel/agent_ui.rs#L621), GL vendor/version
  [gles2.rs:3238-3240](../../../src/kernel/gles2.rs#L3238), pip/python banners
  [cli.rs:17161/17193/17740](../../../src/kernel/cli.rs#L17161), htop/watch headers
  [cli.rs:29836/29997](../../../src/kernel/cli.rs#L29836), uname
  [cli.rs:30775/30778](../../../src/kernel/cli.rs#L30775), OMOP DDL comment
  [omop.rs:2374](../../../src/kernel/omop.rs#L2374), the boot-logo doc comment
  [vga.rs:1691](../../../src/drivers/vga.rs#L1691).
- **Product / device / medical identity → DigiCyst fields** (`DEVICE_NAME`,
  `DISPLAY_NAME`, `MANUFACTURER`, `MODEL`, `HTTP_SERVER_ID`):
  - FHIR device identity [fhir.rs:749-756](../../../src/kernel/fhir.rs#L749) and the
    duplicated `DD_FIELD_TABLE` literals [fhir.rs:775-779](../../../src/kernel/fhir.rs#L775)
    → `MANUFACTURER` / `MODEL` / `DEVICE_NAME` (fhir.rs must import `branding`).
    *Externally served at `/fhir/DeviceDefinition` + FHIR GraphQL — verify the
    JSON still validates after substitution.*
  - HL7 `sending_app` [cli.rs:9141](../../../src/kernel/cli.rs#L9141) /
    [cli.rs:24524](../../../src/kernel/cli.rs#L24524) → `DEVICE_NAME` (MSH-3, sent
    to receiving EHRs).
  - Agent dashboard / config / app titles
    [cli.rs:7682/25370](../../../src/kernel/cli.rs#L7682) and GUI app titles →
    `DEVICE_NAME` / `DISPLAY_NAME`.
- **Console log prefixes (299) → `branding::LOG_PREFIX`** ("digicyst" per config):
  [main.rs](../../../src/main.rs) (249), plus `virtio_input.rs`, `pci.rs`,
  `vga.rs`, `bmp.rs`, `cpufeatures.rs`, `crypto.rs`, `dhcp.rs`, `fs.rs`,
  `power.rs`, `video.rs`, `vm.rs`, `display_virtio_gpu.rs`, `agent_control.rs`.
  Because a runtime `&'static str` const cannot be `concat!`'d into a literal,
  introduce a small **log helper/macro** (e.g. `blog!(uart, "msg")` that writes
  `LOG_PREFIX` + `": "` + msg) and convert the call sites.
  **Exception — do NOT route these through the helper:** the supervisor action
  codes `"nexusai:_supervisor_*"` (Part 4 carve-out).
- **MicroPython frozen Python** ([server.py:98/207](../../../micropython_port/server.py#L98),
  [gl.py:211-213](../../../micropython_port/gl.py#L211),
  [gui.py:4845](../../../micropython_port/gui.py#L4845),
  `agent_os.py`, demos): Python can't see Rust consts. Either expose the needed
  values via the `_os`/an FFI getter, or hardcode to the DigiCyst values to match
  the kernel (server.py currently contradicts the kernel `HTTP_SERVER_ID`). Pick
  the FFI-getter approach where a value already exists in branding (HTTP id),
  else literal.

## Part 3 — Internal rename in lockstep

### 3a. Binary / crate `nexusai` → `nabd`

- [Cargo.toml:2](../../../Cargo.toml#L2) `[package] name`, [Cargo.toml:222](../../../Cargo.toml#L222)
  `[[bin]] name` → `"nabd"`. (No Rust imports the crate by name; implicit lib
  name follows; safe.)
- Centralize via a Makefile `KERNEL_BIN := nabd` variable; update ELF paths
  [Makefile:1](../../../Makefile#L1), `:213`, `:256` and
  [.github/workflows/release.yml:50](../../../.github/workflows/release.yml#L50)
  to use it.
- Dev-fetch user-agent [Makefile:1426](../../../Makefile#L1426) `nexusai-os/0.1`
  → `nabd-os/0.1` (or DigiCyst — minor, choose one).
- **Optional** (not required): rename `micropython_port/nexusai_mp.c` →
  `nabd_mp.c` (build-only refs at micropython_port/Makefile:79/86/97 + CODEOWNERS).
  The C **file** can move; the `nexusai_*` **symbols inside stay** (carve-out).

### 3b. FDE env vars `NEXUSAI_FS_*` → `NABD_FS_*` (atomic)

All three names — `NEXUSAI_FS_ENCRYPTION_OVERRIDE`,
`NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY`, `NEXUSAI_FS_KEY_SEED_PATH` — renamed
together in **every** site:

- [build.rs:127-139](../../../build.rs#L127) (rerun-if-env-changed + parse).
- `tools/stage_nexusai_fs_image.py:247/255/259/274` (derives the **same FDE key**;
  must change in lockstep — this is the documented KDF-drift footgun).
- Makefile — 14 set-sites (1140-1141, 1696-1705, 1978-1983, 2080-2081, 3547-3548).
- Docs: README.md:172-177, branding.yaml:219 comment, the dated plan doc.
- **Optional** consistency: rename the tool file
  `tools/stage_nexusai_fs_image.py` → `stage_nabd_fs_image.py` (Makefile refs at
  1706/1984/2011).

> Risk control: 3b is one atomic commit; verify `make run-llm-*` still mounts the
> encrypted FS afterward (proves no KDF drift).

## Part 4 — Carve-outs (MUST NOT change)

Verified internal / wire-protocol identifiers — renaming breaks linkage, saved
state, classifier matching, or external contracts:

- **FFI C-ABI symbols** `nexusai_*` — 368 in [python.rs](../../../src/kernel/python.rs)
  + `ai_memory.rs`, 272 in [nexusai_mp.c](../../../micropython_port/nexusai_mp.c).
- **KV/config key namespaces** `nexusos_agent.config.*` / `.plugin.*` / `.skill.*`
  / `.memory.*` / `.channel.*` ([cli.rs:22156+](../../../src/kernel/cli.rs#L22156)),
  `build_nexusos_agent_memory_key_*`, `NEXUSOS_AGENT_MEMORY_KEY_MAX` — matched
  bytes; `.memory.*` routes to **persisted/encrypted** `ai_memory`.
- **Supervisor action codes** `"nexusai:_supervisor_*"`
  [agent_control.rs:2185-2187](../../../src/kernel/agent_control.rs#L2185) —
  `starts_with` classifier keys feeding the security state machine (NOT log text).
- **gRPC proto package paths** `nexusai.device.v1.*`, `nexusai.audit.v1.*`, …
  [grpc.rs:564-602](../../../src/kernel/grpc.rs#L564) — HTTP/2 `:path` wire contract.
- **TLS certificate identity** — comes from provisioned PEMs; no hardcoded brand.
- **State/image paths** `.state/nexusai-*.img`, `nexusai-virtio-blk.img`,
  `nexusai-ops/`, `.nexusai-state` — persisted/boot-media names.

## Verification

- `cargo check` clean; `cargo test-host` green.
- `make` builds at `target/.../nabd`; `make run` boots showing DigiCyst with the
  **Nabd OS** platform identity; console logs use the configured `LOG_PREFIX`.
- `BRAND`-free re-point test: change `branding.yaml` `device_name`/`os_name`,
  rebuild → all wired surfaces change together (proves no residual hardcoding).
- `make run-llm-*` mounts the encrypted FS after the env-var rename (no KDF drift).
- gRPC client still reaches `nexusai.device.v1.*`; FHIR `/fhir/DeviceDefinition`
  JSON still validates; uname/HL7 report DigiCyst/Nabd values.
- `git grep -i "NexusAI"` returns only carve-out identifiers + intentional history.

## Risks & mitigations

| Risk | Mitigation |
|---|---|
| Env-var rename drifts FDE key → FS won't mount | Atomic edit across build.rs + stager + Makefile; `make run-llm-*` mount test |
| Log-prefix sweep touches the supervisor action codes | Explicit exclusion; action codes are `starts_with`-matched, not `LOG_PREFIX` |
| FHIR/HL7 JSON breaks external interop | Substitute via branding consts only; re-validate served payloads |
| Python can't read Rust consts | FFI getter for HTTP id; else literal matching DigiCyst |
| Blind grep-replace hits FFI symbols / proto paths / KV keys | Carve-out list in Part 4; replace by site, not by sed |

## Follow-ups (optional, separate)

- FFI prefix rename `nexusai_*`→`nabd_*` (lockstep Rust+C + regenerate headers).
- KV/config namespace rename `nexusos_agent.*` with backward-compatible reads.
- State/image-path migration with back-compat.
- Docs brand sweep (README + docs/**, brand-aware, preserving carve-out tokens).
