# AGENTS.md — NexusAI OS

Guidance for AI coding agents working in this repository. Read this before
making any change. The operator-facing entry point is `HANDBOOK.md`; the
user-facing overview is `README.md`. All project documentation is in English.

## Project overview

**NexusAI OS** is a from-scratch, single-binary, bare-metal operating system
for AArch64 edge devices, written in Rust (`no_std`, `no_main`). It boots on
the QEMU `virt` machine and on real Rockchip RK3588/RK3588S boards (Orange Pi
5B / 5 Plus / 5 Ultra / AI Station), with scaffolded profiles for Raspberry
Pi, Arduino Ventuno Q, and TI AM62x.

The kernel hosts its own cooperative scheduler, EL1 MMU/page-table layer,
network stack, TLS 1.3 implementation, SSH/SFTP server, gRPC client/server,
kernel filesystem, OTA A/B update state machine, a sandboxed MicroPython VM,
an on-device LLM inference runtime (INT4 Llama-family packs, GGUF reader,
RKNPU offload on RK3588), and an "agentic OS" control plane (autonomy modes,
workflows, firewall, audit chain).

The default deployment posture is **HIPAA-bound medical / clinical-adjacent
workloads**. The repo carries a full compliance program (SOC 2, ISO 27001,
ISO 27701, ISO 13485, IEC 62304, ISO 14971, IEC 81001-5-1, HIPAA, FDA
premarket). See `docs/compliance/UCF.md` for the Unified Control Framework —
it is the single source of truth.

Current release state: **release gate open**. See
`docs/PRODUCTION_READINESS.md` for the release gate and blockers.

## Repository layout

- `src/boot.S` — ARM64 reset entry (`_start`), exception vectors.
- `src/main.rs` — kernel entry (`kmain`), panic path, feature wiring.
- `src/arch/` — early architecture helpers; `monotonic.rs` is the monotonic
  counter abstraction (TPM / secure-element / eFuse / simulated backends).
- `src/drivers/` — hardware drivers: UART (PL011/16550), GIC, generic timer,
  PCI/ECAM + virtio (blk, gpu, net, input), RK3588 display/VOP2/HDMI/MIPI,
  header I2C/SPI for apps and operators (`i2c_rk3588.rs`/`spi_rk3588.rs` behind
  `kernel/hw_bus_policy.rs` pure table + `hw_bus.rs` gate/locks + `hw_bus_ffi.rs`;
  `machine.I2C/SPI`, console `bus|i2c|spi`; kernel buses closed, header buses
  operator-enabled, tier-gated; 2026-11-05, board-verify pending),
  camera (CSI), Wi-Fi, wired Ethernet (`net_gmac_rk3588.rs` — DWMAC EQoS
  GMAC1 + RTL8211F RGMII PHY for the Orange Pi 5B RJ45, feature
  `net-gmac-rk3588`), cellular modems (AT engine), USB (DWC3/xHCI/OHCI/HID,
  UVC video capture dongles via `usb_uvc.rs` + the xHCI bulk/isoch
  streaming path, feature `usb-uvc`; since 2026-12-08 two cameras at once,
  camera 0 on an xHCI port (`UVC`) and camera 1 on the EHCI high-speed path
  (`UVC_H`), `camera list|use|both`, `make test-camera-two`, board-unverified),
  storage (NVMe, eMMC, SD/DWMMC, SPI flash), audio codecs, GPU (Mali-G610),
  NPU (`npu.rs` contract + `rknpu/` backend incl. `int8_layout.rs`, the
  shared INT8 tile-scatter used by the LLM and NXGraph paths), video decoders, etc.
- `src/kernel/` — ~200 kernel modules. Notable groups:
  - Core: `memory.rs`, `allocator.rs`, `frame_allocator.rs`, `vm.rs`,
    `scheduler.rs`, `process.rs`, `smp.rs`, `psci.rs`, `syscall.rs`.
    `rtos.rs` (pure fixed-capacity priority/round-robin policy: bounded queues,
    notifications, recursive priority-inheritance mutexes, semaphores and
    notification timers) + `rtos_service.rs` (IRQ-safe tables and syscalls
    400–415), 2026-12-02. EL1 services stay cooperative; `rtos-preempt`
    enables lower-EL timer-IRQ context switching, default-off pending board
    verification. Host tests `tests/rtos_tests.rs`; `make test-rtos` runs the
    QEMU-only `rtos-el0-test` two-worker fixture (ordered queue IPC, timer
    pre-emption, FP/SIMD preservation); console `rtos status|selftest`.
    `process_launch.rs` + the `process_enter_el0`/`process_return_to_kernel`
    trampoline provide production static-ELF launch and last-exit return;
    `rtos exec <path>` maps a 64 KiB user stack, runs the process and returns
    to the console. Queue wakeups use direct handoff (never enqueue AND
    complete the same value); SVC handlers are IRQ-atomic. The RTOS QEMU gate
    also launches real ELFs from EFS2 and checks console reuse, sleeping,
    exact argv contents, exit status and scheduling counters. A resident EL0
    idle task makes lone-process waits real; `SYS_RTOS_WAITPID` (416) wakes
    with a single-consumer exit status. Cyclic mutex waits fail `EDEADLK`.
    Freestanding C ABI `include/nexusai_rtos.h`, guide
    `docs/development/rtos-api.md`; `rtos status` reports selector and
    pre-emption counters.
    Loadable signed EL0 drivers (feature `driver-modules`, default-on,
    2026-12-02; PnP default-on 2026-12-03): `driver_module.rs` parses the
    64-byte `NXDRV001` ELF trailer and fixed-capacity registry/PnP edge tracker;
    `driver_service.rs` verifies NSMF + package hash, installs/restores
    `/opt/nxdrivers`, probes only signed bus/address candidates and enforces the
    same scope on every I²C transfer. Install/boot restore only registers and
    schedules discovery (never enters EL0 in the install/FS/SSH call stack);
    the two-second main loop launches each connected EL0 probe once, disconnect rearms,
    background stdout is captured/discarded (never injected into SSH/SFTP),
    continuous presence does not relaunch, and `driver pnp status|on|off` is a
    RAM-only opt-out (on at boot). `driver_cli.rs` exposes
    `driver list|install|remove|run|scan|pnp|restore`. Syscall 417 uses
    `nx_i2c_request`/`nx_i2c_xfer` and `uaccess`; the central SVC dispatcher
    also enforces the per-process signed capability set and filesystem ACL,
    every legacy EL0 buffer is TTBR0-walked, and raw physical-frame/user-TTBR0
    ABIs return ENOSYS. `driver-test-device` is a QEMU-only virtual bus.
    `tools/nxdrv.py` packages/signs, `nxdev driver push`
    deploys without an OS rebuild, `make test-nxdrv` and `make test-driver-e2e`
    cover parser/signature/scoped-I/O/PnP/unplug-replug/restore. Native EL1 (2026-12-02):
    `el1_module.rs` bounds fixed-address segments and lifecycle symbols;
    `el1_service.rs` maps one 2 MiB executable alias, zeroes every PT_LOAD
    mem_size tail (BSS), calls init/poll/IRQ/deinit, and unmaps on removal.
    `driver list` reports native IRQ calls/delivered/busy/inactive. Native code is fully privileged, not a
    sandbox; live replacement is refused and remove-before-upgrade is required.
    `svc::service_pump` polls residents and invokes queued native IRQ callbacks
    with interrupts masked; the hardware ISR never runs module code (direct ISR
    callbacks broke sustained SFTP transfers, QEMU 2026-12-03). Registration uses
    `try_lock` (a contended console/list lock skips that tick), repeated ticks of
    the one signed IRQ coalesce, removal clears pending callbacks, and shared
    virtual-timer state is restored on unload. C and
    `no_std` Rust examples share the same NXDRV/NSMF protocol and C-compatible
    syscall/EL1 ABIs: `examples/nxdrivers/{virtual_probe,rust_probe,native_irq,rust_native_irq}`.
    Rust EL0 must link `start.o`; native Rust linker scripts `EXTERN` all four
    lifecycle exports against dead-code elimination, and the symbol table stays
    in the package. The VS Code/CLI scaffolder selects Rust with `--lang rust`; native Rust remains
    fully privileged. Guide `docs/development/loadable-drivers.md`. Publisher library (2026-12-03):
    `tools/nxdrv.py certify|verify-cert` signs/verifies an Ed25519 review payload
    bound to package + NSMF hashes, reviewer, targets and evidence (technical
    provenance, NEVER regulatory certification). `drivers/catalog.json` feeds
    `tools/driver_catalog.py build|check`, which generates `docs/site/drivers.html`
    and `docs/site/drivers/`; current downloads are unsigned QEMU samples and
    must say so. `make driver-library|test-driver-library`; review guide
    `docs/development/driver-certification.md`.
  - Security: `security.rs`, `keystore.rs`, `crypto.rs`, `crypto_backend.rs`,
    `tls.rs`, `ssh.rs`, `sshd.rs`, `firewall.rs`, `rbac.rs`, `audit.rs`
    (hash chain + `verify_persisted` on-device verifier, `audit verify`),
    `attestation.rs`, `disk_crypto.rs`.
  - Logging: `logging.rs` (structured events → `/var/log/audit.log`),
    `console_log.rs` + pure leaf `console_line.rs` (UART console tee →
    `/var/log/console.log`; hooks `Uart::write_line`/`write` only, never the
    `write_byte` echo path — 2026-10-23 LOG-001), CLI `log stats|show`.
    Boot/background status notes route through `console_log::status_note`
    (2026-10-27): UART when `console notices on`, log-only via `tee_line`
    otherwise; builds default quiet unless `NEXUSAI_CONSOLE_NOTICES=1`
    (build.rs `NEXUSAI_CONSOLE_NOTICES_DEFAULT`; the QEMU test targets whose
    scenarios grep those lines set it). `unicode_width.rs` (pure leaf,
    2026-10-27): wcwidth-style display width used by the console editor,
    pager, agent_ui wrap and wm taskbar.
    Interaction log (2026-12-09, UCF LOG-007): one METADATA row per exchange
    with a language model or the outside world in `/var/log/interaction.log`
    (256 KiB + one rotated generation) - never a prompt, answer, payload or
    file name.  Pure leaf `interaction_log.rs` (row format, bounded ASCII
    `Field`s, self-chained lines `prev=`/`h=` + `Verifier`, `Filter`,
    `FlowTable` = two rows per TCP/UDP flow instead of one per packet,
    `audit_mirror` table), glue `interaction_svc.rs` (allocation-free
    try-lock queue, ONE append per flush - each EFS2 append is a commit,
    `pump()` from the main-loop service task).  Hooks: every local inference
    at `llm_engine::infer_with_progress_control_inner`, remote calls via
    `llm_remote::InteractionCall` (outermost bracket only), `net.rs` (accept,
    `tcp_connect`, `rx_push`/`tx_push`, all outbound UDP at
    `send_raw_ethernet_frame`, `conn_liveness` for the sweep), USB
    enumeration, and `AuditLog::log` mirrors the audit rows that are
    interactions (a new `AuditAction` MUST be classified in `audit_mirror`;
    `llm*` resources are excluded because the model paths write their own
    row).  `AuditAction::Interaction` = 38 anchors model rows and rotations
    in the audit chain.  Console `log io [n] [key=value ...]|stats|verify`.
    Row format 2 (same day): `v=2 boot= req= org=` before `prev=`; format-1
    rows still verify.  `interaction_svc::request_scope()` in
    `execute_command` numbers each operator-typed line and every model,
    agent and console row it causes carries the number (`log io req=<n>`).
    Console rows are written by the dispatcher with the command WORD
    (`console_verb`: a known command name, else `chat`).  Agent: every
    `note_agent_action` label (never its reason - some call sites pass
    text), `execute_dag_manifest_via_console` start / per-step / end rows
    with the step's first word (`step_verb`), policy refusals, skill name.
    `llm-step` (prefix reuse, decode time, accelerator state) and
    `llm-model` load/unload rows.  `audit_mirror` now also classifies
    ConfigChange by resource class, RoleChange, TimeSet, SystemReset,
    IommuFault and AppRun.  A failed file write keeps the rows in memory
    (`PENDING_CAP`), prints them on the console and warns once per outage
    (`StoreHealth`); queue losses get a `rows-lost` row (`LossLedger`).
    Backup region (same day, feature `io-log-backup`, DEFAULT-OFF, in no
    board bundle): pure leaf `interaction_backup.rs` (8 MiB raw ring of
    CRC'd sectors, sector `seq` at index `seq % n`, `Scan` / `Ring` /
    `LineReader`), glue `interaction_svc::backup` (second copy written
    BEFORE the file in `flush`; `init` refills the file from the ring).  On
    the 5B it is the LAST 8 MiB of the KV raw region (the `gate-gui` slot
    went 68 -> 60 MiB; `kv_region_export.py` zeroes the ring so a seed
    never carries a board's rows) and writes only when
    `llm_engine::kv_raw_region_base_checked()` accepts the region; elsewhere
    the build names the LBA (`NEXUSAI_IO_BACKUP_LBA`, ignored with the KV
    region built) and the marker sector must already be on the medium.  A
    fourth raw writer to the boot medium - keep it behind a reservation.
    `make test-interaction-backup` (three boots: unmarked region never
    written, outage via `fault inject io-log-file-fail|ok`, refill at boot,
    ring read by an independent host reader).  Board gate
    `docs/evidence/board/2026-12-09-io-log-backup-g1.md`, not run.
    Owner decisions (same day, slice 3): text capture ALLOWED on every
    channel, retention the VENDOR's setting, a COLLECTOR on vendor storage,
    and no refusal when no store works (flag + temporary log).  Pure leaf
    `interaction_text.rs` (`Settings` level 1|3, channels
    model/console/agent, `retention_days`; `/etc/agentic/iolog.conf`
    `end`-terminated; `StoreFlag`; `tx`/`txkey` line forms).  Level-3 text
    is SEALED on the device (HPKE ML-KEM-768/HKDF-SHA256/AES-128-GCM,
    `hpke::seal_seq`, one context per boot) to the vendor's public key
    baked by `NEXUSAI_IO_LOG_SEAL_PUBKEY` (raw 1184 bytes, build prints its
    sha256); no key = no text.  Text goes ONLY to a raw region (collector,
    else backup), never the file or `log io`.  Hooks: model prompt/answer
    (local wrapper, remote `InteractionCall`), console line (never a
    secret-bearing verb), agent step command and journal reason.  Collector
    = second ring of the same layout, first LBA `NEXUSAI_IO_COLLECTOR_LBA`,
    size from its marker (`tools/iolog_tool.py mark`), never written
    unmarked.  Collector devices (same day): pure leaf
    `io_collector_pick.rs` (marker v3 = size + key id = sha256(seal
    pubkey)[..16], verdicts, order `NEXUSAI_IO_COLLECTOR_ORDER` default
    nvme,emmc,boot, failover after 3 refused batches -> `collector-switch`
    row), glue `io_store_dev.rs` (boot medium, `blk_emmc` = RK3588 SDHCI or
    PCI SDHCI on QEMU, `blk_nvme` via PCI class 01:08 with 4 KiB RMW);
    eMMC/SSD marker at LBA 2048 (`NEXUSAI_IO_COLLECTOR_DEV_LBA`); console
    `log io collector`; `make test-interaction-collector` (QEMU nvme +
    sdhci-pci emmc).  RK3588 has no PCIe host driver, so a board SSD is
    `absent` until one exists; board eMMC unverified.
    Ring format 2: 26-byte sector header with the write time, a checkpoint
    sector (large rings are entered from it, `walk_forward`), a short
    non-newest sector is a break (`breaks_after`), a refused write is kept
    in a per-region backlog and rewritten.  Retention erases sectors older
    than the limit from the raw regions (needs a set clock; the file keeps
    its own 512 KiB rotation).  `log io config [level|channels|retention] --by <admin>`
    (Admin sign-in, never agent origin, audited `io-log/config`), defaults
    `NEXUSAI_IO_LOG_{LEVEL,CHANNELS,RETENTION_DAYS}`; `log io stats` shows
    `flag=` and `text=`.  Vendor reader `tools/iolog_tool.py
    keygen|mark|rows|read` (private key never on the device).  Test verbs
    `fault inject io-log-store-fail|ok`.  Level 3 puts content (possibly
    PHI) in the vendor's hands: a BA question before it is switched on.
    Retention purge is host-tested only.
    A new external surface gets a hook that passes identifiers and counts
    only (and, for content, a `interaction_svc::text` call).  Host tests `tests/interaction_log_tests.rs`, `make
    test-interaction-log`; board untested.
  - Storage/FS: `fs.rs` (EFS2 — single whole-device volume: log-structured
    HMAC-tagged metadata + 64 KiB extents, inline small files, unlimited
    file size), `storage.rs`, `ota.rs` (A/B slots, signed artifacts,
    rollback guard, replay protection).
  - AI: `llm_engine.rs`, `llm_runtime.rs`, `llm_gguf.rs`, `llm_tokenizer.rs`,
    `llm_workers.rs` (lock-free cross-core mailbox; the publish/claim/drain
    synchronisation core lives in the pure, host-testable `par_slot.rs` —
    generation-tagged slot validation, 2026-10-06 ABA audit; `npu pool
    on|off` pins every fan-out serial, and the load-time
    `llm_engine::pool_parity_probe` on MoE-primary loads replays one short
    greedy generate pooled vs serial and latches the pool off on any bit
    divergence, 2026-11-13 — the QEMU gates never exercise the pool, so the
    board self-checks), `llm_stage_pack.rs`
    (leaf module: Q4→int8 staging conversion — NEON, bit-exact vs its own
    scalar reference, driven in parallel from `llm_engine::stage_int8_parts`),
    `drivers/rknpu/int8_ork.rs` (pure leaf, 2026-12-04: ISC ork-derived
    runtime M>1 INT8 regcmd synthesis and prefill geometry — arbitrary M≤64,
    three-core N splits and 1024-element K chunks with exact i32 accumulation;
    replaces the board-refuted generated M>1 blobs without touching M=1 decode.
    Since 2026-12-05 `npu prefill-batch` is self-armed per model: after the
    primary's warmup `npu::npu_int8_prefill_self_arm` runs the 64×64 sweep and
    the model's own `dim×dim` / `dim×hidden` shapes at the tile size (192)
    bit-exact against the scalar reference; a mismatch latches it off for the
    boot, the planner keeps per-token prefill, `NEXUSAI_NPU_PREFILL_BATCH=0`
    bakes it off. Board: 280 tok/s at 92 tokens with it armed by hand
    (`docs/npu/BATCHED_PREFILL_GEMM.md` run 6); the self-arm itself, prompts
    past one tile and 300 tok/s are board-pending; host tests `int8_ork_tests`),
    `prompt_cache.rs` (pure leaf: greedy-only exact-match prompt→response
    cache — `llm cache`; also the `cpu_rescue_applies` gate, 2026-11-13:
    a zero-byte hardware-backed decode on a ≤256-token non-plan prompt is
    re-run once on the serial reference path (CPU matvecs, worker pool
    pinned off) with cold KV and the block store suspended — a serial answer
    convicts the accelerated path (NPU dispatch or pool), a second empty
    points at the model/template; verdict printed by the console stream
    scaffold, `LLM cpu_rescue=` counter in `llm status`),
    `kv_prefix_store.rs` (pure leaf reusing
    `kv_snapshot::KvGeometry`: chain-hashed 64-token KV prefix block store,
    RadixAttention semantics — `llm kvmemo`; both 2026-10-20;
    `llm kvsnap clear` (2026-11-13) zeroes+drops the in-RAM prefix snapshots
    on both slots and deletes the seven persisted `kv-snapshot-*.bin` files —
    the capture-under-corruption recovery verb, since restore validation
    keys on identity, never the numbers),
    `answer_policy.rs` (pure leaf, 2026-12-01: console chat did-you-mean
    from the loaded model's whole-word vocabulary +
    `assets/answer_policy_words.txt`, held for y/n, never applied silently;
    per-token probability tally armed in `llm_engine::sample_or_argmax` ->
    LOW CONFIDENCE warning after a local answer, `LLM answer_conf` in
    `llm status`; thresholds `assets/answer_policy.conf` = UNCALIBRATED
    design values; host tests `tests/answer_policy_tests.rs`, real-vocab
    case with `ANSWER_POLICY_VOCAB=<gguf tokens, one per line>`),
    `llm_remote.rs` (remote
    OpenAI-compatible/Azure endpoints), `onnx.rs`, `rag.rs`, `memory_agent.rs`,
    `nxgraph.rs` (NXGraph parser + CPU executor for MLP/ViT/CNN; since
    2026-11-15 real multi-token ViTs: batched MatMul, `OP_MATMUL_DYN`
    attention, `OP_CONST`, erf GELU, liveness arena reuse, and
    `Int8CpuBackend` — the host twin of the board's W8A8 arithmetic that
    quantization quality is measured with; `int8_sym_quant.rs` is its pure
    quantiser leaf),
    `nxgraph_npu.rs` (INT8 NPU backend + selftest), `conv_im2col.rs`
    (Conv2D→matmul lowering); spec in `docs/npu/nxgraph.md`. MoE (pack v4,
    2026-11-06): `llm_moe.rs` (pure leaf: softmax-router top-k selection,
    `norm_topk_prob` flag), `llm_moe_cache.rs` (pure leaf: byte-budgeted LRU
    for per-expert NPU weight staging — the dense staging caches are uncapped
    and would grow to ~3072 slices / ~6 GiB int8 under top-k routing),
    `ArchKind::Olmoe` + `TokenizerKind::HfBpeGptNeox` in `llm_model_arch.rs`,
    `llm_pack_header::MoeHeader` (16-byte v4 block: expert_count/expert_used/
    flags; pack v4 also raised `BLOB_MAX_PACK_BYTES` to 8 GiB — a MoE pack
    holds ALL experts resident).  Packer support in `tools/pack_llm_v2.py`
    (`--arch olmoe`, incl. the memory-bounded `build_pack_moe_streaming` —
    the eager dict path froze a 6.9B-param conversion host, 2026-11-06;
    byte-parity pinned by `tests/python/test_moe_pack_streaming.py`) and
    `tools/gguf_to_nxllm.py`.  Expert FFN runs on CPU SDOT by default;
    `npu moe-experts on|off|budget <mb>` opts into the LRU-bounded int8 NPU
    staging (DMA buffers, LOW heap — keep the budget near the 256 MiB default;
    a GiB-scale budget OOM-latches the whole NPU matvec path, board
    2026-11-07).  Streamed-MoE decode speed lever (2026-11-07): the raw-Q4
    expert-slice RAM cache — same `llm_moe_cache` LRU over ~1 MiB pack slices
    allocated from the MODEL_HEAP (`highdram::alloc_zeroed_u8_from`), so
    repeat experts run the parallel SDOT kernels instead of scalar
    `dot_q4_row` + SD re-reads (14.4 s/tok cold on DigiCyst).  Console
    `llm moe-cache [status|<mb>]`; default budget baked by
    `NEXUSAI_MOE_Q4_CACHE_MB` (`MOE_Q4_CACHE_MB ?= 1792` on the moe board
    variants; 0/absent = disabled).  Q2S (2-bit expert stacks, 2026-11-07):
    `llm_q2s.rs` (pure leaf: 78 B per 256-value superblock — 2-bit codes,
    4-bit sub-scales AND per-sub-block min offsets, f16 d/dmin/m; bit-exact
    vs the packer via `tests/fixtures/q2s/`), packer `--moe-expert-quant q2s`
    (from the F16 GGUF — `make pack-olmoe-q2s`, never re-quantize Q4), pack
    quant field `QUANT_MOE_Q2S`; the 2.11 GiB OLMoE Q2S pack is RAM-resident
    on the 8 GB board with dense + planner loaded (`make test-llm-moe-q2s`).
    Expert pruning was measured and rejected (flat routing: keep-32 = 61% of
    routes, `make moe-route-analysis`).  QK-norm permutation (2026-11-09, the
    long-prompt collapse): the packer permutes q/k weight rows
    neox→interleaved, and the QK-norm weights MUST be permuted identically
    (RMSNorm's rms is permutation-invariant, the weight multiply is not) —
    the streaming MoE builder, the eager OLMoE branch, and the Gemma 3
    per-head branch all do this; unpermuted norms degraded attention with
    prompt length until answers went blank (llama.cpp answered the same
    bytes correctly).  Memory-split policy (2026-11-07):
    **high RAM (the [4 GiB, NEXUSAI_RAM_GB) MODEL_HEAP window) is for the
    resident models and the Q4 expert working set** — plain CPU bytes the
    free list genuinely reclaims; **the low heap (< 4 GiB, bump — never
    frees until reboot) is for small DMA bounce/staging buffers only**,
    because the RKNPU DMA path requires < 4 GiB physical addresses.  On the
    8 GB 5B the window is 4.0 GiB total (dense primary ~1.1 GiB + planner
    380 MiB + KV ~300 MiB already resident → ~2.1 GiB free for the cache;
    `llm unload` of the dense primary lets `llm moe-cache 2816` use it).
    Never point a GiB-scale DMA budget at the low heap (the
    `npu moe-experts budget 2048` OOM-latch, board 2026-11-07).  Full MoE
    residency needs a 16 GB board (`NEXUSAI_RAM_GB=16` → 12 GiB window).  `make test-llm-moe` boots a deterministic tiny synthetic OLMoE
    pack (`tools/gen_tiny_moe_pack.py`) in QEMU; `make test-llm-moe-real`
    runs the real OLMoE-1B-7B-Instruct pack (`make download-olmoe &&
    make pack-olmoe`) under QEMU/HVF with a greedy-decode determinism gate —
    12 GiB guest, `NEXUSAI_RAM_GB=12` (extends the `extended-ram` map past
    8 GiB via L1 blocks and doubles as the lost-FDT RAM fallback under HVF;
    the board-only MODEL_HEAP is deliberately NOT used on QEMU — the
    extended-ram low heap would overlap it).  `make test-llm-moe-stream`
    rehearses the BOARD path (llm-streamed-weights windowed reads, and since
    the residency carve-out it also proves MoE packs stream under the
    require-resident DEFAULT — `header_is_moe` exempts MoE from the refusal,
    dense packs keep it).  Board image: `make image-orangepi-5b-full` (formerly `image-orangepi-5b-moe`) builds a
    UNIFIED card — dense primary + planner resident, OLMoE registered as
    slot 2 (`llm model select 2`; `MOE_PRIMARY_SLOT=2` boots MoE-first);
    when the Q3S/Q4 packs exist (`make pack-olmoe-q3s` / `pack-olmoe`) the
    image also carries them as slots 3/4 (MOE2/MOE3_SLOT_PACK +
    NEXUSAI_LLM_MOE2/3_BLOB_LBA, FS base moves to 28311552), FS
    base at 8.5 GiB
    (`NEXUSAI_FS_SD_BASE_LBA=17825792`), KV region intact; the 4.03 GiB pack
    can never fit an 8 GB 5B's 4.00 GiB high-DRAM window, so MoE streams
    (seconds/token; a 16 GB board with NEXUSAI_RAM_GB=16 runs it resident).
    A streamed MoE `open` skips the warmup forward (minutes of SD reads for
    zero expert-staging benefit — experts use the on-demand LRU).  SMP:
    `image-orangepi-5b-moe-smp` keeps all 8 cores and since 2026-11-29 is THE
    5B image (`image-orangepi-5b-full`, what `make flash` builds; variants were
    removed, `make flash MODELS=0` = kernel-only `image-orangepi-5b-nomodels`).
    Models (2026-11-29 evening, after the board plan bench): the primary is
    Qwen2.5-1.5B-Instruct again and the Qwen2.5-0.5B planner is loaded and
    authors plans (`MOE_PLANNER ?= 1`); the Coder-1.5B pack
    (`QWEN25_CODER15_PACK`) is a THIRD resident model, the coder slot
    (`MOE_CODER ?= 1`, `NEXUSAI_LLM_CODER_BLOB_LBA`, boot autoload):
    `llm_engine::CoderGuard` swaps it in for local script / GUI synthesis
    only (`llm coder [status]|open|unload`, `llm route` shows `synth`); chat
    and gate probes stay on the primary.  The slot is CPU-only
    (`npu_matvec_force_cpu` is true while it is live): a second 1.5B's int8
    staging does not fit the low heap (`llm_budget` test
    `coder_slot_fits_only_without_npu_staging`).  The `gui`/`plain` seed
    arms are baked on the coder weights.  `tools/coder_slot_check.sh` is the
    Mac/QEMU check (real packs, not CI); board-unverified.  `MOE_PLANNER=0`
    and `MOE_CODER=0` stay as opt-in builds (parallel
    expert matvecs; no agent worker on any shipped image - it needs
    `smp-secondary-tasks` - so boot prints "agent: auto-remediation skipped:
    this build starts no agent worker").
    QEMU pack-image rule learned the hard way
    (2026-11-06): stage a CONFINED EFS2 volume below the pack
    (`stage_nexusai_fs_image.py --region-end-lba`) — an unconfined
    whole-device volume lets boot-time log/audit writes land ON the pack.
  - Agent control plane: `agent_control.rs`, `agent_runtime.rs`,
    `agent_audit.rs`, `autonomous.rs`, `tool_registry.rs`. Planner data
    path: `agentic_seed.rs` (boot overlay of the compiled-in seed onto
    `/etc/agentic`, `.seed-shas` markers), `agent_manifest.rs` (tool /
    `SKILL.md` / `router.json` parser+validator), `agent_registry.rs`
    (runtime store + audited write paths), `agent_router.rs` (BM25
    `RouteSet`), `plan_template.rs` (`{{name}}` prompt assembly);
    `gui_templates.rs` (pure leaf, 2026-10-28: parameterized GUI template
    registry — 15 skeletons on the native `_gui` surface, `{{slot}}`
    renderer + per-slot validators, `resolve_gate_route` (2026-11-02: the focused
    `synthesis.gate_gui` probe's `gui_template` + `params` answer decides template
    vs model and fills the slots, task-stated values win and `parse_gate_params`
    validates per slot, no cached gate prefix or an abstain falls back to keywords),
    `match_request` heuristic task→template routing with param extraction, `parse_llm_params` two-line
    `template=<id>` + JSON planner contract; cli.rs dispatches the console
    GUI arms through it and trusts rendered bodies by recomputation);
    `json_choice.rs` (pure leaf, 2026-12-12: closed-choice constraint for the
    GUI gate's reply - `gui_template` can only be a real template name,
    `params` keys only that template's slot names, values open a string, no
    trailing comma; armed for ONE decode by `llm_engine::set_reply_grammar`
    from `synth_gate_probe_on`, never on a plan turn, never-starve like the
    plan filters; RAM-only A/B `agent synth gate-grammar on|off`, default on;
    no prompt change, so no KV seed re-bake; host tests `json_choice_tests`,
    QEMU-checked by hand with real packs, board-untested);
    `plan_bench_corpus.rs` (pure leaf, 2026-12-06: the `agent plan bench`
    corpus as data — `assets/plan_bench.conf`, 100 requests tagged level
    essential/normal/comprehensive, severity and use case; operator copy
    `/etc/agentic/plan_bench.conf` edited with `agent plan bench
    list|add|remove|load|reset`, human-only, audited; NOT under
    `.agents/nexusai/` so an edit never stales the KV seed; the first ten
    lines are the original bench, never reorder them);
    `agent_tools.rs` is only a façade over `agent_registry` (arg
    sanitizer + deny list; since 2026-10-27 `sanitize_arg` allows non-ASCII
    UTF-8 — control chars and `;` still rejected). Guide: `docs/architecture/agent-skills-and-routing.md`.
  - Graphics/GL: `gles2.rs` (GLES2/3.x API with VirGL host-GPU and software
    backends), `glsw.rs` (CPU rasterizer + TGSI interpreter),
    `glaccel.rs` (Mali compute present offload, RK3588),
    `glsl.rs` (GLSL→TGSI compiler), `gl_mipmap.rs` (mip helpers),
    `render3d.rs` (legacy demo paths).
  - GUI language (NXUI, 2026-11-03): `ui_markup.rs` (pure leaf: indentation
    DSL parser + validator, stable error codes) and `ui_layout.rs` (pure leaf:
    integer layout); host tests `tests/nxui_tests.rs`, host mirror
    `tools/nxui_check.py` held to the kernel by `tests/fixtures/nxui/`.
    Engine (phase 2): `ui_runtime.rs` (pure state machine), `ui_engine.rs` +
    `ui_ffi.rs` (`_gui.ui_*`), Python binding `micropython_port/ui.py`.
    LLM path (2026-11-03): local GUI synthesis is NXUI-first (`import ui` +
    `ui.load('''doc''')` + `app.run()`); `nxui_script.rs` (pure) validates the
    inline document with the device parser, checks handler/id wiring and
    `normalize`s mechanical omissions (designed for the 0.5B); host eval
    `tools/local_synth_eval` mirrors it.
    Reference `docs/gui/nxui.md`; spec
    `docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md`.
    3D view (2026-11-28): NXUI `view3d` widget - pure leaf `ui_view3d.rs`
    (builtin meshes, OBJ subset parser, integer flat-shaded span rasterizer,
    per-pixel scanline depth buffer; NOT the GLES stack, which owns the whole
    scanout), state in `ui_runtime` (`State::View3d`, `Input::Drag`/`Release`,
    keys, spin), drawn by `ui_engine::draw_view3d_widget` with `fill_rect`
    spans; Python `app.set(id, cmd)` / `app.mesh(id, verts, faces)`; templates
    `viewer3d` and `form3d` (24 templates).  Host tests `view3d` in
    `tests/nxui_tests.rs`; `GUI_TEMPLATES_ONLY=viewer3d,form3d make
    test-gui-templates`.  Board untested.
    Textured example (2026-12-06): builtin `model=bladder` + `Surface::Tissue`
    (`render_surface`, `ui_runtime::view3d_surface`): a SOLID procedural
    texture (`tissue_rgb` = integer value noise of the model point, no UVs,
    no image asset) with perspective-correct per-pixel attributes and smooth
    per-vertex lighting; flat models and `style=wire` still go through
    `render`.  A generated illustration, never an anatomical reference.  The
    model name is NOT in the synthesis prompts (no KV seed re-bake).
    `model=colon` + `Surface::Lining` (same day) is the INSIDE view:
    `render_inside` puts the eye on the tube axis (`COLON_EYE_Z`), yaw =
    roll, pitch held to +-15 degrees, zoom 100..200 %, a light at the eye;
    faces with a corner nearer than `INSIDE_NEAR` are dropped whole and the
    view limits keep those off-screen (host test: no background pixel at
    any view/box).
    `GUI_TEMPLATES_VIEWER3D_MODEL=bladder GUI_TEMPLATES_ONLY=viewer3d make
    test-gui-templates`.
    Baked texture (2026-12-13, stage A of
    `docs/superpowers/specs/2026-12-13-view3d-gpu-shading-design.md`): the
    two textured models no longer evaluate the solid texture per pixel per
    frame (84 ms per 1000x396 colon frame on the host, 8 ms now).
    `ui_view3d::unbaked|textured` re-index the builtin (every ring `seg + 1`
    vertices, `weld` = source vertex for lighting) and bake `lining_rgb` /
    `tissue_rgb` once into an atlas (2x2 samples per texel - one sample
    broke thin vessels into dashes; both atlases 1024x1024);
    `prepare` -> `Prepared::records_rows` writes a two-word record per pixel
    and pure leaf `view3d_shade.rs` (`shade_record` = THE colour definition,
    `Atlas` with half-size levels, wrap column + clamp row) turns records
    into colours.  Glue `view3d_draw.rs`: per-model cache for the boot, bake
    / records / shade as 16-row bands on `llm_workers` (serial when the pool
    refuses), one `vga::write_rows` per frame; `gpu view3d status` prints
    the per-step times.  `render_surface` is `render` for every surface now;
    a script mesh has no atlas and stays flat.  Pictures pinned by sha256 in
    `view3d_records_tests` (`NXUI_DUMP_VIEW3D_DIR` dumps them; change on
    purpose only).  NOT hardware 3D: triangles are resolved on the CPU in
    every state.  Stage B (same day, owner order before any board number,
    HOST-TESTED ONLY, never run on a Mali): the SHADE step alone as a compute
    program, `assets/mali/shaders/view3d_shade_cs.vasm` = `shade_record`
    with only the ops `fb_blit_cs` runs on the board (left shift = IMUL,
    32-bit addresses, nine patched params `view3d_shade::
    SHADE_PARAM_SENTINELS`, every guarded-off thread reads and writes the
    scratch BO; SPD word0 `SHADE_SPD_WORD0` declares the 64-register file -
    the blit's word is 32 per thread = r0-r15 + r48-r63, the shader uses
    r16-r47, and `fb_blit4_cs` naming r16+ under the 32 word is the likely
    cause of its wild board writes).  New on silicon besides the shader:
    that register file, four loads on one slot before a wait, address high
    halves held at 0.  Change the shader and `shade_record` TOGETHER: host test
    `view3d_shade_vasm` interprets the .vasm text against the function and
    refuses other ops, unwritten registers and memory outside the four
    ranges (it is this project's reading of the ops, not the silicon).
    The program lives inside `ComposeBlitContext` (`graphics::
    compose_shade_submit`, own code + SPD BOs, shared mapping/ring/syncobj);
    `glaccel::view3d_buffers` takes 24 MiB of low DRAM once (records
    1920x1080, atlas 2 Mi texels) and rebuilds the present context to map
    them, abandoning the old one (about 2 MiB more, never given back; if
    the build with AND the build without the ranges both fail, the present
    falls to RGA2/CPU for the boot); `glaccel::shade_view3d` writes the box straight into the GUI
    compose buffer via `vga::shade_rows` (flush box rows before, invalidate
    after).  OFF at every boot (`GpuGate::new`): the operator types `gpu
    view3d on`, then a 61x64 box of `selfcheck_block` (threads past the
    right edge run) must come back equal to `shade_record` with the pixels
    after it untouched before it arms; one failed submit latches it off; a
    frame it does not take is shaded on the CPU from the same records
    (pure rule `view3d_shade::GpuGate`).  Console `gpu view3d
    status|on|off` (RAM-only, on/off refused for agent origin); a build
    without `mali-csf` says `gpu=off (no mali)`.  Host shade share was 17 %
    of the frame, so expect little.  Board gate `docs/evidence/board/
    2026-12-13-view3d-gpu-g1.md` (not run; only a PASS there may change
    the default to on - the check judges colours after the job ran, so a
    shader wrong on silicon can fault or write wild first).  Pool speed-up and every board time unmeasured.
    Wiring without Python (2026-11-28): `on=set:<id>:<text>`
    (`Handler::Set`, `{value}` = the firing widget's value) is applied inside
    `ui_runtime::fire` through `App::set` and never fires the target's own
    handler; error codes `bad-set` / `set-target` / `set-value`.  Used by the
    templates only: the synthesis prompt does NOT teach it (two wordings gave
    no gain on Qwen 1.5B or OLMoE, owner decision 2026-11-28), numbers in `docs/evidence/2026-11-28-nxui-set-action-eval.md`.
  - Demo video stream (2026-11-21): the scripted `endo_demo` picture as a
    1080p / 2K / 4K stream at 30 or 60 fps in the `video` widget.  Pure leaf
    `demo_stream_fmt.rs` (formats, `fit`, `Pacer`, `FpsMeter`, the producer
    state machine `Core`, the pane decision `pane`; host tests in
    `tests/medical_gui_tests.rs`), glue `demo_stream_hd.rs` (buffers below
    4 GiB taken once, RGA2 `blit_submit`/`busy` jobs, GUI thread only; the
    script picture renders in row tiles on the `llm_workers` pool since board
    gate G0 measured 14 ms serial, 2026-11-23),
    `vop2_rk3588::video_overlay_*` (an Esmart window on VP2 added with
    `add_vp2_overlay_top`, scale math `vop2_planes::esmart_scale`; opt-in via
    `monitor video overlay on` until board gate G1 passes — never route video
    through `enable_cluster0_video`, it targets VP0 and the 5B's live plane
    is on VP2).  Scenario key `"stream"`; console `monitor video
    status|off|overlay on|off|bench|overlay-test|<res> <fps>`;
    `make test-monitor-video`.  The tag shows the MEASURED rate and always
    ends in `DEMO`.  Board gates G0-G2 in
    `docs/evidence/board/2026-11-21-demo-video-g*.md` (all board-pending).
    Spec `docs/superpowers/specs/2026-11-21-demo-video-stream-design.md`.
  - Barcodes (2026-11-03): `barcode.rs` (pure leaf: QR level M v1-40, Code 128,
    EAN-13/UPC-A, Data Matrix ECC 200 10x10..48x48; `fit` = whole pixels per
    module + quiet zone), `barcode_draw.rs` (framebuffer, always dark on light),
    `barcode_ffi.rs` (`_gui.draw_barcode`/`barcode_matrix`); surfaces: NXUI
    `barcode` widget, `micropython_port/barcode.py`, console `barcode <fmt> <text>`.
    Host tests `tests/barcode_tests.rs` pin goldens that zxing-cpp decoded
    (`tools/barcode_check.py`); `make test-barcode` screenshots the QEMU display
    and decodes it when zxing-cpp is installed.
  - Font library (2026-11-28): addable font packs for GUI text.  Pure leaves
    `font_pack.rs` (bounded `NXFP0001` parser: 4-bit coverage strikes at line
    boxes 16/32/48/64/96, proportional advances, pair kerning, stable refusal
    codes `FP01`..`FP13`; fuzz target `font_pack`) and `font_text.rs` (the one
    layout walk draw and measure share, clipping, default-font policy);
    registry `font_lib.rs` (packs embedded by `build.rs` under
    `fonts-embedded` + `/system/fonts/<family>-<regular|bold>.nxf`, 8 files /
    8 MiB resident, stable `FaceId`s, the AMBIENT face); `font::draw_text` /
    `text_width` (`FaceId::BUILTIN` routes to the unchanged Edge Neo path);
    console `font list|info|sample|install|remove|default` (`font_cli.rs`,
    audited, human-only; UI font in `/etc/font.conf`, deliberately not a
    `medical config` key).  NXUI `font=` (common attribute, syntax-only,
    NOT in the synthesis prompts — no KV seed re-bake); the engine and the
    wm title bar/taskbar set the ambient face for their own drawing, so the
    shared button/check painters follow it while the Python `gui` toolkit
    stays builtin; **a window with any medical widget is drawn wholly in
    Edge Neo** (`ui_markup::window_is_medical`, exhaustive `is_medical_kind`
    — a new `Kind` must be classified).  Python `gui.draw_text(font=)`,
    `text_width(font=)`, `fonts()`.  Host tool `tools/font_to_pack.py`
    (Pillow/FreeType; `--check` mirrors the parser), `make font-packs`
    (`scripts/fetch_fonts.sh`, sha256-pinned Inter / JetBrains Mono / Noto
    Serif, OFL 1.1, `assets/fonts/SOURCES.md`; TTFs and packs are never
    committed; every build prints the sha256 of the packs it embedded, pin a
    release with `NEXUSAI_FONT_PACKS_SHA256`; `font license inter` prints the
    embedded OFL text).  UI font with nothing saved = `inter` when embedded
    (`font_text::initial_default`, owner decision 2026-11-28), else builtin;
    `font default builtin` opts out.  Guide
    `docs/gui/fonts.md`; host tests `tests/font_pack_tests.rs`; `make
    test-fonts`.  Board untested.
    Enlarged builtin text (2026-11-29): `font_smooth.rs` (pure leaf) fills
    Edge Neo at scale >= 2 from the bitmap's own pixel outline with only the
    staircase runs straightened — same cell, same metrics, topology kept
    (potrace-style curve tracing was tried and REJECTED: it closed the waist
    of `8`, `98` read as `90`).  `font.rs` glyph atlas uses it (ASCII; atlas
    scales 4 -> 8, the monitor value scales are 1..=8); scale 1 and non-ASCII
    keep `font_raster`.  RAM-only A/B `font smooth on|off`.  Host tests
    `font_smooth_tests` in `tests/kernel_unit_tests.rs` (counters kept at
    scales 2..=8, golden pixel hash — update it only on purpose).  Monitor
    screens changed pixels: clinical re-look pending; board untested.
  - Sensor sources (2026-11-30, first slice): an operator-connected sensor
    is a second publisher on `vitals_bus` (`Origin::Sensor`; templates never
    change).  Every GUI limit check goes through `vitals_bus::violation_from`,
    which never alarms on a sensor reading; footer `UNVERIFIED SOURCE`, export
    `SENSOR - UNVERIFIED`.  Universal driver path B: pure leaves
    `nxss_proto.rs` (NXSS framed self-describing stream, descriptor checked
    against the catalog, stable refusal codes), `nxss_host.rs` (session:
    nothing published before the operator confirms) and `nxss_emu.rs`
    (reference oximeter), `nxss_text.rs` (the same stream as NMEA-style
    checksummed ASCII lines, `Wire::Text`), `sensor_bind.rs` (saved binding
    `/etc/agentic/medical/sources.conf`, `end`-terminated so a cut-short
    file is rejected; reconnects at boot only when vendor, model, serial and
    inputs match); glue `sensor_svc.rs` (pump-driven, `try_lock`,
    `medical/sources` audit rows, `boot_restore` = wait for the saved sensor
    and connect it when it answers; one source; a `Link` per transport:
    `emulator` is `not(soc-rk3588)`, `uart-text` / `uart-binary` are virt's
    second PL011 under the bench feature `sensor-uart-qemu`, which refuses
    `soc-rk3588` and `safety-link-qemu`; on the 5B `uart0-*` / `uart3-*` are
    header UARTs behind `hw_bus` - `BusKind::Uart`, `bus enable uart0
    [freq=<baud>]`, clock from xin24m in `cru_rk3588::enable_uart`, polled
    DesignWare driver `drivers/uart_dw.rs` with read-back checks and an
    overrun counter, default 19200 baud because the 64-byte FIFO is polled;
    BOARD-UNVERIFIED, gate `docs/evidence/board/2026-11-30-sensor-uart-g1.md`).
    Plug and play: `vitals source add` with no name scans `sensor_svc::ports()`
    and the session opens as `Wire::Auto` (hello in both forms, the first
    description decides); a bare port name does the same, `-text` /
    `-binary` pin the form.  The NORMATIVE protocol text is
    `docs/architecture/nxss-sensor-protocol.md` (NXSS 1) - change it and the
    code together.
    Sensor developer kit (2026-11-30): `tools/nxss_kit/nxss_sensor.h` (sensor
    side in one C header, text form or `-DNXSS_BINARY`) + `example_oximeter.c`,
    `tools/nxss_check.py` (plays the host, checks the standard's checklist
    against the catalog; `--catalog` lists the inputs), host-side skill
    `.agents/skills/nxss-sensor/` with five prompts for vendors' AI
    assistants; `make test-nxss-kit` (host, needs `cc`).  `make
    nxss-kit` (`tools/build_nxss_kit.py`) packs all of it with a REDUCED
    catalog (no limits, no sign-off) into `dist/nxss-kit-1.zip` for vendors,
    with repository paths rewritten and `<!-- repo-only -->` blocks of the
    standard removed; the kit is MIT, (c) AI VOBIS LLC and Okyaz Eminaga
    (owner decision 2026-11-30: open source so vendors stay engaged, and
    permissive because the header is compiled into vendor firmware, which
    GPL-2.0-only would bind) - kit files carry SPDX headers, the kernel code
    stays GPL-2.0-only.
    `monitor <template> sources [bed=N]` (2026-12-01; pure
    `monitor_sources.rs`, `vitals::feeds_of`) lists the inputs a screen names
    (templates are frontends: `src=` ids, comma lists split) and what feeds
    each - nothing, simulator, safety MCU or sensor - and what is still
    missing.  Read-only; an unknown name is "no such preset", never chat.
    Profiles: `assets/sensor_profiles.json` (vendor-written wiring steps,
    `include_str!`'d by the wizard glue - deliberately NOT under
    `.agents/nexusai/`, which would stale the KV seed), parsed by pure
    `sensor_profile.rs`, mirrored by `nxss_check.py --profile`, held together
    by `tests/fixtures/sensor_profile/` (Rust host test + `make
    test-nxss-kit`).  Only a profile with `review` {signer, date} has its
    steps shown; the owner signs, nobody else (never an assistant); the
    wizard asks the product after the port and warns when the sensor found
    is another product.
    Wizard: `sensor_wizard.rs` (pure state machine, host-tested) + glue in
    `cli.rs` (`sensor_wizard_*`, state in `CliState`, every line is an answer
    until `cancel`); started by `vitals source wizard` or by
    `console_predicates::sensor_connect_request` ("how to connect sensors to
    monitor") at the TOP of `handle_console_chat`, before the no-model
    handbook fallback.  It runs the operator's own commands (`bus enable`,
    `vitals source confirm`) through `execute_command_impl`, prints no pin
    numbers (header pins are board-verify-pending) and connects only after a
    typed yes.
    Agent-origin refusals are tested with the TEST-ONLY verb `fault as-agent
    <line>` (feature `fault-injection`, handled at the top of
    `execute_command`; never in a shipped image): `make test-sensor-agent`.
    Watch (OFF by default - it writes unasked to every enabled UART;
    `vitals source watch on|off` is saved in
    `/etc/agentic/medical/sensor_watch.conf`, audited, restored at boot):
    with no source, `sensor_svc` says hello on one enabled port every 2 s; a
    sensor that answers is announced on the console from the main loop
    (`take_notice`) and held unconfirmed; a declined one is not offered
    again until the operator scans.  Units on the wire are ASCII
    (`nxss_proto::wire_unit`: `deg`, `u`, `1` for no unit).
    `tools/nxss_kit/nxss_new.py` (kit only) generates a conformant firmware
    project with AGENTS.md / CLAUDE.md / Cursor / Copilot instructions and
    Claude Code commands for vibe coding.
    USB serial: only the pure recognition leaf `usb_cdc_acm.rs` (CDC ACM
    probe + class requests; bridge chips are named, not driven) - no xHCI
    glue yet.  A sensor
    that goes silent is `no data`; the identical sensor resumes by itself, a
    different one is `sensor-changed`.  `tools/nxss_ref_sensor.py` is the
    reference sensor (text + binary, shares no code with the kernel);
    console `vitals source list|add|confirm|cancel|remove`.  Host tests
    `nxss_tests` / `nxss_session_tests` / `nxss_text_tests` /
    `sensor_bind_tests` in `tests/medical_gui_tests.rs`; `make
    test-sensor-source` (three boots on one disk), `make test-sensor-uart`
    (the external reference sensor over the UART: unplug/replug, boot
    reconnect, a different serial refused, both wire forms).  Vendor guide
    `docs/development/sensor-developer-framework.md`; plan
    `docs/superpowers/plans/2026-11-30-sensor-sources-implementation.md`.
    Board untested.
  - USB recording export (2026-11-16, feature `usb-mtp`, in the 5B LLM images
    since 2026-11-23, off elsewhere; plan 2
    of 3): pure leaves `zip_aes.rs` (streamed WinZip AE-2 AES-256 entry,
    pyzipper-verified fixture), `mtp_proto.rs` (read-only MTP responder,
    fuzz target `mtp_container`), `usb_export_rules.rs`; service
    `usb_export.rs` + `usb_export_cli.rs` (`rec export|unexport|exported`,
    `usb share start|stop|status|enable|disable|selftest`, `usb export mode`,
    `--by <user> <pw> <code>` sign-in from `user_store`); `USB_EXPORT` = 35
    audit rows; `make test-usb-mtp` (in-kernel loopback).  Plan 3 (2026-11-16,
    board transport): pure leaves `usb_role.rs` (role machine: VBUS only in
    Host/Fallback, off before any role change, on after 2 identical ticks;
    since 2026-12-14 CC open = `SocketHost`: the OTG0 host controller runs
    with our rail off, because the 5B's upright USB 2.0 Type-A socket shares
    the USB-C data pair and has its own always-on 5 V - board-unverified),
    `fusb302_logic.rs`, `usb_gadget_desc.rs`, `dwc3_gadget_proto.rs`,
    `mtp_bulk.rs`, `usb_share_ui.rs`; glue `usb_role_svc.rs` + `typec_fusb302.rs`
    (FUSB302 on I2C6 0x22, Try.SNK while sharing; `usb role`),
    `usb_dwc3_gadget.rs` (OTG0 HS device mode, built only with
    `NEXUSAI_USB_GADGET=1`, Makefile default 1 since 2026-11-23), `usb_mtp_transport.rs`,
    `assets/usb/usb_share.nxui` (on-screen sign-in).  `make test-usb-signin`,
    `make image-orangepi-5b-mtp`; BOARD-VERIFY items and gates G1-G3 in
    `docs/evidence/board/*-usb-mtp-g*.md` (all board-pending).  USB drive
    (2026-11-21, default transport `msc`; MTP selectable via `usb share
    transport msc|mtp`): pure leaves `exfat_view.rs` (generated read-only
    exFAT volume over EFS2 files, scope `released|home`) and `msc_scsi.rs`
    (Bulk-Only + SCSI target, every write -> DATA PROTECT), glue
    `usb_msc_transport.rs`; `make test-exfat-view` (host, fsck_exfat/
    fsck.exfat), `make test-usb-msc` (QEMU loopback).  Gate G4 in
    `docs/evidence/board/2026-11-xx-usb-msc-g4.md` (board-pending).  Names,
    sha256 and ciphertext hex in the loopbacks are QEMU-only
    (`not(soc-rk3588)`: the console tee is persisted).  Certificate mode
    (2026-11-25, `all(usb-mtp, cert-bundle)`): pure leaves `cms_env.rs`
    (AuthEnvelopedData DER + random-access AES-256-GCM/GHASH),
    `x509_cert_info.rs` (bounded recipient X.509 metadata, fuzz target
    `x509_cert_info`), `cms_recipients.rs` (RSA-OAEP-SHA-256 + P-256 ECDH/
    AES-wrap), and `usb_export_cert.rs` (recipient gates, neutral names and
    INDEX CSV).  Recipients come only from the verified trust bundle; MSC
    starts `auto(cert)` without sign-in, cert+MTP and all other modes keep
    sign-in.  `make test-usb-cert` drives the auth/failure matrix, three files
    × three OpenSSL 3 keys, INDEX independence, refresh and unplug/eject;
    fault-injection-only attach/transfer hooks are never shipped.  G5 in
    `docs/evidence/board/2026-11-25-usb-cert-g5.md` is board-pending.
  - Wasm apps (2026-11-04, feature `wasm-apps`, default-off in Cargo; in the
    5B LLM images since 2026-12-12 via `LLM_BOARD_FEATURE`, together with
    `example-apps`: build.rs embeds `examples/nxtools/*/main.py` and
    `hello.wasm`, `example_apps::boot_seed` writes them to
    `/sandbox/<name>/main.py` and `/opt/nxapps/` where ABSENT, never over an
    existing file, no manifest seeded; `app run <name>` also runs
    `/sandbox/<name>/main.py`, and ONLY the embedded example names are
    bare-name commands - never any other `/sandbox` name, agent scripts write
    there; `make test-example-apps`, board-untested).  Startup app
    (2026-12-13): pure leaf `startup_conf.rs` + glue `startup_cli.rs`,
    console `startup status|set <app>|off|clear` (changes: local console,
    Admin `--by` sign-in, never agent origin, audited `startup`), saved in kernel-only
    `/etc/agentic/startup.conf`, or baked with `make flash STARTUP_APP=<name>`
    (the board's per-boot FS key loses the saved one); `cli.rs
    startup_app_tick` runs `app run <name>` once per boot at the first idle
    prompt of the local console after a 5 s any-key cancel window - keep that
    window, it is the way back in.  An app NAME only, never a command line.
    `make test-startup-app`; the baked path and the board are untested.
    Wasm runtime: `wasm_app.rs`
    (wasmi 2.0 runtime glue — `portable-dispatch` is REQUIRED, the default
    tail-call dispatch grew the stack per guest op and hung QEMU; fuel
    slices pet the watchdog + poll Ctrl-C; WASI preview-1 subset; signed NSMF
    grants via `sandbox::manifest`, app script ids 32..63, fail-closed
    refusal; `APP_RUN` = 33 audit rows), `wasi_shim.rs` (pure leaf: every
    guest pointer/path/name rule; host tests `tests/wasi_shim_tests.rs`),
    `cli.rs` `app run|list|info`.  Apps in `/opt/nxapps/` (ACL rw), files in
    `/sandbox/<app>/`.  Example `examples/nxapps/hello/` (own crate, excluded
    from the workspace), `make app-build|app-sign`, signer
    `tools/sign_sandbox_manifest.py`.  Guide `docs/development/rust-apps.md`;
    spec `docs/superpowers/specs/2026-11-04-wasm-rust-apps-design.md`.
  - Workflow files (2026-12-06): a developer deploys an agent workflow as
    ONE JSON file (`nxworkflow/1`; YAML is host-only, converted by `nxdev`).
    Pure leaf `workflow_file.rs` (parser, refusal codes `WF01`..`WF12`,
    `to_skill_markdown`); `agent_registry::install_workflow|remove_workflow`
    store it as a skill tagged `origin: workflow` (+ `version`, `publisher`
    frontmatter keys, `SkillOrigin`) - one catalog, no second registry.
    A workflow gains no authority: steps must be registered tools, run goes
    through `agent skill run` (Full tier), install/remove are operator-only
    (agent origin refused) and audited `agentic/skills`; `agent skill` verbs
    and `agent tool rm` respect an installed workflow.  The publisher is an
    UNVERIFIED label until signed packages land (never print it without
    saying so).  Console `agent workflow install|remove|list|show|run`;
    staged upload `/var/nxworkflows/incoming/<name>.json`.  Host
    `tools/nxworkflow.py` (mirror; shared fixtures
    `tests/fixtures/workflow/`, regenerate with its `make_fixtures.py`) and
    `nxdev workflow new|check|push|run|list|remove`.  Example
    `examples/nxworkflows/`; guide `docs/development/workflows.md`; spec
    `docs/superpowers/specs/2026-12-06-workflow-file-design.md`; `make
    test-workflow-deploy`.  Board untested.
    Packages (`nxpackage/1`, same day): one manifest of tools, skills,
    workflows, prompts, policies and configured agents, installed and
    removed whole.  Pure leaves `package_file.rs` (`PK01`..`PK15`, 64 KiB =
    the `signed_conf` cap) and `agent_policy.rs` (policies ONLY tighten:
    allow_tools, max_tier, egress deny by default, require_approval);
    registry side in `agent_registry.rs` (`/etc/agentic/packages/
    {signed,unsigned}/<name>.json`, loaded last, a package that no longer
    fits is skipped and listed, never fatal; package-owned items refuse the
    single-item verbs).  Trust: skills/workflows-only may be unsigned;
    anything else needs an NXSC signature by the device's ConfigVerify key
    (no publisher key role exists) bound to
    `/var/nxpackages/incoming/<name>.json`, then the word `yes` and an Admin
    sign-in on the console; a signed package is replaced only by a signed
    one and removed only with an Admin sign-in; `/etc/agentic/packages` is
    kernel-write-only (`fs_write_policy::KERNEL_ONLY_WRITE_DIRS`).  Policy
    hook = first check in `cli.rs map_tool_name_to_command`
    (`agent_registry::policy_check`).  `agent use <agent>|default` is
    RAM-only and operator-only, refused unless the agent's model role
    (`primary|planner|coder`) is loaded; `agent approve <tool>` = one call.
    Held questions (2026-12-08): the console asks instead of dead-ending
    and holds ONE question for the next line (`CliState::held_ask`, pure
    `console_predicates::{HeldAsk, held_ask_answer}`, glue `held_ask_reply`
    in `cli.rs`): a script request with no task, a plan with no route or a
    tool argument the request never gave, a missing skill/workflow input,
    and a `needs-approval` refusal (`y` = the operator's own audited `agent
    approve` + re-run, one use).  An agent-origin line never answers; a
    known command drops the question.  Only a line the operator typed
    may HOLD one (`CliState::operator_request`, read at the top of
    `execute_command` before chat/skill handlers enter their own agent
    scope; not a plan step's nested command), the approval prompt shows
    exactly what `y` runs, only the refused step's own tool is asked
    about, and an approval the re-run did not use is withdrawn
    (`agent_registry::revoke_approval`).  Outright policy refusals are NOT
    askable (policies only tighten) and end as `plan failed
    (policy-denied)`.  `make test-package-deploy` covers approval and the
    missing input; no-route and missing-argument need a model (untested).
    New `agent` verbs MUST be in `AGENT_SUBCOMMANDS` or the console re-plans
    them as chat (QEMU 2026-12-06).  Host `tools/nxpackage.py` + `nxdev
    package new|check|sign|push|remove|list|models` (nxdev never sends a
    sign-in: ssh arguments show in the process list).  Guide
    `docs/development/packages.md`; spec
    `2026-12-06-agent-package-design.md`; `make test-package-deploy`
    (lab key, Ed25519-only; hybrid path and a selected agent's planning are
    NOT covered in QEMU).  Board untested.
  - Medical protocols (feature-gated; the features genuinely gate the
    code — bundle `medical-device` enables all): `fhir.rs` (read-only
    HTTPS routes on 8443, feature `fhir-r4`), `hl7.rs` + `mllp.rs` +
    `mllpd.rs` (TLS/mTLS MLLP listener on 2575, AA/AE/AR ACK + built-in
    ADT/order/result records, feature `mllp`), `dicom.rs` + `dicom_scp.rs`
    (TLS/mTLS DICOM SCP on 11112, C-ECHO + Secondary Capture C-STORE as
    Part 10 + Study Root C-FIND, feature `dicom`),
    `ieee11073.rs` + `ieee11073d.rs` (TLS/mTLS 11073-20601 manager on
    11073, feature `ieee-11073`), `omop.rs`, `medimg.rs`.
    Script access (2026-12-06): `mllp.open()` / `ieee11073.open()` /
    `dicom.open()` give device Python whole messages while the kernel keeps
    the listener, mTLS, framing and replies.  Pure leaf `med_chan.rs`
    (connection handle with generation, bounded ring, MLLP held-ACK slot,
    outbound cursor, lock-step gate, `mllp_plan`; host tests `med_chan_tests`
    in `tests/medical_gui_tests.rs`), glue `med_chan_svc.rs` (operator switch
    `/etc/agentic/medical/medstream.conf`, `Capability::MedStream` = 12,
    `MED_STREAM` = 37 audit rows, one reader per listener, agent origin
    always refused), shim `micropython_port/medchan.py` + native `_medchan`.
    Console `medstream status|enable|disable <listener> --by ...` (Admin,
    local console).  With a reader attached MLLP HOLDS the ACK until the
    script takes the message (AE "Receiver busy" after 5 s, AR "Message too
    large" over 1 MiB); with none the listeners are unchanged.  Never let a
    kernel reply land inside a draining script message (`out.is_idle()`
    gates in the listeners), and allocate the script's buffer before taking
    a message (`peek_len` then `recv_into`).  UCF `AC-014`;
    `make test-medstream`; board-unverified.
    Listener depth (2026-12-12; host tests + `make test-medical-e2e` in
    QEMU, board-untested, no external interoperability suite, no real
    peer device).  FHIR: pure leaf `fhir_profile.rs` = the project's OWN
    DeviceDefinition profile (data in `assets/fhir/`, status `draft`,
    canonical is a URN because the project owns no domain) + the checker
    behind `POST /fhir/DeviceDefinition/$validate` (read scope, stores
    nothing, fixed issue texts - never echo the posted body); the served
    resource declares the profile and a host test proves its exact bytes
    pass; the CapabilityStatement must list only routes that exist.  R4
    `DeviceDefinition.version` is a list of strings.  HL7: pure leaves
    `hl7_msg.rs` (typed ADT A01/A02/A03/A04/A08/A11/A13, ORM^O01, OML^O21,
    ORU^R01; declared delimiters; over-cap = AR, never truncation) and
    `hl7_store.rs` (RAM-only census 64 / orders 64 / results 256, MSH-3 +
    MSH-4 + MSH-10 duplicate ring of 32); applied in `mllpd.rs` only when
    NO script is attached; never the vitals bus, never an alarm, never
    forwarded (no outbound MLLP client exists).  The builders in `hl7.rs`
    had wrong field positions until this date (PID-5/7/8, OBR-25,
    OBX-11/14, PV1-44 now); the round-trip tests in `hl7_msg.rs` hold
    builder and parser together.  DICOM: pure leaf `dicom_file.rs` (Part
    10 file meta, `decode_image` with refusals `DC01`..`DC11`, C-FIND
    query parse/match; host crate `tests/dicom_file_tests.rs`, fuzz target
    `dicom_file`); stored names over 28 UID characters are
    `u-<24 hex of sha256>.dcm` (EFS2 32-byte components); a data set
    whose own SOP UIDs differ from the command set is refused A900H;
    C-FIND walks `/rec/dicom` with no index, 64 matches, 4096 objects, and
    needs `session::SCOPE_DICOM_QUERY` on the client certificate (0124H
    without it; storing needs no scope); the HL7 duplicate key starts with
    the sender's certificate, never MSH fields alone.
    `dicom_scp::poll` runs from every pump origin, so its file reads and
    writes are deferred unless `svc::listener_fs_legal()` (EFS2 has no
    lock) - keep that gate on any new listener file access.  No C-GET, no
    C-MOVE (outbound PHI: destination allow-list + outbound identity are
    owner decisions).  11073: `ieee11073_obs.rs` (pure: FLOAT/SFLOAT kept
    as mantissa/exponent, BCD time, fixed reports for standard configs
    400/700/800/1500/1700, variable reports, RAM store 8 agents x 32,
    24 h) fed by `ieee11073d.rs`; the kernel's own compact report is the
    PRIVATE event type 0xF001 with config 0x4E58, 0x0D1C is
    MDC_NOTI_CONFIG (answered accepted/unsupported, never stored); codes
    and framing were corrected against the Antidote library headers, not
    the standard text - constants marked unverified in the source stay
    marked until checked.  `usb_phdc.rs` is a recognition/framing leaf
    with NO data path (xHCI has no bulk OUT ring or class claim).
    Patient data over FHIR (same day, evening; QEMU + host tested,
    board-untested): pure leaf `fhir_uscore.rs` (census -> Patient +
    Encounter, order row -> ServiceRequest, result row -> Observation,
    11073 measurement -> Observation with no patient; read, search with a
    FIXED parameter list - an unknown parameter is 400, never ignored;
    `validate` = the same required-element rules on a posted resource),
    glue `fhir_uscore_svc.rs` (routes via `https::register_route_prefix_scoped`,
    `fhir::SCOPE_FHIR_PATIENT_READ` = bit 20, one `MED_STREAM` row
    `fhir/patient-data/<Type>` with a count, interaction log `fhir-read`
    out).  The scope alone is NOT enough: `medstream enable fhir` (fourth
    saved switch in `medstream.conf`, `med_chan_svc::fhir_read_enabled`,
    OFF by default, Admin at the local console; off = 403 + Denied row;
    `$validate` is outside it) - owner decision 2026-12-12, UCF `AC-015`,
    risk `R-041`; the e2e image is staged with `fhir=on` and `make
    test-medstream` flips it.  Agent origin is refused for every
    `medstream enable|disable` BEFORE the sign-in is read, unless the
    device holds the vendor's SIGNED permission
    (`/etc/agentic/medical/medstream_agent.conf` + `.sig`, ConfigVerify,
    read at boot, `med_chan_svc::agent_may_switch`; pure rule
    `med_chan::switch_origin`) AND an Admin of the site allowed it
    (`medstream agent allow|deny --by ...`, person only, saved as
    `agent=` in `medstream.conf`; two parties, 2026-12-13).  A build
    setting was rejected for this - the permission must need the vendor's
    signing key.  The agent NEVER carries a sign-in (2026-12-13): `--by`
    in an agent line is refused; its line names the switch, the console
    holds `HeldAsk::SignIn` and the operator's next typed line is the
    answer, taken at the TOP of `execute_command` before every chat route
    and secret whatever it holds (`cli.rs line_is_signin_reply`: no
    history, audit hash 0, no text capture) - a new question whose answer
    is a credential takes the same path.  The row says `origin=agent`.
    `make test-medstream-agent` (signed) / `test-medstream` (the same
    body unsigned = refused).  A new remote reader of kept patient data
    takes the same switch.  A US Core profile URL is put in `meta.profile` ONLY when the
    resource holds every element this file requires for it; the rules are
    the project's reading of US Core 6.1.0, never run against the HL7
    validator or Inferno - never write "US Core conformant", "US Core
    server" or "certified".  `hl7_store` rows carry `seq` (the FHIR id).
    DICOM storage also takes Explicit VR LE and JPEG Baseline
    (`dicom_file::Encoding`, `scan_keys_enc`, `decode_image_with` + a
    caller-supplied JPEG decoder, refusal `DC12`; FIND/ECHO stay Implicit
    VR); the JPEG decode path has only a stand-in-decoder host test.
    Closing listed gaps (2026-12-13, HOST-TESTED ONLY, not in the QEMU
    e2e, board-untested): FHIR search paging (`_offset`, Bundle `link`
    self/next/previous rebuilt from the PARSED parameters, never the
    request text), `_sort` with one key per type (`date` Observation,
    `occurrence` ServiceRequest; sender stamp as sent) and
    `_include=<Type>:patient` (`fhir_uscore::search`); HL7 ADT A06/A07/A12,
    OMG^O19, OMI^O23, ORU^R30/R31/R32 reuse the existing parsers and store
    rules; DICOM storage also negotiates lossless JPEG (.57, .70) and RLE,
    decoded by `dicom_file::lossless_jpeg` / `rle_frame` (fixtures
    `tests/fixtures/dicom/` written by GDCM, `make_fixtures.py`; predictor
    1 only - predictors 2..7, point transform, restarts unverified);
    11073 extended configurations (0x4000..=0x7FFF) via
    `ieee11073_obs::parse_config_report` -> `ExtConfig` kept per
    ASSOCIATION, accepted only when every numeric object decodes whole,
    never seen from a real agent.  DICOM Modality Worklist C-FIND (same
    day, owner decision: the EXISTING switch): pure leaf `dicom_mwl.rs`
    (`all(dicom, mllp)`; `items` = one entry per open order in
    `hl7_store`, `parse_query`/`matches`/`encode`, inline tests mounted by
    `kernel_unit_tests`), answered in `dicom_scp::handle_cfind_rq` only
    with `SCOPE_DICOM_QUERY` AND the patient-read scope (bit 20,
    `dicom_scp::SCOPE_PATIENT_READ` = `fhir::SCOPE_FHIR_PATIENT_READ`;
    the query scope alone never widens to orders) AND
    `med_chan_svc::fhir_read_enabled()`
    (off = 0124H `remote-reads-switched-off` + Denied row), one
    `MED_STREAM` row `dicom/worklist` with a count (classified in
    `interaction_log::audit_mirror`).  `hl7_msg::Order` gained scheduling
    fields (OBR-18/19/20/24/36, ORC-7.4, TQ1-7, IPC, ZDS-1; positions per
    IHE as read, unverified).  Host tests only, never run against a
    modality or toolkit, no MPPS.  NOT built: JPEG-LS, JPEG 2000.
    Python (same day): `_medchan.proto(op, data)` -> `kernel/med_py.rs`
    gives the shims the SAME parsers (`fhir.profile|validate|conforms`,
    `hl7.parse`, `dicom.info|stored|find|load_image`,
    `ieee11073.decode_report`); replies are the flat records of the pure
    leaf `rec_fmt.rs` (US/RS separated, control characters replaced, so no
    escaping).  Kept patient data (`hl7.census|orders|results`,
    `ieee11073.measurements`, `dicom.stored|find` = op DICOM_KEPT, and
    every script file call under `/rec/dicom` via
    `med_chan_svc::script_store_access` in the `python.rs` FS FFI - a new
    script file-read FFI must call it; the gate is path-based, so a script
    may never rename `/`, `/rec` or `/rec/dicom`:
    `med_chan::is_dicom_store_root_or_above`; acting for the agent,
    `fs_acl::read_allowed|write_allowed` and `cli.rs resolve_cli_path`
    refuse every path in the store, so no console verb reaches it) goes through
    `med_chan_svc::kept_read_allowed` (agent origin refused, MedStream
    capability, `medstream enable`) and one audit row with a count - a new
    Python reader of received PHI takes the same gate.  `medimage.py` is
    embedded since this date (it never was).  Guide
    `docs/development/medical-listeners.md`.
    Console views of received patient data - `medical hl7
    census|orders|results|clear` and `medical ieee11073 measurements
    [clear]` - are local-console only, refuse agent origin, need
    `--by <user> <password> <code>` (Admin or Clinician to read, Admin to
    clear), print values untee'd and audit ids and counts only; a new
    view of received PHI takes the same gate.
  - Frame processing from Python (2026-12-08): device Python has no threads,
    so image operations on packed frames run in the kernel as row bands on
    the `llm_workers` pool.  Pure leaf `img_ops.rs` (resize nearest/bilinear,
    crop, colour convert, box blur, threshold, absdiff, histogram; integer,
    any band split gives the serial bytes), glue `img_ffi.rs` (serial
    fallback when the pool refuses), native `_img`, wrappers in `cv2.py`
    (`resize`/`crop`/`blur` take `size=(w, h)`: frames are bytes).  Numbered
    USB cameras: `VideoCapture('usb0'|'usb1')` in `camera.py` and `cv2.py`
    read one camera each without touching the selection (`read_nowait`),
    `cv2.read_pair(size)` takes both, resized, in one call.  Host tests
    `img_ops_tests`, `make test-img-ops` (QEMU is single-core: results only).
    Pool speed-up and two-camera reads are board-unverified.
  - Real-time detection (2026-12-09, QEMU-tested, board-untested): pure
    leaves `det_*.rs` (tiles, pipeline slots, decode/NMS), glue `det_svc.rs`
    (pump-driven, results withdrawn after 500 ms = AI PAUSED) and the console
    verb `detect on|off|status|bench` (`det_cli.rs`, local console only).
    Python reads with `cv2.detections()` / `cv2.detect_status()` (`_img`
    natives in `img_ffi.rs`, `try_lock`, read-only: Python never starts or
    stops it).  A detection aid, never a diagnosis.  `make test-detect`.
    Layers: `detect on tasks=det,seg,txt segmodel=<path> segevery=<n>
    txtevery_ms=<ms>`; `det_seg.rs` (160x90 class map, `cv2.segmentation()`),
    `det_caption.rs` (`cv2.caption()`, withdrawn after max(500 ms,
    3 x txtevery_ms); `detect caption` prints it on the local console only,
    never tee'd to the log; the txt backend is a TEST-ONLY stub under
    `fault-injection`, so shipped builds have no caption model); a layer over
    its 15 ms budget latches off.  NXUI `video` AI layers (`ai=`, `classes=`
    det only, `segclasses=` seg only with class 0 = background, `:min` ignored
    for segclasses, `mask=`, `text=`, `label=`, `src=detect` = same-frame
    pairing of picture and boxes; banners NO PICTURE / AI OFF / AI PAUSED /
    AI STATE UNKNOWN; `docs/gui/nxui.md`), template `vision_overlay`, VS Code
    skill `.agents/skills/nexusai-vision-gui` + `app_check` NXUI checks.
    `AuditAction::Detect` = 40 (`DETECT`) and an interaction-log detect
    session row.  Live pane (2026-12-10, QEMU-tested, board-untested): NXUI
    `video src=live` shows the analysed frame + same-seq boxes (`live_pane.rs`
    pure, `live_pane_svc.rs`); default path `fb-cpu`, path A VOP2 overlay is
    opt-in (`monitor video overlay on`) and FAIL-CLOSED (any other GUI-plane
    writer via `vga::gui_plane_writes` keeps it off; unlatched flip bound 3
    pairs/100 ms -> `overlay=stuck`).  Picture removed at 500 ms (NO SIGNAL /
    AI PAUSED); bar `AI ON - PICTURE DELAYED <lag> ms` (amber, red > 100 ms)
    with tag `AI <fps> fps <lag> ms`; `fit=cover` ignored.  `detect status`:
    `live= live_copy_skipped= live_lag_ms= src_fps= overlay=`; fault verbs
    `detect-src-stall|ok`.  Spec `2026-12-10-live-video-pane-design.md`.
    Risk R-040 / hazard H-16 NOT accepted (live-pane modes unscored, owner);
    board gate G1 (`docs/evidence/board/2026-12-09-detect-m1-g1.md`, Step 7
    = live pane) pending.
  - Screen/console capture (2026-11-30): pure leaves `png_enc.rs` (streaming
    PNG, Up filter + fixed-Huffman distance-1 runs, no dependency) and
    `screen_rec_fmt.rs` (`NXSR0001` timestamped PNG frames; host
    `tools/nxsr_to_mp4.py`; `FLAG_COMPOSITE` on screen captures,
    `FLAG_SOURCE` for `rec source` = camera frames unmodified with a
    sha256 per frame, overlays in a separate `.overlay` track - source
    images are only ever OVERLAID, never changed; `<path>.chain` + hybrid
    signed `<path>.sig` by the per-device recording key, `rec source key`
    prints its id to pin, UCF `DP-003`, spec
    `2026-12-10-source-image-integrity-design.md`), glue `screen_capture.rs` (background jobs
    advanced by `svc::service_pump` only from MainLoop / GuiEventLoop /
    PythonVmHook - EFS2 has no lock - results via `take_notice` in the main
    loop; `rec console` copies lines after console_log redaction) and
    `capture_ffi.rs` (`_gui.screenshot`).  Console `shot screen|console|
    status`, `rec screen|console`.  Files live directly in `/rec` because
    `rec export` names cannot hold `/`.  Host tests `tests/capture_tests.rs`
    (decoded by Python zlib), `make test-screen-capture`.  Board untested.
  - Speech-to-text (2026-12-01, feature `stt`, default-on since 2026-12-03;
    the 5B LLM images stage Whisper at LBA 2621440 and lazy-load it on first
    use, `STT_IMAGE=0` opts out; other images use `listen load <lba>`): console
    `listen status|load <lba>|<file.wav>` runs
    whisper-tiny.en (English) on the CPU over a 16-bit PCM WAV (first 30 s).
    Pure leaves `wav.rs`, `stt_mel.rs` (filter bank comes from the pack),
    `stt_pack_header.rs` (`.nxstt`, f16 weights), `stt_tokenizer.rs`,
    `stt_infer.rs` (encoder + greedy decoder, `repeat_guard` stops silence
    loops); glue `stt_engine.rs` (raw `NXSTTPK1BLOB` blob; generic images
    have no baked LBA, the 5B LLM recipes bake their staged LBA).
    STT/TTS GELU retries a non-finite `erff` result
    through f64 `erf`; current-EL IRQ saves/restores q0-q31 and FPCR/FPSR so
    timer interrupts cannot corrupt inference (QEMU/HVF 2026-12-03).
    Transcripts are never audited (PHI).  Host
    tests `tests/stt_tests.rs` vs Hugging Face goldens from
    `tools/whisper_goldens.py` (`make test-stt-host`, real-model cases need
    `STT_PACK`); `make download-whisper-tiny pack-whisper-tiny test-stt`.
    `make test-tts-host` runs the TTS stages and full synthesis against the
    ONNX goldens with `TTS_VOICE_PACK` (default `.state/voice.nxtts`).
    Design `docs/superpowers/specs/2026-12-01-speech-to-text-design.md`;
    Python (2026-12-02): `audio.say(text)`, `audio.listen(source)` and
    `audio.talk(source)` accept a WAV path or in-memory WAV/raw PCM (speech
    to speech: listen -> `_llm.chat` -> say, refused while a remote LLM is
    active unless `allow_remote=True`). `audio.Endpointer`,
    `audio.record_utterance` and `audio.converse` provide RAM-only
    endpointed turns. `_audio` playback and capture go through `audio_out`.
    Step 2, 5B microphone (2026-12-02): `audio_es8388.rs` `record_start`/
    `record_stop`/`read_samples` (onboard mic on LINPUT2/RINPUT2, fixed
    48 kHz, mono = L/R average) and the console check `listen mic [secs]`,
    behind `speech ambient on|off` (default off), the `Microphone` /
    `AmbientListen` grants and the one-time press token (`speech_gate.rs`,
    `speech_policy.rs`). Gate QEMU-tested (`make test-stt`); capture itself
    BOARD-UNVERIFIED (QEMU has no codec). Board 2026-12-13: `listen mic`
    captured 0 samples; fixes UNVERIFIED: the SDI pin was never muxed
    (`i2s1m0_sdi1` = GPIO4_B6 func 3), and trcm tx-only needs TXS|RXS started
    together (as Linux does), so capture starts both and `play_stop` keeps TX
    while recording; a failed check prints `i2s xfer= ckr= rxfifo= txfifo=`.
    `listen mic` and `speech_turn::listen_turn` lazy-load the staged pack.
    `listen talk [chat] [turns]` (same day): spoken conversation at the
    console - record turn, transcript, LOCAL plain chat (system text
    `assets/speech/talk_system.txt`), answer spoken, listen again.
    Actions (owner request, same day; `listen talk chat` = answers only): a
    line the agent router has hits for (not widened), or that names a
    workflow or skill, and does not open like an explanation question
    (pure `speech_endpoint::spoken_wants_action`), is READ BACK and runs
    only after a spoken yes (`spoken_yes_no`, strict: a no anywhere or more
    than five words is not a yes).  It then takes the typed chat path
    unchanged (`cli.rs listen_talk_act` -> `handle_console_chat`: agent
    origin, autonomy tier, package policy - no new authority), output
    captured with the UART intercept, printed, and summed up aloud by the
    model (`assets/speech/talk_result_system.txt`; the printed output is
    the truth).  Such a line IS tee'd like a typed request.  A held
    question or guided workflow takes the next spoken line as its answer;
    a policy APPROVAL is never given by voice (typed `y`, conversation
    ends).  Python: `voice.chat(tools={name: fn}, confirm=True)` calls the
    app's own functions (`voice.pick_tool`, `voice.is_yes`).  Text rules
    host-tested; the spoken loop is BOARD-UNVERIFIED (QEMU has no mic); mic closed while it thinks and speaks; refused for
    agent origin and while a remote model is active; words via `write_echo`
    only, never the console tee. Not always-on wake-word listening.
    Live speech (same day, BOARD-UNVERIFIED): the answer streams
    (`infer_with_token_stream`) and is spoken in short phrases as they
    complete - pure `speech_endpoint::phrase_cut` (mark + space, or 6 words;
    the voice model renders ~3 s per call, `tts_infer::MAX_DEC_FRAMES`).  On
    the 5B a phrase is only QUEUED: pure SPSC `pcm_ring.rs` + the I2S1
    transmit interrupt (GIC 213, `audio_es8388_live.rs` `live_*` /
    `handle_tx_irq`, dispatched in `interrupts.rs`; lock-free, heap-free;
    an interrupt that fires with no FIFO room 2000 times, or a ring that
    does not drain for 1 s, latches live off for the boot and the polled
    `JackSink` is used), `jack_sink::LiveSink`, `speech_turn::say_live` /
    `live_finish` (drain before the mic opens: capture re-inits the codec).
    Synthesis still runs between two tokens on the main thread.  16-bit
    FIFO words carry a whole stereo frame (HWT = 0: left low, right high):
    playback wrote only the left half and capture read two words per frame
    (= double speed) before this date; both corrected, unverified.  The 5B
    full image stages the voice pack at `ORANGEPI5B_FULL_TTS_LBA` (it staged
    none before) and the speech pack `STT_IMAGE_PACK` (medical base.en
    fine-tune when packed, else tiny.en; loader cap 256 MiB).
    Python (same day): `speech_turn::answer_live` + `PhraseVoice` are the ONE
    streamed-answer path (console `listen talk` and `_audio.answer`); natives
    `_audio.say_live` / `_audio.wait` / `_audio.answer`; `audio.say(text,
    wait=False)`, `audio.wait()`, `audio.answer()`; the easy module
    `micropython_port/voice.py` (`say`, `wait`, `listen`, `ask`, `chat`,
    `MicUnavailable`; MicroPython has no `PermissionError`).  The mic rules
    are unchanged: `voice.chat` past one turn needs `AmbientListen`.
    `make test-voice-python` (QEMU: surface + refusals, no sound); guide
    `docs/python_api/voice.md`.
    asyncio (2026-12-14): `MICROPY_PY_ASYNC_AWAIT` is ON and
    `micropython_port/asyncio.py` is a real single-thread scheduler (own
    code, CPython names; written with plain generators + `_coro` =
    `types.coroutine` on the host so `tests/python/test_asyncio.py` runs
    under CPython AND on the device via `make test-voice-python`; no
    sockets; all-tasks-waiting = RuntimeError, never a hang).  An
    `__aexit__` written as `if False: yield` is NOT a generator under
    MicroPython (the dead branch is not compiled) - use `yield from
    _DONE.__iter__()`.  Long voice calls give turns: `_audio.answer` /
    `_audio.listen(pcm)` take a `tick` callable the kernel calls between
    two tokens / recogniser steps (`speech_turn::answer_live_ctl`, the STT
    `cancel` hook -> `nexusai_audio_tick_c` in nexusai_mp.c).  The tick is
    a PROTECTED call (an exception must never unwind through the Rust
    frames of a running inference: it is kept, the kernel stops, the native
    re-raises it) and a second long voice call from inside it is refused
    ("busy"; `InferGuard` is the engine's own backstop).  Python:
    `voice.aio.say|wait|listen|ask|chat` (one lock; recording itself does
    NOT yield - the capture FIFO is polled), `audio.speaking()`,
    `App.run_async()` in `ui.py` (`run()` untouched).  Same day: `_llm.chat`
    takes the same `tick` (local answer only, shares the voice calls'
    begin/end guard, a stopped answer never falls through to the remote
    endpoint), `agent_os.aio.chat|answer`, one lock for all of them
    (`asyncio._engine_lock`), and `VideoCapture.read_async()` in
    `camera.py` / `cv2.py`.  Tick during
    recognition is QEMU-tested (`make test-stt`, `async_tick.py`); the tick
    during a model answer has no QEMU model and is BOARD-UNVERIFIED.
  - Screensaver (`screensaver.rs`, styles bouncing_logo|starfield|clock|blank,
    defaults in `branding.yaml`, console `screensaver status|timeout|style|
    reset|dismiss`): since 2026-12-06 the MAIN LOOP drives it on the idle
    start-logo screen (`screensaver::idle_tick`, pure policy leaf
    `screensaver_idle.rs`: frame pacing 15 fps or 4x the frame cost); before
    that only the WM run loop drew it, so an idle board never showed one.
    Activity = `record_activity` or the input drivers' stamp; dismissal
    restores `vga::show_boot_logo_still`.  A foreground Python / NXUI / WM
    session is NEVER covered (it may be a patient monitor) - keep it that
    way.  Runtime timeout/style are RAM-only.  Host tests
    `screensaver_idle_tests`, `make test-screensaver` (QEMU screendumps);
    board untested.
  - Redundancy group (2026-12-09, feature `redundancy-group`, default-off,
    in no board bundle; QEMU-tested, board-UNTESTED): N devices on one
    Ethernet agree on one leader that alone owns the OUTPUTS (service IPv4
    address, the declared medical listener ports, display state).  Protocol
    crate `crates/nxgroup` (no_std, no alloc: Raft-style election with
    pre-vote, lease counted from the heartbeat SEND stamp, new leader claims
    after lease + 25 % or a confirmed fence; group log ring; NXG1 frames
    HMAC'd per member pair with a replay window; NXGR0001 declaration,
    refusals GR01-GR10).  Host tool `tools/nxgroup.py check|report|pack`
    (GR11/GR12 host-only) bakes the declaration via `REDUNDANCY=<json>` ->
    `NEXUSAI_GROUP_DECL_FILE`; the member is chosen by the device's own IPv4
    address.  Glue `group_svc.rs` (pump from every origin, file writes only
    from MainLoop/GuiEventLoop/PythonVmHook; a stored vote or log that
    cannot be read means NOT VOTING, never "fresh"), `group_store.rs` (pure),
    `group_net.rs` (UDP 7411, key `/etc/agentic/group/key.bin` is
    KERNEL_ONLY_PATHS - unreadable to operators; `group` lines carrying the
    key or a sign-in never reach history), `group_peer_hw.rs` (`PeerHw`:
    fence = a reset PULSE confirmed only by the alive line going quiet,
    select read back, lines only in a two-member group; backends none /
    QEMU bench `group-peer-qemu` on virt's second PL011 to
    `tools/group_witness_emu.py` / RK3588 GPIO).  `net.rs` answers the
    service address only while owning (gratuitous ARP on claim, per-conn
    local address) and DROPS new SYNs to the declared listener ports and the
    service address on a non-owner (`group_svc::refuses_connection`).
    Console `group status|log|step-down|takeover|key` (Admin sign-in, local
    console, agent origin refused); `REDUNDANCY` = 39 audit rows
    (`group/<event>`).  Two members and no witness = operator takeover
    only, not configurable.  Taskbar chip STANDBY / REDUNDANCY DEGRADED /
    NOT IN THE GROUP (full-screen NXUI windows do not show it yet).  Never
    write "fault-free" or "fail-safe": the claim is "tolerates one fault of
    the classes listed for this layout"; identical software fails together.
    Guide `docs/development/redundancy-group.md`, spec
    `docs/superpowers/specs/2026-12-09-redundancy-group-design.md`, UCF
    `AVL-002`.  `make test-group-single|test-group|test-group-dual`.
  - Management profiles (`nxmdm 1`, 2026-12-13; QEMU-tested, board-untested):
    one signed text file sets the startup app, lists required apps and
    carries one-time commands (`reboot`, `run-app <name>`; NO `lock`/`wipe` -
    owner decision pending, a signed file with either is refused MD03).  Pure
    leaf `mdm_doc.rs` (parser, refusals `MD01`..`MD10`, `accept`, `pending`,
    report text), glue `mdm_svc.rs` (`/var/nxmdm/incoming/profile.conf` +
    `.sig` verified by `signed_conf` ConfigVerify bound to that path; state
    `/etc/agentic/mdm.state` and `/var/nxmdm/report.txt` are kernel-only
    files; the state is saved BEFORE a command runs so a reboot command
    never loops; a pair that fails to verify on the automatic path is judged
    only at the second look - body and signature arrive as two files).
    Only a profile with a HIGHER seq than the applied one sets anything
    or runs a command (`mdm_doc::is_new`; the applied file stays in the
    folder and must not undo an Admin's later `startup` change); `/var/nxmdm`
    is closed to agent-origin writes (`fs_write_policy::app_program_target`).
    Looked at every 5 s from the local console's idle prompt (`cli.rs
    mdm_tick`) and at boot; applied on the SIGNATURE ALONE, no sign-in
    (unlike packages) - that is the point of unattended management, keep it
    stated.  Console `mdm status|report|apply` (apply refused for agent
    origin).  Device id baked by `make flash DEVICE_ID=<id>`
    (`NEXUSAI_DEVICE_ID`), `unset` accepts only `device *`.  `signed_conf`
    keeps its own counter floor per path, apart from `seq`.  Host
    `tools/nxmdm.py new|check|sign|report|fleet` (mirror parser, fixtures
    `tests/fixtures/mdm/`; `fleet` = reports of many devices over nxdev, not
    run against a live device).  No server, no network check-in, no
    third-party MDM enrollment.  Needs a persistent FS key to survive a
    reboot.  Guide `docs/development/mdm.md`; `make test-mdm` (lab key,
    Ed25519-only).
  - Misc services: `ntp.rs`, `dhcp.rs`, `dns.rs`, `weather.rs`, `webhook.rs`,
    `tts_*.rs` (text-to-speech), `video.rs`, `wm.rs` (window manager),
    `python.rs` (fallback interpreter when MicroPython is disabled).
- `micropython_port/` — MicroPython bare-metal port. `Makefile` builds
  `libmicropython.a` from the pinned `third_party/micropython` tree
  (`make fetch-micropython`: upstream v1.22.2 +
  `tools/third_party/patches/micropython/`); the
  top-level `*.py` files are the device-side standard library shims
  (`agent_os.py`, `cv2.py`, `grpc.py`, `gui.py`, `fhir.py`, …). The embedded
  `sklearn.py` supports fitted Pipelines, ColumnTransformer, imputation,
  one-hot encoding, cross-validation/grid search and NXSK JSON persistence;
  `tools/sklearn_export.py` converts real fitted scikit-learn objects, including
  kernel, neighbor, Naive-Bayes, tree/ensemble, isolation and Gaussian-process
  models, with numerical-parity fixtures; since 2026-12-13 scripts written for
  scikit-learn run as they are (`from sklearn.<sub> import ...` via `sys.modules`
  entries, `score`/`get_params`/`set_params`/`clone`, `stratify=`,
  `StratifiedKFold`, `classification_report`, tuple / 1-D array / DataFrame
  input; `tests/python/test_sklearn_compat.py`), and `sklearn` is in `VMODS` with
  the `_skaccel.read_signed_model`/`model_saved` bindings (before that date
  `import sklearn` failed on the device while every host test passed); device-trained
  `KNeighborsClassifier`/`KNeighborsRegressor`/`GaussianNB`; `skimage` embedded too;
  `numpy` has 2-D arrays (flat storage + `shape`, row/`[i, j]` indexing, `axis=`
  reductions); MicroPython `array` has no `tobytes`/`frombytes` - the shims use
  `bytes(a)` / `array(tc, raw)`, the old calls made every `_skaccel` tree/PCA/
  skimage/scipy path fail on the device and fall back silently; `signed_conf` verifies their detached
  NXSC ConfigVerify signature before inference (`make test-sklearn-export`,
  two-boot `make test-sklearn-pipeline`).
- `.agents/nexusai/` — planner data (hidden, host-editable): `tools/<name>.json`
  manifests, `skills/<name>/SKILL.md`, `prompts/planner/{system,schema,rules,
  example,layout}.md`, `prompts/synthesis/{system_plain,system_gui,gate,gate_gui,clarify}.md`
  (local script-synthesis system instructions + first-gate requirement
  extractor, surfaced on-device as the `synthesis.*` prompts; `clarify` =
  the question the model writes when a script request names no task,
  2026-12-08, host eval `tools/local_synth_eval/gate_eval.py`), `router.json`. `tools/build_agentic_bundle.py`
  validates and packs it (`make lint-agentic`); `build.rs` embeds the archive
  (pin with `AGENTIC_SEED_SHA256`). Names are capped at 24 chars (EFS2 32-byte
  path components). `.agents/skills/` next to it holds host-side developer
  skills, not device data.
- `boot/rk3588-skeleton/` — **separate crate** (excluded from the workspace):
  minimal EL3 skeleton bootloader for RK3588 that can chainload TF-A BL31 and
  ERET into the kernel at `0x00480000`. It runs MMU-off and deliberately
  keeps `+strict-align`.
- `tools/` — host-side Python/shell tooling: model packers
  (`pack_llama_q4.py`, `pack_llm_v2.py`, `gguf_to_nxllm.py`), NXGraph ONNX
  compiler (`onnx_to_nxgraph.py`) + real-model shape manifests
  (`gen_vision_geometries.py` → committed `nxgraph_vision_geometries.json`),
  pathology foundation models (`pathology_models.json` candidate list —
  every field from the model card, `pathology_export.py` timm/transformers →
  ONNX in the optional `make pathology-env` `.venv-ml`,
  `nxgraph_quant_report.py` kernel-executor int8-vs-float report; no weights
  are ever committed), RAG helper
  (`rag_system.py`), flashing/imaging (`flash_device.py`, `rk3588_make_sdimage.py`,
  `nexusai_imager.py`), video bridges, RKNPU blob generators, and
  `tools/compliance/` (UCF export, SBOM generation).
- `scripts/` — board image/SD-card preparation and flashing shell scripts;
  defaults in `scripts/board_image_defaults.env`.
- `tests/` — see *Testing* below; NXGraph golden fixtures live in
  `tests/fixtures/nxgraph/{mlp_tiny,vit_tiny,cnn_tiny,ext_tiny,vit_real_tiny,cnn_real_tiny}/` (with
  `make_fixtures.py` regenerator).
- `hybrid_moe/` — bare-metal hybrid-MoE engine (Qwen routed experts as
  1.58-bit ternary on the A76 cluster, shared backbone on the 3 NPU cores):
  `tools/pack_ternary_moe.py` (HF safetensors → 2-bit ternary raw-LBA image,
  `--verify` bit-exact round-trip), `cpu/ternary_gemv_a76.c` (NEON TBL decode
  + SDOT GEMV/GEMM M=4 + lock-free cluster barrier), `npu/npu_cpu_scheduler.c`
  (A55 NVMe CQ polling → rknn_mmu PTE remap + ZAP_CACHE → PC_OP_EN kick → A76
  doorbell state machine), `npu/regcmd_matmul.c` (CNA/CORE/DPU descriptor
  structs + bitfield packers; balanced multi-task regcmd for [M=4, K=1536,
  N=8960] INT4/INT8, capture-parity with `src/drivers/rknpu/int4_gen.rs`),
  `cpu/gdn_state_update_f16.c` (Gated DeltaNet FP16 rank-1 state update,
  bit-exact vs scalar fmadd reference), `npu/rga_clut_expand.c` (RGA2
  2bpp→CLUT ternary expander + NEON u32→s8 compaction; 32-bit PA limit —
  source must be < 4 GiB; includes the EXPERIMENTAL palette→Y4 path that
  emits packed INT4 tiles (2 weights/byte) with no compaction pass), `include/hmoe_common.h`. Freestanding C20; register
  vocabulary mirrors `src/drivers/rknpu/regs.rs`. Not part of the cargo build.
- `crates/nxcert-bundle/` — certificate trust bundle crate (2026-11-24,
  workspace member, `no_std`, dependency-free, `#![forbid(unsafe_code)]`):
  NXCB0001 zero-copy parser, hybrid root→signer→bundle policy verifier and
  alloc-gated encoder; `mkbundle` is the dev-only fixture generator.
  `kernel/cert_bundle_svc.rs` verifies, audits and persists the active bundle
  (`cert status`, local-console `cert load`); `make test-cert-bundle` proves
  the accept/refusal matrix and reboot restore on QEMU.
- `server/certsvc/` — multi-tenant certificate service (Plan C, 2026-11-26;
  **separate host crate**, own lockfile, excluded from the workspace, rustls
  only): axum server-rendered portal (argon2 + TOTP, tenant-scoped RBAC,
  two-person approvals), CSR-only issuance via OpenBao PKI, NXCB bundles signed
  hybrid through `BundleSigner` (Ed25519 in OpenBao transit, ML-DSA-65 seed
  stored only transit-wrapped; `file` backend dev/test only) and re-verified
  with the real `nxcert-bundle` before storing, board mTLS API `GET
  /v1/boards/self/bundle?after=<seq>`, refresh scheduler, and a per-tenant
  hash-chained audit (`src/audit.rs` + `migrations/0005_audit_chain.sql`: the
  chain is a DB trigger, UPDATE/DELETE refused, `certsvc_app` least-privilege
  role, `verify_chain`, formula-safe CSV export + chain head; operator and
  console actions on the reserved system chain, nil tenant). NexusAI never
  holds a key that opens PHI and the bundle root stays offline (`mkbundle` dev
  ceremony). Production gates (2026-11-27, host and Docker tests; not
  deployed; CI runner run pending): serves as `certsvc_serve` and only
  `certsvc migrate` uses the owner (`src/privilege.rs` start-up self-check,
  prod refuses an over-privileged login or a stale schema); OpenBao AppRole +
  pinned CA + root-token refusal, `openbao-provision` split from a
  verify-only serve, audited `issuer register`, policy
  `deploy/openbao/certsvc-policy.hcl`, tenant sub-CAs on NESTED
  `pki-tenant/<uuid>` mounts (OpenBao's ACL `+` matches whole segments; never
  mount a flat `pki-tenant`); user lifecycle by invite (`src/users.rs`,
  `src/user_requests.rs`, `src/users_portal.rs` — one route table for router
  and RBAC matrix; two-person account changes, transitive
  inviter-relationship independence over every accepted invite
  (migration 0021, write-once invite rows; the requester on approvals, the
  target on every account-request decision), console-only `certsvc user
  create-operator|reset --break-glass|list`; the system audit chain is read by
  operators on `/portal/operators/audit` (+ `.csv`) and on the console with
  `certsvc audit verify --system` / `certsvc audit export --system <out.csv>`);
  SIGTERM drain (`src/shutdown.rs`); supply chain
  `deny.toml` + `scripts/supply-chain.sh` (one ignore list; hosted only,
  never shipped — owner decision 2026-11-28; TLS provider chosen in
  `src/tls.rs`: ring by DEFAULT (one deny exception, also dev-only rcgen),
  opt-in ring-free `--no-default-features --features tls-rustcrypto` =
  rustls-rustcrypto 0.1.0-pre.0, self-described "DO NOT USE THIS IN
  PRODUCTION", + vendored `third_party/sqlx-core`, kept ring-free by
  `scripts/ring-free-check.sh` in CI; own `third_party/sync_wrapper` in both).
  Compose dev stack = PostgreSQL + OpenBao DEV mode; hardened test stack
  `docker-compose.hardened.yml`; images pinned by multi-arch index digest.
  Runbook, portal-HTTPS rules and known limitations in
  `server/certsvc/README.md`; UCF `AC-006`/`CR-008`/`LOG-006`, HIPAA BA
  question `PRIV-003` (blocks selling).
- `crates/nxsafe-link/` — safety link protocol crate (2026-11-17, workspace
  member, `no_std`, no deps, no alloc, `#![forbid(unsafe_code)]`; IEC 62304
  Class C): the wire format and link state machine shared by the NexusAI host
  and the ICU monitor's safety MCU (frame + CRC-32C, HKDF session key + HMAC
  tag via a caller-supplied `Platform`, 13 message types with NO pause/ack/
  confirm message, `Endpoint` handshake/sequence/session machine, display
  text + display token).  `src/generated.rs` is compiled from the medical
  catalog by `tools/gen_safety_signal_table.py` (`make gen-safety-table`,
  drift check `make lint-safety-table`; signal list
  `crates/nxsafe-link/safety_signals.json` deliberately NOT under
  `.agents/nexusai/`, which would stale the KV seed).  The table is
  append-only — signal, part, quantity and unit-alternative indices are wire
  protocol and MCU stored settings; pre-commit and CI enforce it with
  `--check --against <ref>`; renumber on purpose only by raising
  `table_version`.  `text.rs`
  must equal `vitals_bus::fmt_x10` / `display_safe` and
  `medical_units::UnitView::convert` bit for bit (`safety_link_parity` in
  `tests/medical_gui_tests.rs`).  The kernel links it under `safety-link`
  (2026-11-21, host side first slice, QEMU bench only): pure leaves
  `kernel/safety_stream.rs` (UART framing, shared with the emulator) and
  `kernel/safety_host.rs` (`HostLink`, `DeviceView`, render report), glue
  `kernel/safety_link_svc.rs` (pump-driven `tick`, `try_lock` only, no FS
  I/O; `Origin::Device` on the local bed; `SAFETY_LINK` = 36 audit rows;
  `safety status`), `drivers/safety_uart.rs` (virt's second PL011, feature
  `safety-link-qemu` = bench transport + all-zero key, compile error with
  `soc-rk3588` or any `board-*`); `ui_engine` draws `vital` / `vital_group` / `alarm_bar`
  for device signals from the MCU's strings only and never evaluates a limit
  for them (other widgets still read the bus).  Bundle `icu-monitor` (no
  `dicom`).  `make test-safety-host-link`.  Reference
  `docs/architecture/safety-host-link.md`.
  Reference `docs/architecture/safety-link-protocol.md`; spec
  `docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md`.
- `crates/nxsafe-core/` — alarm core of the ICU monitor's safety MCU
  (2026-11-17, workspace member, `no_std`, no alloc, no unsafe, depends only
  on `nxsafe-link`; IEC 62304 Class C): the hardware-independent logic that
  DECIDES alarms.  Sans-IO and clock-free (every call takes `now_ms`).
  `signals.rs` (arming policy), `conditions.rs` (limits, stale, asystole,
  apnea, technical), `alarms.rs` (active/latched, AUDIO-PAUSE key, host-origin
  alarms outside the pause), `settings.rs` + `storage.rs` (host may only
  propose; hardware CONFIRM applies; two-copy power-loss-safe store),
  `hostwatch.rs` (display trust, bounded AP reset), `engine.rs` (`Core`).
  NO clinical value in Rust: all come from `Table.clinical`, compiled from the
  `clinical` block of `crates/nxsafe-link/safety_signals.json`, which are
  UNSIGNED DESIGN VALUES (`CLINICAL_SIGNOFF` false) — never set the sign-off.
  `tools/safety_mcu_emu/` (own lockfile, excluded from the workspace) is the
  real core driven by the mounted `vitals_sim.rs`; it must never grow alarm
  logic of its own.  Reference `docs/architecture/safety-mcu-alarm-core.md`.
- `fuzz/` — standalone `cargo-fuzz` crate (own workspace) fuzzing the DICOM,
  FHIR, HL7, webhook-URL, MTP, safety-link/core, NXCB bundle and USB recipient
  X.509 parsers.
- `docs/` — architecture, compliance, deployment, development, security,
  API (`openapi.yaml`, proto), NPU capture notes, RFCs.
- `desktop/` — Electron wrapper (`main.cjs`) for the NexusAI Imager GUI.
  `desktop/macos-recordings/` — native SwiftUI Mac app (SwiftPM, CLT only)
  that copies + unlocks the board's USB MTP exports (pure core `NexusMTP`,
  `make test-mac-recordings`, `make mac-recordings-app`; 2026-11-17,
  board-verify = G3 step 10).
- `assets/` — bundled boot logo, video test clips, RKNPU matvec blob folders (blobs NOT distributed, git-ignored, supplied locally; see THIRD_PARTY.md), Mali
  firmware, TTS models, `nxgraph/` (golden NXGraph models/inputs baked into
  the kernel image for `ai nxgraph selftest|run`).
- Root config files: `Cargo.toml`, `build.rs`, `Makefile` (~5,300 lines, the
  primary task runner; `make help` lists the documented targets), `linker.ld` (QEMU/edge, load `0x40080000`),
  `linker_rk3588.ld` (RK3588, load `0x00480000`), `rust-toolchain.toml`,
  `.cargo/config.toml`, `clippy.toml`, `deny.toml`, `.gitleaks.toml`,
  `.pre-commit-config.yaml`, `branding.yaml`.

### Directories that are NOT the project source

- `qemu/` — a vendored QEMU source checkout (has its own `.git`). Do not
  modify it; the system `qemu-system-aarch64` binary is used to run the OS.
- `.claude/worktrees/`, `.worktrees/` — stale agent worktree copies of this
  repo. Never edit or trust files there; always work in the root tree.
- `target/`, `dist/`, `.state/`, `.nexusai-state/`, `.cache/`, `log/` — build
  and runtime outputs.
- Root-level `build.log`, `exp_out.txt`, `*.img.xz` — untracked build
  outputs. Tracked one-off scripts were deleted 2026-09-29;
  `tools/ci/check_tree_hygiene.py` (pre-commit + CI) rejects new ones.

## Toolchain and prerequisites

- Rust is pinned by `rust-toolchain.toml`: channel **1.95.0**, components
  `rustfmt`, `clippy`, `rust-src`, `llvm-tools-preview`; targets
  `aarch64-unknown-none` (kernel); host tests use `--target host-tuple`.
- `.cargo/config.toml` sets the default target to `aarch64-unknown-none`
  with `target-cpu=cortex-a72`, `--nmagic`, and `-strict-align` **disabled**
  (deliberate: the bare-metal default `+strict-align` destroyed NEON LLM
  hot-loop performance; MMU is on before any compiler-generated unaligned
  access can occur).
- QEMU: `qemu-system-aarch64` on PATH. macOS: `make deps-macos` to check,
  `make deps-macos-install` to install via Homebrew.
- Python 3 for host tooling; the Makefile prefers `.venv/bin/python3` when
  present. Model packers need `numpy safetensors sentencepiece`.
- The MicroPython build requires the pinned tree (`bash scripts/fetch_micropython.sh`).
- Optional linters: `pre-commit`, `cargo-deny`, `cargo-audit`,
  `cargo-llvm-cov`, `gitleaks`, `semgrep` (all run in CI).

## Build and run

All everyday work goes through the **Makefile**. Cargo profile is selected
with `KERNEL_PROFILE` (`debug` default = cargo `dev` profile, opt-level 2;
board images ship `release` with LTO; `fast` = release without LTO).

```bash
make build                 # kernel ELF: target/aarch64-unknown-none/<profile>/nexusai
make run                   # boot in QEMU virt, UART CLI in the terminal
make run-8s                # bounded 8-second boot (macOS-safe)
make smoke                 # boot and print first serial lines
make run-hvf               # Apple Silicon HVF acceleration (falls back to TCG)
make run-llm               # boot with the local LLM image (needs LLM_REMOTE_API_KEY for remote)
```

Direct cargo invocation also works:

```bash
cargo build --target aarch64-unknown-none                      # default features
cargo build --target aarch64-unknown-none --no-default-features
cargo build --target aarch64-unknown-none --features board-orangepi-5b
```

### Feature flags (`Cargo.toml`)

Everything hardware- or product-specific is Cargo-feature-gated. Default
features: `micropython`, `video-vpu`, `npu-rk3588`, `npu-rk3588s`,
`llm-gguf-direct`, `memory-agent`, `hdmi-rx`, `usb-uvc`,
`display-virtio-gpu`, `stt`. The two capture features are default-on so camera/HDMI
input work from Python (`import camera`) on every image; their RK3588 MMIO
paths are additionally gated on `soc-rk3588` (see
`kernel::memory::ENABLE_USB_DWC3` and the probes in `drivers/camera.rs`), so
QEMU builds compile them inert and fall back to the test-pattern backend.
`display-virtio-gpu` is default-on so QEMU builds show the GUI out of the box
(runtime falls back to the software framebuffer with no device attached; the
PCI ECAM probe is compiled out under `hvf-runtime`). The RK3588 native
backend presents through a page-flip double buffer by default
(`drivers/vga_scanout.rs` `FlipChain`; escape hatch `gpu flip off`), with the
present blit owned by Mali CSF compute (`mali-csf` builds) → RGA2 → CPU, in
that order. USB HID touch digitizers (usage page 0x0D) feed absolute
coordinates into the gesture engine (`virtio_input::inject_touch_abs`).
Important bundles:

- `agentic-os` = `llm-runtime` + `agent-control` — the agent control plane.
- `board-orangepi-5b` / `-ai-station` / `-5-ultra` / `-5-plus`,
  `board-raspberry-pi`, `board-arduino-ventuno-q`, `board-ti-am62x` — board
  profiles pulling in the right display/camera/storage/NPU drivers. The 5B
  bundle also enables `net-gmac-rk3588` (wired Ethernet: DHCP at boot,
  `net status` and inbound SSH work on the 5B; outbound routing by the DHCP
  lease is QEMU-verified, 5B verification pending — NET workstream). Note the 5B's OEM WiFi (AP6275P)
  is PCIe-attached, not SDIO — `wifi_rk3588` detects it via PCIe link-up but
  has no FullMAC data path for it yet; don't "fix" WiFi by aiming the SDIO
  scaffold at it.
- `medical-device` = `fhir-r4` + `hl7-v2` + `ieee-11073` + `dicom` + `mllp`
  + `smart-on-fhir`.
- `qemu-hvf` / `qemu-hvf-smp` — Apple HVF runtime gating (`hvf-runtime`);
  call-sites that must avoid HVF-trapping instructions are
  `#[cfg(feature = "hvf-runtime")]`.

**Danger flags — do not enable casually** (the comments in `Cargo.toml`
document the incidents behind them):

- `npu-high-dram-model-heap` — caused allocator free-list corruption on
  silicon (2026-07-04). Root causes fixed 2026-08-23 (range clamped by the
  `NEXUSAI_RAM_GB` build env, NPU DMA staging pinned to the low heap,
  boot-time write/readback sweep that disables the heap on failure).
  **Default-on in the Orange Pi 5B LLM image since 2026-10-02**
  (`LLM_BOARD_FEATURE` in the Makefile): the low 2.81 GiB heap cannot hold
  primary 1.5B + parked 0.5B planner + both NPU INT8 stagings (board
  2026-10-02: planner open tripped the global weight-staging OOM latch,
  CPU-falling every matvec). Still **opt-in everywhere else** — outside
  that image default, enable it only for boards with > 4 GiB fitted,
  together with `NEXUSAI_RAM_GB=<fitted GiB>`.
- `smp-secondary-tasks` — reintroduces the cross-core shared-state corruption
  removed in SP1; secondaries must run only the `llm_workers` mailbox, the
  lock-free core-1 demo-stream worker (`demo_stream_worker_loop`, SP1-legal
  since 2026-10-28: seqlock-published, zero-heap), or park.
- `rknpu-stub-blobs` / `mali-stub-blobs` — CI-only sentinel blobs; never ship.
- `fault-halt-debug` — panics/traps HALT instead of resetting and the kernel
  never arms the watchdog; bring-up debugging only, pair with
  `SKELETON_WDT=0` on RK3588. `fault-injection` — test-only `fault inject`
  verbs; never in a shipped image.
- `lab-no-mfa` (2026-11-23) — LAB BENCH ONLY: device-user sign-in skips
  the TOTP step (any 6 digits pass, password still checked), warns at every
  boot, audits each skip as `lab_no_mfa`. `make flash LAB_NO_MFA=1` adds it
  to the 5B LLM images; `make test-lab-no-mfa`. Never in a shipped image.

Board image/flash workflows (`make image-orangepi-5b-uboot`,
`make sd-card-<board>`, `make flash-<board>`, `scripts/prepare_board_media.sh`)
are documented in `README.md` and `docs/architecture/flashing-strategy.md`.

## Testing

The kernel binary is bare-metal (`[[bin]] test = false`) and **cannot compile
or link for a host target**, so testing is split into three layers:

1. **Host-native unit tests** — `tests/kernel_unit_tests.rs` re-includes pure
   kernel/driver modules via `#[path = "../src/..."]` and exercises their
   logic with std. Run on the host target, never the default one:

   ```bash
   cargo test --locked --target host-tuple --tests   # every [[test]] crate
   ```

   `tests/real_modules.rs` mounts REAL security/kernel modules (crypto,
   audit via the recording shim `tests/support/audit_shim.rs`, keystore,
   auth, rng health, tls, allocators) — add new pure logic there or in
   kernel_unit_tests.rs, and never write a replica;
   `tools/ci/check_dead_inline_tests.py` fails on inline `#[test]`s no crate
   compiles.

   CI runs every `[[test]]` crate on `ubuntu-24.04-arm` (the kernel bin is
   compiled for the host and needs aarch64); `tools/ci/coverage_gate.py`
   gates src-only coverage, ratchets the instrumented share of src/ and
   enforces a measured floor on crypto.rs production lines (76 %, target 80 %; inline `#[cfg(test)]` code excluded). When you add pure logic to a kernel/driver
   module, extend a host test crate to cover it.

2. **QEMU expect-style integration tests** — Make targets boot the kernel and
   grep the serial transcript:

   ```bash
   make test-cli                 # CLI + storage lifecycle over a serial pipe
   make test-log-storage         # persisted console tee + per-verb audit +
                                 # on-device chain verification (LOG-001/003)
   make test-cert-bundle         # two-boot offline trust-bundle gate: seq 1 -> 2,
                                 # rollback/wrong-group/bad-signature refusals,
                                 # recipients + audit rows, seq 2 restored at boot 2
   make test-certsvc             # host, Docker: server/certsvc/scripts/test.sh —
                                 # certsvc integration matrix vs real PostgreSQL +
                                 # OpenBao dev containers (tenant isolation, quota,
                                 # two-person approval, users, CSR checks, renewal,
                                 # revocation, bundle seq, audit tamper detection),
                                 # serving login = certsvc_serve, prod refuses the
                                 # owner, SIGTERM drain; certsvc-test project; CI
                                 # job `certsvc`
   make test-certsvc-hardened    # host, Docker: scripts/test-hardened.sh — non-dev
                                 # OpenBao 2.4 (raft, TLS 1.3, audit device), AppRole
                                 # + least-privilege policy, 13 counted 403s, sub-CA
                                 # leg, start-up refusals; certsvc-hardened-test
                                 # project; CI job `certsvc`
   make certsvc-supply-chain     # host: scripts/supply-chain.sh — cargo-deny +
                                 # cargo-audit on server/certsvc/Cargo.lock, one
                                 # drift-checked ignore list; CI job `certsvc`
   make test-interaction-log     # interaction log (LOG-007): SSH flow open/close rows with
                                 # byte totals, DHCP flow, failed local inference row, a
                                 # prompt marker in no row, filters, `log io verify`; boot 2
                                 # continues the chain and finds a hand-added line; not in
                                 # test-qemu-ci
   make test-interaction-backup  # interaction log backup region (io-log-backup): an unmarked
                                 # region is never written, rows reach the raw ring, a failed
                                 # file write holds + prints rows, boot refills the file from
                                 # the ring; fault-injection build; not in test-qemu-ci
   make test-pip-cli             # on-device pip install/list/show/uninstall
   make test-llm-selftest        # NPU stub offload self-test
   make test-llm-moe             # MoE (OLMoE, pack v4) load + greedy decode
                                 # determinism on a synthetic tiny pack
   make test-llm-moe-real        # real OLMoE-1B-7B-Instruct under QEMU/HVF
                                 # (needs make download-olmoe && pack-olmoe)
   make test-llm-moe-stream      # real OLMoE via the board's streamed-weights
                                 # path (windowed reads, `llm resident allow`)
   make test-nxgraph             # NXGraph NPU-backend selftest (`ai nxgraph selftest`):
                                 # mlp_tiny + the baked true ViT (vit_real_tiny,
                                 # token-batched matmuls + attention, 2026-11-15)
   make test-nxgraph-python      # NXGraph from device Python: nn.NxModel runs the
                                 # seg_tiny decoder vs its onnxruntime golden
   make test-nxgraph-fullshape   # opt-in, not CI: ViT-B/16 + ResNet-18 SHAPES with
                                 # random weights vs the kernel arena/parse limits
   make test-agent-workflows     # agent workflow engine + integrity baseline
   make test-agent-route         # agentic seed + registry at boot, agent route,
                                 # live tool add, planner template rejection
   make test-agent-plan-run      # a plan turn end to end, no model: agent plan bench <n> run
                                 # executes the plan (workflow step runs in the turn),
                                 # scores steps and summary state
   make test-agent-journal       # agent journal console view (ages, routine-tick
                                 # collapse, filter), no raw tick= leak
   make test-agent-llm-remediation
   make test-llm-real-hvf        # encrypted real-model path on macOS/HVF
   make test-vga-cli-all         # display profiles
   make test-flash-tools         # CI-safe flash tooling smoke test
   make test-screen-capture      # shot screen|console, rec screen|console as
                                 # background jobs (console answers meanwhile),
                                 # gui.screenshot, files checked on the device
   make test-screensaver         # screensaver on the idle logo screen: comes up after the
                                 # timeout, animates, key and pointer restore the logo,
                                 # a foreground GUI is never covered; not in test-qemu-ci
   make test-img-ops             # cv2 frame operations in the kernel (resize, crop, blur,
                                 # threshold, absdiff, histogram, cvtColor), numbered USB
                                 # cameras absent; single core, not in test-qemu-ci
   make test-open-builtin        # whole-file open() builtin: write/read/append,
                                 # binary round-trip, os.open, error contract
   make test-hw-bus              # I2C/SPI app access on the empty (non-5B) bus table:
                                 # bus list, i2c scan refusal, machine.I2C ENODEV, struct, memoryview
   make test-sensor-source       # operator-connected sensor (emulated NXSS oximeter):
                                 # look, confirm, sensor-origin readings, finger off,
                                 # simulator refused, remove; not in test-qemu-ci
   make test-sensor-agent        # agent origin (fault as-agent) cannot add/confirm/remove a
                                 # sensor, start the wizard, or answer/cancel one; not in CI
   make test-stt                 # `listen` speech-to-text on the JFK clip: no-model
                                 # refusal, transcript, missing file, 30 s truncation,
                                 # Ctrl-C; needs the whisper pack; not in test-qemu-ci
   make test-sensor-uart         # external reference sensor (tools/nxss_ref_sensor.py)
                                 # over virt's second UART: text + binary, unplug and
                                 # replug, boot reconnect; not in test-qemu-ci
   make test-monitor-video       # demo video stream: `monitor video` verb, format
                                 # choice carried into a video preset, measured rate
                                 # on the simulated path; not in test-qemu-ci
   make test-nxui                # NXUI window end to end: QMP-typed form appends a
                                 # JSON record, Python handler fires (ui.py binding)
   make test-gui-chat-badge      # GUI request typed at the console (no model): badge
                                 # template, one field, Code 128, entries appended
   make test-gui-resolutions     # display resolution matrix on virtio-gpu: every tier
                                 # mode-sets, WM demo renders at the scale-ladder tiers,
                                 # frames increase, invalid modes rejected
   make test-gl-software         # GLES stack on the software backend (no host 3D):
                                 # gl-demo full pipeline gl_error=0x0 accel=cpu,
                                 # fixed-point 3d-demo
   make test-fonts               # font library: list, install/refuse (FP05), UI font on
                                 # an NXUI window, medical window unchanged, Python
                                 # font=, sample, remove, audit rows; boot 2 restores.
                                 # Needs `make font-packs` (network once); not in CI
   make test-workflow-deploy     # deployed workflow file (nxworkflow/1): install, list, show,
                                 # route, run with an input, refusals (unknown tool, taken
                                 # name, WF03, truncated upload, agent origin), upgrade;
                                 # boot 2 restores, removes, audit verifies; not in CI
   make test-mdm                 # signed management profile (nxmdm 1): picked up by itself,
                                 # startup app + command + report, refusals (tampered, other
                                 # device, older seq, unknown verb, agent, kernel-only files),
                                 # no command twice, reboot command; lab key, not in test-qemu-ci
   make test-app-new             # app project from the editor's New App command
                                 # (tools/vscode-nexusai/src/app.js: GUI template at the
                                 # kernel defaults in assets/gui_templates/defaults.json,
                                 # brief + rules for a coding agent, `check-app`) pushed
                                 # with nxdev and run in its sandbox: template window,
                                 # the examples/nxtools/door-alert example, /sandbox file
                                 # round-trip (/var is refused there); not in test-qemu-ci
   make test-package-deploy      # agent package (nxpackage/1): signed install with Admin
                                 # confirm, refusals, policy + one-use approval, kernel-only
                                 # store, unsigned skills-only package; boot 2 restores and
                                 # removes; lab key, not in test-qemu-ci
   make test-wasm-app            # Wasm app sandbox: outcomes + limits, then (boot 2)
                                 # signed grants, bad signature, tampered module
   make test-sftp                # SFTP server vs a real OpenSSH `sftp` client: files from
                                 # 0 bytes to 5 MiB up and down, overwrite, reput/reget,
                                 # rename (file, directory, taken name), refusals, path
                                 # spellings, 40 files, two sessions, a transfer held
                                 # behind a GUI app; not in test-qemu-ci
   make test-nxdrv               # host: NXDRV descriptor, registry/PnP policy, package/signature
   make test-driver-library      # publisher review certificates + generated public catalog/page
   make test-driver-e2e          # three boots: provision key, compile+push+auto-probe EL0
                                 # and native EL1 resident/IRQ drivers without OS rebuild,
                                 # PnP opt-out + unplug/replug, out-of-scope + bad-signature
                                 # refusals, deinit/unload, boot restore; not in test-qemu-ci
   make test-safety-link         # safety-link protocol crate + safety MCU alarm core
                                 # (host tests, bare-metal build, no-panic clippy
                                 # gate); not a QEMU test
   make test-safety-mcu-emu      # safety MCU emulator: real alarm core driven by the
                                 # kernel vitals simulator, alarm-delay measurement
   make test-safety-host-link    # kernel (safety-link-qemu) vs the safety MCU emulator
                                 # over virt's second UART: link up, device numerics,
                                 # ASYSTOLE on the alarm bar, MCU display-failure
                                 # verdicts, MCU restart; wall-clock timed, not in CI
   make test-sshd-pqc            # post-quantum hybrid SSH KEX (mlkem768x25519-sha256)
                                 # with a real OpenSSH >= 9.9 host client; not in
                                 # test-qemu-ci (ubuntu-24.04 runners ship 9.6)
   make test-usb-msc             # USB read-only drive: in-kernel Bulk-Only loopback
                                 # (no medium before sign-in, becoming ready, exFAT
                                 # listing, zip decrypts with pyzipper, writes refused)
   make test-usb-cert            # USB certificate mode: auth/failure matrix, neutral
                                 # MSC/MTP objects, 3 files × 3 OpenSSL 3 keys,
                                 # INDEX CSV/key independence, unplug/eject; not in CI
   make test-lab-no-mfa          # lab-only lab-no-mfa build: boot warning, 000000
                                 # confirms + enables sharing, wrong password refused
   make test-usb-signin          # USB sign-in window typed over QMP; the encrypted
                                 # `msc` drive becomes ready while the window is open
   make test-exfat-view          # host, MANUAL gate (not in CI): the generated exFAT
                                 # volume checked by fsck_exfat/hdiutil or fsck.exfat,
                                 # needs those exFAT tools installed
   make test-net-autoaddr        # baked static address (`NET_STATIC`) is up at boot on
                                 # a blank disk, `net config dhcp` still overrides
   make test-medstream           # Python message channels on the medical listeners:
                                 # switch off refusal, Admin sign-in, held MLLP ACK,
                                 # reply + lock-step, 60 KiB send, "Receiver busy",
                                 # 11073 PRST copy, agent refusal; lab-no-mfa +
                                 # fault-injection build; not in test-qemu-ci
   make test-group               # redundancy group: three QEMU members on a hub - hung
                                 # leader replaced, isolated leader lets go, service
                                 # address + DICOM listener follow the owner; not in CI
   make test-group-dual          # two members + vendor-arbiter emulator (fence, select);
                                 # then no witness = operator takeover only; not in CI
   make record-medical-listeners # site videos of the four medical listeners: the real
                                 # mTLS exchanges + console views in QEMU, drawn as MP4
                                 # into docs/site/media (lab-no-mfa build, synthetic data;
                                 # exits non-zero when a reply is not the expected one)
   make test-medical-e2e         # mTLS e2e for the four medical listeners
                                 # (FHIR 8443 incl. profile + $validate / MLLP
                                 # 2575 / DICOM 11112 incl. C-STORE + C-FIND /
                                 # 11073 11073) from host clients; the HL7 seed
                                 # comes from tools/fuzz_seed_hl7.rs;
                                 # see tools/medical_test_env/README.md
   ```

   QEMU scenarios are prompt-driven via `tools/qemu_harness`
   (`make test-qemu-ci`); CI runs them plus `test-medical-e2e`. Reproduce
   the arm64 Linux CI locally with `make ci-linux-local`.
   Pool-coverage caveat (2026-11-13): every `qemu-hvf` build is `single_core`
   (the bundle includes it), so HVF gates never run the `llm_workers` pool —
   the pool-live repro harnesses `llm_moe_pool_repro` / `llm_dense_pool_repro`
   run TCG `smp=8` instead (PSCI works there; boot the kernel built WITHOUT
   `qemu-hvf`, WITH `qemu-hvf-smp` for the extended-ram heap).

3. **Python/device-side tests** — `tests/python/` (MicroPython compatibility
   suite + host-side CLI regressions, run via `make test-python`),
   `tests/gui_python/` (`make test-gui-python`, `test-gui-python-ci`),
   `tests/python/test_onnx_to_nxgraph_vit.py` (real-ViT lowering, checked
   against onnxruntime), `tests/nxgraph_fullshape.py`,
   `tests/llm_fidelity_smoke.py`, `tests/nxgraph_fidelity_smoke.py`
   (host NXGraph compiler fidelity gate, `make test-nxgraph-fidelity`),
   `tests/uart_long_run_regression.py`.

Fuzzing: `cd fuzz && cargo fuzz run dicom_parser` (also `fhir_parser`,
`hl7_parser`, `webhook_url`, `safety_link_frame`, `safety_core_events`,
`cert_bundle`, `x509_cert_info`, `font_pack`, `dicom_file`; from `fuzz/`
pass `--target host-tuple` to plain `cargo check`); runs nightly in CI (`fuzz-nightly.yml`).

## Lint, format, and CI gates

CI (`.github/workflows/ci.yml`, plus `security-nightly.yml`,
`compliance.yml`, `release.yml`) enforces, and you should run locally before
submitting:

- pinned toolchain via `.github/actions/rust-pinned` (never
  `dtolnay/rust-toolchain@stable`); SHA-pinned actions
  (`tools/ci/check_workflow_policy.py`); feature matrix
  `tools/ci/feature_matrix.json` (every board bundle, medical-device,
  agentic-os); clippy warning ratchet `tools/ci/lint_ratchet.py`; tree
  hygiene `tools/ci/check_tree_hygiene.py`.
- `cargo fmt --check`
- `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness -W clippy::suspicious -W clippy::perf -W clippy::pedantic -A clippy::module_name_repetitions`
  (phased: correctness is blocking; the rest are warnings until the SP-2
  cleanup lands). `--bins`, not `--all-targets`: the std-only host test
  crates are `required-features = ["host-unit-tests"]`-gated and cannot
  link for a bare-metal target, and cargo compiles the bin in test mode
  under `--all-targets` even with `test = false`. The test crates are
  linted on the host target instead:
  `cargo clippy --target host-tuple --tests -- -D clippy::correctness`
- `cargo check/build --target aarch64-unknown-none --no-default-features`
- `cargo deny check` (`deny.toml`: license allowlist, RustSec advisories,
  yanked = deny, `openssl`/`native-tls` banned)
- `cargo audit`, `gitleaks` (`.gitleaks.toml`), `semgrep`
- `python3 tools/compliance/ucf_export.py --check` — UCF drift check
- SBOM generation (`tools/compliance/generate_sbom.sh`), SLSA provenance on
  release

Pre-commit hooks (`.pre-commit-config.yaml`): gitleaks, standard hygiene
hooks (LF line endings enforced), `cargo fmt --check`, and
`cargo check --target aarch64-unknown-none --no-default-features`. Install
with `pip install pre-commit && pre-commit install`.

## Code style and conventions

- **`no_std` kernel.** No standard library on the device; use `core`/`alloc`
  and the `kernel::*` facilities. Dependencies are minimal, `no_std`-
  compatible crypto crates (RustCrypto, dalek, sunset for SSH). `sunset` is
  vendored at `third_party/sunset` via `[patch.crates-io]` with a NexusAI
  patch adding server-side `Runner::send_exit_status()` (upstream has no
  exit-status send API); patch hunks are marked `// NexusAI patch:` — keep
  them when rebasing onto a newer sunset release.
- **Comments are dense and historical.** This codebase documents *why*,
  including dated incident notes (e.g. "board-diagnosed 2026-07-11"). Match
  that style: explain the hardware/compliance reason, not the obvious.
  Keep existing memory-note comments intact when editing nearby code.
- **Prompts, tools, skills and knowledge are data under `.agents/nexusai/`,
  never Rust literals.** Add a tool as a manifest, a skill as a `SKILL.md`,
  planner wording in a template; the kernel parses, validates, ranks and
  renders but authors none of it (spec
  `docs/superpowers/specs/2026-10-11-agent-router-skills-design.md`).
  Writes to that data are configuration changes and must stay audited
  (`agentic/*` CONFIG_CHANGE rows; SOC 2 CC8.1, ISO 27001 A.8.32).
- **Feature-gate everything platform-specific** with the existing flag
  taxonomy (`soc-rk3588`, `hvf-runtime`, board bundles, …). Runtime CPU
  feature detection goes through `cpufeatures::has_*()` with software
  fallbacks (e.g. SDOT vs NEON FMA matvec is runtime-gated on FEAT_DotProd).
- **Hardware registers**: use volatile MMIO helpers as in existing drivers;
  RK3588 register maps are TRM-sourced — keep offsets traceable to the TRM.
- **Comments/configs carry compliance traceability** (e.g. `clippy.toml`,
  `deny.toml` headers cite SOC2 CC7.1, IEC 62304 §5.5.2). Preserve these
  annotations; new security-relevant config should cite the relevant control.
- **Profiles**: `dev`/`release` use `panic = "abort"`; the `test` profile
  uses `panic = "unwind"` so `cargo test` can catch panics. Do not change.
- **MSRV**: declared as 1.95 in `clippy.toml` (`msrv`) and `Cargo.toml`
  (`rust-version`), matching the pinned toolchain 1.95.0 — the three stay in
  sync (the declared 1.78 was stale since 2026-09-30).
- Make targets use bash; the Makefile auto-picks free ports for QEMU runs
  (`RUN_AUTO_PORTS=1`) and prefers `.venv` Python.

## Security considerations

- Threat model in `SECURITY.md`: remote exploitation of network services,
  malformed protobuf/TLS/SSH input, OTA rollback, brute-force SSH, OTA state
  replay are in scope; physical access and side channels are out of scope.
- **TLS 1.3 only**, with `X25519MLKEM768` hybrid key agreement and ML-DSA-65
  CertificateVerify identities by default; HPKE/ECH uses ML-KEM-768. SSH uses
  `mlkem768x25519-sha256` plus `ssh-mldsa-65` host/user authentication by
  default. OTA, verified boot, signed config, pins/revocations, net-policy and
  sandbox manifests, attestation and SMART-on-FHIR assertions all require their
  ML-DSA-65 component by default. The shared `pqc_sig`/`tls_pqc` primitives are
  available in every build; feature flags gate algorithm selection, not whether
  the no-default-features build can compile. `NEXUSAI_ALLOW_CLASSICAL=1` is the
  explicit whole-image N-1 migration escape hatch, never an automatic fallback.
  The classical-only MIoT v1 envelope and RSA/P-256 USB CMS recipient mode are
  refused outside that migration build. No OpenSSL is linked into the kernel —
  it is banned in `deny.toml`; OpenSSL/OpenSSH are host-side interoperability
  tools only. Evidence: `make test-sshd-pqc`, `make test-medical-e2e`, Sunset's
  authenticated KEX tests and the host PQ signature/HPKE suites. RK3588 skeleton
  image recipes default to `SKELETON_VERIFIED_BOOT=pq` (hybrid v3 only, signing
  keys required); `=1` permits v2/v3 migration and `=0` explicitly disables
  verification. This is lab-only, board-verification pending. The remaining
  release gates and migration details live in `docs/PRODUCTION_READINESS.md` and
  `docs/compliance/CRYPTO_MODULE_STATEMENT.md` §8.
- Outbound server authentication (2026-12-06; host-tested, QEMU-tested
  2026-12-12 by `make test-tls-client-pqc`, board-unverified). Operator
  revocation list (2026-12-12): `ServerPinKind::RevokedCertSha256`, pin-file
  kind 4 with host `*`, `server-pin revoke-cert|unrevoke-cert <hex>` (lifting
  = local console, never agent origin), `SERVER_REVOKED=` bake;
  `x509_chain::revoked_position` runs FIRST in `server_pin::verify_handshake`
  and `PinDecision::DenyRevoked` beats a pin match and a valid chain (alert
  `certificate_revoked`). A deny list, never call it CRL/OCSP. Kind 4 is
  deliberately NOT in `decode_kind` (the Python FFI validator). The QEMU
  scenario's certificates are ML-DSA-65: the client offers no classical
  signature scheme. Per host, a leaf pin (`server_pin.rs`, decides alone) or a CA
  trust anchor (`ServerPinKind::CaCertSha256`, pin-file kind 3, `server-pin
  add-ca|remove-ca`) that triggers full chain validation in the pure leaf
  `kernel/x509_chain.rs` (signatures to the anchor, SAN host name, validity,
  CA/pathLen/usage, dNSName + iPAddress name constraints; unknown critical
  extensions, directoryName constraints and P-521 issuers refused; no
  revocation; ML-DSA-65 only unless `NEXUSAI_ALLOW_CLASSICAL`, then also
  Ed25519, ECDSA P-256/P-384 (`p384` crate), RSA PKCS#1 v1.5 and PSS).
  Precedence is `x509_chain::decide_server_auth`; a failed chain is fatal in
  permissive mode too, and no clock = refused. Strict mode is the boot
  default in EVERY compliance mode; permissive is only an explicit
  `server-pin strict off` / pin-file `strict off`, refused under HIPAA. No CA bundle, by design. Host tests
  `tests/x509_chain_tests.rs`, fixtures `tests/fixtures/x509_chain/`
  (`make_fixtures.sh`, OpenSSL >= 3.5, no keys kept). Baked into an image:
  `make flash SERVER_ANCHORS="host" SERVER_PINS="host=<hex>"`
  (`tools/bake_server_pins.py` -> `NEXUSAI_SERVER_PINS_FILE` -> build.rs ->
  `server_pin::apply_baked`, pins/anchors only, never `strict`; QEMU-checked). Operator guide
  `docs/security/OUTBOUND_TLS_SERVER_AUTH.md`; HANDBOOK.md has no spare
  chunk in its on-device index budget (768), so it does not mention this.
- Zero-trust client policy from the trust bundle (2026-12-01, feature
  `cert-bundle`; QEMU/host only, board-unverified): an NXCB v2 bundle carrying
  `clients`/`revoked_fp` makes certsvc the only grantor (legacy `/etc/zt_*.bin`
  pins/scopes ignored, legacy revocations still apply). Pure leaf
  `kernel/zt_policy.rs` (decision, 7-day grace, `verb_allowed`), glue
  `kernel/zt_bundle.rs` (bundle layer + tighten-only restriction store
  `/etc/agentic/zt_restrict.conf`; unreadable store or no valid bundle after a
  v2 one = deny-all). Local verbs only tighten; lifting (`zt unrestrict`,
  `restrict-reset`) needs Admin sign-in on the local console. Scope names:
  `crates/nxcert-bundle/zt_scopes.json` (`make gen-zt-scopes|lint-zt-scopes`).
  Guide `docs/security/ZERO_TRUST_USAGE.md`; UCF `AC-007`/`CR-010`;
  `make test-cert-bundle`.
- **Never commit secrets.** gitleaks + detect-private-key run pre-commit and
  in CI. Remote LLM API keys are runtime/customer-owned — never bake keys
  into an image (`llm remote key <api_key>` at the console,
  `LLM_REMOTE_API_KEY` for host-side staging only).
- `clippy.toml` `disallowed-methods` bans `str::from_utf8_unchecked*` and
  `CStr::from_ptr` (Group G regression class) — use the checked variants.
- Filesystem encryption at rest is on by default with a per-boot random key;
  persistent model staging requires the provisioned-seed strategy documented
  in `README.md` (`NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac`).
- Raw KV-snapshot region (`kernel/kv_raw_region.rs` pure layout + `llm_engine`
  I/O, feature `kv-raw-region`, in `board-local-llm`, 2026-10-29): the
  persisted system-prompt KV vectors (`kv-snapshot-synth[-plain]` / `-gate[-planner]`)
  survive reboot under the default per-boot random FS key by living in a
  384 MiB raw region ending at the EFS2 base (LBA 7602176..8388608). It is
  used ONLY when the image build reserved it (`tools/reserve_kv_region.py`,
  run by `image-orangepi-5b-llm*`, which refuses if any pack overlaps) and
  only under an ephemeral FS key; provisioned-key builds keep the
  authenticated EFS2 file. Integrity is checksum-only (no stable secret
  exists; offline card write is out of scope in SECURITY.md). A third raw
  writer to the boot media besides EFS2 and OTA - keep the LBA constants in
  sync with `fs::FS_SD_BASE_LBA` and the tool. Prefill is M=1 GEMV (~335 ms/token,
  `docs/npu/BATCHED_PREFILL_GEMM.md`), so a cold GUI-prompt warm can take minutes:
  Since 2026-11-03 snapshots are `KVS2`: they also store a binding of the prefix
  token ids to the prompt text AND the tokenizer, so boot adopts the stored ids
  instead of BPE-tokenizing the system prompts (`adopted N prefixes` in the boot
  line). Bump `llm_engine::PREFIX_IDS_TOKENIZER_EPOCH` whenever a tokenizer change
  could encode the same text differently, then re-bake the seed.
  bake it once - `make export-kv-region EXPORT_DEV=/dev/rdiskN` after a board warmed
  the card, and later `image-orangepi-5b-llm*` builds splice `.state/kv-region.bin`
  (`KV_REGION_SEED`) in; stale seeds are clean misses (key re-validated).
  No board needed: `make gen-kv-seed-mac` (tools/gen_kv_seed_mac.sh) runs a `kv-host-seed` kernel
  under QEMU+HVF on the Mac (~25 min, M=1 prefill), dumps `agent synth export` over
  the console and writes the same `.state/kv-region.bin`; the snapshot carries
  `HOST_SEED_BACKEND_TAG` (0x80) and the board accepts it via
  `validate_key_accepting_host_seed` (only the numeric-path pin is relaxed; float CPU
  vs int8 NPU drift, operator-approved 2026-10-29). Pass the board's primary LBA
  (default ORANGEPI5B_LLM_LBA) - the snapshot is pinned to `disk-blob:<LBA>`.
  Restore order (2026-10-29): the primary store (EFS2 file under a persistent FS key, raw
  region under an ephemeral one), then the SHIPPED seed in the raw region (read-only), so a
  freshly flashed card or a stale local snapshot still restores the baked bin into RAM at
  boot with no warmup.
  `make gen-kv-seed-mac` bakes SIX arms with BOTH models loaded under QEMU (1.5B primary +
  0.5B planner): gui, plain, gate (1.5B) and plan, gate-planner, gate-gui (0.5B); `agent synth warm|export
  <arm>` (arm = gui|plain|gate|gate-planner|gate-gui|plan) drive it. Measured 2026-11-02: gui 94.8, plain 32.9, gate 79.9, gate-planner 34.2, plan 16.8 MiB.
  Re-run it after ANY change to the agentic seed data - synthesis/planner prompts, tools, skills,
  router (the image build
  REFUSES a seed whose `.meta.json` prompt digest differs - `KV_SEED_ALLOW_STALE=1`
  overrides).  Long-warmup policy (2026-10-30, "avoid at any cost"): `agent synth auto`
  defaults OFF = a missing cached prefix NEVER triggers a prefill - boot only restores,
  and a request falls to the deterministic templates at once with the cost in the notice
  (one exception since 2026-12-06: the `gate-gui` probe on the 0.5B planner pays its cold
  prefill once, capped at 120 s with Ctrl-C, then persists it - the planner is the GUI
  triage; a pass that does not finish latches the exception off for the boot; board-unverified);
  an explicit `agent synth warm` still runs and forces serial attention (bit-identical,
  the parallel pool collapsed the rate past pos 256 on the board). `agent synth warm` pre-pays
  the prefill and reports PERSISTED vs RAM-only.
- Persistent backends: virtio-blk (QEMU, whole device) and, under
  `blk-tf-sdmmc`, the RK3588 boot microSD via `blk_dwmmc` (`DwmmcSd` backend,
  EFS2 region at LBA 8388608 / 4 GiB → card end minus 4 MiB tail guard —
  keep in sync with the Makefile blob-placement guards). Board boot order:
  virtio → SD → in-RAM stub. `blk_dwmmc::real_capacity_sectors()` decodes
  the card CSD (CMD9); the FS refuses to mount when it returns `None`.
- The `rec` CLI family (recordings, `/rec/` dir) is a thin wrapper over
  EFS2 — there is no second volume. `format fs CONFIRM` wipes the volume
  on-device.
- Secret-bearing CLI commands (e.g. `wifi configure`) are excluded from CLI
  history — preserve that behavior when extending the CLI.
- Operator FS ACL (`src/kernel/fs_write_policy.rs` pure engine +
  `src/kernel/fs_acl.rs` persisted store, 2026-10-20): every
  operator-reachable mutation path (console `write`/`append`/`writehex`/
  `appendhex`/`touch`/`cp`/`mkdir`/`rm`/`rmdir`/`mv`, `edit`/`nano` save,
  vga/camera capture saves, SFTP write-class ops, and — since 2026-10-26 —
  the MicroPython FS FFI: `_os.write_text`/`open()` writes, `mkdir`,
  `remove`, `rename`, `copy`) consults the ACL table; reads are free unless
  an entry says `deny`. Managed on-device via
  `fs acl set|remove|list|check` (audited `fs_acl` ConfigChange rows;
  `/etc/agentic/fs_acl.conf` is kernel-written only). Defaults: `/var`,
  `/rec`, `/sandbox`, `/opt/nxskills`, `/opt/nxapps`, `/opt/nxmodels`, `/videos`,
  `/agent-chat.py` are `rw`; everything else `ro`. The console-script capability set
  (`sandbox::DEFAULT_SCRIPT_ID`) has carried FsRead+FsWrite since
  2026-10-26 — the capability says "may write at all", the ACL says where.
  Kernel-internal writers (OTA, prompt store, agent registry, audit chain,
  pip store) bypass the gate by construction — when you add a new operator
  write/read verb, gate it with `fs_acl::write_allowed` /
  `fs_acl::read_allowed`. Acting for the agent, the same gate refuses any
  mutation of a program an operator launches by name (2026-12-13:
  `fs_write_policy::app_program_target` = any `.py`/`.mpy` under `/sandbox`,
  everything in `/opt/nxapps`; `fs_acl::agent_dir_move_refused` for a folder
  renamed into `/sandbox` - a new rename site must call it); app data files
  stay writable.
- Compliance cross-walk files (`docs/compliance/COMPLIANCE_*_CONTROLS.md`) are **generated**
  from the UCF — do not edit by hand; regenerate with
  `python3 tools/compliance/ucf_export.py --emit`.

## Documentation map

- `HANDBOOK.md` — operator handbook: quick start, console ops, security
  model, networking, LLM integration, provisioning, audit tooling,
  troubleshooting. **Start here for behavior questions.**
- `README.md` — short introduction: what it is, how to try it, where to go
  next. Keep it short and lead with what the system does (owner, 2026-12-15).
- `docs/REFERENCE.md` — feature inventory with maturity tags, build/run/flash
  recipes, CLI reference (the README body until 2026-12-15).
- `docs/development/medical-listeners.md` — how to try the four medical
  listeners, who may do what, and the Python functions over them.
- `docs/development/feature-usage.md` — command-by-command guide for signed
  C/Rust drivers and PnP, EL0 RTOS, speech-to-text, NXUI 3D and scikit-learn.
- `docs/architecture/` — system overview, LLM runtime format, PCI, CPU
  features, display/flashing strategy, RKNPU offload.
- `docs/compliance/` — UCF schema, control catalog, risk register, readiness.
- `docs/development/` — app development, branching, releases.
- `docs/security/` — audit tooling, production gate checklist, zero trust.
- `docs/deployment/` — A/B partition layout, per-board boot/verified-boot.
- `docs/api/` — OpenAPI, GraphQL schema, protobuf definitions.
- `docs/python_api/` — per-module API reference for every device-side
  MicroPython shim in `micropython_port/` (`README.md` index + one
  `<module>.md` per shim: functions, classes, constants, parameters).
