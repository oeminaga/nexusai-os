# ICU monitor safety architecture: safety MCU + NexusAI host

**Status:** Draft for approval (2026-11-17, rev 2) · **Approach chosen:** option A (separate safety MCU)
**Evidence:** `docs/research/icu-monitor-real-time-architecture/report.md` and its notes in
`docs/research/icu-monitor-real-time-architecture/notes/` (five research tracks, 2026-11-17).
Items marked **TO VERIFY** come from manufacturer disclosures, standard rationale or
secondary sources because the standards' body clauses are paywalled; they must be checked
against purchased copies before they become requirements.

This is the system-level design. Each part in §8 gets its own spec and plan, in the order given.

## 1. Intent

NexusAI OS should be the platform for an **ICU bedside vital-signs monitor** that:

- acquires its own sensors (ECG with impedance respiration, SpO2, NIBP, temperature);
- raises the standard physiological and technical alarms that IEC 60601-1-8 and the
  particular standards require;
- runs on-device AI tools that raise **additional** alerts about patient deterioration.

Why: the operator wants NexusAI OS to be ready for ICU devices. A missed or late alarm can kill
a patient, so the alarm path must be provably independent of everything that can stall in a
large OS: the LLM, NPU bursts, GUI, network stack, SD I/O and OTA.

The device **monitors**; it does not deliver therapy (no ventilator or infusion control).

## 2. Goals, non-goals, anti-goals

**Goals**

- G1. Standard alarms (HR high/low, asystole, apnea, SpO2 low/high, NIBP limits, temperature
  limits, and technical alarms: lead-off, sensor-off, equipment failure, battery, display
  failure) work with the RK3588 host hung, rebooting, flooded or mid-OTA.
- G2. ECG heart-rate and asystole alarms sound within 10 s of the triggering event (the cap
  manufacturers disclose against IEC 60601-2-27, normative clause **TO VERIFY**). The time from
  alarm decided to tone/LED is in the tens of milliseconds.
- G3. No silent failure: every failure of either processor, the link, the speaker or power ends
  in an audible signal or a defined safe state.
- G4. The Class C scope shrinks to the safety MCU firmware (a few thousand lines). The **ICU
  monitor build** of NexusAI OS on the RK3588 targets **IEC 62304 Class B**, justified by
  hardware segregation (§5.3.5). That build leaves out the Class C imaging code (`medimg.rs`,
  `dicom.rs`, `_medimg`); other NexusAI images keep it and stay Class C.
- G7. The design builds on the existing NexusAI features instead of duplicating them (§5.7).
- G8. A **compromised** host (not only a faulty one) cannot silence, delay or reconfigure a
  standard alarm.
- G5. AI alerts are a separate advisory channel. They add information and never change the
  standard alarm system.
- G6. Release 1 (the monitor without AI alerts) is submittable as an ordinary multiparameter
  monitor. AI alerts follow in a separate submission.

**Non-goals**

- Making the NexusAI kernel preemptive or hard real-time. It keeps its cooperative scheduler and
  carries no alarm deadline.
- Therapy control, closed-loop anything.
- Central-station alarm delivery in release 1. HL7/11073/FHIR export stays an information
  system (DIS in IEC 60601-1-8 AMD2 terms), not part of the alarm system.
- AI alerts with alarm tones or alarm-priority colours in release 1.

**Anti-goals** (a failure even if everything "works")

- Any path by which host code, AI or the network can mute, delay, downgrade or reconfigure a
  standard alarm without an operator action confirmed by the MCU.
- A host failure that leaves stale but plausible numbers on screen with no alarm.
- The LLM deciding whether an alert exists.
- Alarm settings lost or reset by a host OTA (a recalled failure class).

## 3. Constraints

- **Standards:** IEC 60601-1, -1-2, -1-8 (Ed 2.2, 2006+A1:2012+A2:2020), IEC 60601-2-27:2011,
  IEC 80601-2-49:2018+A1:2024, IEC 80601-2-30:2018, ISO 80601-2-61:2026, ISO 80601-2-56,
  IEC 62304, ISO 14971.
- **From IEC 60601-1-8:**
  - IFU disclosure of delay statistics when the mean delay exceeds 5 s or the max exceeds 10 s.
  - Settings restored automatically after a power loss of 30 s or less.
  - Audible signal on alarm-system power failure for at least 120 s (rationale, **TO VERIFY**).
  - Auditory pulse durations: HIGH 75–200 ms, MEDIUM/LOW 125–250 ms.
  - Flash rates and burst patterns: **TO VERIFY**.
- **From IEC 80601-2-30 (NIBP):** cuff overpressure and over-time limits hold in single fault
  condition, so software on the pump-driving processor cannot be the only protection.
- **Regulatory:** any alert computed from monitor signals is a device function (FDA CDS
  guidance, Jan 2026). FDA has authorized no generative-AI device, and every cleared AI
  deterioration predicate is adjunctive only (Edwards HPI DEN160044, CLEWICU K200717, Rothman
  K172959, eCART K233253).
- **Hardware:** the RK3588 has no safety manual, no ECC on LPDDR4/5, and its three Cortex-M0s
  are Rockchip housekeeping cores. It is a non-safety host. Orange Pi 5B is development
  hardware only; production uses an RK3588J SoM at normal-mode operating points.
- **Codebase:** the kernel is one address space with a cooperative scheduler. The
  `smp-secondary-tasks` rule allows secondaries only the lock-free worker pattern (`par_slot`).
  The vitals pipeline exists: `vitals_bus.rs` (`Origin::{Sim, Device}`, `Quality`, stale
  detection), `vitals_sim.rs`, `vitals_trend.rs`, `vitals.rs`, and the `monitor <preset>` GUI
  screens. Today `vitals_bus` also computes limit violations for the alarm bar.

## 4. Approaches considered

| | Approach | Trade-off | Verdict |
|---|---|---|---|
| A | **Separate safety MCU** owns acquisition, standard alarms, alarm audio and LEDs; RK3588 is a supervised host | Second processor, firmware and link protocol; but hardware segregation is IEC 62304's own example, matches the GE/Philips multi-processor pattern, and isolates the alarm path from all host interference | **Chosen** |
| B | Real-time island on a reserved RK3588 core | One board; but shares L3, DRAM, interconnect, PMIC, clock and reset with LLM/NPU/GPU DMA (up to 14× slowdowns measured even with cache partitioning), MPAM probably absent (**TO VERIFY**), and the SoC has no safety documentation. Fails together with the host | Rejected; at most a bench stopgap |
| C | Make the whole kernel preemptive hard real-time | Bounds scheduling but not segregation, so the whole kernel stays Class C; years of retrofit across ~200 modules | Rejected |

## 5. Architecture

### 5.1 Block diagram

```
                  PATIENT (CF, defibrillation-proof applied parts)
  ECG 5/10-lead + resp     SpO2 probe      NIBP cuff        Temp probe
 ================== ISOLATED PATIENT ISLAND (2 MOPP) ======================
  ECG AFE (ADS1298R)    SpO2 OEM board   NIBP OEM module   Temp front end
  defib network,        (Masimo/Nonin)   + HW overpressure (TBD)
  lead-off                               switch -> dump valve
        | SPI               | UART          | UART              |
 ========= reinforced digital isolators + 2 MOPP medical DC-DC ============
 +----------------------------------------------------------------------+
 | SAFETY MCU (STM32H5, ECC flash/SRAM, ST X-CUBE-STL self-tests)       |
 | Rust, Ferrocene + RTIC, no alloc — IEC 62304 Class C                 |
 | acquisition -> detectors -> ALARM ENGINE -> audio + LEDs             |
 | settings + high-priority alarm log in FRAM                           |
 +---+-----------+-----------+------------------+-----------------------+
     | WDI       | audio     | LEDs             | safety link (SPI+DRDY)
  TPS3430     speaker w/    red/yellow/cyan     | AP_RESET, AP_PWR_EN
  window WDT  feedback +    + TRUSTED DISPLAY   |
     |        backup piezo  (small, MCU-driven) |
     |                      + CONFIRM and       |
     |                        AUDIO-PAUSE keys  |
     +----->  independent equipment-failure     |
              sounder (own gate, supercap)      |
 +----------------------------------------------------------------------+
 | HOST: RK3588J SoM, NexusAI OS — target Class B                       |
 | link service + alarm/numeric render path on a dedicated core         |
 | GUI/NXUI, LLM, NPU models, network, OTA, audit chain on the others   |
 | AI ADVISORY channel (locked NPU models; LLM explains only)           |
 +----------------------------------------------------------------------+
```

### 5.2 Responsibilities

| Function | Safety MCU (Class C) | NexusAI host (Class B) |
|---|---|---|
| Sensor acquisition, lead-off, sensor-off, low perfusion | Owns | Never touches sensors |
| HR/QRS, asystole, apnea, limit alarms, NIBP cycle supervision | Owns detection, priority, escalation, latching | Displays only |
| Alarm audio and alarm lights | Owns all, with speaker feedback self-test | No alarm tones; non-alarm UI sounds only, on a separate path |
| Alarm settings and presets | Authoritative copy in FRAM; validates ranges; restores after power loss | Edit UI; proposes changes |
| Audio pause / acknowledge | Hardware key wired to the MCU; enforces the pause time limit | May show the pause state; cannot pause on its own |
| Confirming a settings change | Shows the proposed value on its own trusted display; applies it only after the hardware CONFIRM key | Proposes; has no authority |
| Hard bounds on alarm settings | Enforces fixed clinical bounds compiled in from the signal catalog; some alarms (asystole, equipment failure) cannot be disabled | Cannot widen them |
| Waveforms, numerics, trends | Sends CRC-protected values | Renders, trends, echoes back what it rendered |
| High-priority alarm log | Minimal mandatory log in FRAM | Full log in the hash-chained audit trail |
| AI alerts | Logs receipt for traceability; does not annunciate in release 1 | Generates advisory alerts and shows their basis |
| Network, EHR export, central station | None | Owns; rate-limited, kept off the link-service core |
| Software update | Own signed image, verified by the MCU bootloader | NexusAI OTA A/B; may carry an MCU image but cannot install it without the MCU's own signature check |

### 5.3 Safety link protocol

Physical: SPI, host as bus master, MCU data-ready line. Treated as a **black channel**
(IEC 61784-3 practice; not mandated by the medical standards): both ends detect corruption,
repetition, wrong sequence, loss, unacceptable delay, insertion, masquerade and mis-addressing.

Frame fields: protocol version, message type, source ID, destination ID, 32-bit session ID
(random per boot of each side, so frames from before a reset are rejected), 32-bit monotonic
sequence number, MCU timestamp, payload length, payload, CRC-32 (independent of any SPI hardware
CRC; polynomial chosen for the maximum frame length).

| Message | Direction | Rate (design value) | Purpose |
|---|---|---|---|
| `ALARM_STATE` | MCU→host | on change + every 250 ms | Active alarms: id, priority, latched/ack/paused, onset time |
| `NUMERICS` | MCU→host | 1 Hz + on change | Values, quality, units, per-block display token (CRC) |
| `WAVE` | MCU→host | ~40 ms blocks | ECG (8 ch × 500 SPS × 24 bit ≈ 12 kB/s), pleth, resp |
| `TECH_STATUS` | MCU→host | on change | Lead-off, sensor-off, module faults, battery, self-test |
| `SETTINGS_ECHO` | MCU→host | on request/change | MCU's authoritative settings, plus any staged change and its outcome (applied, rejected, timed out) |
| `HEARTBEAT` | host→MCU | 100 ms | Host alive, last `ALARM_STATE` seq rendered, display-token echo |
| `SETTINGS_PROPOSE` | host→MCU | operator action | Stages a change. MCU validates against hard bounds, shows it on the trusted display, applies only on the hardware CONFIRM key |
| `AI_ADVISORY` | host→MCU | event | Logged only; never enters the alarm engine in release 1 |
| `TIME_SYNC` | host→MCU | 1/min | Wall-clock offset for logs; alarm timing uses the MCU clock only |

Rates and timeouts are design proposals. They are justified in the risk file and verified under
maximum host load.

**Authentication (compromised host in scope).** Every frame also carries a 128-bit tag
(HMAC-SHA-256, truncated) under a per-session key. The session key is derived (HKDF) at the link
handshake from a device-unique key, provisioned into the MCU at manufacturing and held on the
host by the existing `keystore`, plus both session IDs. The CRC stays, so the random-fault
argument does not depend on key state. The handshake also exchanges protocol version, MCU
firmware version and hash, and the digest of the signal catalog both sides were built from; a
mismatch is a technical alarm.

The tag stops insertion and masquerade by anything else on the bus. It does **not** stop a
compromised host, which holds the host-side key. Protection against a compromised host comes
from giving host messages no authority:

- No host message can pause audio, acknowledge, or apply a setting. `PAUSE_REQUEST` is dropped
  from the protocol; pause is the hardware key only.
- `SETTINGS_PROPOSE` only stages a change. The MCU shows the staged value on its own trusted
  display, and applies it only when the operator presses the hardware CONFIRM key within a
  timeout. `SETTINGS_CONFIRM` from the host is dropped from the protocol.
- The MCU enforces the hard bounds above regardless of what is proposed.
- A compromised host can still blank or falsify its own screen. Blanking is detected (heartbeat,
  display token). Falsifying is bounded by the trusted display, which always shows HR, SpO2 and
  the highest active alarm category.

### 5.4 Failure behaviour

| Fault | Detection | Behaviour |
|---|---|---|
| Host hang, GUI freeze, kernel panic | Heartbeat missing > ~500 ms, or rendered seq / display token stale | MCU marks the display untrusted; at ~2 s raises technical alarm "display failure" on its own audio/LEDs and keeps annunciating physiological alarms; after a disclosed timeout asserts AP_RESET |
| Wrong numbers on screen | Echoed display token ≠ sent token | Technical alarm. Pixel corruption after the echo point is a residual risk (§9) |
| Link corruption or loss | CRC, sequence, session failure; timeout | Frame discarded; MCU alarms continue; technical alarm above an error-rate threshold |
| MCU hang | TPS3430 window violation; host sees MCU silence | Watchdog resets the MCU and latches the independent sounder via its own gate; host shows "MONITORING UNAVAILABLE" |
| Speaker failure | Audio feedback at start-up and periodically | Technical alarm; backup piezo takes over |
| Mains loss | Supply monitor | Battery continues; low-battery technical alarm; supercap sounder ≥ 120 s on total loss (**TO VERIFY**); settings restored after power loss of 30 s or less |
| NIBP overpressure / overtime | Hardware pressure switch + MCU timer | Hardware dump valve, no software involved |
| Network overload | Host rate limiting | No effect on the MCU or on the link-service core |
| Host OTA / reboot | Session ID change | MCU keeps monitoring and alarming; settings live on the MCU, so updates cannot reset them |
| Compromised host forges link messages | Not detectable by tag (host holds the key) | No effect on alarms: host messages cannot pause, acknowledge or apply settings; staged changes need the hardware CONFIRM key against the trusted display; hard bounds hold |
| Host and MCU built from different signal catalogs | Catalog digest mismatch at handshake | Technical alarm; MCU alarms continue on its own table; host shows values but marks the screen degraded |

### 5.5 AI alert rules

1. AI never suppresses, delays, re-prioritises or mutes a standard alarm. No host message can
   change MCU alarm logic.
2. Alerts come from **locked NPU models** with characterised sensitivity, PPV and alerts per
   patient-day. Updates go through a PCCP, delivered over the OTA path.
3. The LLM only phrases or explains an alert a validated model has already raised. Displayed
   text stays faithful to the structured alert, so an LLM failure cannot change clinical content.
4. Every alert shows its basis (the contributing vitals and trends).
5. Release 1 has no AI alerts on screen. The models run in **shadow mode**, logged but not shown,
   until a clinical study supports display.
6. When shown, AI alerts are visual-only advisories in a distinct tier, with no alarm-priority
   colour or tone, so they cannot be mistaken for IEC 60601-1-8 alarm signals.
7. Promoting AI into the MCU's priority alarm channel is a later, separately submitted decision.
8. Every AI output, a hash of its inputs and the model version go to the hash-chained audit log
   (maps to EU AI Act Art. 12 logging).

### 5.6 What changes in NexusAI OS

- **New `Origin::Device` producer:** a safety-link service feeds `vitals_bus` from MCU
  `NUMERICS`/`WAVE`/`TECH_STATUS` frames, replacing `vitals_sim` on real hardware. The simulator
  stays for demos and tests, and the footer keeps showing `SIMULATED` for it.
- **Alarm bar from `ALARM_STATE` only** when the source is the MCU. The host-side limit
  evaluation in `vitals_bus` stays only for `Origin::Sim` and is labelled non-clinical. The host
  never decides that an alarm exists.
- **Dedicated core** for the link service and the alarm/numeric render path, built on the
  existing lock-free secondary-core worker pattern. This is for availability (no nuisance
  display-failure alarms under LLM load), not a safety claim.
- **Settings UI** (`medical_settings.rs`) becomes a client of the propose/echo protocol and
  prompts the operator to press CONFIRM on the device. The MCU's FRAM copy is authoritative.
- **Audit:** link events, settings changes, MCU resets and AI outputs become audited rows in the
  existing hash chain.
- **Compliance docs:** `IEC62304_SOFTWARE_CLASSIFICATION.md` §5/§7 gains the hardware
  segregation argument; `RISK_FILE_14971.md` gains the hazards in §5.4.

### 5.7 How this builds on existing NexusAI features

Nothing below is replaced. Each existing feature gets a defined role, and the new code is the
link, the MCU firmware and the glue.

| Existing feature | Role in the monitor | Change needed |
|---|---|---|
| `vitals_bus` (`Origin`, `Quality`, stale detection), `vitals.rs` beds | The host-side live data model. MCU frames become the `Origin::Device` producer | Add the producer; alarm bar reads `ALARM_STATE` for device origin |
| `vitals_sim` + `.agents/nexusai/medical/scenarios/` | Demo mode, and the stimulus for the MCU emulator: the same scenarios drive the real alarm-engine code built for the host, so QEMU tests and demos use one deterministic stream | Scenario player feeding the emulator |
| `vitals_trend` (24 h, 1 sample / 5 s), `vitals_events` | Trend screens, and the input window for the AI models | None for trends; AI reads it read-only |
| `signals.json`, `units.json`, `medical_catalog`, `medical_units` | **Single source of truth for signals, units, default limits and hard bounds.** The MCU's table is generated from the same files at build time; the digest is checked at handshake | Add hard-bound fields; build step that generates the MCU table |
| Monitor presets, NXUI screens, `medical_route`, `gui_templates` | The clinical screens, now showing live data. `icu_bedside` is the release-1 screen | Screens draw MCU-supplied strings verbatim for device origin |
| `medical_policy` (refuses screens that widen limits or drop required readings) | Stays the gate for human- and AI-authored screens | New rules for device origin: alarm bar and required numerics must be present and bound to the MCU stream |
| `medical_settings`, `config` verb, settings window | The settings UI | Alarm keys become proposals to the MCU; display keys unchanged |
| `user_store`, `rbac`, step-up sign-in | Who may propose alarm settings (Clinician/Admin), before the hardware confirm | Permission check on propose |
| `audit` hash chain (actions up to 35) | Full alarm, settings, link and AI history. After a host reboot the MCU's FRAM log is reconciled into the chain | New action 36 `SafetyLink`; reconciliation |
| `keystore`, `key_hierarchy`, `KEY_CEREMONY.md` | Holds the host side of the link key | Provisioning step for the device-unique key |
| `attestation` | Boot measurement includes the MCU firmware version and hash from the handshake | Extend the measurement |
| `ota` A/B, signed artifacts, rollback guard | Carries the MCU image as a signed component; the MCU bootloader verifies it itself. A host update never interrupts alarms | MCU component in the manifest; staged MCU update flow |
| Kernel hardware watchdog, panic path | Stay as the host's own recovery | MCU adds AP_RESET as an outside supervisor |
| `svc` bounded-latency service pump, `firewall` | Keep listeners responsive; rate-limit the network | Link service stays off this path, on its own core |
| `hw_bus_policy` (kernel buses closed) | The link SPI bus is a kernel bus, closed to apps and operators | One table entry |
| `fhir`, `hl7`/`mllp`, `ieee11073` | Export of real observations from the bus, as an information system (DIS), never an alarm path | Observations sourced from device-origin readings, with quality flags |
| `rec`, USB MTP export | Recording and export of waveforms and alarm history | Recording source from the bus |
| `nxgraph` + `nxgraph_npu`, `nn.NxModel`, `nxgraph_quant_report.py` | Runtime and characterisation tooling for the **locked AI alert models** | Model packaging with version and hash for the audit row |
| LLM runtime, `prompt_cache`, prompts under `.agents/nexusai/prompts/` | Explains an alert a model already raised; prompt is data | New explanation prompt; output checked against the structured alert |
| Agent control plane, `tool_registry` deny list, autonomy modes | Agents may read vitals and draft screens. They can never reach the link | Link verbs are not tools; deny-list entry as defence in depth |
| MicroPython and Wasm apps (sandbox, capabilities) | Dashboards and research apps over read-only vitals | Read-only vitals capability; no link access |
| TTS, UI sounds | Non-alarm audio only, on a path physically separate from the alarm speaker | Document the rule; no code path to the alarm speaker exists |
| `central_station`, remote beds | Remote view over the network, labelled as information only | Label; not part of the alarm system in release 1 |

**Build variant.** A new feature bundle `icu-monitor` = `safety-link` + `fhir-r4` + `hl7-v2` +
`mllp` + `ieee-11073`, without `dicom`. `medimg` gains its own feature gate (on in the other
bundles, off here). Image target `image-orangepi-5b-icu` for the bench.

## 6. Decided by the operator

- Monitoring only, with AI tools that fire alerts (2026-11-17).
- The device reads its own sensors (2026-11-17).
- Option A, separate safety MCU (2026-11-17).
- The ICU monitor build leaves out the medical-imaging code, so the host can target Class B
  (2026-11-17).
- Design against a compromised host, not only a faulty one (2026-11-17).
- The design must complement the existing NexusAI features (2026-11-17); see §5.7.

## 7. Calls made in this design (correct any)

- NexusAI OS stays the host OS, targeting Class B. Not a hardened Linux.
- Safety MCU: STM32H5 (single core) plus an external window watchdog, rather than a lockstep
  part (TMS570, AURIX). Rationale: best Rust ecosystem and a certified self-test library. A
  lockstep part stays the fallback if the risk analysis demands it.
- MCU firmware in Rust on Ferrocene with RTIC (static, no allocation). Fallback: SAFERTOS or
  embOS-Safe with C, if the Rust certification argument fails.
- One shared `no_std` protocol crate (frame codec, CRC, sequence/session checks, message types)
  used by both the MCU firmware and the NexusAI kernel, host-tested like the existing pure leaves.
- Alarm detection logic lives **only** on the MCU. The host never runs a second copy that could
  disagree.
- **The MCU drives a small trusted display** (HR, SpO2, highest alarm category, and the staged
  value during a settings confirm) next to the hardware CONFIRM and AUDIO-PAUSE keys. This follows
  from the compromised-host decision: a confirmation is only meaningful if the operator reads the
  value from a screen the host cannot falsify. It also closes the display trust gap that was an
  open risk. It adds a part to the hardware.
- Link authentication uses HMAC-SHA-256 in software on the MCU, so the choice of MCU does not
  depend on a hardware crypto unit.
- Release 1 scope: adult ICU; ECG + impedance respiration, SpO2, NIBP, temperature; US 510(k)
  first.
- Bench prototype hardware: Orange Pi 5B + Nucleo-H563ZI + TI ADS1298ECGFE-PDK + an OEM SpO2 eval
  kit + a patient simulator.
- Central-station link deferred; export remains DIS.
- MCU sources live in a new top-level `safety_mcu/` crate, excluded from the kernel workspace
  (like `boot/rk3588-skeleton/`). The shared protocol crate lives at `crates/nxsafe-link/`.
- **Shared crate rules:** one codebase, developed under the Class C process; `#![no_std]`, no
  `alloc`, no `unsafe`, `core` only (staying within Ferrocene's certified `core` subset where it
  can). It must build on both the Ferrocene release chosen in sub-project 1 and the kernel's
  pinned rustc 1.95. The kernel takes it as a path dependency; host tests and a fuzz target cover
  it like the existing pure leaves.
- **Display token:** the MCU sends display-ready strings for numerics and alarm text (value
  already in the selected unit and formatted, label, alarm message). The host draws them
  verbatim, with no unit conversion or character substitution. The token is a CRC over the exact
  strings the host handed to the renderer, computed after layout, and states how many alarm
  entries fitted on screen. Unit conversion and formatting therefore move to the MCU (in the
  shared crate). Waveforms are excluded from the token; a frozen waveform is caught by the
  rendered-sequence check.
- **Threading:** the secondary core runs only SPI transfers, frame decode/encode and heartbeat
  transmission, through lock-free, heap-free slots (the `par_slot` pattern, within the SP1 rule).
  All drawing stays on core 0. Core 0 writes the rendered sequence and display token after each
  frame it draws, and the heartbeat carries those, so a heartbeat attests that core 0 drew.
  `qemu-hvf` builds are single-core, so the multi-core path is tested under TCG `smp=8`, like
  the existing pool harnesses.
- **Settings split:** alarm limits, alarm priorities and delays, pause duration, minimum alarm
  volume and units move to the MCU (authoritative in FRAM). Display options and the preset
  library stay on the host; applying a preset stages its alarm values on the MCU, which lists
  them on the trusted display for one hardware confirm. With no MCU attached (simulator),
  settings behave as today and the screen keeps showing `SIMULATED`. An MCU rejection or a
  confirm timeout is shown to the operator and audited.
- **Bench scope (sub-project 2):** ECG + impedance respiration first, SpO2 second. NIBP and
  temperature payloads are defined in sub-project 1 so the protocol is complete, but their
  hardware (including the NIBP dump valve) arrives in sub-project 6.
- **Transport:** the link service sits behind a transport trait. On the board it owns a
  kernel-reserved SPI bus plus DRDY, AP_RESET and AP_PWR_EN GPIOs, never one of the
  operator-enabled header buses; pins are chosen in sub-project 3. In QEMU it runs over a serial
  port to an MCU emulator built from the real MCU alarm-engine code compiled for the host, so the
  test exercises the same logic as the device.

## 8. Sub-projects, in order

Each gets its own spec and plan.

1. **Safety link protocol + shared crate**: frame codec, CRC, session-key handshake and frame tag,
   signal-table generator from `signals.json`, session/sequence/timeout state
   machines for both ends, message types, host tests and a fuzz target. Pure software; no hardware
   needed.
2. **MCU firmware, bench stage**: acquisition from the ADS1298 EVM, QRS/HR and asystole detector,
   limit alarms, alarm engine (priority, latching, escalation, pause), audio/LED drivers, trusted
   display and CONFIRM/AUDIO-PAUSE keys, FRAM settings, watchdog, link endpoint. Validated against a patient simulator.
3. **NexusAI host integration**: link service on a dedicated core, `Origin::Device` producer, alarm
   bar from `ALARM_STATE`, settings confirm flow, heartbeat with display token, audit rows, and a
   QEMU test with an MCU emulator on a serial or virtio port.
4. **Fault-injection and timing harness**: kill or hang the host, corrupt or replay frames, hang
   the MCU, while LLM + NPU + GUI + network flood run. Produces the alarm-delay distributions the
   IFU must disclose.
5. **AI advisory channel**: shadow-mode NPU models, audit logging, LLM explanation of structured
   alerts. Display stays off until evidence supports it.
6. **Engineering prototype hardware and compliance**: custom carrier with RK3588J SoM, isolated
   patient island, defibrillation protection, battery and supercap, hardware NIBP protection;
   classification and risk-file updates; purchase the standards and resolve every TO VERIFY.

## 9. Left to the builder and open risks

- Exact timeouts, rates and CRC polynomial, justified in the risk file.
- **Residual display risk:** the echo proves the host rendered the right values, not that the
  right pixels reached the panel. The trusted display bounds this for HR, SpO2 and alarm
  category; other numerics and waveforms on the main screen remain host-trust. The risk file
  must state this.
- Size and type of the trusted display, and how a multi-value preset is reviewed on it.
- Key provisioning at manufacturing and key replacement when a host board or MCU board is
  swapped in service.
- Temperature front end and ISO 80601-2-56 requirements were not researched.
- Rust on a Class C medical MCU is first-of-kind publicly. Ferrocene is qualified for IEC 62304
  Class C, but its certified `core` subset covers IEC 61508/ISO 26262 only.
- RK3588 supply: Rockchip has stepped back from direct board supply; pick a SoM vendor with a
  written PCN/EOL policy.
- Usability engineering (IEC 62366) was not researched; alarm-pause recalls show it matters.
