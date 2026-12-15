# Interface Contracts (Initial)

> These are the initial (MVP) contracts. Later work extended several of them
> and this page was not kept in step everywhere. Known differences, checked
> against the code 2026-12-13: the filesystem is EFS2 (log-structured,
> extent-based, no fixed file-size limit; `docs/architecture/efs2-format-v6.md`);
> the RK3588 build uses GICv3, QEMU `virt` GICv2 (`src/drivers/gic.rs`); OTA
> has a fourth signature algorithm, hybrid Ed25519 + ML-DSA-65, and a
> health-gated boot confirmation (`docs/deployment/AB_PARTITION_LAYOUT.md`).
> The current description of the tree is `AGENTS.md`.

## Boot -> Kernel Contract
- Boot symbol: `_start`
- Kernel entry function: `kmain() -> !`
- Precondition: code and data mapped by linker script
- Early responsibility: zero `.bss` before normal kernel logic

## Kernel -> Driver Contract
- Drivers expose deterministic, no-allocation init paths for early boot
- UART contract in MVP:
  - `Uart::new()` obtains fixed MMIO mapping
  - `write_byte(u8)` and `write_line(&str)` are non-blocking except TX-full wait
- Timer contract in MVP:
  - `Timer::new()` snapshots ARM64 generic counter frequency
  - `ticks()` returns monotonically increasing virtual count
  - `delay_ms(u64)` performs cycle-based wait suitable for early bring-up

## NPU Driver Contract (MVP)
- NPU integration is capability-driven through `NpuDevice`
- Probe states: `Unsupported`, `Ready`, `Busy`, `Fault`
- Inference API split:
  - `submit(request)` queues work
  - `poll_complete()` performs non-blocking completion checks
- Backend selection is done through `NpuBackend::auto_select()`
- Concrete backend targets include `Rk3588`, `Hailo`, `EthosU`, `Nvidia`, and `VendorFirmware`
- Probe toggles are disabled by default to avoid unsafe MMIO probing on unsupported platforms
- Probe toggles can be enabled via build features (`npu-rk3588`, `npu-hailo`, `npu-ethosu`, `npu-nvidia`, `npu-vendor-fw`)
- NPU IRQ line is routed through GIC and signals completion events to runtime service logic
- Inference completions carry per-job identifiers for in-flight tracking
- Driver owns completion latching; IRQ and status polling are unified into one completion source
- Submission path uses a fixed-depth bounded queue (no dynamic allocation)
- MMIO backend executes one in-flight job while queued jobs await dispatch
- Telemetry surface exposes queue depth, queue drops, and in-flight job ID

## OTA Contract (Prototype)
- OTA model uses A/B slots with explicit active and candidate metadata
- State machine stages: `Idle -> Downloading -> Verifying -> Staged -> PendingBoot -> Confirmed`
- Rollback guard is armed in `PendingBoot` and cleared only after boot confirmation
- Confirmed boot rotates candidate slot to maintain rollback-safe future updates
- Artifact acceptance requires trusted key ID + SHA-256 manifest hash + signature verification checks
- Signature verification is algorithm-dispatched (`HmacSha256`, `Ed25519`, `EcdsaP256`, `HybridEd25519MlDsa65`)
- Ed25519/ECDSA use runtime-registered verifier hooks; verification fails closed when hooks are absent
- Candidate staging is blocked until verification succeeds
- Manifest version is checked against minimum accepted version (anti-rollback gate)
- Confirmed boot pins minimum accepted version to the newly confirmed manifest
- OTA snapshot includes explicit verification error reason for runtime policy decisions
- OTA exposes persistence hooks:
  - `export_persistent_state()` serializes slot/stage/error/version metadata
  - `import_persistent_state(bytes)` restores state from verified persisted bytes
  - Serialized state encrypts OTA metadata payload with a nonce-derived stream and appends HMAC-SHA256 integrity tag
  - Restore fails closed on integrity mismatch or invalid decrypted metadata
  - Serialized state carries a persistence key ID hint and format version for rotation-safe parsing
  - Import attempts hinted key verification, then active/legacy HMAC keys for controlled key rotation
  - `persistence_migration_required()` signals when restored state used a non-active key and should be re-sealed
  - Restore explicitly denies blobs hinted with revoked persistence keys and exposes import status via `last_persistence_import_error()`
  - Persisted state includes a monotonic sequence number; import rejects non-increasing sequence values (anti-replay)
  - Anti-replay sequence policy is anchored to architecture monotonic counter abstraction (`arch::monotonic`)
  - Export ensures sequence strictly exceeds monotonic floor; import rejects sequence at or below hardware floor

## Security Contract (MVP)
- Trusted-key lookup is centralized in `kernel::security`
- Keys can be revoked at runtime through a key-revocation bitmap
- Secure-boot policy flag is available for boot/runtime gating decisions

## Monotonic Counter Contract (MVP)
- `arch::monotonic` abstracts hardware-backed monotonic counters with a simulated fallback
- Backend profiles are selected through `init_auto()` using feature flags:
  - `monotonic-tpm`
  - `monotonic-secure-element`
  - `monotonic-efuse`
- API surface:
  - `load_counter()` reads current monotonic floor
  - `commit_counter(value)` commits strictly increasing values
  - `ensure_at_least(value)` raises floor for anti-replay checkpoints
  - `register_backend(read, commit)` enables board/TPM/secure-element backends
  - `backend()` returns selected backend profile for runtime observability

## Kernel Scheduling Contract (MVP)
- Scheduler type is fixed-capacity and allocation free
- Tasks are periodic and cooperative (`fn(&mut TaskContext)`)
- Dispatch rule: run task when `now_ticks >= next_deadline` under wrapping arithmetic
- Scheduler liveness currently depends on polling loop and timer delay pacing
- EL1 services remain cooperative; `rtos-preempt` enables timer-IRQ context switching only for EL0 processes
- `rtos.rs` is the allocation-free priority/round-robin policy; `rtos_service.rs` owns the IRQ-safe tables
- RTOS syscalls 400–416 provide bounded `u32` queues, direct notifications, recursive priority-inheritance mutexes with cycle detection, binary/counting semaphores, sleep, notification-based software timers, and blocking process waits with exit statuses
- A resident lowest-priority EL0 idle task lets a lone application block without spinning; `rtos status` reports selections, context switches, pre-emptions and worst selector duration
- `include/nexusai_rtos.h` is the freestanding C ABI; `docs/development/rtos-api.md` documents arguments, timeouts, errors and object limits
- A zero timeout is non-blocking, `u64::MAX` waits forever, and timeout expiry returns `-ETIMEDOUT`
- Queue send/receive wakeup uses direct handoff: a completed value is not also retained in the ring
- `rtos exec <path>` loads a static AArch64 ELF, maps a 64 KiB NX stack, enters EL0, and returns to the console after the last process exits

## Filesystem Contract (MVP)
- The filesystem is EFS2: one whole-device volume with log-structured, HMAC-tagged metadata, 64 KiB extents, inline small files and no fixed file-size limit (the fixed-inode-table MVP described here originally was replaced)
- Backing store: virtio-blk on QEMU, the boot microSD on RK3588 builds with `blk-tf-sdmmc`, otherwise an in-RAM stub
- Namespace model supports directories and files under `/`
- Public API surface:
  - `init()` formats root filesystem
  - `select_storage_backend(kind)` switches backend and reformats namespace
  - `storage_backend()` reports active backend profile
  - `create_dir(parent, name)` creates directory entries
  - `create_file(parent, name, data)` allocates inode and writes payload
  - `append_file(inode, data)` extends file within fixed capacity
  - `read_file(inode, out)` returns byte-accurate content length
  - `lookup(parent, name)` and `list_dir(parent, out)` provide namespace traversal
  - `capacity_summary()` surfaces inode/block utilization telemetry
- Path API surface:
  - `resolve_path(path)` supports absolute namespace lookup
  - Absolute paths are normalized (duplicate slashes collapsed; root canonicalized to `/`)
  - Dot segments (`.` / `..`) are rejected to prevent traversal ambiguity
  - `create_dir_path(path)` supports recursive directory creation
  - `create_file_path(path, data)` and `upsert_file_path(path, data)` support absolute-path file writes
  - `append_file_path(path, data)` and `read_file_path(path, out)` support absolute-path data IO
  - `create_ai_blob_path(path, expected_size)` preallocates model/artifact files for chunked ingest
  - `preallocate_file_path(path, size)` reserves deterministic file capacity for large AI payloads
  - `write_file_chunk_path(path, offset, data)` and `read_file_chunk_path(path, offset, out)` support chunked random-access IO
  - `rename_path(old, new)` supports rename and same-filesystem move semantics
  - `delete_path(path)` deletes files or empty directories

## Init/Supervisor Contract (MVP)
- Service set is fixed-capacity and allocation free
- Boot startup order is deterministic: `CoreScheduler -> Telemetry -> NpuRuntime`
- Service health model includes `Stopped`, `Starting`, `Running`, `Faulted`
- Supervisor tick applies per-service restart backoff before re-entering `Running`
- Service heartbeat updates are explicit and task-driven
- Fault-injection hook can force `Running -> Faulted` transitions for test validation
- Restart counters are queryable per service for runtime observability
- Services exceeding restart thresholds enter `Quarantined` state
- Quarantine transitions raise escalation signals for higher-level policy handling

## Timer/Interrupt Hook Contract (MVP)
- Virtual timer is armed in unmasked mode for periodic kernel tick IRQs
- GICv2 distributor and CPU interface are initialized during early boot
- IRQ handler acknowledges and ends interrupts through GIC IAR/EOIR flow
- Timer IRQ handling rearms the next tick and signals scheduler preemption

## Exception and IRQ Contract (MVP)
- Vector table symbol `__exception_vectors_start` is installed into `VBAR_EL1` at boot
- IRQ entry saves/restores general-purpose register state and returns with `eret`
- Rust IRQ bridge signals a kernel-local pending tick flag
- Unmasked hardware IRQ delivery is enabled after vector/timer/GIC setup

## Kernel Memory Contract (MVP)
- QEMU `virt` RAM range is modeled as constants for deterministic bring-up
- Linker exports `__heap_start` and `__heap_end` for early heap ownership
- Heap region is fixed-size and contiguous in MVP (no paging yet)
- Frame allocator range starts at first 4 KiB boundary after `__heap_end`

## Page-Frame Allocation Contract (MVP)
- `PAGE_FRAMES` manages physical 4 KiB pages from remaining RAM
- Allocator is monotonic and lock-free (`alloc_frame`, `alloc_frames`)
- No free/recycle policy exists yet (bootstrap-only semantics)
- Intended consumers: future page-table growth, DMA-safe buffers, kernel mappings

## Virtual Memory Contract (MVP)
- Kernel boot installs an EL1 identity map before enabling interrupts
- Initial map uses L1->L2 translation tables with 2 MiB block granularity
- 0x0000_0000..0x3FFF_FFFF is mapped as Device memory with execute-never
- 0x4000_0000..0x7FFF_FFFF is mapped as Normal cacheable memory
- Kernel text region within RAM is mapped executable; remaining RAM defaults to execute-never
- Section-aware access policy is applied at L2 granularity:
  - `.text` and `.rodata` mapped read-only
  - `.data`, `.bss`, and heap-mapped ranges mapped read-write
- MAIR/TCR/TTBR0 are configured for 4 KiB granule and 39-bit VA space
- MMU + instruction/data caches are enabled after translation register setup

## Kernel Allocation Contract (MVP)
- `BOOT_ALLOCATOR` is a lock-free bump allocator for early kernel allocations
- `init()` must execute before first allocation attempt
- Allocation API is monotonic (`alloc(size, align)` only; no free/reclaim)
- Scheduler and early drivers remain no-allocation even though allocator exists

## Logging Contract (MVP)
- Boot-critical logs must print before any non-essential subsystem init
- Panic path must emit at least one terminal marker (`nexusai: panic`)

## Update Contract (Planned)
- Active slot remains immutable during installation
- Boot confirmation required before marking new slot healthy
- Automatic rollback on failed health confirmation
