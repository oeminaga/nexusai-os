# NexusAI OS reference

The full feature inventory with maturity tags, the build, run and flash
recipes, and the console command reference. This text was the body of the
top-level README until 2026-12-15; the [README](../README.md) is now the
short introduction.

Release state: the release gate has open items. They are listed in
[PRODUCTION_READINESS.md](PRODUCTION_READINESS.md).

## Current Scope

Maturity tags: **[5B]** exercised on Orange Pi 5B silicon · **[QEMU]** exercised only under QEMU `virt` · **[unverified]** code exists but never ran on the named hardware · **[scaffold]** register map or stub without a working data path. Untagged items are kernel features exercised in QEMU and, where the hardware applies, on the 5B.

For command-by-command usage of loadable drivers/PnP, EL0 RTOS, speech-to-text, NXUI 3D and scikit-learn, see the [Feature usage guide](development/feature-usage.md).

- ARM64 QEMU `virt` machine baseline
- Monolithic kernel direction
- Soft real-time orientation
- UART boot logging vertical slice
- Cooperative EL1 scheduler on core 0 on the generic timer (secondary cores run only the LLM worker pool; EL0 processes have a priority/round-robin policy with optional, default-off pre-emption); a service pump keeps SSH and the medical listeners serviced while Python, a focused GUI window or LLM decode runs (SVC, 2026-09-29; 5B verification pending)
- Memory map, boot bump allocator and free-list kernel heap
- Unmasked virtual timer IRQ path via GICv2 routing
- Exception vector table with Rust IRQ dispatch bridge
- Initial EL1 MMU bootstrap with identity-mapped L1 table
- NPU abstraction layer with QEMU-safe stub backend
- Service supervisor: stall detection, restart hooks, quarantine, critical-service escalation to a safe reset
- Page-frame allocator bootstrap from post-heap RAM range
- Fine-grained L2 MMU mappings with executable kernel text window
- Section-aware VM permissions (text/rodata read-only, data/bss/heap read-write)
- **[QEMU]** Defined fault response: persisted reset reason, hardware watchdog (RK3588 DW-WDT / QEMU i6300esb), boot-loop safe hold (fault-injection verbs exist only in test builds) — QEMU-verified; 5B verification pending
- NPU backend auto-selection (RKNPU2 on RK3588 **[5B]**; stub fallback in QEMU)
- NPU queue telemetry (depth/drops/in-flight) for runtime health visibility
- OTA A/B prototype state machine with rollback guard + slot confirmation flow
- OTA artifact verification: hybrid Ed25519 + ML-DSA-65 signatures (`NXOTAMF2`) required by default, trusted key IDs and revocation
- Kernel security key-management module for trusted-key lookup, revocation, and secure-boot mode
- EFS2 filesystem (`src/kernel/fs.rs`, superblock v6; v5 volumes are migrated in place): one whole-device volume, log-structured HMAC-tagged metadata, 64 KiB extents, inline small files
- Block backends: virtio-blk (QEMU) and the RK3588 microSD via DWMMC **[5B]**; in-RAM stub when neither is present
- Filesystem absolute-path operations (resolve/create/rename/delete + upsert semantics)
- Filesystem path normalization with traversal-segment rejection (`.` and `..`)
- AI-oriented model artifact APIs (blob preallocation + chunked read/write)
- AI batched chunk-write API for model artifacts (single path resolution per batch)
- Sharded INT4 Llama-family runtime for compact local LLM inference (`src/kernel/llm_engine.rs`)
- LLM manifest loader + CLI decode path (`llm open`, `llm unload`, `llm infer`)
- NPU queue depth tuned for burst throughput (8 in-flight queued jobs)
- AI CLI microbench (`ai bench [all|fs|npu]`) for quick QEMU-side performance checks
- Model execution CLI (`model run <model-path-or-id> <input>`) via NPU backend pipeline
- NXGraph flat model format for NPU-offloaded MLP/ViT/CNN inference (spec `docs/npu/nxgraph.md`): ONNX→NXGraph host compiler (`tools/onnx_to_nxgraph.py`), W8A8 hybrid execution (int8 matmuls on the RKNPU2, everything else f32 on CPU), `ai nxgraph selftest|run <path>` CLI, real-model shape manifests for SigLIP-So400m ViT / ResNet-18 / MLP-Mixer-S/16 (`make gen-vision-blobs`)
- Script runner CLI (`script run <path>`, or the Unix-style `./<name>` / `<name>.sh` shorthand) to execute command files from the NexusAI OS filesystem
- UART interactive CLI with fixed-size command parser (`help`, `status`, `fs`, `npu`, `ota`, `video`, `wifi`, `ls`, `cat`, `write`, `mkdir`, `rm`, `mv`, `ssh`, `echo`, `pip`, `python`)
- Persistent logging & auditability (LOG-001/LOG-003): everything printed on the local console is teed to `/var/log/console.log` (keystroke echo never logged, credential-bearing lines redacted), every CLI verb on console and SSH is hash-chain audited at dispatch (`CONSOLE_COMMAND`), and the trail is verifiable on-device via `audit verify` (also verified automatically every boot); operator verbs `log stats` and `log show console|event [n]` (`make test-log-storage`)
- Interaction log (LOG-007): every exchange with a language model (local or remote) and with the outside world (network connections, console commands, sign-ins, USB devices, exports, agent tool runs) is one metadata row in `/var/log/interaction.log` — who, what, when, how much, outcome; never prompt, answer or payload text. `log io [n] [chan=… dir=… outcome=… peer=…]`, `log io stats`, `log io verify` (`make test-interaction-log`; QEMU-tested, board untested)
- Quiet console by default (2026-10-27): boot/background status notes (`nexusai:`/`console:`/`sshd:` init, DHCP/ARP progress, SMP online, USB HID probes, LLM plan-prefix warm) go to `/var/log/console.log` only, keeping the interactive prompt clean; `console notices [on|off]` re-enables/disables console printing at runtime (in-memory), and test images that grep the serial transcript build with `NEXUSAI_CONSOLE_NOTICES=1`
- Multilingual (BMP Unicode) end-to-end (2026-10-27): the UART console and SSH shell accept UTF-8 input with char-wise cursor/delete editing, the console/audit logs store it unmangled, the local tokenizer and remote LLM path handle non-ASCII prompts, and the GUI renders BMP scripts via the bundled GNU Unifont pipeline (wide glyphs, Arabic shaping + RTL). `language <name>` selects the agent reply language (spanish, french, german, italian, portuguese, russian, greek, chinese, japanese, korean, arabic, hindi; `language english` resets). Physical keyboards stay US QWERTY — script input comes over serial/SSH (`make test-i18n`)
- Interactive MicroPython REPL (`python` with no arguments): multi-line blocks with a ` py... ` continuation prompt and blank-line termination, Ctrl-C discards a pending block, per-mode history persisted to `/var/log/console-command-history.log` (details: `docs/ondevice_handbook/python.md`)
- Console markdown rendering (`src/kernel/markdown.rs`): model answers print with styled headings, bold/italic, bullets, links and code fences (streaming-safe, on by default, `md off` restores raw passthrough); `md <path>` renders a file through the pager
- Built-in on-device handbook (`handbook list|show <topic>|search <terms>|ask <question>`) — curated usage docs compiled into the kernel image, auto-indexed into the RAG store at boot; console chat auto-grounds usage questions in it, and plans can consult it via the `handbook_search` tool
- MicroPython `pip` compatibility layer for local single-file module installs into `/packages` with filesystem-backed imports
- Console video playback (`video demo`, `video mjpeg <path>`, `video raw <path> <width>x<height> [fps]`, `video mp3 <path>`)
- Boot-time video autoplay (`src/main.rs`: `ENABLE_BOOT_VIDEO_AUTOPLAY`, `false` in the checked-in tree, so off by default)
- Host-side video command helper (`python3 tools/video_console.py demo|mjpeg <path>|raw <path> <width>x<height> [--fps N]`)
- FFmpeg bridge for common media (`python3 tools/ffmpeg_prepare_video.py --input <host-video> --mode mjpeg|raw --size 320x240 --fps 24 --edge-path /videos/out.mjpeg`)
- Hardware-accelerated ffmpeg decode path on macOS (`--hwaccel videotoolbox` or `make video-prepare-hw ...`)
- One-step convert+upload+play helper (`python3 tools/video_push_and_play.py --input <host-video> ...` or `make video-push-play ...`)
- WiFi CLI automation (`wifi on`, `wifi scan`, `wifi configure <ssid> <password>`, `wifi status`, `wifi disconnect`) with secret-bearing commands excluded from CLI history — **[scaffold]**: the RK3588 Wi-Fi driver fabricates scan results and connection state; the 5B's AP6275P is PCIe-attached and has no data path
- Wi-Fi on the Orange Pi 5 Plus (RTL8852BE station, feature `wifi-rtl8852be`): `wifi scan`, `wifi connect <ssid> [<password>]`, `wifi status`, `wifi disconnect`; WPA2, WPA3-Personal, Enhanced Open, WPA2/3-Enterprise (`wifi enterprise`); a 5 GHz access point at -70 dBm or better is preferred; a typed network is saved once joined and joined again at every boot (`wifi forget` removes it; board-unverified); `make flash BOARD=orangepi-5-plus WIFI_SSID=<name> WIFI_PASSWORD_FILE=<file>` bakes a network into the image (the password is stored in clear in the image); diagnostics `wifi hw|phy|trace|survey|txtest|opt`. A WPA3 join ran on the board 2026-12-20; on 2026-12-28 a board joined at 5 GHz (20 MHz wide, the default since 2026-12-27; `wifi opt 5g-80mhz on` goes back), got its address by DHCP and pinged its gateway. The join at boot and the Enterprise modes are board-unverified. Guide: `docs/development/wifi-5-plus.md`
- Bluetooth Low Energy sensors (feature `bluetooth`; board transport in the Orange Pi 5 Plus images): console `bt`, Python `import bluetooth`, example apps `bt-scan` and `heart-rate`; the site's signed profile or an Admin switches the radio on, an app never pairs; QEMU-tested against a simulated sensor (`make test-bt`); on the 5 Plus scan, connect, read and notifications ran on 2026-12-30, pairing has not; guides `docs/development/bluetooth-python.md`, `docs/development/bluetooth.md`
- Wired Ethernet on Orange Pi 5B (DWMAC GMAC1 + RGMII PHY, RTL8211F or Motorcomm YT8531 by PHY id; feature `net-gmac-rk3588` in the board bundle): DHCP at boot (netmask, router and DNS installed; lease renew/rebind/relinquish), persisted static IPv4 (`net config static`), `net status`, `net arp`, `gmac` diagnostics and `ping` (routing by the DHCP lease or static config — QEMU-verified, 5B verification pending), SSH/gRPC over the onboard RJ45 **[5B]**. The 5B's OEM AP6275P WiFi (PCIe) is detected but has no data path yet — use Ethernet for connectivity
- Host-side WiFi script generator (`python3 tools/wifi_config.py --ssid <name> --password <pass> [--scan-first]`)
- **[scaffold]** Cellular modem driver (SIM / eSIM) with AT-command engine for Quectel EC200U, SIMCom SIM7600 and generic 3GPP AT — its UART path programs PL011 registers at RK3588 UART4, which is a DesignWare 16550, so it cannot work on that SoC
- **[scaffold]** eSIM (eUICC) profile-management command set (GSMA SGP.22 list/activate/download/delete)
- **[scaffold]** Cellular registration / PDP-context AT sequences (no IP data path)
- **[scaffold]** SMS AT sequences (AT+CMGF text mode)
- **[scaffold]** MicroPython `cellular.CellularModem` class (not embedded in the device image)
- SSH CLI supports policy export/import (`ssh export`, `ssh import <hex>`) for host-file backed reboot workflows
- Storage CLI supports hotplug simulation (`storage attach`, `storage mount`, `storage unmount`, `storage detach`, `storage list`, `storage events`, `storage events clear`)
- Secure unary gRPC client CLI (`grpc status`, `grpc call <target> <method> <req-path> <resp-path>`) for built-in services and external IP-addressable endpoints
- Periodic runtime scheduler/supervisor/NPU logs are written to `/var/logging.log` (read with `cat /var/logging.log`), with rollover to `/var/logging.log.1`
- OTA persistent-state hooks stored through filesystem path `/ota/state.bin`
- OTA delivery CLI (`ota fetch <ipv4> <port> <artifact-path> <image-path>`) — HTTP GET of a hybrid Ed25519 + ML-DSA-65 `NXOTAMF2` artifact + image, verification of both signatures, candidate-slot write to the boot medium (virtio-blk in QEMU, the boot SD on RK3588; board rehearsal pending), pending-boot arming, and A/B boot-control block (BCB) staging at LBA 16383 (RFC 0002 Phase 3 kernel doorbell; `make test-ota-delivery` covers it under QEMU). Classical `NXOTAMF1` is refused by default; `NEXUSAI_OTA_ALLOW_CLASSICAL=1` is an explicit N-1 migration override
- OTA persisted-state integrity protection (HMAC-SHA256 over serialized state)
- OTA persisted-state confidentiality (encrypted metadata payload + HMAC integrity)
- OTA persisted-state key rotation support (key-ID hint, legacy verify fallback, migration re-seal)
- Architecture monotonic-counter abstraction for replay-resistant OTA sequence policy
- Ternary (-1/0/+1) models, BitNet b1.58 2B4T first (2026-12-23): `make download-bitnet-2b pack-bitnet-2b`, check with `llm ternary-selftest`; CPU only, prefill token by token; model slot 6 of the Orange Pi 5 Plus full image when the pack is built. Host and QEMU tested (`make test-llm-bitnet`); first 5 Plus run 2026-12-27: correct text, 64 ms per token (15.7 tok/s). The faster kernel added after that run has not been timed on a board; `docs/architecture/llm-runtime.md`
- Qwen3-4B-Instruct-2507 (dense, 2026-12-19): `make download-qwen3-4b pack-qwen3-4b`; model slot 5 of the Orange Pi 5 Plus full image when the pack is built (`llm unload`, `llm model select 5`, `llm open selected`; `QWEN3_PRIMARY=1` boots it as the console model). The NPU and the CPU share all 36 layers. 5 Plus run 2026-12-28: 147.1 ms per token (6.79 tok/s, one run); `llm npu-validate all` not run there; `docs/evidence/board/2026-12-28-qwen3-npu-share.md`
- Startup app: `startup status|set <app>|keep <app>|off|clear` opens one app after boot, and with `keep` starts it again whenever it ends; changes need an Admin at the local console. `make flash STARTUP_APP=<app> [STARTUP_KEEP=1]` builds it in; QEMU-tested, board-untested
- App recovery (2026-12-25, Python apps): `app.profile` beside `main.py` says what happens when the startup app is closed, crashes or stops responding, and how much state is kept (`make test-app-profile`); `main` lines name up to 8 mains that run side by side, each with its own restart rule (2026-12-29, one thread); saving state to storage needs an Admin's `app state allow`; QEMU-tested, board-untested; guide `docs/development/app-profile.md`
- Device management (`nxmdm 2`, 2026-12-26): a signed profile per device sets the startup app, lists required apps, locks the local console and carries one-time commands (`reboot`, `run-app`). Pushed over SSH, or fetched from the certificate service, where a second person approves it; the device leaves a report. Console `mdm status|report|apply|sync|reboot|unlock|reset`. Needs a set clock and storage that survives a restart. QEMU-tested (`make test-mdm`, `make test-mdm-lock`, `make test-mdm-sync`), board-untested; guide `docs/development/mdm.md`
- Web search: `web-search <query>` against a SearXNG server you configure (`web-search configure <https-url> [api-key]`); the server needs a certificate pin or CA anchor. `tools/searxng/setup.sh` starts one in Docker with an ML-DSA-65 certificate; details `docs/ondevice_handbook/network.md`
- NPU backends: RKNPU2 on RK3588 **[5B]**; Hailo, Ethos-U, NVIDIA and TI TIDL are **[scaffold]** MMIO maps whose LLM matvec returns `Err` (`src/drivers/npu.rs`), plus the vendor-firmware path
- SSH channel manager with ACL + required-key policy and filesystem-backed policy persistence
- SFTP file transfer protocol (RFC draft-ietf-secsh-filexfer-02) for standard file operations via `sftp`, `scp`, and GUI clients
- Medical device protocol listeners (features `mllp`, `dicom`, `ieee-11073`, `fhir-r4`; bundle `medical-device`): HL7 v2 over MLLP/TLS on port 2575 (typed ADT, order and result messages kept as an in-memory census and recent lists; AA/AE/AR replies), DICOM TLS SCP on port 11112 (C-ECHO, C-STORE of 81 classes - images such as CT, MR and ultrasound, reports, waveforms, radiotherapy - as Part 10 files in `/rec/dicom/`, Study Root C-FIND, C-GET behind a switch of its own, and, behind the same operator switch as the FHIR patient reads, a Modality Worklist answered from the kept HL7 orders; exam reports (MPPS) are shown next to the order and, behind a switch that is off by default, take a completed one off the worklist), ISO/IEEE 11073-20601 manager over TLS on port 11073 (association, configuration and event reports, decoded recent measurements), FHIR R4 routes on the HTTPS server (8443: device profile, `$validate`, and patient-data reads behind an operator switch) — all TLS 1.3 with mandatory mTLS, live state via `medical status`; QEMU and host tested, no external interoperability suite, board-untested; details in `docs/development/medical-listeners.md`
- PDF reader (2026-12-29): `pdf info|text|tables|figures|save|index <file.pdf>` and `pdf fetch <https://..> <out.pdf>`, Python `import pdf`; text, tables and figures, no OCR, no encrypted files; an address needs a trusted server; QEMU-tested, board-untested; `docs/python_api/pdf.md`
- HTML pages in an app (2026-12-29): `gui.Browser`, a widget with address bar, links, history and scrolling that draws pages from files, from HTTPS servers the device trusts, or from the app itself; own renderer in the kernel (text, tables, PNG / JPEG, simple CSS), no JavaScript, no forms; QEMU-tested, board-untested; `docs/python_api/gui.md`
- Sign-in of people to an app (2026-12-29): Python `import sso`, OpenID Connect device flow (QR code on the display, sign-in on the phone), SAML only through a server such as Keycloak; gives no rights on the device; QEMU-tested against a stand-in server, no real sign-in server, board-untested; `docs/python_api/sso.md`
- FHIR change notices for an app on the device (2026-12-23): `fhir.open()` says which kept records were created, updated or removed, `fhir.kept()` reads one; needs `medstream enable mllp` or `ieee11073`; remote clients get no notices; QEMU-tested, board-untested; `docs/python_api/fhir.md`
- Access tokens on the FHIR patient reads (feature `smart-on-fhir`, in `medical-device`, 2026-12-23): the device accepts access tokens from the hospital's SMART authorization server and checks them on every request together with the client certificate; off until an Admin loads a signed settings file, console `medstream smart load|remove` and `medstream enable|disable smart|smart-only`; it signs nobody in and issues no tokens; QEMU-tested, tokens of a real Keycloak server checked on the host, never used with a hospital's server, board-untested; guide `docs/development/medical-listeners.md`
- Reading from a hospital's servers (feature `medical-remote`, in `medical-device`, 2026-12-23): a FHIR R4 client with SMART Backend Services sign-in and an HL7 v2 patient query (IHE PDQ) over mutual TLS, read-only, off until an Admin enters each server with its certificate or CA fingerprint; console `medical remote`, Python `fhir.remote_read|remote_search|remote_next` and `hl7.remote_patients` for a signed app an Admin approved for the server (right `search`; one patient at a time, never a list, 2026-12-27); QEMU and host tested against this project's own servers, never against a hospital's system, board-untested; in a board image only with `make flash MEDICAL_REMOTE=1`; guide `docs/development/medical-remote.md`
- Sending measurements to a hospital's EHR (feature `medical-send`, in no bundle or board image, experimental, 2026-12-23): a Clinician at the local console releases recent IEEE 11073 measurements for one confirmed patient, as HL7 v2 `ORU^R01` or a FHIR R4 transaction; off until an Admin sets it up; new destinations are test mode, production needs a reviewed code table (none yet); no automatic retry; tested on the host and in QEMU against test servers from this repository, with made-up data and in test mode only; production mode not tested end to end; no real EHR, 11073 device or board; guide `docs/development/medical-send.md`
- Medical access for apps and the agent (2026-12-24): a signed Python app (`tools/py_app.py sign`, `app run <name>`) or the agent asks a hospital's records (`records.ask`) and sends readings to an EHR (`results.send`) once an Admin approved it per right and server (`medical app allow|remove|list`); a clinician confirms a send on the device's own panel, or, with the separate right `send-unattended`, nobody does and the message says so; asking needs `medical-remote`, sending `medical-send`; tested in QEMU with test servers, made-up patients, scripted model replies and test mode only; no board, real EHR or real 11073 device; guide `docs/development/app-medical-access.md`
- Zero-trust client policy from the trust bundle (feature `cert-bundle`; QEMU/host tested, board-unverified): when the active NXCB v2 bundle carries client grants or revoked fingerprints, only those clients connect. Console: `zt status|list|rev-list|scope-list` (read only), `zt rev-add <64hex>` and `zt scope-drop <64hex> <mask>` (local tighten only), `zt unrestrict <64hex> --by <user> <pw> <code>` and `zt restrict-reset --by <user> <pw> <code>` (Admin sign-in, local console); guide `docs/security/ZERO_TRUST_USAGE.md`
- Plug-and-play storage manager (MVP) for attach/detach/mount/unmount lifecycle
- PCI storage inventory for real devices/controllers (virtio-blk, NVMe, SATA/AHCI, IDE, SCSI/SAS, RAID, xHCI controller detection)
- virtio-blk PCI filesystem backend with on-disk metadata persistence for QEMU-backed block devices
- Display backend auto-detection: native RK3588 VOP2 / HDMI-TX **[5B]**; Raspberry Pi and TI AM62x native paths are **[scaffold]**
- HDMI input capture on the Orange Pi 5 Plus / 5 Ultra (feature `hdmi-rx`, in both board bundles; runs on the 5 Plus since 2026-12-17 - a 3840x2160 60 Hz source captured and streamed to the HDMI output with `camera stream`; the 5 Ultra is unverified): the driver brings up the RK3588 Synopsys DW-HDMI-RX with EDID sink emulation + HPD, input timing detection, and DMA frame capture (RGB888/ARGB8888) into the camera pipeline (`camera hdmi [<WxH>] [fps]`, `camera capture <path>`) and the boot-time pass-through blit (`video: HDMI-RX frame shown via RGA`). A runtime input-hotplug poller (`hdmi_rx_hotplug_rk3588`, on by default) watches the TMDS lock at 5 Hz and re-initialises the receiver + presents a frame when a source is plugged in after boot — `camera hdmi hotplug [on|off|status|show]`. Board diagnostics (2026-12-16, after a 5 Plus run that captured only all-zero frames): `camera hdmi regs` (read-only register dump + every byte of the last frame) and the RAM-only, local-console A/B switches `camera hdmi mute <RRGGBB>|reset`, `hdcp on|off`, `tmds on|off`, `grf bsp|ml`, `rbswap on|off|reset` (the DMA's red/blue swap bit; on the 2026-12-17 board run it did not change the byte order - the receiver stores B,G,R and the camera copy swaps it to R,G,B), `hpd`, `edid`. The base Orange Pi 5 / 5B (RK3588S) has no HDMI input jack and keeps the feature off Open bring-up items are listed in the `src/drivers/hdmi_rx_rk3588.rs` header.
- USB HDMI capture via UVC dongles (feature `usb-uvc`, in the 5B / 5 Plus / 5 Ultra board bundles): generic USB Video Class driver — VS descriptor parsing, PROBE/COMMIT negotiation, alt-setting bandwidth selection, xHCI bulk/isochronous streaming, and MJPEG/NV12/YUY2 → RGB888 conversion (NV12 via RGA2 CSC) into the camera pipeline (`camera usb [<WxH>] [fps]` — with `WxH` the mode is re-negotiated in place; `camera modes` lists the parsed formats with bandwidth verdicts, `camera diag` dumps streaming counters, `camera xdump <addr> <count>` reads MS2109 XDATA via the dongle's HID mailbox). Two cameras can stream at once, one on the USB-C / blue port and one on a black port: `camera list`, `camera use 0|1|auto`, `camera both [count]` (side by side; board-unverified, design `docs/superpowers/specs/2026-12-08-two-usb-cameras-design.md`). This is the only HDMI-input option on the 5B (no on-chip input jack there). Port-location agnostic: each xHCI controller hosts up to two devices (e.g. the dongle + a keyboard), and front-port USB2 input uses the independent OHCI path
- VGA CLI mode control (`vga mode <width>x<height>`) with 4K/8K capability reporting
- HDMI hotplug on the RK3588 native display path (feature `display-native-rk3588[s]`): an HPD poller re-runs the EDID-driven modeset when a monitor is plugged in after boot, or — when the scanout was inherited from U-Boot / the skeleton — only re-asserts the sink's SCDC link state and leaves VOP2/PHY untouched (`vga hotplug [on|off|status]`, `vga reprobe` for a manual re-probe; default ON; on the `board-local-llm` image the poller never runs the full modeset itself)
- HDMI output mode (2026-12-17, RK3588 native display): `hdmi modes` lists every progressive mode the monitor's EDID names (block-0 and CEA descriptors, CEA VICs, HDMI 1.4 HDMI_VICs) and whether this output can drive it (at most 3840x2160, at most the sink's own TMDS limit, above 340 MHz only with SCDC). The mode is chosen at boot by `make flash HDMI_MODE=auto|preferred|max|<W>x<H>[@<Hz>]` (default `auto` since 2026-12-18 = 3840x2160 at the highest refresh the monitor and the link offer, else the monitor's first mode; `preferred` = the monitor's first mode; `max` = most pixels, then highest refresh); `hdmi mode <policy>` tries it live until reboot (a live VOP2 re-modeset may not latch: the re-probe then keeps the previous mode). `camera stream` on the HDMI input switches the output to the input's resolution first when the monitor offers it (`camera follow on|off`, default on), and places the picture by `camera fit contain|cover|stretch`; `camera hdmi` with no size gives the source's own size, `camera hdmi <W>x<H> [fps]` scales. Board-unverified. When the mode changes (any of these, or a monitor re-plugged or one whose EDID changed - its short HPD pulse makes the poller read the EDID again and re-probe only if it differs), the screen follows: the idle start screen is redrawn, the `gui run` desktop takes the new size and fits its windows, an NXUI window is laid out again (a monitoring screen that no longer fits is replaced by a notice and ends with an `error` event, never shown clipped), the Python `gui` toolkit already re-reads the size, and the hardware cursor is set up again. Board-unverified. From device Python (same day): `display.size|refresh|generation|changed|modes|link|mode|policy|set_mode` ([docs/python_api/display.md](python_api/display.md); `set_mode` refused for a script acting for the agent) and `camera.stream|fit|follow|direct|source` + `imshow(..., fit=...)` ([camera.md](python_api/camera.md)); `make test-display-python` (QEMU: everything except the HDMI mode calls, which refuse there).
- Software 3D demo renderer with perspective projection, triangle rasterization, and Z-buffered cube demo (`vga 3d-demo [frames] [fps]`)
- Python GPU 3D probe helpers (`cv2.gpu_3d_status()`, `cv2.gpu_3d_probe()`, `camera.gpu_3d_status()`, `camera.gpu_3d_probe()`) for OpenGL/virgl readiness checks
- Boot splash screen with module-loading style progress bar during kernel initialization
- PCI ECAM high-memory mapping at 0x4010000000 for virt machine PCIe support
- PCI bus enumeration with vendor/device filtering for virtio devices
- Automatic PCI BAR size probing and MMIO address programming
- PCI capability discovery for virtio 1.0 modern devices (COMMON_CFG, NOTIFY_CFG, ISR_CFG, DEVICE_CFG)
- Boot-time CPU feature detection probing 6 ARM64 ID registers (ID_AA64ISAR0/1_EL1, ID_AA64PFR0/1_EL1, ID_AA64MMFR2_EL1, DCZID_EL0)
- 18 ARM64 feature flags: CRC32, SHA1, SHA256, SHA3, SHA512, AES, PMULL, LSE, RNG, DIT, FP16, DotProd, SVE, I8MM, FlagM, SB, SSBS, BTI
- Hardware-accelerated SHA-256 via ARM SHA2 NEON instructions (SHA256H/SHA256H2/SHA256SU0/SHA256SU1) with software fallback
- Hardware-accelerated CRC32C via ARM CRC32 extension with software lookup-table fallback
- Hardware-accelerated HMAC-SHA-256 delegating to the accelerated SHA-256 path
- Fast memory zeroing via DC ZVA (Data Cache Zero by VA) with STP-based 128-byte loop fallback
- Data Independent Timing (DIT) enabled around filesystem and RNG crypto where the CPU implements FEAT_DIT (QEMU `max`); the RK3588's Cortex-A76/A55 do not, so it is a no-op on every shipped board
- Cache prefetch hints (PRFM PLDL1KEEP, PSTL1KEEP, PLDL2STRM) injected into filesystem, network, and block I/O hot paths
- Speculation barrier (SB instruction with ISB fallback) for Spectre mitigation
- Redundancy group (feature `redundancy-group`, default-off, QEMU-tested only): several devices on one Ethernet agree on one leader that owns the service address, the medical listeners and the display state; `make ... REDUNDANCY=<redundancy.json>`, `tools/nxgroup.py report` prints what a layout tolerates, optional vendor lines (fence, alive, select) for two-board products. Guide: `docs/development/redundancy-group.md`

Note: Filesystem state persists across full QEMU restarts when a `virtio-blk-pci` disk is present and the kernel selects the `virtio-blk` backend. Without a virtio block device, NexusAI OS falls back to the RAM/persistent-stub backend and state is not retained across full QEMU process restarts.

## Prerequisites
- Rust toolchain (`rustup` + `cargo`)
- Target: `rustup target add aarch64-unknown-none`
- QEMU: `qemu-system-aarch64`

### macOS quick prep
- Check toolchain/deps: `make deps-macos`
- Auto-install deps (Homebrew): `make deps-macos-install`
- Bounded run without GNU `timeout`: `make run-8s`

## Build
```bash
make build
```

## LLM Runtime
The default local models are Qwen2.5 packs; `tinystories-llama-20m-q4` below is the small test model.

Pack a Llama-family checkpoint into the kernel runtime format:
```bash
python3 tools/pack_llama_q4.py \
	--config /path/to/config.json \
	--tokenizer-model /path/to/tokenizer.model \
	--safetensors /path/to/model.safetensors \
	--host-out-dir .state/tinystories20m-pack \
	--edge-dir /models/tinystories20m \
	--family tinystories-llama-20m-q4
```

Python dependencies for the packer:
```bash
python3 -m pip install numpy safetensors sentencepiece
```

If you want to keep filesystem encryption enabled and still stage a model pack
offline into a raw virtio image, do not use the default per-boot random FS key.
Use the provisioned persistent key strategy instead:

```bash
python3 -c "from pathlib import Path; import os; p = Path('.state/fs_key_seed.bin'); p.write_bytes(os.urandom(32)) if not p.exists() else None"

NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin \
	cargo build --target aarch64-unknown-none --features agentic-os,display-virtio-gpu,qemu-hvf

NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin \
	python3 tools/stage_nexusai_fs_image.py \
		--image .state/llm-preloaded-encrypted.img \
		--image-size 64M \
		--source-dir .state/tinystories20m-pack \
		--guest-dir /models/tinystories20m
```

`ephemeral-random` keeps data encrypted at rest, but it regenerates the data key
on every boot and is therefore incompatible with offline-staged persistent model
payloads.

### Persistent filesystem (EFS2) — whole-device, unlimited file size

The kernel filesystem (**EFS2**, `src/kernel/fs.rs`) is a single volume
covering the whole device: log-structured HMAC-tagged metadata + 64 KiB
extent allocation, small files (≤ ~3.9 KiB) stored inline in their log
record, file size bounded only by free space. Every mutation is one 4 KiB
log record (data first, record = commit point); a power cut loses at most
the tail record, never the volume.

- **QEMU virtio-blk**: the volume spans the whole disk image (grows with
  `VIRTIO_DISK_SIZE`).
- **RK3588 boards** (`blk-tf-sdmmc`, in every board bundle): the volume
  starts by default at **LBA 8388608 (4 GiB)** on the boot microSD — above the
  bootloaders/kernel/LLM/TTS/planner fixed-LBA map — and runs to the end of
  the card minus a 4 MiB tail guard. The full 5B image (`make flash`) stages
  more model packs and moves the base with `NEXUSAI_FS_SD_BASE_LBA`
  (17825792 = 8.5 GiB, or higher when the extra OLMoE packs are staged; see
  `MOE_FS_BASE_LBA` in the `Makefile`). It still runs to the end of the card
  minus the tail guard (the flasher zeroes the card's last
  4 MiB on every flash). Card capacity is decoded from the CSD; if it
  cannot be determined the volume refuses to mount rather than guess.
  Boot log: `nexusai: fs backend dwmmc-sd`.

Persistence across reboots requires `provisioned-hmac` (with the default
`ephemeral-random` key the on-device HMAC never verifies and the volume is
reformatted each boot). The 5B image builds set both variables already
(`Makefile` `image-orangepi-5b-*` flows). Note the provisioned seed is
embedded in the kernel binary, which sits unencrypted on the card — physical
extraction of the card yields the FS key (physical access is outside the
threat model, but do not treat the card region as protection against it).

To pre-stage files into the card region from the host (e.g. `agent.conf`;
pass the FS base LBA the image was built with):

```bash
python3 tools/stage_nexusai_fs_image.py \
	--image board.img --sd-base-lba 8388608 \
	--source-dir .state/board-fs-seed --guest-dir /
```

Large-file recording flows (video-scale) use the `rec` CLI family, backed by
the same volume (files live under `/rec/`): `rec create <name>`,
`rec append <name> <text>`, `rec sync <name>`, `rec finalize <name>`,
`rec cat <name>`, `rec list`, `rec rm <name>`, `rec df`.
Screen and console capture (background jobs, files under `/rec/`):
`shot screen [path]`, `shot console [lines] [png] [path]`, `shot status`,
`rec screen start [auto|1-10] [30s|5m|1h]|stop|status`, `rec console
start|stop`; Python `gui.screenshot()`; `tools/nxsr_to_mp4.py` converts a
recording to MP4. `auto` (the default) follows the screen: a frame is stored
only when the picture changed, up to 30 per second, but the device's PNG
encoder is the real limit (a few frames per second at 1080p). With a time the
recording stops by itself. One recording holds at most 3600 frames.
`rec source start [1-10] [30s|5m|1h]|stop|status|key` records the camera
frames unmodified (2 per second unless given), with a signed hash chain; the
time counts from the command, not from the first camera frame.

The volume can be reformatted on-device from the console (bootloaders,
kernel slots and model blobs live outside the filesystem and are never
touched):

```text
format fs CONFIRM      ← wipe the volume (config, /etc, recordings; boot re-seeds defaults)
```

`format fs CONFIRM` runs at the LOCAL console only (refused over SSH and
from an agent since 2026-11-26). It overwrites the superblock and the whole
metadata log; data extents stay encrypted on the card until overwritten. A
volume that fails to mount is never formatted: the boot runs with storage OFF
(UART, `fs`, a red `STORAGE OFF` chip on the display; recordings, exports,
saves under `/rec`, `/var`, `/videos` and DICOM C-STORE refused; medical
settings apply for the session only, labelled NOT SAVED). After `format fs CONFIRM` from
that state a reboot is REQUIRED. For recovery, power off and image the whole
card first; the device writes nothing to the region while degraded.

The same provisioned seed now also bootstraps the in-kernel secure vault through
domain-separated key derivation, so filesystem encryption, webhook signing,
medical-image crypto, and other future secret material do not reuse the same
raw key bytes.

Inside the guest, verify the active security state with:

```text
security
status
```

`security` reports whether the secure vault is initialized, whether the device
root came from a provisioned seed or an ephemeral fallback, and the exact HIPAA
validation failure reason when compliance is `no`. It also says whether file
system encryption at rest is active and what kind of key it uses. `status` includes the same
security lines alongside the filesystem, OTA, and LLM runtime state.

Runtime CLI flow inside NexusAI OS:
```text
llm model register 0 /models/tinystories20m/manifest.nxllm small 1024
llm model select 0
llm selftest
llm open selected
llm infer 32 hello from nexusai
llm cache status
llm kvmemo status
llm unload
llm unload all        # model + planner, prints freed memory and whether the selected pack now fits
```

Two avoid-recompute caches (2026-10-20) sit in front of prefill/generation.
When they were added, prefill on RK3588 was ~335 ms/token of sequential M=1
GEMV work, so not recomputing it was the main lever (details:
`docs/architecture/llm-runtime.md` › Avoid-recompute caches). Since
2026-12-05 batched NPU prefill arms itself per model after a bit-exact
self-check (`npu prefill-batch`; 280 tok/s at 92 tokens measured on the 5B
with it armed by hand; the self-arm and prompts past one tile are
board-pending, `docs/npu/BATCHED_PREFILL_GEMM.md`). The caches still skip
the work entirely on a hit:

- `llm cache [status|on|off|clear|entries <n>]` — exact-match
  prompt→response cache. An identical repeated prompt under identical
  sampling parameters replays the response from RAM, skipping prefill and
  decode entirely; a hit prints `prompt cache: hit reused=<n> tokens`.
  Greedy-only (bypassed when temperature > 0), default 16 entries / 4 MiB
  (`prompt_cache_entries` in `llm.conf`, round-trips via `llm save`),
  RAM-only — `clear` zeroes the buffers and the store is dropped on model
  unload and on `llm sampling` changes.
- `llm kvmemo [status|on|off|clear|budget <mb>]` — KV prefix memoization.
  Chain-hashed 64-token KV blocks (RadixAttention semantics) restore the
  longest previously computed prompt prefix instead of re-running NPU/CPU
  GEMV prefill. Prefix-only by construction (a token's KV depends on the
  full preceding context + absolute RoPE), per-backend tagged, budget
  256 MiB on `npu-high-dram-model-heap` builds / 32 MiB otherwise, RAM-only
  — the persisted declared-prefix snapshots (`/etc/agentic/kv-snapshot*.bin`)
  remain the only persisted KV. Cleared on model unload, context change,
  and backend-mode change.

Both surface as trailer lines in `llm status`; both emit ConfigChange audit
rows on mutation, and a prompt-cache hit logs a DataRead row with a CRC32
fingerprint of the key — never content (SOC 2 CC8.1).

NXGraph runtime (MLP/ViT/CNN, NPU-offloaded — spec `docs/npu/nxgraph.md`):
```text
ai nxgraph selftest          ← dispatch a known matvec through the NPU backend and verify the result
ai nxgraph run <path>        ← execute a .nxgraph model from the filesystem
```

Remote LLM configuration is runtime/customer-owned. Do not bake distributor
API keys into a shipped image. Users with a standard OpenAI-compatible API key
can configure the guest with only the key:

```text
llm remote key <api_key>
llm remote status
```

The default OpenAI-compatible host is `api.openai.com` and the default model is
`gpt-4o-mini`. Users can override the model:

```text
llm remote key <api_key> gpt-5-mini
```

Other providers have their own form:

```text
llm remote claude <api_key> [model]
llm remote gemini <api_key> [model]
llm remote compatible <host> <api_key> [model]
```

`compatible` is for any other OpenAI-compatible host, such as Kimi.

Public providers normally present RSA or ECDSA certificates, which a default
image refuses. Reaching one needs an image built with
`NEXUSAI_ALLOW_CLASSICAL=1` (this applies to the whole image) and a pin or
trust anchor for the host; see `docs/security/OUTBOUND_TLS_SERVER_AUTH.md`.

A line with a key or a `--by` sign-in is kept out of the console history and
is never sent to a model. If it is mistyped, the console refuses it and asks
for the exact command. Images built before 2026-12-23 saved the key of the
`claude`, `gemini` and `compatible` forms in the history: replace a key that
was entered on one.

For host-side staging during development, export the key and run the LLM target:

```bash
export LLM_REMOTE_API_KEY=<api_key>
make run-llm
```

Azure OpenAI still uses the explicit endpoint/deployment shape:

```text
llm remote configure <host> <deployment> <api_version> <api_key>
```

## Host-side RAG workflow

Use the lightweight local RAG helper to index this repository and answer
questions grounded in local docs/code.

Build an index:
```bash
python3 tools/rag_system.py build --root . --out .state/rag/index.json
```

Build only documentation sources:
```bash
python3 tools/rag_system.py build --root . --out .state/rag/docs-index.json --preset docs-only
```

Build only kernel sources:
```bash
python3 tools/rag_system.py build --root . --out .state/rag/kernel-index.json --preset kernel-only
```

Run retrieval only:
```bash
python3 tools/rag_system.py query --index .state/rag/index.json --question "How does agent triage work?" --top-k 5
```

Run hybrid retrieval against just the kernel slice of an existing index:
```bash
python3 tools/rag_system.py query --index .state/rag/index.json --question "How does agent workflow scan run?" --top-k 5 --retrieval-mode hybrid --source-preset kernel-only
```

Generate an answer from retrieved context (offline prompt preview):
```bash
python3 tools/rag_system.py answer --index .state/rag/index.json --question "How does llm fallback work?" --offline
```

Emit machine-readable JSON for workflow integration:
```bash
python3 tools/rag_system.py json --index .state/rag/index.json --question "How does agent workflow scan run?" --top-k 3 --source-preset kernel-only --include-answer --offline
```

The `query`, `answer`, and `json` commands support:
- `--retrieval-mode hybrid|tfidf|keyword`
- `--source-preset full|docs-only|kernel-only`
- `--max-per-path N` to limit repeated hits from the same file

By default, `docs-only` uses a stricter diversification policy and returns at
most one chunk per file path unless you override it with `--max-per-path`.

The `json` command returns structured retrieval results, source metadata, the
assembled context, and optionally either an answer or the augmented prompt.

Interactive chat mode:
```bash
python3 tools/rag_system.py chat --index .state/rag/index.json --source-preset docs-only
```

To call Azure OpenAI in `answer`/`chat` mode, set:
`AZURE_OPENAI_ENDPOINT`, `AZURE_OPENAI_API_KEY`, and
`AZURE_OPENAI_DEPLOYMENT`.

Agent control is also part of the `agentic-os` build. The console remains the
control channel, but the kernel now has a live remediation loop behind the
`agent` command surface:

```text
agent status
agent workflows
agent workflow run scan
agent workflow run all
agent baseline refresh
agent enable
agent disable
agent autonomy advisory
agent autonomy staged
agent autonomy full
agent journal
agent journal all
agent journal <word>
fw status
```

What the local planner may call is data, not Rust: tool manifests, `SKILL.md`
skills, the five planner prompt templates and `router.json` live under
`.agents/nexusai/`. They are validated and packed into the image at build
time (`make lint-agentic` checks them without building), seeded into
`/etc/agentic` at boot, and overlaid by console edits. A BM25 router picks,
per request, the tools and skills the planner is shown, and the plan grammar
mask admits only those. Format reference, overlay rules and release pinning
(`AGENTIC_SEED_SHA256`) are in `docs/architecture/agent-skills-and-routing.md`.

```text
agent route "<request>"                         # ranked candidates + the routed set
agent tool add <name> <manifest-json>           # e.g. {"name":"disk_usage","description":"...","cli_template":"storage status","tier":"advisory","examples":["how full is the disk"]}
agent tool edit <name> <manifest-json>          # replace; also: rm <name> | list | show <name>
agent skill add <name> <path-to-SKILL.md>       # create; edit = replace, save = either
agent skill run <name> [k=v ...]                # also: list | show <name> | rm <name>
llm prompt show planner.rules                   # keys: planner.system|schema|rules|example|layout
llm prompt set planner.rules --from-file <path> # validated at set time; or inline text
llm prompt reset planner.rules                  # back to the seeded text
agent plan prompt <request>                     # the planner prompt exactly as sent
agent plan bench [n] [verbose]                  # pass P/R routed-out X missing-tools Y ...
agent plan bench normal|comprehensive           # 30 or 100 requests (default essential = the original 10)
agent plan bench comprehensive critical security # narrow by severity (routine|important|critical) and/or use case
agent plan bench list|add|remove|load|reset     # edit the corpus on the device (operator copy, audited)
agent plan bench [n] run                        # also execute each passing plan: steps ok/failed/skipped + summary state
```

The console now also accepts plain-English requests for common bounded
operations. It first tries to recognize shell commands, auto-corrects obvious
command typos, and otherwise maps conversational requests onto the existing
status, workflow, and LLM actions while printing a short plan and action
summary. Internal reasoning is not printed.

```text
show me the agent status
scan for viruses in models
check the firewall
refresh the integrity baseline
show me the llm status
```

Autonomy modes currently behave as follows:

- `off`: no monitoring or remediation
- `advisory`: consume structured runtime/auth/security logs and journal proposed actions only
- `staged`: automatically apply targeted SSH lockdown after repeated auth failures, but only queue broader default-drop escalation
- `full`: apply targeted SSH lockdown after repeated auth failures and escalate to a catch-all drop rule after sustained security failures

The agent tracks structured log events emitted by the kernel logger, journals
its own proposals and actions to `/var/log/agent-actions.log`, and exposes the
current remediation state in `agent status` (`ssh_lockdown`, `default_drop`,
`observed_logs`, `last_policy_tick`).

When the OS LLM runtime is enabled and a selected model is available, the agent
now uses the in-kernel LLM as a bounded planner. The model does not get raw
control of the system: the agent first computes the policy-allowed candidate
actions from the current autonomy mode and pressure thresholds, then asks the
LLM to choose among only those allowed actions. If the model is unavailable,
fails, or returns an unusable answer, the agent falls back to the deterministic
rule path. `agent status` exposes this as `llm_ready`, `llm_plans`,
`llm_fallbacks`, and `last_llm_tick`.

The control plane now also runs scheduled workflows inside the OS. These cover
periodic log review, firewall audit, heuristic threat scanning over `/etc`,
`/var`, and `/models`, and error triage that records a bounded solution hint
for the operator. `agent status` and `agent workflows` expose the scheduler
state as `workflows`, `threat_findings`, `log_review_tick`,
`firewall_audit_tick`, `threat_scan_tick`, and `error_triage_tick`. The threat
scan is a lightweight heuristic sweep for suspicious payload names and small
script markers; it is not a full signature-based antivirus engine.

The threat scan now also keeps a signed-content-style integrity baseline for
`/etc` and `/models` at `/etc/agentic/integrity.baseline`. Use
`agent baseline refresh` after intentional configuration or model updates. The
agent compares the live snapshot against that baseline during threat scans and
surfaces `integrity_ready`, `integrity_entries`, `integrity_mismatches`, and
`baseline_tick` in `agent status`. A mismatch raises the same threat counter as
heuristic hits.

For deterministic operator checks and regression tests, you can also force
workflow execution from the CLI with `agent workflow run <log|firewall|scan|triage|all>`.
When error triage sees an LLM engine fault, staged/full autonomy performs a
bounded remediation and records the result as `llm_reloads` /
`remediation_tick` in `agent status`. The remediation never unloads a
resident model (2026-09-26 operator policy): if the selected model is still
loaded, the fault is usually a transient (timeout/cancel) latched in
`last_error`, so the agent keeps the resident model — preserving the KV
prompt-prefix cache and NPU weight staging every chat/plan turn depends on —
soft-clears the error, and journals `resident-model-kept`. Only with no
model resident does it load the selected model (that case increments
`llm_reloads`). A genuine reload remains available to the operator via
`llm open selected`.

On first boot, if `/etc/agentic/agent.conf` does not exist yet, the OS now
persists `enabled=1` and `autonomy=staged` automatically. That means the agent
starts monitoring immediately and can enforce SSH lockdown without extra
console setup. `agent enable` also restores this staged default when the agent
was previously turned off.

Firewall rules are now enforced for new inbound TCP service connections when the
firewall is enabled and at least one rule exists, so agent-managed lockdown rules take effect on live
traffic instead of only being stored in policy state. When the active ruleset changes, existing inbound TCP
service sessions are also re-evaluated and evicted if the updated policy denies them.

After three wrong SSH logins from one address within a minute, or ten within an hour, the agent
(`staged` or `full`) closes SSH for that address, also on an idle device. Everyone else can still log in. When ten wrong logins
within an hour come from four or more addresses (at most three of each count), it closes SSH for everyone. A forgotten job with an old key every five
minutes gets its own address blocked. Refused HTTPS, FHIR, HL7, DICOM and 11073 clients do not count. A block covers only the port SSH is set to
(`sshd port`, 22 by default): while the agent's blocks are the only rules, the default policy is not applied and the other ports stay open. Each lifts by itself after 15 minutes
(counted again from a restart) and comes back if the wrong logins go on.

- `fw status` shows who is blocked and for how long. To lift a block earlier: `fw del <id>`, `fw save`.
- `fw ssh-allow add <ip>` puts your own computer on a list of up to 8 addresses that keep SSH when it is closed for everyone
  (`fw ssh-allow`, `fw ssh-allow del <ip>`). Wrong logins from a listed address still block that address. Only a person at the
  local console can change the list. It is saved at once; on an image with a file system key per boot it is gone after a restart.
- Computers behind one router share an address and are blocked together.
- Not run on a board yet; the steps are in `docs/evidence/board/2026-12-27-ssh-block-g1.md`.

With the firewall switched off (`fw off`) the blocks work as well, your saved rules stay inactive, and the agent never switches the firewall back on.

`llm status` now also reports the active LLM NPU backend, whether the last Q4 matvec path ran in `hardware`, `emulated`, or `unavailable` mode, and the offload versus CPU fallback counts.

QEMU regression for the direct LLM offload primitive self-test:
```bash
make test-llm-selftest
```
This boots the kernel with `agentic-os,display-virtio-gpu`, runs `llm selftest`, and verifies the QEMU stub backend reports `backend=stub`, `mode=emulated`, and at least one recorded offload.

QEMU regression for the NXGraph (MLP/ViT/CNN) NPU backend:
```bash
make test-nxgraph            # boots QEMU, asserts `ai nxgraph selftest` PASS
make test-nxgraph-fidelity   # host-side: re-runs the ONNX→NXGraph compiler self-check
                             # on the three fixtures and gates rel-err <= 2e-2
```
NPU dispatch blobs are baked into the kernel image at build time, so staging a new model means regenerating blobs and rebuilding: `make gen-nxgraph-blobs MODEL=path/to/model.nxgraph` for an NXGraph-compiled model, or `make gen-vision-blobs` for the committed SigLIP-So400m ViT / ResNet-18 / MLP-Mixer-S/16 shape manifest.

macOS/HVF regression for the encrypted real-model path:
```bash
make test-llm-real-hvf
```
This rebuilds the hardened encrypted kernel under `.state/llm-target-enc`, stages a boot-ready image with persisted LLM config/registry under `.state/llm-preloaded-encrypted.img`, boots it with HVF, verifies `encryption=on mode=provisioned-hmac`, confirms the TinyStories 20M model is auto-selected and auto-loaded on boot, runs two prompts, and checks the post-run LLM status.
The test keeps the full transcript at `.state/tests/llm-real-hvf.expect.log` and writes latency summaries to `.state/tests/llm-real-hvf.summary.txt`.

QEMU regression for the workflow engine and integrity baseline path:
```bash
make test-agent-workflows
```
This boots the `agentic-os` build, refreshes an integrity baseline, tampers a monitored file under `/etc/agentic`, disables the firewall, forces the agent workflows from the CLI, and verifies the journal/status output reports both the firewall audit failure and the integrity mismatch.

QEMU regression for the data-driven tool/skill registry and router:
```bash
make test-agent-route
```
This boots the `agentic-os` build and checks that the agentic seed installs (`failed=0`) and loads 76 tools and 54 skills. It then checks that `agent route` ranks `fw_status` and `rag_query` for a firewall/RAG request without widening, that a tool added with `agent tool add` is scored and routable immediately, and that `llm prompt set planner.rules` with a placeholder that template does not allow is rejected. It is part of `make test-qemu-ci`.

QEMU regression for bounded LLM fault remediation:
```bash
make test-agent-llm-remediation
```
This boots the same encrypted `agentic-os` image, forces a deterministic `manifest-read-failed` engine fault with a bad `llm open` path, runs `agent workflow run triage`, and verifies the agent performs a bounded reload of the selected model. The regression checks that `llm status` first reports the failure, then returns to `error=none`, and that `agent status` increments `llm_reloads` with a nonzero `remediation_tick`.

Interactive macOS/HVF launch for the encrypted real-model path:
```bash
make run-llm-real-hvf
```
This uses the same hardened build and encrypted staging flow, then drops you into the UART CLI with the TinyStories 20M model already selected and loaded from persisted config. Once the prompt appears, run:

```text
llm status
llm infer 32 tell me a short story about a clinic robot
```

Interactive 4K auto-port launch for the same real-model path:
```bash
make run-hvf-4k-auto LLM_REAL=1
```
This reuses the boot-ready encrypted LLM image, auto-picks forwarded ports and a non-busy disk path, and launches the guest in the 4K HVF profile while keeping the model ready to infer at the CLI prompt.

On macOS hosts where the Homebrew QEMU binary lacks the Hypervisor entitlement and `run-hvf*` falls back to TCG, the launcher now uses the validated higher-resource profile by default: 8 guest vCPUs, 8192 MB RAM, and the existing single auto-selected in-kernel NPU backend.

See `docs/architecture/llm-runtime.md` for the runtime format and current limits.

Prepare MP4/H.264 media for NexusAI OS playback with FFmpeg:
```bash
make video-prepare VIDEO_IN=assets/video.mp4 VIDEO_MODE=mjpeg VIDEO_SIZE=320x240 VIDEO_FPS=24 EDGE_VIDEO_PATH=/videos/video_out.mjpeg
```
Use macOS hardware acceleration (VideoToolbox) for conversion:
```bash
make video-prepare-hw VIDEO_IN=assets/video.mp4 VIDEO_MODE=mjpeg VIDEO_SIZE=320x240 VIDEO_FPS=24 EDGE_VIDEO_PATH=/videos/video_out.mjpeg
```
If ffmpeg is not installed yet, preview commands without converting:
```bash
make video-prepare VIDEO_IN=assets/video.mp4 VIDEO_MODE=mjpeg VIDEO_DRY_RUN=1 EDGE_VIDEO_PATH=/videos/video_out.mjpeg
```
or directly:
```bash
python3 tools/ffmpeg_prepare_video.py --input assets/video.mp4 --mode mjpeg --size 320x240 --fps 24 --hwaccel videotoolbox --edge-path /videos/video_out.mjpeg
```
Then run in NexusAI OS console:
```text
video mjpeg /videos/video_out.mjpeg
```

Inspect MP3 stream metadata in NexusAI OS console:
```text
video mp3 /audio/sample.mp3
```

Binary upload helpers in NexusAI OS CLI (used by automation):
```text
writehex <path> <hex>
appendhex <path> <hex>
```

Console/SFTP write policy (2026-10-20): operator-reachable mutation verbs
(`write`, `append`, `writehex`, `appendhex`, `touch`, `cp`, `mkdir`, `rm`,
`rmdir`, `mv`, the `edit`/`nano` save, vga/camera capture saves, and SFTP
OPEN-write/REMOVE/MKDIR/RMDIR/RENAME) are governed by the operator
filesystem ACL (`src/kernel/fs_write_policy.rs` engine +
`src/kernel/fs_acl.rs` store).  Default posture: `/var`, `/rec`,
`/sandbox`, `/opt/nxskills`, `/opt/nxapps`, `/opt/nxdrivers`, `/opt/nxmodels`,
`/videos` and `/agent-chat.py` are `rw`;
everything else is `ro`.  Manage per-file/per-folder permissions with
`fs acl list` / `fs acl check <path>` / `fs acl set <ro|rw|deny> <prefix>` /
`fs acl remove <prefix>` — longest matching prefix wins, `deny` also
blocks reads, a folder with a rule inside it cannot be renamed or moved,
and the table persists in `/etc/agentic/fs_acl.conf`
(kernel-written only; unreachable from the console write verbs).
All changes and denials are audit-logged (`fs_acl` / `console_write` /
`console_read` / `sftp_write` / `sftp_read`).

Header I2C/SPI buses (Orange Pi 5B; empty table elsewhere): `bus list`,
`bus enable <bus> [freq=<hz>]`, `bus disable <bus>`, `i2c scan <bus>`,
`i2c read <bus> <addr> <n> [reg=<r>] [addrsize=8|16]`,
`i2c write <bus> <addr> <hex> [reg=<r>] [addrsize=8|16]`,
`spi xfer <bus> <cs> <hex> [rx=<n>] [mode=0-3] [hz=<n>]`. Header buses are off
until enabled (persisted in `/etc/agentic/hw_bus.conf`); kernel-owned buses are
refused for every verb. Python: `machine.I2C` / `machine.SPI`
([docs/python_api/machine.md](python_api/machine.md)). Header pin mapping
and SPI4 CS0 are board-verify.

One-step convert + upload + play (requires QEMU run with SSH forwarding and sshd running):
```bash
make video-push-play VIDEO_IN=assets/video.mp4 VIDEO_MODE=mjpeg VIDEO_SIZE=320x240 VIDEO_FPS=24 VIDEO_HWACCEL=videotoolbox EDGE_VIDEO_PATH=/videos/out.mjpeg VIDEO_PUSH_HOST=127.0.0.1 VIDEO_PUSH_PORT=2222
```

SFTP file transfer (requires QEMU with SSH port forwarding and sshd running):
```bash
# Start QEMU with SSH forwarding
make run-ssh

# sshd is initialised at boot. Its listener opens on port 22 only when the SSH
# key policy is satisfied (a required key is enrolled and usable); otherwise it
# stays closed until then (`sshd status`, `sshd start`).
# NexusAI OS boots with password auth disabled and key-required policy enabled.
# For lab-only password access, first use the local UART console:
#   ssh key off
#   sshd password <temporary-password>
# Then connect from another terminal:
sftp -P 2222 -o "StrictHostKeyChecking=no" root@127.0.0.1

# SFTP commands:
# ls                 - list files
# cd /videos         - change directory
# put local.mp4      - upload file
# get remote.mjpeg   - download file
# mkdir /data        - create directory
# rm file.txt        - delete file
# exit               - disconnect

# Or use SCP for quick one-off uploads:
scp -P 2222 -o "StrictHostKeyChecking=no" video.mp4 root@127.0.0.1:/videos/

# File managers also work (tested with FileZilla, Cyberduck):
# Protocol: SFTP - SSH File Transfer Protocol
# Host: 127.0.0.1
# Port: 2222
# Username: root
# Password: <temporary-password set with `sshd password <pw>`>
```

Remote app/tool development (`tools/nxdev.py`): deploy and debug MicroPython
or Wasm apps over the same authenticated Ethernet SSH/SFTP service, with
host-key pinning, read-back-verified uploads, app exit propagation, interactive
console access, log download, and configuration commands:
```bash
python3 tools/nxdev.py --host 127.0.0.1 --port 2222 --user admin \
  --identity ~/.ssh/nexusai_admin --known-hosts ~/.ssh/nexusai_known_hosts \
  tool push hello ./hello/ --run
```
See [Remote development with `nxdev`](development/remote-developer-tool.md);
`make test-nxdev` runs the host tests and `make test-nxdev-e2e` exercises the
workflow against a real OS in QEMU.

Loadable signed drivers (feature `driver-modules`, default-on): freestanding C
and `no_std` Rust AArch64 modules use the same NXDRV/NSMF package protocol and
can be compiled, signed, pushed, and probed without rebuilding the OS. Examples
cover both languages and execution models: `examples/nxdrivers/{virtual_probe,
rust_probe,native_irq,rust_native_irq}`. The descriptor binds code to its
lifecycle and bus/address. One-shot EL0 probes run sandboxed; one native EL1
module can run resident, poll from the service pump, receive IRQs, and be
deinitialized/unmapped on removal. Native C and Rust code is fully privileged
and must be review-signed. `nxdev driver push|list|scan|run|remove` deploys
packages; `/opt/nxdrivers` restores them at boot. PnP is on by default for
signed EL0 I²C packages: installation, boot restore and signed-address
connection edges probe automatically, continuous presence does not relaunch,
and `driver pnp status|on|off` controls the RAM-only setting. The VS Code new
driver workflow and `nexusai-os new-driver ... --lang rust` scaffold either
language without deploying. See
[Loadable, plug-and-play drivers](development/loadable-drivers.md) for the
exact protocol, build/install commands and `make test-driver-e2e`; board
verification is pending.

Host-backed SSH policy storage workflow:
- `make ssh-policy-save` exports current in-kernel SSH policy to `.state/ssh_policy.hex`
- `make ssh-policy-restore` boots, imports policy from `.state/ssh_policy.hex`, and prints active policy

SSH auth hardening operations:
- `ssh auth list` shows authorized Ed25519 keys (allowlist)
- `ssh auth add <64hex>` / `ssh auth del <64hex>` manage allowlist entries
- `ssh auth save` / `ssh auth load` persist allowlist entries to `/etc/ssh_authkeys.bin`
- `sshd throttle status` (or `list`) shows active per-IP failure counters and lockout timers
- `sshd throttle clear` clears lockout/failure state after incident response

Storage inventory operations:
- `storage rescan` re-enumerates PCI storage and controller devices
- `storage status` now shows detected device kind and PCI address for real hardware inventory

Real block storage notes:
- NexusAI OS now prefers a `virtio-blk` filesystem backend at boot when QEMU exposes a `virtio-blk-pci` device
- Filesystem metadata and file contents are stored on the virtio block disk instead of only in RAM when that backend is active
- Other detected storage classes (NVMe, SATA/AHCI, RAID, xHCI) are inventory-only for the filesystem. An NVMe block driver (`src/drivers/blk_nvme.rs`) exists but is used only as an interaction-log collector device (QEMU-tested; RK3588 has no PCIe host driver)

NPU target profile builds:
- `make build-rk3588`
- `make build-hailo`
- `make build-ethosu`
- `make build-nvidia`
- `make build-vendorfw`
- `make build-ti-tidl`

Display-native profile build:
- `make build DISPLAY_FEATURES=display-native-rk3588`
- `make build DISPLAY_FEATURES=display-native-rpi`
- `make build DISPLAY_FEATURES=display-native-arduino-ventuno-q`
- `make build DISPLAY_FEATURES=display-native-ti-am62x`
- `make build DISPLAY_FEATURES=display-virtio-gpu`
- `make build-display-rk3588`
- `make build-display-rpi`
- `make build-display-ventuno-q`
- `make build-display-ti-am62x`

Board profile builds:
- `make build-orangepi-ai-station`
- `make build-orangepi-5-ultra`
- `make build-arduino-ventuno-q`
- `make build-ti-am62x`
- `make build-raspberry-pi`
- `cargo build --target aarch64-unknown-none --features board-orangepi-ai-station`
- `cargo build --target aarch64-unknown-none --features board-orangepi-5-ultra`
- `cargo build --target aarch64-unknown-none --features board-arduino-ventuno-q`
- `cargo build --target aarch64-unknown-none --features board-ti-am62x`
- `cargo build --target aarch64-unknown-none --features board-raspberry-pi`

Board flashing and boot-media guidance:
- `make flash` (`scripts/flash.sh`) is the flashing command in use; it builds the image and writes the SD card for the Orange Pi 5B. See "End-to-end flasher" below. The packaging, sync and SD-card targets further down are the per-board flows for the other board profiles, none of which is verified on silicon.
- `docs/architecture/flashing-strategy.md`
- `docs/architecture/flash-tooling-smoke-tests.md`

Board packaging targets:
- `make image-all-boards`
- `make image-orangepi-ai-station`
- `make image-orangepi-5-ultra`
- `make image-arduino-ventuno-q`
- `make image-ti-am62x`
- `make image-raspberry-pi`
- `make image-raspberry-pi RPI_FIRMWARE_DIR=/path/to/raspberrypi/bootfiles`
- `bash scripts/prepare_default_board_images.sh`
- `bash scripts/prepare_default_board_images.sh --dry-run`
- `bash scripts/prepare_board_images.sh --boards all`
- `bash scripts/prepare_board_images.sh --boards orange-pi`
- `bash scripts/prepare_board_images.sh --boards edge`
- `bash scripts/prepare_board_images.sh --boards raspberry-pi --rpi-firmware-dir /path/to/raspberrypi/bootfiles`

Default board image configuration:
- `scripts/board_image_defaults.env`
- Copy this file for site-specific defaults, then run `bash scripts/prepare_default_board_images.sh --config /path/to/custom.env`.

End-to-end flasher (`make flash` → `scripts/flash.sh`) saved defaults:
- `make flash-config BOARD=orangepi-5b DEVICE=/dev/diskN DEV=1` writes the untracked `.state/flash.conf`; afterwards `make flash` needs no arguments. Optional `KEEP_MOUNTED=1`, `KV_SEED=auto|regen|stale|off`.
- One 5B image (2026-11-29): `make flash` builds the full image (8-core kernel, primary model, OLMoE slots, prompt seed); `MODELS=0` / `--no-models` builds the kernel-only image for driver work. `--variant` / `VARIANT=` were removed.
- Servers the image trusts at first boot (2026-12-06): `make flash SERVER_ANCHORS="api.example.org" SERVER_PINS="10.0.0.5=<sha256 hex>"` bakes CA trust anchors and leaf pins into the kernel (`host[:port]` is fetched and checked against this machine's CA store, `host=<hex>` is taken as given); a console `server-pin add` does not survive a reboot on these images. A default image still accepts ML-DSA-65 chains only. See `docs/security/OUTBOUND_TLS_SERVER_AUTH.md`.
- KV seed (5B full image): before building, `make flash` checks `.state/kv-region.bin` against the current `.agents/nexusai/` data and runs `make gen-kv-seed-mac` (~25 min) only when it is missing or stale (`KV_SEED=auto`, default). `regen` always regenerates, `stale` ships it anyway, `off` leaves it to the image build (which refuses a stale seed).
- `make flash-config-show` / `make flash-config-clear`. Command-line flags (`make flash BOARD=…`) override the file.
- Where the image goes: 5B images are built in `.state/rk3588-boot/`. A new build deletes the earlier whole-card images in that folder, and after a successful flash the built image is deleted too (a 5B image is about 13 GiB and the card has it). `KEEP_IMAGE=1` (`--keep-image`) keeps it; a `--skip-image` run never deletes the image it reused.
- The SD drive is checked before anything is built. With no device given, or a saved one that is gone (macOS disk numbers change on replug), `make flash` looks for a card: one is selected; none or several list the disks and ask for a path (a blank answer, or no terminal input, aborts before the build). External disks that do not report removable media (backup SSDs) are never auto-selected; type the path or pass `DEVICE=` if you mean it. A device named on the command line is never substituted.
- The final yes/no prompt always stays and shows the target disk's size and media name. Auto-detection refuses `FLASH_CONFIRM=1`, so an unattended flash has to name its disk.
- A reflash KEEPS the card's EFS2 data volume (recordings, users, audit chain). A card last written under another build host's FS key then boots degraded (resolve with `format fs CONFIRM` at the local console); `WIPE_FS_VOLUME=1` (`flash_device.py --wipe-fs-volume`) destroys the volume after a typed `WIPE`.

Board sync-to-media targets:
- `make flash-orangepi-ai-station BOOT_MOUNT=/Volumes/NXAI_OPI`
- `make flash-orangepi-5-ultra BOOT_MOUNT=/Volumes/NXAI_OPI5`
- `make flash-arduino-ventuno-q BOOT_MOUNT=/Volumes/NXAI_VQ`
- `make flash-ti-am62x BOOT_MOUNT=/Volumes/NXAI_TI`
- `make flash-raspberry-pi BOOT_MOUNT=/Volumes/bootfs`
- `make flash-raspberry-pi BOOT_MOUNT=/Volumes/bootfs RPI_FIRMWARE_DIR=/path/to/raspberrypi/bootfiles`
- `bash scripts/prepare_board_images.sh --boards all --sync-orangepi-ai-station /Volumes/NXAI_OPI --sync-orangepi-5-ultra /Volumes/NXAI_OPI5 --sync-arduino-ventuno-q /Volumes/NXAI_VQ --sync-ti-am62x /Volumes/NXAI_TI --sync-raspberry-pi /Volumes/bootfs`

SD card preparation targets:
- GUI wizard:
	- `make board-media-gui`
	- `bash scripts/prepare_board_media.sh --gui`
	- `python3 scripts/prepare_board_media_gui.py`
	- Build a no-Python-runtime GUI executable: `make board-media-gui-exe GUI_EXE_ARGS="--install-deps --python /usr/bin/python3"`
	- Direct build script form: `bash scripts/build_board_media_gui_executable.sh --install-deps --python /usr/bin/python3`
	- After packaging, launch `dist/NexusAIMediaWizard` or `dist/NexusAIMediaWizard.app`. Run it from this checkout, or set `NEXUSAI_MEDIA_REPO=/path/to/OS`.
- Unified selection script:
	- Interactive: `bash scripts/prepare_board_media.sh`
	- Explain choices: `bash scripts/prepare_board_media.sh --explain`
	- List removable devices: `bash scripts/prepare_board_media.sh --list-devices`
	- Package only: `bash scripts/prepare_board_media.sh --board edge --package-only`
	- Mounted card: `bash scripts/prepare_board_media.sh --board ti-am62x --mount-point /Volumes/NXAI_TI`
	- Format card: `bash scripts/prepare_board_media.sh --board raspberry-pi --device /dev/diskN --format --yes --rpi-firmware-dir /path/to/raspberrypi/bootfiles`
	- Make wrapper: `make board-media BOARD_MEDIA_ARGS="--board orangepi-5-ultra --mount-point /Volumes/NXAI_OPI5"`
- The unified script prints a plan summary before it runs. Device-format mode also prints a `DESTROYS DATA` warning and requires `--yes`.
- Safe mounted-volume mode:
	- `make sd-card-orangepi-ai-station BOOT_MOUNT=/Volumes/NXAI_OPI`
	- `make sd-card-orangepi-5-ultra BOOT_MOUNT=/Volumes/NXAI_OPI5`
	- `make sd-card-arduino-ventuno-q BOOT_MOUNT=/Volumes/NXAI_VQ`
	- `make sd-card-ti-am62x BOOT_MOUNT=/Volumes/NXAI_TI`
	- `make sd-card-raspberry-pi BOOT_MOUNT=/Volumes/bootfs RPI_FIRMWARE_DIR=/path/to/raspberrypi/bootfiles`
- Explicit device-format mode:
	- macOS: `make sd-card-raspberry-pi SD_DEVICE=/dev/diskN SD_FORMAT=1 SD_YES=1 RPI_FIRMWARE_DIR=/path/to/raspberrypi/bootfiles`
	- Linux: `make sd-card-ti-am62x SD_DEVICE=/dev/sdX SD_FORMAT=1 SD_YES=1`
	- Linux eMMC/SD node example: `make sd-card-arduino-ventuno-q SD_DEVICE=/dev/mmcblk0 SD_FORMAT=1 SD_YES=1`
- Direct script form:
	- `bash scripts/prepare_sd_card.sh --board ti-am62x --mount-point /Volumes/NXAI_TI`
	- `bash scripts/prepare_sd_card.sh --board raspberry-pi --device /dev/diskN --format --yes --rpi-firmware-dir /path/to/raspberrypi/bootfiles`

Board preflight verification targets (no writes):
- `make preflight-orangepi-ai-station BOOT_MOUNT=/Volumes/NXAI_OPI`
- `make preflight-orangepi-5-ultra BOOT_MOUNT=/Volumes/NXAI_OPI5`
- `make preflight-arduino-ventuno-q BOOT_MOUNT=/Volumes/NXAI_VQ`
- `make preflight-ti-am62x BOOT_MOUNT=/Volumes/NXAI_TI`
- `make preflight-raspberry-pi BOOT_MOUNT=/Volumes/bootfs`
- `make preflight-raspberry-pi BOOT_MOUNT=/Volumes/bootfs RPI_FIRMWARE_DIR=/path/to/raspberrypi/bootfiles`
- `bash scripts/prepare_board_images.sh --boards all --verify-only --sync-orangepi-ai-station /Volumes/NXAI_OPI --sync-orangepi-5-ultra /Volumes/NXAI_OPI5 --sync-arduino-ventuno-q /Volumes/NXAI_VQ --sync-ti-am62x /Volumes/NXAI_TI --sync-raspberry-pi /Volumes/bootfs`

Orange Pi RK3588 U-Boot load address:
- The all-board script and Orange Pi image targets use `0x00480000` by default, matching `linker_rk3588.ld`.
- Manual U-Boot command: `fatload mmc 0:1 0x00480000 kernel.bin && go 0x00480000`

Generic edge U-Boot load address:
- Ventuno Q and TI AM62x image targets use `0x40080000` by default, matching `linker.ld`.
- Manual U-Boot command: `fatload mmc 0:1 0x40080000 kernel.bin && go 0x40080000`

Flash tooling smoke test target (CI-safe, no hardware required):
- `make test-flash-tools`
- Runs package + preflight + sync checks in a temporary directory and verifies manifest generation.

Flash verification and audit output:
- Sync commands now verify mount path safety, expected volume label, and board-specific required files before copy.
- If `RPI_FIRMWARE_DIR` is supplied, Raspberry Pi sync enforces firmware completeness (`start*.elf`, `fixup*.dat`, `*.dtb`, `overlays/`).
- After copy, sync prints per-file size and SHA-256 checksums and writes a timestamped manifest under `.state/flash-manifests`.
- Override labels or manifest output path with:
	- `ORANGEPI_VOLUME_LABEL=<label>`
	- `VENTUNO_Q_VOLUME_LABEL=<label>`
	- `TI_AM62X_VOLUME_LABEL=<label>`
	- `RPI_VOLUME_LABEL=<label>`
	- `FLASH_MANIFEST_DIR=<path>`

Arduino Ventuno Q compatibility profile builds:
- `make build-arduino-ventuno-q`
- `cargo build --target aarch64-unknown-none --features display-native-arduino-ventuno-q`
- `cargo build --target aarch64-unknown-none --features camera-arduino-ventuno-q`
- `cargo build --target aarch64-unknown-none --features board-arduino-ventuno-q`

Texas Instruments AM62x profile builds:
- `make build-ti-am62x`
- `cargo build --target aarch64-unknown-none --features display-native-ti-am62x`
- `cargo build --target aarch64-unknown-none --features camera-ti-am62x`
- `cargo build --target aarch64-unknown-none --features npu-ti-tidl`
- `cargo build --target aarch64-unknown-none --features board-ti-am62x`

Monotonic backend profile builds:
- `cargo build --target aarch64-unknown-none --features monotonic-tpm`
- `cargo build --target aarch64-unknown-none --features monotonic-secure-element`
- `cargo build --target aarch64-unknown-none --features monotonic-efuse`

Cellular modem profile builds:
- `make build-modem-quectel`
- `make build-modem-simcom`
- `make build-modem-generic`
- `cargo build --target aarch64-unknown-none --features modem-quectel`
- `cargo build --target aarch64-unknown-none --features modem-simcom`
- `cargo build --target aarch64-unknown-none --features modem-generic-at`

Validation helpers:
- `make test-python` runs the MicroPython compatibility suite plus host-side CLI regressions including SSH hardening and pip support wiring
- `make test-nxgraph` boots QEMU and asserts the `ai nxgraph selftest` NPU-backend path; `make test-nxgraph-fidelity` re-runs the host compiler fidelity gate on the NXGraph fixtures; `make gen-nxgraph-blobs MODEL=…` / `make gen-vision-blobs` stage the INT8 dispatch blobs (build-time-baked — rebuild after staging)
- `make test-gui-python` boots QEMU, verifies the `gui python` launcher path, asserts fullscreen `demo:mjpeg` frame advancement, and checks the `gui illustration` Media preview path
- `make test-pip-cli` boots headless QEMU and validates live `pip install`, `pip list`, `pip show`, Python import, and uninstall behavior through the serial CLI
- `make test-sshd-hardening-cli` runs only the SSH hardening CLI/doc regression check
- `make test-wasm-app` boots QEMU twice on one disk and drives the Wasm app sandbox: exit codes, traps, time limit, Ctrl-C, guest OOM, bad modules, then signed capability grants, a wrongly signed manifest and a tampered module
- `python3 tools/extract_vga_dumphex.py --input .state/assess/boot-widget-capture.log --output-dir .state/assess/extracted --png` converts boot-widget serial framebuffer dumps into viewable images for GUI inspection

Python package notes:
- `pip install <path.py>` copies a local single-file module into `/packages/<name>.py`
- `pip install https://.../module.py` downloads a direct HTTPS single-file module into `/packages`
- `pip list`, `pip show <name>`, and `pip uninstall <name>` work from the NexusAI OS shell and from the Python REPL shorthand
- `python -c "import pip; print(pip.list())"` works from the DigiCyst shell for one-shot Python execution
- `python -m pip --version` and `python -m pip list` are supported aliases for the device-side pip shim
- `import pip` is available inside MicroPython for script-driven installs and inventory queries
- `make export-pypi-singlefile PKG=six` downloads a PyPI release on the host, extracts a compatible single-file module when possible, and writes it to `.state/pypi-export/`
- `make push-pypi-singlefile PKG=six` exports the module on the host, uploads it to DigiCyst over the existing SSH CLI helper, and runs `pip install` on-device
- Host export is intentionally constrained to archives that contain one clear single-file module; multi-file packages still need a fuller installer

Rust apps (WebAssembly sandbox, feature `wasm-apps`, **[QEMU]**):
- `make app-build APP=examples/nxapps/hello` builds an ordinary `std` Rust crate for `wasm32-wasip1` into `target/nxapps/<name>.wasm`; copy it to `/opt/nxapps/` on the device
- `app run [--time <s>] <name> [args...]`, `app list`, `app info <name>` run and inspect apps in the wasmi interpreter (fuel-sliced, 64 MiB memory cap, 60 s default time limit, Ctrl-C)
- Unsigned apps get no capabilities; `make app-sign APP=<name> KEY=<pem> SCRIPT_ID=<32..63> VERSION=<n> CAPS=fs-read,fs-write` signs an NSMF manifest bound to the module hash that grants file access under `/sandbox/<name>/` (UCF SBX-001)
- Guide: `docs/development/rust-apps.md`

Workflow files (deployable agent workflows; device commands **[QEMU]**, the `nxdev` SSH transport host-tested against a simulated device only):
- A workflow is one JSON or YAML file (`format: nxworkflow/1`): named steps, each calling a tool already on the device, with optional `needs` ordering and string inputs
- `python3 tools/nxdev.py workflow new|check|push|run|list|remove` writes a starter file, validates it with the device's own rules, deploys it over SSH and runs it; no OS rebuild
- On the device: `agent workflow install <file.json>`, `list`, `show <name>`, `run <name> [k=v ...]`, `remove <name>`; an installed workflow is stored as a skill, survives reboot, is routable by the planner and every install/removal is audited
- A workflow gains no authority: it can only call registered tools, running needs the `agent skill run` autonomy tier, the agent cannot install or remove one, and the publisher name is an unverified label until signed packages land
- Example `examples/nxworkflows/ward-morning-check/`; guide: `docs/development/workflows.md`; `make test-workflow-deploy`
- Agent packages (`nxpackage/1`): tools, skills, workflows, prompts, policies and configured agents in one signed manifest, installed after an Admin confirms on the device. Example `examples/nxpackages/acme-ward-kit/`; guide: `docs/development/packages.md`; `make test-package-deploy` (QEMU; not board-tested)

gRPC protobuf helper:
- `python3 tools/grpc_proto_helper.py encode-health-check --output .state/health.req`
- `python3 tools/grpc_proto_helper.py decode-health-check-response --input .state/health.resp`
- `python3 tools/grpc_proto_helper.py decode-device-status --input .state/device.resp`

## Run (QEMU)
```bash
make run
```

High-resource TCG launch without HVF:
```bash
make run-tcg-max
```

`make run-tcg-max` keeps the normal non-HVF QEMU path, switches to `-accel tcg,thread=multi`, sizes `QEMU_SMP` from the host logical CPU count, and sizes `QEMU_MEM` from host RAM minus a reserve for macOS. Override the auto-sizing when needed with `RUN_TCG_MAX_SMP`, `RUN_TCG_MAX_MEM_MB`, or `RUN_TCG_MAX_HOST_RESERVE_MB`.

`make run-tcg-max` caps its default guest SMP to `4` (`RUN_TCG_MAX_SAFE_SMP`) unless you explicitly override `RUN_TCG_MAX_SMP`. The `virt` kernel uses the GICv2 MMIO layout; its boot stacks allow up to 8 cores (`BOOT_STACK_MAX_CORES`).

Example:
```bash
make run-tcg-max RUN_TCG_MAX_SMP=10 RUN_TCG_MAX_MEM_MB=12288 RUN_GL=off
```

On macOS, `make run` now defaults to the stable non-GL `virtio-gpu-pci` path with the Cocoa display backend. This avoids the host-side SDL/Cocoa main-thread abort seen with `virtio-gpu-gl-pci`. Use `make run-virgl` only on a QEMU build and host setup that you know can run virgl safely.

If you invoke an `run-hvf*` target on macOS and the installed `qemu-system-aarch64` binary is missing the `com.apple.security.hypervisor` entitlement, the Makefile now prints a short HVF warning and falls back to the non-HVF TCG path instead of exiting immediately.

On this fallback path, the launcher also forces the stable non-GL `virtio-gpu-pci` display mode by default, even if you asked for `RUN_GL=on`. The current guest boot/UI path is still 2D-only, and some Homebrew QEMU + SDL GL combinations on macOS show a black window even while the guest reports successful frame flushes. If you intentionally want to keep testing that host GL path, override it with `RUN_HVF_TCG_FALLBACK_GL=on`.

For the same reason, `run-hvf-4k*` no longer tries to emulate a full 3840x2160 GUI when it has to downgrade to TCG on this Mac. The fallback now clamps the guest window to `2560x1440` by default so the dashboard and interactive GUI stay responsive. If you explicitly want to keep the larger resolution anyway, set `RUN_HVF_TCG_FALLBACK_KEEP_RES=1`.

The UART CLI stays in the terminal that launched `make run`, not in the Cocoa display window. Press `Ctrl+C` in that terminal to stop QEMU.

If the Qwen2.5 pack `.state/qwen25.nxllm` is present (`RUN_LLM_MANIFEST`, `RUN_LLM=auto`), `make run` automatically stages an `agentic-os` disk image with that local model preselected for UART chat. In that mode, typing `hello` at the UART prompt is routed to the OS agent. To force the older non-LLM disk path, run `make run RUN_LLM=off`.

Board-specific display profile runs:
```bash
make run-ventuno-q-display
make run-ventuno-q-display-8s
make run-ti-am62x-display
make run-ti-am62x-display-8s
```

Experimental QEMU virtual-screen profile (opens a display window):
```bash
make run-qemu-virt-screen
```

This target opens the QEMU display window and keeps the UART console in your terminal.
It requires a QEMU build that includes the `ramfb` device.

Experimental QEMU virtual-screen profile (8s bounded, macOS-safe):
```bash
make run-qemu-virt-screen-8s
```

Use this to quickly confirm both boot screen (GUI window) and boot logs/CLI prompt (terminal).

If the local QEMU window is inaccessible, use VNC display fallback:
```bash
make run-qemu-vnc
```
or bounded:
```bash
make run-qemu-vnc-8s
```
These targets pick the first free VNC port in `5901-5931`.

For a fixed endpoint at `vnc://127.0.0.1:5901`:
```bash
make run-qemu-vnc-5901
```
Then connect from macOS Finder:
- Go -> Connect to Server
- `vnc://127.0.0.1:5901`
- If Screen Sharing still asks for a password, choose **Guest** (QEMU VNC is launched with auth disabled).

macOS alternative with no VNC login flow (recommended if Finder keeps prompting):
```bash
make run-qemu-cocoa
```
This opens a local QEMU window directly and avoids Screen Sharing/VNC authentication behavior.

If you need both the boot screen and UART command console in one run:
```bash
make run-qemu-gui-console
```
This enables the `display-virtio-gpu` kernel feature and launches QEMU with a local GUI window plus serial console in the terminal (using MMIO `virtio-gpu-device` compatible with the current kernel probe path).

Common cursor pitfall on macOS/Cocoa: if QEMU is launched with `show-cursor=on`, the host pointer can be rendered over the guest UI and make the guest cursor look "stuck" even while guest mouse input is working. Keep `show-cursor=off` on interactive GUI launch paths so the visible pointer is the in-guest cursor.

To attempt host-accelerated virtio-gpu rendering on a virgl-capable QEMU build:
```bash
make run-virgl
```
This target requires QEMU to expose `virtio-gpu-gl-pci`. If that device is missing, the target exits immediately with a clear error instead of silently falling back to 2D-only virtio-gpu.

The GL stack (`src/kernel/gles2.rs`) has two backends, selected at `gl_init()`:

- **VirGL** (QEMU with `virtio-gpu-gl-pci`): state and draw calls are translated into VirGL/Gallium command buffers and executed on the host GPU, including FBOs, VAOs, mipmapped textures, `glReadPixels` readback, and (dialect-dependent) compute dispatch.
- **Software** (`src/kernel/glsw.rs`, every other target — including real boards): the same GLES2 API is executed on the CPU — the GLSL compiler's TGSI output is interpreted per vertex/fragment, triangles are rasterized with an edge-function z-buffer pipeline into the VOP2/virtio scanout framebuffer. Supports the GLES2 feature set (shaders, textures with mipmaps, FBO render-to-texture, blending, depth/stencil state, scissor). Limitations: triangle primitives only (no points/lines), no compute, mipmapped min filters sample level 0 (scalar pipeline, no derivatives).
- **Mali compute offload** (`src/kernel/glaccel.rs`, RK3588 boards with `mali-csf`): full-screen `glClear` fills and the per-frame present are executed by the Mali-G610's compute path via a persistent `GlOpsContext` (one AS1 mapping, two prebuilt command streams over the verified `fb_blit_cs` kernel: fill = 1×1 color source scaled up, present = color BO → VOP2 scanout blit, ~0.7 ms/frame on silicon). The same engine also drives the **GUI present**: the vga flush path hands each dirty row-band to `glaccel::present_compose` (a persistent `ComposeBlitContext` over the flip chain's front/back scanout buffers) before falling back to RGA2, then CPU. The GL color buffer is a GPU-visible BO in BGRX order so neither op needs CPU pixel conversion. Triangle rasterization stays on the CPU — the Mali tiler pipeline is currently blocked on silicon (see `docs/superpowers/plans/2026-06-28-mali-compute-fb-fill.md`). The demo line reports `accel=mali-compute` vs `accel=cpu`. Board images need the CSF firmware once: `make stage-mali-csffw` (gitignored blob from linux-firmware; the `image-orangepi-*`/`flash-*` flows auto-stage it when missing). On-board diagnostics: `gpu compute-clear`, `gpu compute-fill`, `gpu blit`, `gpu blit-from`, `gpu blit-loop [n] [async]`.
- **VirGL upload DMA** (QEMU): texture/buffer uploads above 256 bytes go through `TRANSFER_TO_HOST_3D` DMA from the attached backing instead of dword-inlined command-stream writes.

To exercise the full GL pipeline end to end (GLSL compile → 3D indexed draw with depth → 2D blended textured quad → `glReadPixels` of the centre pixel):
```bash
vga gl-demo [frames]
```
This prints the frame count, the read-back centre pixel, the GL error code, and the GL version string (which names the active backend: `VirGL` vs `NexusAI SoftGL`). It works in both QEMU (either backend) and on boards (software backend).

Inside the guest CLI you can inspect the discovered virtio-gpu 3D state with:
```bash
vga 3d-status
```
On a 3D-capable host this reports the feature label, capset count, whether a virgl or virgl2 capset was exposed, and whether the guest driver currently supports 3D submission.

Per-resolution GUI readiness, the 2D/3D acceleration paths, their evidence gates (`make test-gui-resolutions`, `make test-gl-software`, `make test-vga-cli-all`, `make test-hvf-4k`) and the board runs still owed are tracked in `docs/gui/readiness.md`.

If terminal output is empty on your machine, use the log-backed variant:
```bash
make run-qemu-gui-console-log-8s
cat .state/gui-console.log
```
This captures UART output to `.state/gui-console.log` so you can inspect `display output` and `virtio-gpu init status` lines.

For the most reliable diagnostics (no GUI dependency), use:
```bash
make run-qemu-virtio-log-8s
cat .state/virtio-console.log
```
This runs headless with `virtio-gpu-device` and captures UART logs to `.state/virtio-console.log`.

### Time and clock

- At boot the wall clock is seeded from the board RTC (HYM8563 on the Orange Pi 5B, PL031 on QEMU) and then disciplined by SNTP; it is never fabricated. The PL031 path is QEMU-verified; the HYM8563 path awaits 5B verification pending the TIME board batch.
- `time status` shows the time, its quality (`unset|rtc|ntp|manual`) and the last sync; `time sync` syncs now.
- See HANDBOOK §7.7 and `docs/architecture/time-service.md`; `make test-time` runs the QEMU time tests.

### Text editor (`edit` / `nano`)

- `edit <path>` (alias `nano`) opens a nano-style full-screen editor on the console (UART, SSH or virtio keyboard). It sizes itself to the terminal window (80x24 if the terminal does not answer the size query); press `^L` after resizing. `^G` shows every key.
- Files: `^S` save, `^O` write out (asks for a file name, so it also works as save-as), `^X` exit (offers to save).
- Editing: `^K` cut line, `M-6` copy line (repeat either to collect a block), `^U` paste, `^Z`/`M-U` undo, `M-E` redo.
- Search and navigation: `^W` search, `M-W` find next, `^\` replace (Y/N/All), `^_` go to `line[,col]`, `^C` cursor position.
- Moving: arrows, Home/End, PgUp/PgDn, Ctrl+arrows by word, Ctrl+Home/End.
- Options: `M-N` line numbers, `M-I` auto-indent (on by default), `M-Y` syntax colors. `M-x` means Alt+x, or Esc then x.
- Syntax colors are on by default for `.py` (Python) and `.rs` (Rust) files: keywords, builtins and types, strings, numbers, comments, decorators/attributes/macros, and the names that `def`/`class`/`fn`/`struct` define. Multi-line strings and block comments are colored correctly.
- In `.py` files, Tab inserts 4 spaces, and a line ending in `:` indents the next line. Pasted text goes in unchanged (bracketed paste).
- Saves follow the operator FS ACL (`fs acl list`); a read-only path shows `[Read-only]` in the status bar. Files larger than 128 KiB, or with lines longer than 4096 bytes, open truncated (`[Truncated]`), and saving one asks for confirmation first.
- `make test-edit-cli` runs the QEMU end-to-end check; the editor logic is covered by the host `editor_*` tests.

#### Ask AI in the editor (`^T`)

- `^T` opens a prompt box under the text. Type what you want ("add a function that parses this line") and press Enter. The reply streams in under a spinner; Esc or `^C` interrupts it.
- The result is shown as a change to review: green `+` lines are added, red `-` lines are removed. Nothing in the file changes until you press `Y`. `N` rejects, `R` asks again, `E` goes back to edit the request. An accepted change is one undo step (`^Z`).
- Where it writes: with no mark, new code goes at the cursor line. `M-A` sets a mark; move the cursor to cover more lines and `^T` then rewrites those lines.
- Commands in the prompt box: `/fix [what]` (marked lines, or the whole file), `/file <request>` (rewrite the whole file), `/explain [question]` (answers in the panel and changes nothing), `/model` (auto, local, remote), `/help`.
- For a Python file (`.py`) the model is the coder model when one is loaded (`llm coder status`), also when `llm priority` puts remote first; the name at the right of the hint row shows which one is used. `/model` switches to the chat model or the remote one for this editor session.
- For other files, or with no coder loaded, the model is the one the console chat uses: the loaded on-device model, or `llm remote` when that is configured and `llm priority` allows it. The first remote request of an editor session asks before any file text leaves the device.
- A small on-device model works best on short pieces: one function, a loop, a fix to a few marked lines. How much text it can take follows the model's context size; the panel says so when a request is too large.
- The prompts are data, not code: `.agents/nexusai/prompts/editor/*.md`, editable on the device with `llm prompt set editor.<name>`.
- `make test-edit-ai` drives the whole loop in QEMU against a synthetic test model; the parsing, reply clean-up and diff logic are covered by the host `editor_ai_*` tests.

## gRPC Client Example

NexusAI OS includes built-in TLS-protected gRPC services on port `50051` and a unary client CLI.
Targets may be a hostname (resolved through the interface's DHCP/static DNS servers and gated by NetPolicy) or a numeric IPv4 address.
If the certificate name differs from the IP, use `authority@ip:port` so SNI uses `authority` while TCP connects to `ip:port`.

Built-in service methods:
- `/grpc.health.v1.Health/Check`
- `/nexusai.device.v1.DeviceInfo/GetStatus`
- `/nexusai.audit.v1.AuditLog/GetEntries`
- `/nexusai.Metrics/StreamUtilization`, `/nexusai.Logs/StreamEntries`, `/nexusai.NPU/StreamResults` (streaming; see docs/MGMT_CHANNELS.md)

For RPCs with an empty protobuf request body, pass `-` as the request path.
That is enough for the built-in health and device-status services.

Health-check example from the NexusAI OS CLI:
```bash
grpc call 10.0.2.15:50051 /grpc.health.v1.Health/Check - /var/health.resp
```

Download `/var/health.resp` from NexusAI OS, then decode it on the host:
```bash
python3 tools/grpc_proto_helper.py decode-health-check-response --input .state/health.resp
```

Expected response:
```json
{
	"status": "SERVING",
	"status_code": 1
}
```

Device-status example:
```bash
grpc call 10.0.2.15:50051 /nexusai.device.v1.DeviceInfo/GetStatus - /var/device.resp
```

Then decode the downloaded response on the host:
```bash
python3 tools/grpc_proto_helper.py decode-device-status --input .state/device.resp
```

If you need a non-empty `HealthCheckRequest` with a specific service name, generate a protobuf payload on the host:
```bash
python3 tools/grpc_proto_helper.py encode-health-check --service grpc.health.v1.Health --output .state/health.req
```

Upload it to NexusAI OS and call:
```bash
grpc call 10.0.2.15:50051 /grpc.health.v1.Health/Check /var/health.req /var/health.resp
```

MicroPython can use the same client path:
```python
import grpc

channel = grpc.secure_channel('10.0.2.15:50051', grpc.ssl_channel_credentials())
call = channel.unary_unary('/grpc.health.v1.Health/Check')
response = call(b'')
print(response)
```

Notes:
- `grpc call` currently supports unary-unary RPCs only.
- The request and response files are raw protobuf payloads, not `.proto` text or gRPC wire frames.
- Host names are resolved through DNS and gated by NetPolicy (see above). The server is authenticated by the outbound TLS rules: an operator leaf pin or a trust anchor per host (`server-pin`, `docs/security/OUTBOUND_TLS_SERVER_AUTH.md`); a target with neither is refused by default. There is no CA bundle.
- The built-in gRPC server on port `50051` is TLS 1.3 only (no plaintext mode) and its device and audit services require a client certificate (mTLS).

If interactive CLI input is not working, capture VGA status non-interactively:
```bash
make vga-status
```
This boots briefly, sends `vga status` over serial, and prints the captured status line.

Run with RK3588 native display profile enabled:
```bash
make run-rk3588-display
```

Run with RK3588 native display profile (8s bounded):
```bash
make run-rk3588-display-8s
```

Run with Raspberry Pi native display profile enabled:
```bash
make run-rpi-display
```

Run with Raspberry Pi native display profile (8s bounded):
```bash
make run-rpi-display-8s
```

Run with TI AM62x native display profile enabled:
```bash
make run-ti-am62x-display
```

Run with TI AM62x native display profile (8s bounded):
```bash
make run-ti-am62x-display-8s
```

Expected serial output includes (status notes are quiet by default since 2026-10-27; build with `NEXUSAI_CONSOLE_NOTICES=1` to see them on the UART, otherwise read `/var/log/console.log`):
- `nexusai: kernel boot start`
- `nexusai: cpu features: CRC32 SHA256 AES PMULL ...` (detected features vary by CPU)
- `nexusai: dc zva block size: 64 bytes` (if DC ZVA is available)
- `nexusai: arm64 + qemu virt baseline online`
- `nexusai: cooperative scheduler online`
- `nexusai: boot allocator probe ok`
- `nexusai: exception vectors installed`
- `nexusai: mmu l2 split map + ro/rw/x policy enabled`
- `nexusai: gic irq routing online`
- `nexusai: virtual timer irq armed (unmasked)`
- `nexusai: interrupts enabled`
- `nexusai: npu backend stub`
- `nexusai: npu submit unavailable`
- `nexusai: npu irq completion signaled`
- `nexusai: npu queue drop observed`
- `nexusai: ota slot confirmed`
- `nexusai: ota active slot switched`
- `nexusai: ota manifest version pinned`
- `nexusai: secure boot policy active`
- `nexusai: ota status clean`
- `nexusai: init supervisor online`
- `nexusai: last reset: <cause> streak=<n> hw=0x…`
- `nexusai: watchdog: <backend> armed timeout_ms=<ms>`
- `nexusai: filesystem initialized`
- `nexusai: display backend software`
- `nexusai: display backend boot-handoff`
- `nexusai: display backend virtio-gpu`
- `nexusai: display backend native-rpi`
- `nexusai: display backend native-rk3588`
- `nexusai: display backend native-ti-am62x`
- `nexusai: uart cli ready`
- `nexusai: type 'help' for commands`
- `nexusai: fs backend persistent-stub`
- `nexusai: fs created /etc`
- `nexusai: fs read config ok`
- `nexusai: fs rename path ok`
- `nexusai: fs delete path ok`
- `nexusai: fs absolute lookup ok`
- `nexusai: fs created /models`
- `nexusai: fs ai blob preallocated`
- `nexusai: fs ai chunk io ok`
- `nexusai: fs root listing ok`
- `nexusai: fs capacity telemetry online`
- `nexusai: ota state restored`
- `nexusai: ota state restore failed`
- `nexusai: ota state key migration complete`
- `nexusai: ota state key migration failed`
- `nexusai: ota restore blocked by revoked key`
- `nexusai: ota restore replay detected`
- `nexusai: ota state sequence accepted`
- `nexusai: monotonic backend tpm-profile`
- `nexusai: monotonic backend secure-element-profile`
- `nexusai: monotonic backend efuse-profile`
- `nexusai: monotonic backend simulated`
- `nexusai: monotonic backend custom`
- `nexusai: monotonic counter floor loaded`
- `nexusai: monotonic counter at genesis`
- `nexusai: ota monotonic policy active`
- `nexusai: page-frame allocator range online`
- `nexusai: page-frame allocator probe ok`

## Smoke Check
```bash
make smoke
```

CLI end-to-end smoke test:
```bash
make test-cli
```

Pip CLI end-to-end smoke test:
```bash
make test-pip-cli
```

VGA hardware-accelerated CLI smoke test (native RK3588 profile):
```bash
make test-vga-cli
```

VGA hardware-accelerated CLI smoke tests (all native profiles):
```bash
make test-vga-cli-all
```

Headless framebuffer verification (works even when GUI says "Display output is not active"):
```bash
make test-vga-headless
```

PCI infrastructure tests:
```bash
# Test high-memory PCI ECAM with virtio-gpu-pci
./test_pci_display.sh

# Test low-memory PCI fallback (highmem=off)
./test_pci_lowmem.sh

# Test MMIO virtio-gpu transport
./test_mmio_gpu.sh
```

## Repository Layout
- `src/boot.S` — ARM64 reset entry symbol (`_start`)
- `src/main.rs` — kernel entry (`kmain`) and panic path
- `src/arch/aarch64.rs` — early architecture helpers
- `src/arch/monotonic.rs` — monotonic counter abstraction (hardware backend + simulated fallback)
- `src/drivers/gic.rs` — GICv2 (QEMU) and GICv3 (RK3588) interrupt controller
- `src/drivers/npu.rs` — NPU device contract, stub backend, RKNPU2 backend selection and scaffold backends (RKNPU2 backend in `src/drivers/rknpu/`)
- `src/kernel/memory.rs` — QEMU memory map and heap range symbols
- `src/kernel/allocator.rs` — lock-free bump allocator for early boot
- `src/kernel/frame_allocator.rs` — lock-free page-frame allocator for 4 KiB frames
- `src/kernel/supervisor.rs` — init/supervisor lifecycle and health manager
- `src/kernel/ota.rs` — OTA A/B slot metadata and state machine prototype
- `src/kernel/security.rs` — key trust/revocation and secure-boot policy primitives
- `src/kernel/cpufeatures.rs` — ARM64 CPU feature detection and hardware-accelerated primitives (SHA-256, CRC32C, DIT, prefetch, fast zeroing)
- `src/kernel/fs.rs` — EFS2 log-structured filesystem (virtio-blk / DWMMC / RAM backends)
- `src/kernel/scheduler.rs` — no-allocation cooperative scheduler
- `src/kernel/vm.rs` — initial EL1 MMU/page-table bootstrap
- `src/drivers/uart.rs` — UART console (PL011 on QEMU, 16550 on RK3588)
- `src/drivers/timer.rs` — ARM64 generic timer wrapper (counter, polling timer, virtual timer IRQ hooks)
- `src/drivers/pci.rs` — PCI ECAM enumeration, BAR programming, and virtio-pci device driver
- `docs/architecture/display-configuration.md` — Raspberry Pi, Orange Pi 5, and TI AM62x display bring-up strategy
- `docs/architecture/flashing-strategy.md` — board-specific flashing and boot-media strategy for Orange Pi AI Station and Raspberry Pi
- `docs/architecture/cpu-features.md` — CPU feature detection, hardware acceleration paths, and side-channel mitigations
- `docs/architecture/pci-implementation.md` — PCI infrastructure design and virtio-gpu integration
- `.agents/nexusai/` — planner data: tool manifests, `SKILL.md` skills, planner prompt templates, `router.json` (see `docs/architecture/agent-skills-and-routing.md`)
- `linker.ld` — load address and section layout (QEMU/edge, `0x40080000`); `linker_rk3588.ld` — RK3588 (`0x00480000`)
- `.cargo/config.toml` — default ARM64 bare-metal target config

## Compliance

NexusAI OS is **designed toward** the frameworks below. This is a list of design targets, not of certifications held: the project holds none.

- SOC2 Type 2, ISO/IEC 27001:2022, ISO/IEC 27701:2019
- ISO 13485:2016, IEC 62304:2006+A1:2015, ISO 14971:2019, IEC 81001-5-1:2021
- HIPAA Security Rule, FDA cybersecurity premarket guidance (2023)

The single source of truth is the **Unified Control Framework**:

- [`docs/compliance/UCF.md`](compliance/UCF.md) — schema and taxonomy
- [`docs/compliance/UCF_CONTROLS.yaml`](compliance/UCF_CONTROLS.yaml) — machine-readable control catalog
- [`docs/compliance/RISK_REGISTER.md`](compliance/RISK_REGISTER.md) — cyber risk register (ISO 27005 + NIST 800-30)
- [`docs/compliance/READINESS_ASSESSMENT.md`](compliance/READINESS_ASSESSMENT.md) — historical (2026-05-06) readiness snapshot with a generated current control-status table

Per-framework cross-walks (`docs/compliance/COMPLIANCE_SOC2_CONTROLS.md`, `docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md`, etc.) are
generated from the UCF — do not edit by hand. Regenerate with:

```bash
python3 tools/compliance/ucf_export.py --emit
```

To report a vulnerability: see [`SECURITY.md`](../SECURITY.md).
