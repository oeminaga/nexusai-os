# NexusAI OS System Overview (2026-05 design targets; current state: README.md and docs/PRODUCTION_READINESS.md)

## Design Targets
- Hardware: ARM64 SBC class devices (QEMU `virt` first)
- Kernel model: monolithic
- Real-time profile: soft real-time
- Update model: A/B atomic OTA with rollback
- Language priority: Rust-first implementation

## Component Boundaries
- Boot and Bring-up
  - Reset entry, low-level handoff, transition into `kmain`
- Kernel Core
  - Scheduling, memory management, interrupt/timer paths (incremental)
- Platform/HAL
  - Board-agnostic interfaces over concrete ARM64 peripherals
- Core Services
  - Init/supervision, configuration, health management
- Storage
  - EFS2 log-structured kernel filesystem over virtio-blk, DWMMC microSD or an in-RAM stub
- Update and Integrity
  - Artifact verification, slot switch, rollback safety
- Observability
  - Structured logs and health metrics

## Primary Data and Control Flows
1. Boot flow: reset -> `_start` -> `kmain` -> driver init -> service bring-up
2. Fault flow: panic/trap/SError/hang -> dump + persisted reset record -> safe reset (PSCI or CRU) or safe hold -> next boot prints + audits the cause (kernel::fault, drivers::wdt)
3. Update flow (target): fetch artifact -> verify -> stage to inactive slot -> reboot -> confirm -> commit/rollback
4. Filesystem flow: format root -> select backend profile -> absolute-path create/rename/delete -> preallocate AI blobs -> chunked read/write -> list directory entries
5. OTA persistence flow: export OTA state -> store `/ota/state.bin` -> restore state on subsequent boot path

## Current Implemented Slice
- Boot symbol `_start` in assembly
- Rust kernel entry (`kmain`)
- BSS zeroing
- PL011 UART output for boot visibility
- ARM64 generic counter timer wrapper
- Fixed-capacity cooperative EL1 scheduler with periodic task dispatch
- Fixed-capacity EL0 RTOS policy (priorities, round-robin time slicing, queues, notifications, mutexes/semaphores and software timers), with optional timer-IRQ pre-emption
- Exception vectors + GIC-routed timer IRQ dispatch scaffold
- Initial EL1 MMU L2 split-map bootstrap with text execute window
- NPU abstraction layer and scheduler-integrated service heartbeat
- Multi-target NPU backend scaffold (RK3588/Hailo/Ethos-U/NVIDIA/vendor firmware)
- Init/supervisor scaffold with ordered startup and restart backoff policy
- Page-frame allocator bootstrap for 4 KiB physical page provisioning
- Kernel filesystem MVP with root directory, fixed inode table, fixed dir-entry table, and backend-selectable block device
