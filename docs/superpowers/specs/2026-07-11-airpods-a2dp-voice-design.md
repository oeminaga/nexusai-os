# LLM Voice Output Through AirPods — Design

**Date:** 2026-07-11
**Target:** Orange Pi 5B (RK3588S), AP6275P WiFi/BT combo, UART4 HCI transport
**Goal:** `say "<text>"` (and LLM responses) rendered by on-device neural TTS and
streamed to Apple AirPods over Classic Bluetooth A2DP.

## Context

The OS today has:

- `src/drivers/bluetooth_hci.rs` — a BLE-only HCI driver (advertise/scan). No
  connections, no Classic BT, no firmware download. Its UART register map is
  PL011-style, which does not match RK3588's DesignWare 8250-compatible UARTs,
  so the transport has never worked on silicon.
- `src/drivers/audio_es8316.rs` — a working codec driver with
  `write_samples()`, play/stop, and volume control (headphone jack).
- An NPU/CPU LLM inference runtime (see `src/drivers/npu.rs`, recent
  perf(llm) commits) but no TTS of any kind.
- An Armbian image in the repo root
  (`Armbian_community_26.2.0-trunk.904_Orangepi5b_*.img.xz`) from which the
  AP6275P Bluetooth patchram firmware (`.hcd`) can be extracted.

AirPods stream audio over Classic Bluetooth (BR/EDR) A2DP only — BLE is not an
audio path for them. The missing stack is therefore: controller firmware
download, Classic HCI (inquiry/paging/SSP pairing), L2CAP, minimal SDP, AVDTP,
an SBC encoder, and a TTS engine to produce the PCM in the first place.

## Architecture

Two tracks meeting at a single interface — a PCM sample stream:

```
LLM text ─→ TTS (VITS on inference runtime) ─→ PCM ─→ PcmSink
                                                        ├── JackSink   (ES8316, exists)
                                                        └── A2dpSink   (SBC → AVDTP → AirPods)
```

`PcmSink` is a small trait (write samples, start, stop, sample-rate query).
The voice side never knows which sink is active; the CLI selects it.

## Milestone 1 — Voice path, wired

**Deliverable:** `say "<text>"` produces intelligible speech from the
headphone jack.

- Port a Piper-style VITS TTS model (~20–60 MB) to the existing inference
  runtime, following the same bring-up pattern used for the LLM.
- Text front-end: embedded pronunciation lexicon + letter-to-sound fallback
  rules. A full espeak-ng phonemizer port is explicitly out of scope for v1;
  imperfect pronunciation of rare words is acceptable.
- Output PCM (22.05 or 44.1 kHz mono, upmixed/resampled as needed) feeds
  `JackSink` backed by the existing ES8316 driver.
- New module: `src/kernel/tts.rs` (front-end + runtime glue),
  `src/kernel/pcm_sink.rs` (trait + JackSink).

## Milestone 2 — Classic Bluetooth bring-up (pair, no audio)

**Deliverable:** `bt status` shows the AirPods paired with a held ACL link,
surviving reboot (link key persisted).

1. **Transport rewrite.** Replace the PL011 register map in
   `bluetooth_hci.rs` with the DW-8250 map used by RK3588 UART4
   (0xFEB5_0000), including RTS/CTS auto flow control (required for H4 at
   high baud) and the CRU clock/reset setup via `cru_rk3588.rs`.
2. **Firmware download.** Extract the AP6275P `.hcd` blob from the Armbian
   image; store on eMMC. Implement the Broadcom patchram sequence:
   HCI Reset → Download Minidriver (VSC 0xFC2E) → Write_RAM chunks
   (VSC 0xFC4C) → Launch_RAM (VSC 0xFC4E) → vendor Update Baud Rate
   (VSC 0xFC18) to 1.5 Mbps → Reset → Read Local Version to confirm.
3. **Classic HCI.** Inquiry with EIR parsing (AirPods advertise their name in
   EIR), Remote Name Request, Create Connection (paging), Secure Simple
   Pairing in "just works" mode (IO capability NoInputNoOutput),
   authentication + encryption enable.
4. **Link-key store.** Persist BD_ADDR → link key on eMMC so subsequent
   boots reconnect without re-pairing.

New/changed: `bluetooth_hci.rs` grows a Classic side or splits into
`bt_transport.rs` / `bt_hci.rs`; new `bt_store.rs` for link keys.

## Milestone 3 — A2DP streaming

**Deliverable:** `say "<text>"` heard in the AirPods.

- **L2CAP (minimal):** signaling channel; connect/configure/disconnect for
  PSM 0x0001 (SDP) and PSM 0x0019 (AVDTP). Basic mode only, MTU negotiation.
- **SDP client (minimal):** one ServiceSearchAttribute request to confirm the
  AudioSink record; not a general SDP implementation.
- **AVDTP:** initiator state machine — discover → get capabilities →
  set configuration → open → start; media channel on a second L2CAP channel.
- **SBC encoder** (pure Rust, no_std): 44.1 kHz joint stereo, blocks 16,
  subbands 8, loudness allocation, bitpool ≤ 53 (A2DP high-quality default).
- **Media path:** RTP header + SBC frames packed to the negotiated MTU,
  paced by sample clock; `A2dpSink` implements `PcmSink`.
- New modules under `src/drivers/` or `src/kernel/bt/`: `l2cap.rs`,
  `sdp.rs`, `avdtp.rs`, `sbc.rs`, `a2dp.rs`.

## Error handling

- Every layer exposes a CLI diagnostic verb in the existing bring-up style
  (`npu status` precedent): `bt fw`, `bt scan`, `bt pair <addr>`, `bt status`,
  `bt a2dp`.
- Any BT failure degrades to `JackSink`; the voice path is never blocked on
  Bluetooth.
- AVDTP/L2CAP timeouts abort to a clean disconnected state; reconnect is a
  fresh paging cycle using the stored link key.
- AirPods sleep aggressively: `A2dpSink::start()` re-pages and re-opens the
  stream if the ACL has dropped, before the first samples are due.

## Testing

On-silicon via the serial console (see Orange Pi UART memory note), milestone
by milestone:

- M1: `say` regression phrases; audible check on the jack.
- M2: `bt scan` sees the AirPods; `bt pair` completes SSP; power-cycle and
  confirm keyless reconnect.
- M3: 440 Hz test tone through `A2dpSink` first (isolates SBC/AVDTP from
  TTS), then full `say` path.
- Host-side unit tests (std) for the pure-logic pieces: SBC encoder bit
  exactness against reference vectors, AVDTP/L2CAP packet
  encode/decode round-trips.

## Risks

- `.hcd` blob location/format inside the Armbian image is unverified until
  extracted; fallback is pulling it from the vendor SDK or a running Armbian
  install on the board.
- The DW-8250 transport rewrite is on the critical path for everything BT.
- TTS model port size depends on which operators the inference runtime
  already supports; unsupported ops fall back to CPU kernels.
- AirPods reconnect behaviour may need iteration on real hardware.

## Out of scope (v1)

- AAC codec, AVRCP (play/pause controls), HFP (microphone), multi-device
  pairing UI, espeak-ng-quality phonemization, BLE Audio.
