.section .text._start
.global _start
.global __exception_vectors_start
.global EARLY_EXCEPTION_SCRATCH

// ── Early exception trace scratch region ──────────────────────────────────
// 256 bytes of zero-init BSS the AArch64 exception vector can spill into
// without touching the (potentially-broken) kernel stack.  Layout used by
// the diagnostic prologue below:
//   +0x00  saved x0
//   +0x08  saved x1
//   +0x10  saved x2
//   +0x18  ESR_EL1
//   +0x20  FAR_EL1
//   +0x28  ELR_EL1
//   +0x30  MPIDR_EL1
//   +0x38  current SP
//   +0x40  (reserved for x16/IP0 if ever needed)
//   +0x48  (reserved for IP1 if ever needed)
//   +0x50  saved x17
//   +0x58  saved x30 (LR — critical for trap-frame integrity)
//   +0x60  saved x9
//   +0x68  saved x10
//   +0x70  saved x11
//   +0x78  saved x12
//   +0x80  saved x13
//   +0x88..+0xff  reserved
.section .bss.early_exception_scratch, "aw", %nobits
.align 6
EARLY_EXCEPTION_SCRATCH:
    .space 256

// One byte per EC value (EC field is 6 bits → 64 entries).  Used to emit
// a single "TRAP_EC=0xNN\r\n" marker per unique unrecovered EC, even if
// the subsequent full diag dump itself faults.
.global EXCEPTION_TRAP_EC_LOGGED
EXCEPTION_TRAP_EC_LOGGED:
    .space 64

.section .boot_stack, "aw", %nobits
.align 12
.global __boot_stack_start
__boot_stack_start:
    // Layout (total 12 MiB, SP1):
    //   [start + 0*1M  .. start + 1*1M)  → Core 1 stack (1 MiB)
    //   [start + 1*1M  .. start + 2*1M)  → Core 2 stack (1 MiB)
    //   ...
    //   [start + 6*1M  .. start + 7*1M)  → Core 7 stack (1 MiB)
    //   [start + 7*1M  .. start + 8*1M)  → unused slot
    //   [start + 8*1M  .. start + 12*1M) → Core 0 stack (4 MiB, SP = __boot_stack_end)
    // Secondary cores get 1 MiB each (SP1: insurance against stack overflow on
    // the gated AMP mailbox/park path). Core 0 gets 4 MiB (deep Python/GUI).
    // No two cores' stacks overlap.
    .space 12582912          // 12 MiB: 8 secondary slots * 1 MiB + core 0 4 MiB (SP1)
.global __boot_stack_end
__boot_stack_end:

.section .text._start

.extern kmain
.extern boot_set_fdt_ptr
.extern irq_current_el_spx_handler
.extern irq_lower_el_aarch64_handler
.extern exception_default_handler
.extern svc_handler

// ARM64 Linux kernel image header so the bootloader passes the FDT in x0.
_start:
    b _real_start              // code0: branch to startup code
    .long 0                    // code1: reserved
.if SOC_RK3588
    // RK3588 boots via U-Boot `booti`, the standard arm64 path that passes the
    // device tree (with U-Boot's auto-added simple-framebuffer node → HDMI) in
    // x0.  Advertise a 64 MiB image reservation so U-Boot does not fall back to
    // its legacy 16 MiB assumption for this ~32 MiB kernel.bin.  Flags bit 3
    // ("2 MiB-aligned base may be anywhere") tells it to keep the image where
    // boot.cmd fatload'd it (0x0048_0000, our link address) rather than relocate
    // to the base of RAM — so relocated_addr == load_addr and no copy occurs.
    .quad 0x80000              // text_offset
    .quad 0x04000000           // image_size (64 MiB reservation)
    .quad 0xA                  // flags: LE | 4K pages | placement-anywhere
.else
    .quad 0x40080000           // text_offset (QEMU loads the ELF by phdrs; ignored)
    .quad 0                    // image_size (0 = undefined)
    .quad 0                    // flags
.endif
    .quad 0                    // res2
    .quad 0                    // res3
    .quad 0                    // res4
    .long 0x644d5241           // magic "ARM\x64"
    .long 0                    // res5

_real_start:
    // Debug UART base for the raw probes + TRAP dump below: RK3588 UART2
    // (DesignWare 16550 @ 0xFEB5_0000 on Orange Pi 5B) vs QEMU virt PL011
    // (@ 0x0900_0000).
    // Both place THR/DR at offset +0x00, so only the base address differs and a
    // single immediate write reaches the FIFO on either chip.
.ifndef SOC_RK3588
    .equ SOC_RK3588, 0
.endif
.if SOC_RK3588
    .equ EARLY_UART_BASE, 0xFEB50000
.else
    .equ EARLY_UART_BASE, 0x09000000
.endif
    // RAW UART PROBE: write "BOOT\r\n" to the debug UART THR/DR
    // before any driver init or stack setup -- confirms execution reached here.
    movz x2, #(EARLY_UART_BASE >> 16), lsl #16
    mov w3, #0x42; str w3, [x2]   // 'B'
    mov w3, #0x4f; str w3, [x2]   // 'O'
    mov w3, #0x4f; str w3, [x2]   // 'O'
    mov w3, #0x54; str w3, [x2]   // 'T'
    mov w3, #0x0d; str w3, [x2]   // '\r'
    mov w3, #0x0a; str w3, [x2]   // '\n'

.if SOC_RK3588
    // ── Drop EL2 → EL1 (RK3588 only) ───────────────────────────────────
    // U-Boot `booti` enters the kernel at EL2 (TF-A owns EL3 and provides
    // PSCI).  Every register this kernel programs — TTBR0_EL1, SCTLR_EL1,
    // the GIC sysreg CPU interface, the EL1 exception vectors — governs the
    // EL1 regime, so running at EL2 would leave the MMU map and IRQ path
    // inert.  Drop to EL1h here.  QEMU `virt` enters at EL1, so the runtime
    // CurrentEL check below makes this a no-op there too; gating the whole
    // block on SOC_RK3588 additionally keeps it out of every QEMU/HVF build,
    // whose EL handling is already tuned.
    //
    // IMPORTANT: x0 holds the FDT pointer that `booti` passed per the Linux
    // arm64 boot protocol (consumed later at `mov x19, x0`), and it survives
    // `eret` unchanged — so this block uses x9 as scratch and never touches x0.
    mrs     x9, CurrentEL
    lsr     x9, x9, #2
    cmp     x9, #2
    b.ne    .Lel1_ready                 // already EL1 (or EL0/EL3) — skip

    // Do not preserve U-Boot's HCR_EL2. Some vendor paths leave EL2 host or
    // trap bits set; returning to EL1 with those still live can make `eret`
    // fault before our first EL1 breadcrumb. Keep only RW=1 so EL1 is AArch64.
    movz    x9, #0x8000, lsl #16        // HCR_EL2.RW = 1: EL1 is AArch64
    msr     hcr_el2, x9
    isb

    // Let EL1 see the counter/timers (virtual timer PPI 27 drives the tick).
    mrs     x9, cnthctl_el2
    orr     x9, x9, #(1 << 0)           // EL1PCTEN: EL0/1 physical counter
    orr     x9, x9, #(1 << 1)           // EL1PCEN:  EL0/1 physical timer
    msr     cnthctl_el2, x9
    msr     cntvoff_el2, xzr            // virtual offset 0 → vtime == ptime

    // Sane SCTLR_EL1 (MMU/caches off, RES1 bits set) before we land at EL1.
    movz    x9, #0x0800
    movk    x9, #0x30d0, lsl #16        // 0x30D0_0800 (U-Boot's EL1 init value)
    msr     sctlr_el1, x9

    // Don't trap FP/SIMD or coprocessor access from EL1/0 to EL2.
    mov     x9, #0x33ff
    msr     cptr_el2, x9                // CPTR_EL2: RES1 pattern, no FP/TZ traps
    msr     hstr_el2, xzr

    mov     x9, #0x3c5                  // SPSR: DAIF masked, M[3:0]=0b0101 (EL1h)
    msr     spsr_el2, x9
    adr     x9, .Lel1_ready
    msr     elr_el2, x9
    eret
.Lel1_ready:
.endif

    // Force stack selection to SP_ELx (kernel stack), not SP_EL0.
    msr spsel, #1
    isb

    // Mask all exceptions (Debug, SError, IRQ, FIQ) immediately.
    // HVF may start the guest with PSTATE D/A/I/F partially unmasked,
    // causing an early exception to fire before the stack is set up.
    msr daifset, #0xf
    isb

    // Install a provisional stack immediately so any early exception
    // vector prologue has a safe place to spill registers.
    ldr x1, =__boot_stack_end
    mov sp, x1
    // Probe: confirm stack was set (prints 'S' to UART)
    movz x2, #(EARLY_UART_BASE >> 16), lsl #16
    mov w3, #0x53; str w3, [x2]

    // x0 holds the FDT pointer that `booti` passes per the Linux arm64 boot
    // protocol. BUT this RK3588 image boots via U-Boot `go` (the vendor `booti`
    // aborts on this U-Boot), which hands off NO device tree — x0 then holds
    // garbage (observed x0=1, which the FDT parser dereferenced into a data abort,
    // FAR=0x5). Zero it on RK3588 so the kernel deterministically takes its no-FDT
    // RAM fallback instead of trusting a wild pointer. (boot_set_fdt_ptr also
    // bounds/magic-validates as defense-in-depth; this kills it at the source.)
    // x19-x28 are callee-saved scratch registers we can use here.
.if SOC_RK3588
    mov x0, #0
.endif
    mov x19, x0

    // Derive the logical core ID = Aff0 | Aff1.  QEMU-virt indexes cores
    // in Aff0 (Aff1=0); RK3588 indexes them in Aff1 (Aff0=0 — cores at
    // MPIDR 0x000/0x100/0x400/... per rk3588-base.dtsi).  ORing the two
    // fields yields the correct 0..7 on both (the index is never in both),
    // so the primary/secondary gate AND the per-core secondary stack
    // offset below stay correct on RK3588 — the old Aff0-only mask made
    // every core read 0, take the primary path, and share core 0's stack.
    mrs x0, mpidr_el1
    ubfx x1, x0, #8, #8     // x1 = Aff1
    and x0, x0, #0xFF       // x0 = Aff0
    orr x0, x0, x1          // x0 = logical core id
    cbnz x0, .Lsecondary_cpu // non-zero => secondary

.Lprimary_cpu:
    // --- Primary CPU (Core 0) Layout ---
    // Stack: Top of __boot_stack_end
    ldr x1, =__boot_stack_end
    mov sp, x1

    // Enable FP/SIMD access in CPACR_EL1 (assuming EL1)
    mrs x0, cpacr_el1
    orr x0, x0, #(3 << 20)
    msr cpacr_el1, x0
    isb

    // Restore FDT pointer to x0 for the Rust call
    mov x0, x19
    bl boot_set_fdt_ptr
    bl kmain
    b .Lhang

.Lsecondary_cpu:
    // --- Secondary CPU Layout ---
    // Each secondary core N (N >= 1) gets its own dedicated 1 MiB slot.
    // Slot N-1 spans [start + (N-1)*1MiB, start + N*1MiB); SP starts at the top.
    // Stacks grow DOWN so SP = start + N*1MiB.  Core 0 owns [start + 8*1MiB, start + 12*1MiB)
    // (4 MiB) — no overlap with any secondary.
    ldr x1, =__boot_stack_start
    movz x2, #0x10, lsl #16   // 1 MiB (0x100000) stack size per secondary core (SP1)
    mul x2, x0, x2            // Offset = CoreID * 1 MiB  (top of slot CoreID-1)
    add x1, x1, x2            // SP = __boot_stack_start + CoreID * 1 MiB
    mov sp, x1

    // Enable FP/SIMD access in CPACR_EL1 (assuming EL1) before calling Rust
    mrs x0, cpacr_el1
    orr x0, x0, #(3 << 20)
    msr cpacr_el1, x0
    isb

    // Jump to secondary rust entry point
    bl kmain_secondary
    b .Lhang

.Lhang:
    wfe
    b .Lhang

.align 11
__exception_vectors_start:
    b exception_current_el_spx_entry
    .balign 128
    b irq_current_el_spx_entry
    .balign 128
    b exception_no_recover_entry
    .balign 128
    b exception_no_recover_entry

    .balign 128
    b exception_current_el_spx_entry
    .balign 128
    b irq_current_el_spx_entry
    .balign 128
    b exception_no_recover_entry
    .balign 128
    b serror_current_el_spx_entry

    // ── Lower EL using AArch64 ──
    // 0x400: Synchronous (SVC from EL0)
    .balign 128
    b svc_lower_el_aarch64_entry
    // 0x480: IRQ from lower EL
    .balign 128
    b irq_lower_el_aarch64_entry
    // 0x500: FIQ
    .balign 128
    b exception_no_recover_entry
    // 0x580: SError
    .balign 128
    b exception_no_recover_entry

    // ── Lower EL using AArch32 ──
    // 0x600: Synchronous
    .balign 128
    b exception_no_recover_entry
    // 0x680: IRQ
    .balign 128
    b exception_no_recover_entry
    // 0x700: FIQ
    .balign 128
    b exception_no_recover_entry
    // 0x780: SError
    .balign 128
    b exception_no_recover_entry

// 2026-12-19 (5 Plus board): a masked, pending SError is fatal the moment
// the kernel makes an SMC - BL31 tries to hand the abort back to EL1, EL1
// keeps it masked, and after 100 rounds BL31 panics ("PANIC at PC" inside
// sync_exception_aarch64).  `arch::aarch64::drain_pending_serror` arms
// SERROR_DRAIN_ARMED, unmasks A for one instruction and lands here: record
// the syndrome, disarm, return.  Not armed = the fatal path, as before.
serror_current_el_spx_entry:
    stp     x16, x17, [sp, #-16]!
    ldr     x16, =SERROR_DRAIN_ARMED
    ldr     w17, [x16]
    cbz     w17, 1f
    str     wzr, [x16]
    mrs     x17, esr_el1
    ldr     x16, =SERROR_DRAIN_ESR
    str     x17, [x16]
    ldp     x16, x17, [sp], #16
    eret
1:
    ldp     x16, x17, [sp], #16
    b       exception_no_recover_entry

exception_no_recover_entry:
    stp     x16, x17, [sp, #-32]!
    str     x18, [sp, #16]
    b       .Lxcpt_no_lowptr_recover

exception_current_el_spx_entry:
    // Same-EL data/instruction aborts mean EL1 is already executing bad
    // control flow or dereferencing invalid kernel memory.  Do not try to
    // recover by skipping bytes or jumping via LR; preserve the first fault
    // and let the full diagnostic path report ESR/ELR/FAR/registers.
    stp     x16, x17, [sp, #-32]!
    str     x18, [sp, #16]
    mrs     x16, esr_el1
    ubfx    x16, x16, #26, #6
    cmp     x16, #0x25
    b.eq    .Lxcpt_no_lowptr_recover
    cmp     x16, #0x21
    b.eq    .Lxcpt_no_lowptr_recover
    cmp     x16, #0x22
    b.eq    .Lxcpt_no_lowptr_recover
// FAULT (2026-09-29, review core-kernel-06): only three same-EL
// synchronous exceptions are recoverable, and none of them hides a bug:
//   0x07 FP/SIMD access trap  -> enable CPACR.FPEN, retry the insn
//   0x01 trapped WFI/WFE      -> skip the hint (ELR+4; never LR)
//   0x33 software step        -> clear SS, resume
// Everything else — BRK 0x3C (LLVM's UB-trap/abort lowering), BKPT
// 0x38, trapped MSR/MRS 0x18 (a skipped read leaves its destination
// stale), CP15/LDC 0x03/0x05/0x06, FP exceptions 0x08/0x2C, breakpoint
// 0x31, watchpoint 0x35, unknown ECs — is FATAL: full dump, persisted
// reset record, kernel::fault::safe_reset.  The old skip-and-resume-at-LR
// heuristic let corrupted execution continue silently.
cmp     x16, #0x07
b.eq    .Lxcpt_recover_fp_enable          // FP/SIMD access trap — enable and retry
cmp     x16, #0x01
b.eq    .Lxcpt_recover_skip_hint          // Trapped WFI/WFE — skip the hint only
cmp     x16, #0x33
b.eq    .Lxcpt_recover_swstep             // SW step same EL — clear SS and resume
b       .Lxcpt_no_lowptr_recover

.Lxcpt_recover_swstep:
    // Debug breadcrumb: raw 'W' to the early UART (software-step recover).
    movz    x16, #(EARLY_UART_BASE >> 16), lsl #16
    mov     w17, #'W'
    str     w17, [x16]
    // Clear MDSCR_EL1.SS (bit 0) and PSTATE.SS (SPSR_EL1 bit 21) so the
    // pipeline does not immediately re-trap on the resumed instruction.
    mrs     x16, mdscr_el1
    bic     x16, x16, #1
    msr     mdscr_el1, x16
    mrs     x16, spsr_el1
    bic     x16, x16, #(1 << 21)
    msr     spsr_el1, x16
    isb
    ldr     x18, [sp, #16]
    ldp     x16, x17, [sp], #32
    eret

.Lxcpt_recover_fp_enable:
    // Debug breadcrumb: raw 'F' to the early UART (no locks, no waits) so a
    // recursing FP-access trap storm is visible as a flood of F characters.
    movz    x16, #(EARLY_UART_BASE >> 16), lsl #16
    mov     w17, #'F'
    str     w17, [x16]
    // Enable FP/SIMD access (CPACR_EL1.FPEN = 0b11) then return without
    // advancing ELR so the trapping instruction re-executes successfully.
    mrs     x16, cpacr_el1
    movz    x17, #0x30, lsl #16               // (3 << 20)
    orr     x16, x16, x17
    msr     cpacr_el1, x16
    isb
    ldr     x18, [sp, #16]
    ldp     x16, x17, [sp], #32
    eret

.Lxcpt_data_abort_path:
.Lxcpt_check_nontxt_recover_dabort:
.Lxcpt_check_nontxt_recover:
.Lxcpt_recover_null_marker:
.Lxcpt_recover_dabort_marker:
.Lxcpt_recover_badfar_marker:
.Lxcpt_recover_nontxt_marker:
    // Same-EL abort recovery corrupts control flow by resuming after the
    // faulting instruction. Preserve the first trap state in the fatal path.
    b       .Lxcpt_no_lowptr_recover
.Lxcpt_recover_skip_hint:
    // Trapped WFI/WFE: the hint has no architectural side effect to lose,
    // so resume at the next instruction.
    mrs     x16, elr_el1
    add     x16, x16, #4
    msr     elr_el1, x16
    ldr     x18, [sp, #16]
    ldp     x16, x17, [sp], #32
    eret

// Wait until the early debug UART can take one more byte.  Clobbers w18;
// expects x17 = UART base.  The DW-16550 (RK3588) exposes THRE in LSR
// (+0x14 bit 5, 1 = ready); the PL011 (QEMU virt) exposes TXFF in FR
// (+0x18 bit 5, 1 = full).  Needed by any marker longer than the TX FIFO.
.macro xcpt_early_putc_wait
.if SOC_RK3588
9:  ldr     w18, [x17, #0x14]
    tbz     w18, #5, 9b
.else
9:  ldr     w18, [x17, #0x18]
    tbnz    w18, #5, 9b
.endif
.endm

.Lxcpt_no_lowptr_recover:
    // Emit one-shot "TRAP_EC=0xNN\r\n" marker before falling through to the
    // full fatal/diag path.  Guarantees we see at least the EC byte even
    // if the heavier dump faults.  x16/x17/x18 are still spilled below SP
    // from the prologue, so we can freely use them here.
    mrs     x16, esr_el1
    ubfx    x16, x16, #26, #6                 // x16 = EC (0..63)
    adrp    x17, EXCEPTION_TRAP_EC_LOGGED
    add     x17, x17, :lo12:EXCEPTION_TRAP_EC_LOGGED
    ldrb    w18, [x17, x16]
    cbnz    w18, .Lxcpt_trap_ec_marker_done
    mov     w18, #1
    strb    w18, [x17, x16]
    movz    x17, #(EARLY_UART_BASE >> 16), lsl #16  // debug UART THR/DR (+0x00)
    mov     w18, #'T'; str w18, [x17]
    mov     w18, #'R'; str w18, [x17]
    mov     w18, #'A'; str w18, [x17]
    mov     w18, #'P'; str w18, [x17]
    mov     w18, #'_'; str w18, [x17]
    mov     w18, #'E'; str w18, [x17]
    mov     w18, #'C'; str w18, [x17]
    mov     w18, #'='; str w18, [x17]
    mov     w18, #'0'; str w18, [x17]
    mov     w18, #'x'; str w18, [x17]
    lsr     w18, w16, #4
    and     w18, w18, #0xF
    cmp     w18, #10
    b.lo    1f
    add     w18, w18, #('a' - 10)
    b       2f
1:  add     w18, w18, #'0'
2:  str     w18, [x17]
    and     w18, w16, #0xF
    cmp     w18, #10
    b.lo    3f
    add     w18, w18, #('a' - 10)
    b       4f
3:  add     w18, w18, #'0'
4:  str     w18, [x17]
    // Append " ELR=<16 hex> FAR=<16 hex>" so a boot that dies before the
    // full diag dump (observed 2026-07-11: BL31 chain, lone TRAP_EC=0x25
    // then silence) still names the faulting instruction and address.
    // Unlike the EC bytes above, these ~44 extra chars overflow the TX
    // FIFO, so each store waits for THR-empty first (xcpt_early_putc_wait
    // handles the DW-16550 vs PL011 status-register difference).
    xcpt_early_putc_wait
    mov     w18, #' '; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'E'; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'L'; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'R'; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'='; str w18, [x17]
    mrs     x16, elr_el1
    .rept 16
    ror     x16, x16, #60                     // top nibble -> bits [3:0]
    xcpt_early_putc_wait
    and     w18, w16, #0xF
    cmp     w18, #10
    b.lo    5f
    add     w18, w18, #('a' - 10)
    b       6f
5:  add     w18, w18, #'0'
6:  str     w18, [x17]
    .endr
    xcpt_early_putc_wait
    mov     w18, #' '; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'F'; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'A'; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'R'; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'='; str w18, [x17]
    mrs     x16, far_el1
    .rept 16
    ror     x16, x16, #60
    xcpt_early_putc_wait
    and     w18, w16, #0xF
    cmp     w18, #10
    b.lo    5f
    add     w18, w18, #('a' - 10)
    b       6f
5:  add     w18, w18, #'0'
6:  str     w18, [x17]
    .endr
    // Append " ESR=<16 hex>".  EC alone cannot distinguish WHY an
    // instruction fetch aborted; the ISS/IFSC bits [5:0] can:
    //   0b0001xx translation fault (level xx)  -> page tables
    //   0b0011xx permission fault              -> XN / AP bits
    //   0b010000 synchronous external abort    -> TZC / firewall blocked
    // For the 2026-09-14 `smc #0` abort (EC=0x21 at PSCI_VERSION, a
    // side-effect-free call) that distinction picks between a kernel
    // page-table bug and a secure-world access block, which lead to
    // completely different fixes.
    xcpt_early_putc_wait
    mov     w18, #' '; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'E'; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'S'; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'R'; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #'='; str w18, [x17]
    mrs     x16, esr_el1
    .rept 16
    ror     x16, x16, #60
    xcpt_early_putc_wait
    and     w18, w16, #0xF
    cmp     w18, #10
    b.lo    5f
    add     w18, w18, #('a' - 10)
    b       6f
5:  add     w18, w18, #'0'
6:  str     w18, [x17]
    .endr
    xcpt_early_putc_wait
    mov     w18, #0x0d; str w18, [x17]
    xcpt_early_putc_wait
    mov     w18, #0x0a; str w18, [x17]
.Lxcpt_trap_ec_marker_done:
    ldr     x18, [sp, #16]
    ldp     x16, x17, [sp], #32
.ifdef EARLY_EXCEPTION_TRACE
    // ── Early UART exception diagnostics ─────────────────────────────────
    // Runs BEFORE any stack push.  Spills x0/x1/x2 to the BSS scratch
    // region, reads ESR/FAR/ELR/MPIDR/current-SP, and writes them out the
    // PL011 UART at 0x09000000 as ASCII hex.  Restores x0/x1/x2 and falls
    // through into the original register-save prologue.  Never touches sp.
    //
    // Why: under HVF on Apple Silicon a secondary fault inside this
    // prologue's stp pre-decrements can leave HVF unable to decode the
    // originating ESR (ISV=0 for MMIO writes), aborting the VM with no
    // syndrome.  Dump the originating syndrome BEFORE the stack moves so
    // we can identify the real fault even if the VM dies right after.
    //
    // Helpers __early_diag_putc / __early_diag_puthex64 are stackless and
    // restore x0 from the scratch slot themselves so this code never
    // touches sp.  All registers other than x0/x1/x2 are preserved by the
    // caller (the helpers clobber only x9/x10/x11/x12/x13 — see helpers).
    //
    // We must avoid x9-x13 here too because the helpers clobber them,
    // and avoid x0-x2 because we use them as the scratch-address base.
    // Use x16/x17 (IP0/IP1) for the scratch base — these are kernel-owned
    // and not preserved across calls anyway, and we save the originals
    // immediately into the scratch BSS so the eventual prologue still
    // sees the correct architectural state.

    // First: save x16,x17 (IP0/IP1) to scratch slots +0x40/+0x48 so we
    // can use them freely below.  Get the scratch base into a register
    // without clobbering anything important — use adrp+add via x16/x17
    // chain: bootstrap by saving x16 to FAR slot temporarily... actually
    // simpler — we can use the fact that x16/x17 are intra-procedure
    // scratch (IP0/IP1) and conventionally clobberable.  The eventual
    // prologue saves them at offset -48 via `stp x16, x17, ...`; that
    // architectural value is captured here AFTER our diagnostic by
    // restoring from scratch.

    // Load scratch base into x16 using adrp/add (no memory access).
    adrp    x16, EARLY_EXCEPTION_SCRATCH
    add     x16, x16, #:lo12:EARLY_EXCEPTION_SCRATCH

    // Save the architectural x0,x1,x2 — they're what the rest of the
    // diagnostic and helpers will trash.
    stp     x0, x1, [x16, #0x00]    // +0x00: x0, +0x08: x1
    str     x2, [x16, #0x10]        // +0x10: x2

    // Also save x17 to a slot so we can use it as a second scratch reg
    // for hex formatting if needed.  (Helpers don't use x17.)
    str     x17, [x16, #0x50]       // +0x50: x17

    // CRITICAL: every `bl __early_diag_*` below clobbers x30 (LR).  The
    // existing prologue at the end of this function saves x30 via
    // `stp x30, xzr, [sp, #-16]!` and the exception_default_handler
    // inspects that saved frame.  We must preserve the architectural x30
    // across our diagnostic so the trap snapshot remains accurate.
    str     x30, [x16, #0x58]       // +0x58: x30 (LR)

    // x9-x13 are also clobbered by the helpers.  Stash them so the
    // architectural state at the time of the trap is recoverable from
    // the saved frame (the existing prologue does `stp x8,x9 / stp x10,x11
    // / stp x12,x13` and the handler reads from there).  We'll restore
    // them just before falling through to the prologue.
    stp     x9,  x10, [x16, #0x60]  // +0x60..0x67: x9 ; +0x68..0x6f: x10
    stp     x11, x12, [x16, #0x70]  // +0x70: x11 ; +0x78: x12
    str     x13,      [x16, #0x80]  // +0x80: x13

    // Read the diagnostic system registers BEFORE printing anything,
    // so the values aren't perturbed by helper-induced load/store traffic.
    mrs     x0, esr_el1
    str     x0, [x16, #0x18]
    mrs     x0, far_el1
    str     x0, [x16, #0x20]
    mrs     x0, elr_el1
    str     x0, [x16, #0x28]
    mrs     x0, mpidr_el1
    str     x0, [x16, #0x30]
    mov     x0, sp
    str     x0, [x16, #0x38]

    // Emit a clear marker prefix so the dump is easy to spot in the
    // serial log:  '\r' '\n' '!' 'X' 'C' 'P' 'T' ' '
    mov     w0, #0x0d
    bl      __early_diag_putc
    mov     w0, #0x0a
    bl      __early_diag_putc
    mov     w0, #'!'
    bl      __early_diag_putc
    mov     w0, #'X'
    bl      __early_diag_putc
    mov     w0, #'C'
    bl      __early_diag_putc
    mov     w0, #'P'
    bl      __early_diag_putc
    mov     w0, #'T'
    bl      __early_diag_putc
    mov     w0, #' '
    bl      __early_diag_putc

    // ESR=
    mov     w0, #'E'; bl __early_diag_putc
    mov     w0, #'S'; bl __early_diag_putc
    mov     w0, #'R'; bl __early_diag_putc
    mov     w0, #'='; bl __early_diag_putc
    // Reload scratch base — helpers clobber x16 (see notes below).
    adrp    x16, EARLY_EXCEPTION_SCRATCH
    add     x16, x16, #:lo12:EARLY_EXCEPTION_SCRATCH
    ldr     x0, [x16, #0x18]
    bl      __early_diag_puthex64
    mov     w0, #' '; bl __early_diag_putc

    // FAR=
    mov     w0, #'F'; bl __early_diag_putc
    mov     w0, #'A'; bl __early_diag_putc
    mov     w0, #'R'; bl __early_diag_putc
    mov     w0, #'='; bl __early_diag_putc
    adrp    x16, EARLY_EXCEPTION_SCRATCH
    add     x16, x16, #:lo12:EARLY_EXCEPTION_SCRATCH
    ldr     x0, [x16, #0x20]
    bl      __early_diag_puthex64
    mov     w0, #' '; bl __early_diag_putc

    // ELR=
    mov     w0, #'E'; bl __early_diag_putc
    mov     w0, #'L'; bl __early_diag_putc
    mov     w0, #'R'; bl __early_diag_putc
    mov     w0, #'='; bl __early_diag_putc
    adrp    x16, EARLY_EXCEPTION_SCRATCH
    add     x16, x16, #:lo12:EARLY_EXCEPTION_SCRATCH
    ldr     x0, [x16, #0x28]
    bl      __early_diag_puthex64
    mov     w0, #' '; bl __early_diag_putc

    // MPIDR=
    mov     w0, #'M'; bl __early_diag_putc
    mov     w0, #'P'; bl __early_diag_putc
    mov     w0, #'I'; bl __early_diag_putc
    mov     w0, #'D'; bl __early_diag_putc
    mov     w0, #'='; bl __early_diag_putc
    adrp    x16, EARLY_EXCEPTION_SCRATCH
    add     x16, x16, #:lo12:EARLY_EXCEPTION_SCRATCH
    ldr     x0, [x16, #0x30]
    bl      __early_diag_puthex64
    mov     w0, #' '; bl __early_diag_putc

    // SP=
    mov     w0, #'S'; bl __early_diag_putc
    mov     w0, #'P'; bl __early_diag_putc
    mov     w0, #'='; bl __early_diag_putc
    adrp    x16, EARLY_EXCEPTION_SCRATCH
    add     x16, x16, #:lo12:EARLY_EXCEPTION_SCRATCH
    ldr     x0, [x16, #0x38]
    bl      __early_diag_puthex64

    // Trailing CRLF
    mov     w0, #0x0d; bl __early_diag_putc
    mov     w0, #0x0a; bl __early_diag_putc

    // Restore architectural x0,x1,x2,x9-x13,x17,x30 from scratch so the
    // existing prologue saves the correct trap-time values.
    // x16 (IP0) is intentionally left clobbered: the very next
    // instruction (`stp x0, x1, [sp, #-16]!`) doesn't read x16, and the
    // later `stp x16, x17, [sp, #-16]!` will save whatever x16 contains.
    // Architectural x16 (IP0) is documented as inter-procedure-call
    // scratch and is not preserved across C-ABI calls — losing it in a
    // diagnostic build is acceptable.
    adrp    x16, EARLY_EXCEPTION_SCRATCH
    add     x16, x16, #:lo12:EARLY_EXCEPTION_SCRATCH
    ldp     x0, x1,  [x16, #0x00]
    ldr     x2,      [x16, #0x10]
    ldr     x17,     [x16, #0x50]
    ldr     x30,     [x16, #0x58]
    ldp     x9,  x10, [x16, #0x60]
    ldp     x11, x12, [x16, #0x70]
    ldr     x13,      [x16, #0x80]
.endif
    stp x0, x1, [sp, #-16]!
    stp x2, x3, [sp, #-16]!
    stp x4, x5, [sp, #-16]!
    stp x6, x7, [sp, #-16]!
    stp x8, x9, [sp, #-16]!
    stp x10, x11, [sp, #-16]!
    stp x12, x13, [sp, #-16]!
    stp x14, x15, [sp, #-16]!
    stp x16, x17, [sp, #-16]!
    stp x18, x19, [sp, #-16]!
    stp x20, x21, [sp, #-16]!
    stp x22, x23, [sp, #-16]!
    stp x24, x25, [sp, #-16]!
    stp x26, x27, [sp, #-16]!
    stp x28, x29, [sp, #-16]!
    stp x30, xzr, [sp, #-16]!
    mov x0, sp
    bl exception_default_handler
    // Halt after handling the exception. Do NOT fall through to
    // irq_current_el_spx_entry; its eret would return to ELR_EL1 (the
    // faulting instruction) causing an infinite recursive exception storm.
    b .Lhang

irq_current_el_spx_entry:
    // Timer IRQs can interrupt the NEON/f32 inference hot loops. Preserve the
    // complete FP/SIMD state, not just the integer registers: the lower-EL
    // entry already uses this 800-byte frame (x0..x30, q0..q31, FPCR/FPSR).
    sub sp, sp, #800
    stp x0,  x1,  [sp, #0]
    stp x2,  x3,  [sp, #16]
    stp x4,  x5,  [sp, #32]
    stp x6,  x7,  [sp, #48]
    stp x8,  x9,  [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    stp x30, xzr, [sp, #240]
    add x3, sp, #272
    stp q0,  q1,  [x3, #0]
    stp q2,  q3,  [x3, #32]
    stp q4,  q5,  [x3, #64]
    stp q6,  q7,  [x3, #96]
    stp q8,  q9,  [x3, #128]
    stp q10, q11, [x3, #160]
    stp q12, q13, [x3, #192]
    stp q14, q15, [x3, #224]
    stp q16, q17, [x3, #256]
    stp q18, q19, [x3, #288]
    stp q20, q21, [x3, #320]
    stp q22, q23, [x3, #352]
    stp q24, q25, [x3, #384]
    stp q26, q27, [x3, #416]
    stp q28, q29, [x3, #448]
    stp q30, q31, [x3, #480]
    mrs x0, fpcr
    mrs x1, fpsr
    add x3, sp, #784
    stp x0, x1, [x3]

    bl irq_current_el_spx_handler

    add x3, sp, #272
    ldp q0,  q1,  [x3, #0]
    ldp q2,  q3,  [x3, #32]
    ldp q4,  q5,  [x3, #64]
    ldp q6,  q7,  [x3, #96]
    ldp q8,  q9,  [x3, #128]
    ldp q10, q11, [x3, #160]
    ldp q12, q13, [x3, #192]
    ldp q14, q15, [x3, #224]
    ldp q16, q17, [x3, #256]
    ldp q18, q19, [x3, #288]
    ldp q20, q21, [x3, #320]
    ldp q22, q23, [x3, #352]
    ldp q24, q25, [x3, #384]
    ldp q26, q27, [x3, #416]
    ldp q28, q29, [x3, #448]
    ldp q30, q31, [x3, #480]
    add x3, sp, #784
    ldp x0, x1, [x3]
    msr fpcr, x0
    msr fpsr, x1
    ldp x0,  x1,  [sp, #0]
    ldp x2,  x3,  [sp, #16]
    ldp x4,  x5,  [sp, #32]
    ldp x6,  x7,  [sp, #48]
    ldp x8,  x9,  [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldp x30, xzr, [sp, #240]
    add sp, sp, #800
    eret

// ── SVC handler: Lower EL AArch64 Synchronous (offset 0x400) ──────────────
// Called when a user-mode process (EL0) executes SVC.  The hardware has
// already switched to SP_EL1 (kernel stack) and saved ELR_EL1/SPSR_EL1.
//
// Trap frame layout (SavedRegisters in process.rs):
//   sp+0   : x0 .. x30  (31 × 8 = 248 bytes)
//   sp+248 : sp_el0
//   sp+256 : elr_el1
//   sp+264 : spsr_el1
//   sp+272 : q0 .. q31 (512 bytes)
//   sp+784 : fpcr, fpsr
//   Total  : 800 bytes (50 × 16-byte aligned)
svc_lower_el_aarch64_entry:
    // EL1 syscall execution is cooperative: a timer IRQ must not save a
    // half-mutated RTOS object or switch frames in the middle of an SVC.
    msr daifset, #2
    sub sp, sp, #800

    stp x0,  x1,  [sp, #0]
    stp x2,  x3,  [sp, #16]
    stp x4,  x5,  [sp, #32]
    stp x6,  x7,  [sp, #48]
    stp x8,  x9,  [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    str x30,      [sp, #240]

    mrs x0, sp_el0
    mrs x1, elr_el1
    mrs x2, spsr_el1
    str x0,      [sp, #248]
    stp x1, x2,  [sp, #256]
    add x3, sp, #272
    stp q0,  q1,  [x3, #0]
    stp q2,  q3,  [x3, #32]
    stp q4,  q5,  [x3, #64]
    stp q6,  q7,  [x3, #96]
    stp q8,  q9,  [x3, #128]
    stp q10, q11, [x3, #160]
    stp q12, q13, [x3, #192]
    stp q14, q15, [x3, #224]
    stp q16, q17, [x3, #256]
    stp q18, q19, [x3, #288]
    stp q20, q21, [x3, #320]
    stp q22, q23, [x3, #352]
    stp q24, q25, [x3, #384]
    stp q26, q27, [x3, #416]
    stp q28, q29, [x3, #448]
    stp q30, q31, [x3, #480]
    mrs x0, fpcr
    mrs x1, fpsr
    add x3, sp, #784
    stp x0, x1, [x3]

    mov x0, sp
    bl svc_handler

    add x3, sp, #272
    ldp q0,  q1,  [x3, #0]
    ldp q2,  q3,  [x3, #32]
    ldp q4,  q5,  [x3, #64]
    ldp q6,  q7,  [x3, #96]
    ldp q8,  q9,  [x3, #128]
    ldp q10, q11, [x3, #160]
    ldp q12, q13, [x3, #192]
    ldp q14, q15, [x3, #224]
    ldp q16, q17, [x3, #256]
    ldp q18, q19, [x3, #288]
    ldp q20, q21, [x3, #320]
    ldp q22, q23, [x3, #352]
    ldp q24, q25, [x3, #384]
    ldp q26, q27, [x3, #416]
    ldp q28, q29, [x3, #448]
    ldp q30, q31, [x3, #480]
    add x3, sp, #784
    ldp x0, x1, [x3]
    msr fpcr, x0
    msr fpsr, x1
    ldr x0,      [sp, #248]
    ldp x1, x2,  [sp, #256]
    msr sp_el0,   x0
    msr elr_el1,  x1
    msr spsr_el1, x2

    ldp x0,  x1,  [sp, #0]
    ldp x2,  x3,  [sp, #16]
    ldp x4,  x5,  [sp, #32]
    ldp x6,  x7,  [sp, #48]
    ldp x8,  x9,  [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30,      [sp, #240]

    add sp, sp, #800
    eret

.ifdef EARLY_EXCEPTION_TRACE
// ── Stackless PL011 UART helpers for early exception diagnostics ─────────
// These are leaf functions that DO NOT touch sp at all — they spill no
// registers because callers explicitly track which registers each helper
// clobbers and re-load anything they need from EARLY_EXCEPTION_SCRATCH.
//
// Clobber contract (must match the comments in the diag prologue above):
//   __early_diag_putc:     in: w0 = byte to print.  Clobbers w0,x9,x10.
//   __early_diag_puthex64: in: x0 = u64 value.       Clobbers x0,x9,x10,x11,x12,x13.
//
// PL011 base = 0x09000000.  DR at +0x00, FR at +0x18, FR bit5 = TXFF.

.global __early_diag_putc
__early_diag_putc:
    movz    x9, #(EARLY_UART_BASE >> 16), lsl #16
.if SOC_RK3588
1:  ldr     w10, [x9, #0x14]        // 16550 LSR
    tbz     w10, #5, 1b             // wait UNTIL THRE (bit5) set (FIFO has room)
    strb    w0, [x9]                // THR (+0x00)
.else
1:  ldr     w10, [x9, #0x18]        // PL011 FR
    tbnz    w10, #5, 1b             // wait WHILE TXFF (bit5) set
    strb    w0, [x9]                // DR (+0x00)
.endif
    ret

.global __early_diag_puthex64
__early_diag_puthex64:
    mov     x11, x0                 // x11 = value (preserved across loop)
    mov     x12, #16                // x12 = digits remaining (16 nibbles)
    movz    x13, #(EARLY_UART_BASE >> 16), lsl #16   // x13 = debug UART base
.Lhex_loop:
    // Bring the top nibble into the low 4 bits via rotate-right-by-60
    // (== rotate-left-by-4).  After 16 iterations the value is rotated
    // back to its original position.
    ror     x11, x11, #60
    and     x9, x11, #0xf           // x9 = nibble value 0..15
    cmp     x9, #10
    b.ge    .Lhex_alpha
    add     w9, w9, #'0'
    b       .Lhex_emit
.Lhex_alpha:
    add     w9, w9, #('a' - 10)
.Lhex_emit:
    // Inline the UART write so we don't recurse without a stack.
    // (A bl __early_diag_putc would require LR-spilling; avoid it.)
.Lhex_wait:
.if SOC_RK3588
    ldr     w10, [x13, #0x14]       // 16550 LSR
    tbz     w10, #5, .Lhex_wait     // wait UNTIL THRE set
.else
    ldr     w10, [x13, #0x18]       // PL011 FR
    tbnz    w10, #5, .Lhex_wait     // wait WHILE TXFF set
.endif
    strb    w9, [x13]
    sub     x12, x12, #1
    cbnz    x12, .Lhex_loop
    ret
.endif

// ── IRQ handler: Lower EL AArch64 (offset 0x480) ─────────────────────────
// Same register save/restore as the current-EL IRQ entry but for EL0→EL1
// transitions.  Delegates to the same Rust IRQ handler.
irq_lower_el_aarch64_entry:
    sub sp, sp, #800

    stp x0,  x1,  [sp, #0]
    stp x2,  x3,  [sp, #16]
    stp x4,  x5,  [sp, #32]
    stp x6,  x7,  [sp, #48]
    stp x8,  x9,  [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    str x30,      [sp, #240]

    mrs x0, sp_el0
    mrs x1, elr_el1
    mrs x2, spsr_el1
    str x0,      [sp, #248]
    stp x1, x2,  [sp, #256]
    add x3, sp, #272
    stp q0,  q1,  [x3, #0]
    stp q2,  q3,  [x3, #32]
    stp q4,  q5,  [x3, #64]
    stp q6,  q7,  [x3, #96]
    stp q8,  q9,  [x3, #128]
    stp q10, q11, [x3, #160]
    stp q12, q13, [x3, #192]
    stp q14, q15, [x3, #224]
    stp q16, q17, [x3, #256]
    stp q18, q19, [x3, #288]
    stp q20, q21, [x3, #320]
    stp q22, q23, [x3, #352]
    stp q24, q25, [x3, #384]
    stp q26, q27, [x3, #416]
    stp q28, q29, [x3, #448]
    stp q30, q31, [x3, #480]
    mrs x0, fpcr
    mrs x1, fpsr
    add x3, sp, #784
    stp x0, x1, [x3]

    mov x0, sp
    bl irq_lower_el_aarch64_handler

    add x3, sp, #272
    ldp q0,  q1,  [x3, #0]
    ldp q2,  q3,  [x3, #32]
    ldp q4,  q5,  [x3, #64]
    ldp q6,  q7,  [x3, #96]
    ldp q8,  q9,  [x3, #128]
    ldp q10, q11, [x3, #160]
    ldp q12, q13, [x3, #192]
    ldp q14, q15, [x3, #224]
    ldp q16, q17, [x3, #256]
    ldp q18, q19, [x3, #288]
    ldp q20, q21, [x3, #320]
    ldp q22, q23, [x3, #352]
    ldp q24, q25, [x3, #384]
    ldp q26, q27, [x3, #416]
    ldp q28, q29, [x3, #448]
    ldp q30, q31, [x3, #480]
    add x3, sp, #784
    ldp x0, x1, [x3]
    msr fpcr, x0
    msr fpsr, x1
    ldr x0,      [sp, #248]
    ldp x1, x2,  [sp, #256]
    msr sp_el0,   x0
    msr elr_el1,  x1
    msr spsr_el1, x2

    ldp x0,  x1,  [sp, #0]
    ldp x2,  x3,  [sp, #16]
    ldp x4,  x5,  [sp, #32]
    ldp x6,  x7,  [sp, #48]
    ldp x8,  x9,  [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30,      [sp, #240]

    add sp, sp, #800
    eret


// Production EL0 launch/return trampoline. The kernel context layout is
// x19..x30, SP, x18, DAIF (15 u64 slots), matching process_launch.rs.
.global process_enter_el0
process_enter_el0:
    stp x19, x20, [x1, #0]
    stp x21, x22, [x1, #16]
    stp x23, x24, [x1, #32]
    stp x25, x26, [x1, #48]
    stp x27, x28, [x1, #64]
    stp x29, x30, [x1, #80]
    mov x2, sp
    str x2, [x1, #96]
    str x18, [x1, #104]
    mrs x2, daif
    str x2, [x1, #112]
    mov x3, x0
    ldr x0, [x3, #248]
    ldp x1, x2, [x3, #256]
    msr sp_el0, x0
    msr elr_el1, x1
    msr spsr_el1, x2
    add x4, x3, #272
    ldp q0,  q1,  [x4, #0]
    ldp q2,  q3,  [x4, #32]
    ldp q4,  q5,  [x4, #64]
    ldp q6,  q7,  [x4, #96]
    ldp q8,  q9,  [x4, #128]
    ldp q10, q11, [x4, #160]
    ldp q12, q13, [x4, #192]
    ldp q14, q15, [x4, #224]
    ldp q16, q17, [x4, #256]
    ldp q18, q19, [x4, #288]
    ldp q20, q21, [x4, #320]
    ldp q22, q23, [x4, #352]
    ldp q24, q25, [x4, #384]
    ldp q26, q27, [x4, #416]
    ldp q28, q29, [x4, #448]
    ldp q30, q31, [x4, #480]
    add x4, x3, #784
    ldp x0, x1, [x4]
    msr fpcr, x0
    msr fpsr, x1
    ldp x0,  x1,  [x3, #0]
    ldp x4,  x5,  [x3, #32]
    ldp x6,  x7,  [x3, #48]
    ldp x8,  x9,  [x3, #64]
    ldp x10, x11, [x3, #80]
    ldp x12, x13, [x3, #96]
    ldp x14, x15, [x3, #112]
    ldp x16, x17, [x3, #128]
    ldp x18, x19, [x3, #144]
    ldp x20, x21, [x3, #160]
    ldp x22, x23, [x3, #176]
    ldp x24, x25, [x3, #192]
    ldp x26, x27, [x3, #208]
    ldp x28, x29, [x3, #224]
    ldr x30, [x3, #240]
    ldp x2, x3, [x3, #16]
    eret

.global process_return_to_kernel
process_return_to_kernel:
    ldp x19, x20, [x0, #0]
    ldp x21, x22, [x0, #16]
    ldp x23, x24, [x0, #32]
    ldp x25, x26, [x0, #48]
    ldp x27, x28, [x0, #64]
    ldp x29, x30, [x0, #80]
    mov x1, x0
    ldr x2, [x1, #96]
    mov sp, x2
    ldr x18, [x1, #104]
    ldr x2, [x1, #112]
    msr daif, x2
    ret
