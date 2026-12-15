# NexusAI RTOS application ABI

`include/nexusai_rtos.h` is the freestanding C interface for static AArch64
EL0 programs. It uses the kernel syscalls directly and requires no libc,
dynamic linker, TLS, or external runtime.

## Launch and arguments

`rtos exec <elf-path> [args...]` accepts a static ELF64 AArch64 image of at
most 4 MiB. Each load gets its own address space and a 64 KiB NX user stack.
At entry, `x0` contains `argc`, `x1` contains the user virtual address of the
NUL-terminated `argv` pointer vector, and `x2` is zero. `argv[0]` is the ELF
path and the vector has a final null pointer. The initial stack pointer is
16-byte aligned. There is no environment block yet.

`nx_write(1, bytes, length)` writes to the serial console. `nx_exit(status)`
terminates with an `i64` status, which `rtos exec` prints and a parent can
collect with `nx_waitpid(pid, timeout)`. Exit statuses are single-consumer;
the highest-priority blocked waiter receives one, and additional waiters get
`NX_EINVAL`. The polling `SYS_WAIT` ABI remains available.

## Scheduling and waiting

Priorities are `uint8_t`; higher numbers run first and equal priorities rotate
round robin. Timer-IRQ pre-emption of EL0 is enabled only by the
`rtos-preempt` build feature. EL1 services stay cooperative.

Timeouts and timer intervals are architected counter ticks, not milliseconds.
Zero means non-blocking and `NX_WAIT_FOREVER` means no deadline. A blocked
sole application switches to the resident lowest-priority EL0 idle task, so
sleeping and timed waits do not spin. `NX_ETIMEDOUT` is returned on expiry.

Queues carry `u32` values and have a maximum depth of 16. Wakeup uses direct
handoff: a value delivered to a blocked receiver is not also left in the ring.
Mutexes are recursive and use priority inheritance. A cyclic owner chain is
refused immediately with `NX_EDEADLK`; recursive locking by the existing owner
is still allowed. Semaphores support binary and counting forms.

Software timers notify their destination task with the configured bits and
value. They do not execute arbitrary callbacks in interrupt context. Periodic
expirations coalesce their values when a task does not run promptly.

The fixed limits are 16 tasks (one reserved for idle), 8 queues, 8 mutexes, 8
semaphores, and 16 timers. `rtos status` and `rtos selftest` expose the target
state. `make test-rtos` covers host policy, real ELF launch/exit, sleeping,
two-worker pre-emption, ordered IPC, and FP/SIMD preservation in QEMU. Board
verification remains pending.

## Signed driver I/O

With feature `driver-modules`, `nx_i2c_request` and `nx_i2c_xfer` (syscall 417)
perform one descriptor-scoped I²C transaction. The request names the bus and
7-bit address, up to three write bytes, and up to 256 read bytes. Every pointer
is validated through `uaccess`; the active process must be an installed signed
driver with `hw-bus`, and its descriptor must match that exact bus/address.
Negative results are errno-style refusals. See
[Loadable, plug-and-play drivers](loadable-drivers.md) for packaging and the
one-shot-probe lifecycle.

## Native EL1 lifecycle ABI

Native modules export `nx_module_init`, `nx_module_poll`, `nx_module_irq`, and
`nx_module_deinit` from a fixed-address static ELF. `init` receives a versioned
kernel-API table (logging, IRQ enable/disable, MMIO read/write, monotonic
ticks). The loader zeroes each `PT_LOAD` segment's full `mem_size`, including
the BSS tail beyond `file_size`, before copying its file bytes. `poll` runs
from the service pump when the descriptor sets resident, matching IRQs dispatch
when it sets IRQ, and removal calls deinit before the mapping is released. IRQ
dispatch skips a contended driver lock instead of blocking interrupt context;
`driver list` reports call/delivery/busy/inactive counters. The alias is limited
to 2 MiB and one module is live at a time; live replacement is refused. This ABI
is fully privileged and is not a userspace sandbox. See
[Loadable, plug-and-play drivers](loadable-drivers.md).
