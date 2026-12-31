use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

const UART_TX_NO_OWNER: usize = usize::MAX;
const UART_TX_LOCK_SPIN_MAX: usize = 1_000_000;

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: UART FIFO-polling helper on the serial hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn dsb_sy() {
    // Safety: DSB SY system barrier, no memory operands — orders the UART MMIO write.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

// Debug UART base.  QEMU virt = PL011 (ARM PrimeCell) @ 0x0900_0000; RK3588 =
// DesignWare 16550 (UART2) @ 0xFEB5_0000 on Orange Pi 5B. THR/RBR/DR sit at +0x00 on both,
// so only the status-register polling (UART_STATUS + the helpers below) differs.
#[cfg(feature = "soc-rk3588")]
const PL011_BASE: usize = 0xFEB5_0000;
#[cfg(not(feature = "soc-rk3588"))]
const PL011_BASE: usize = 0x0900_0000;
const UART_DR: usize = 0x00;
const UART_IER_16550: usize = 0x04;
const UART_FCR_16550: usize = 0x08;
const UART_LCR_16550: usize = 0x0c;
const UART_MCR_16550: usize = 0x10;
const UART_IBRD: usize = 0x24;
const UART_FBRD: usize = 0x28;
const UART_LCRH: usize = 0x2c;
const UART_CR: usize = 0x30;
const UART_ICR: usize = 0x44;
const UART_SRR_16550: usize = 0x88;
const UART_FR: usize = 0x18;
const FR_TXFF: u32 = 1 << 5;
const FR_RXFE: u32 = 1 << 4;
/// PL011 FR.BUSY — set whenever the TX shifter is actively pushing bits
/// out on the wire OR there are unsent bytes in the TX FIFO. Used by
/// `flush_tx()` so callers can guarantee bytes have left the device
/// before relying on the host to have observed them.
const FR_BUSY: u32 = 1 << 3;
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;
const CR_RTSEN: u32 = 1 << 14;
const CR_CTSEN: u32 = 1 << 15;
const LCRH_FEN: u32 = 1 << 4;
const LCRH_WLEN_8BIT: u32 = 0b11 << 5;

// Status register + chip-specific TX/RX probes.  RK3588 16550: LSR @ 0x14 —
// THRE(bit5)=room to send, DR(bit0)=data ready, TEMT(bit6)=transmitter idle.
// PL011: FR @ 0x18 — TXFF(bit5)=full, RXFE(bit4)=empty, BUSY(bit3)=busy.
#[cfg(feature = "soc-rk3588")]
const UART_STATUS: usize = 0x14; // 16550 LSR
#[cfg(not(feature = "soc-rk3588"))]
const UART_STATUS: usize = UART_FR; // PL011 FR (0x18)

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: UART FIFO-polling helper on the serial hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn canonical_uart_base(base: usize) -> usize {
    if base == PL011_BASE {
        base
    } else {
        PL011_BASE
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: UART FIFO-polling helper on the serial hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn uart_tx_has_room(raw_base: usize) -> bool {
    let base = canonical_uart_base(raw_base);
    // Safety: base is the probed PL011/16550 MMIO window (canonical_uart_base); UART_STATUS is its flag/LSR register.
    let s = unsafe { core::ptr::read_volatile((base + UART_STATUS) as *const u32) };
    #[cfg(feature = "soc-rk3588")]
    {
        s & (1 << 5) != 0 // LSR.THRE: FIFO has room
    }
    #[cfg(not(feature = "soc-rk3588"))]
    {
        s & FR_TXFF == 0 // !FR.TXFF: not full
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: UART FIFO-polling helper on the serial hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn uart_rx_has_data(raw_base: usize) -> bool {
    let base = canonical_uart_base(raw_base);
    // Safety: base is the probed PL011/16550 MMIO window; UART_STATUS flag/LSR register.
    let s = unsafe { core::ptr::read_volatile((base + UART_STATUS) as *const u32) };
    #[cfg(feature = "soc-rk3588")]
    {
        s & 1 != 0 // LSR.DR: data ready
    }
    #[cfg(not(feature = "soc-rk3588"))]
    {
        s & FR_RXFE == 0 // !FR.RXFE: not empty
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: UART FIFO-polling helper on the serial hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn uart_tx_idle(raw_base: usize) -> bool {
    let base = canonical_uart_base(raw_base);
    // Safety: base is the probed PL011/16550 MMIO window; UART_STATUS flag/LSR register.
    let s = unsafe { core::ptr::read_volatile((base + UART_STATUS) as *const u32) };
    #[cfg(feature = "soc-rk3588")]
    {
        s & (1 << 6) != 0 // LSR.TEMT: transmitter fully drained
    }
    #[cfg(not(feature = "soc-rk3588"))]
    {
        s & (FR_TXFF | FR_BUSY) == 0
    }
}

static UART_INITIALIZED: AtomicBool = AtomicBool::new(false);
static UART_TX_LOCK: AtomicBool = AtomicBool::new(false);
static UART_TX_OWNER: AtomicUsize = AtomicUsize::new(UART_TX_NO_OWNER);
static UART_TX_RECURSION: AtomicUsize = AtomicUsize::new(0);
static UART_RX_COUNTER: AtomicU32 = AtomicU32::new(0);
/// Set on the first RX byte; consumed once by `take_first_rx_pending` so the
/// CLI can log "uart rx active" through `kernel::logging` instead of printing
/// into the operator's prompt line (2026-10-16).
static UART_RX_FIRST_PENDING: AtomicBool = AtomicBool::new(false);
static UART_RX_FIRST_SEEN: AtomicBool = AtomicBool::new(false);

/// Returns true exactly once, after the first RX byte has been received.
pub fn take_first_rx_pending() -> bool {
    UART_RX_FIRST_PENDING.swap(false, Ordering::AcqRel)
}
/// DAIF saved by the outermost `lock_tx` acquirer on the owning core, restored
/// by the matching outermost `unlock_tx`. Masking interrupts for the TX
/// critical section keeps the lock-hold time bounded (a few MMIO stores) so a
/// holder cannot be preempted mid-write — which is what let the 1M-spin
/// force-unlock fire and garble output under multi-core contention. Only the
/// outermost (non-re-entrant) acquire writes this; re-entrant acquires leave
/// it alone.
static UART_TX_SAVED_DAIF: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Set to the core id of a core that has taken a fatal trap and is printing its
/// diagnostic dump.  While this is not [`UART_TX_NO_OWNER`], every *other* core
/// blocks in `lock_tx` (politely spinning, NOT force-breaking the TX lock) so it
/// cannot interleave bytes into the dump.  Without this gate, the `lock_tx`
/// force-break recovery lets a surviving core steal the UART mid-dump and shred
/// the trap output — which is exactly why a real secondary-core trap could only
/// be captured as unreadable interleaved garbage.  The owner releases the gate
/// via [`end_panic_uart`] when the dump completes so a surviving primary's CLI
/// can resume.
static PANIC_UART_OWNER: AtomicUsize = AtomicUsize::new(UART_TX_NO_OWNER);

/// Seize the UART for an exclusive, force-break-proof diagnostic dump.
///
/// Called at the very top of the fatal exception handler.  Records the calling
/// core as the panic owner, then claims the TX lock for it — first politely
/// (giving any in-flight writer a bounded grace period to finish its line so
/// the dump header isn't smudged), then by force if the holder is wedged.
/// After this returns the owner's `write*` calls pass straight through (the
/// re-entrant owner path in `lock_tx`) while every other core blocks until
/// [`end_panic_uart`].  Concurrent panics serialize: only one owner at a time.
pub fn begin_panic_uart() {
    let core_id = crate::arch::aarch64::get_core_id() as usize;
    loop {
        match PANIC_UART_OWNER.compare_exchange(
            UART_TX_NO_OWNER,
            core_id,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(existing) if existing == core_id => break,
            Err(_) => core::hint::spin_loop(),
        }
    }
    // Graceful-first: let an in-flight writer release the lock (bounded) before
    // force-claiming, mirroring Linux's "normal IPI then NMI" two-phase stop.
    let mut spins = 0usize;
    while UART_TX_LOCK.load(Ordering::Acquire) && UART_TX_OWNER.load(Ordering::Acquire) != core_id {
        core::hint::spin_loop();
        spins = spins.wrapping_add(1);
        if spins >= 200_000 {
            break;
        }
    }
    UART_TX_OWNER.store(core_id, Ordering::Release);
    UART_TX_RECURSION.store(1, Ordering::Release);
    UART_TX_LOCK.store(true, Ordering::Release);
}

/// Release the panic-UART gate after a diagnostic dump completes so a surviving
/// core (e.g. the primary's CLI, when a secondary trapped non-fatally for the
/// system as a whole) can resume normal console output.
pub fn end_panic_uart() {
    UART_TX_RECURSION.store(0, Ordering::Release);
    UART_TX_OWNER.store(UART_TX_NO_OWNER, Ordering::Release);
    UART_TX_LOCK.store(false, Ordering::Release);
    PANIC_UART_OWNER.store(UART_TX_NO_OWNER, Ordering::Release);
}
/// Monotonic count of TX byte-write attempts. The CLI poll loop snapshots
/// this every time it draws the prompt; if it changes between draws,
/// something printed behind the prompt's back (boot logs from background
/// init paths, async device events, etc.) and the CLI redraws the prompt
/// so the user always sees an interactive cursor at the end of output
/// without having to press Enter to refresh.
static UART_TX_COUNTER: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[inline]
pub fn tx_counter() -> u32 {
    UART_TX_COUNTER.load(Ordering::Relaxed)
}

/// Bytes `write_byte_raw` gave up on because the TX FIFO never showed room
/// within its spin budget (2026-11-19).  Board that week: replies whose
/// captured bytes were identical run to run (`llm soak`: same) arrived on
/// the terminal with words missing or as garbage.  A non-zero count here
/// convicts this driver's bounded wait; zero points at the line or the
/// receiving side.  Shown by `llm soak`.
static UART_TX_DROPS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[inline]
pub fn tx_drops() -> u32 {
    UART_TX_DROPS.load(Ordering::Relaxed)
}

#[inline]
pub fn rx_counter() -> u32 {
    UART_RX_COUNTER.load(Ordering::Relaxed)
}

// ── UART output intercept (used by sshd to capture CLI output) ─────────────────
const INTERCEPT_SIZE: usize = 8192;
static INTERCEPT_ACTIVE: AtomicBool = AtomicBool::new(false);
static INTERCEPT_LEN: AtomicUsize = AtomicUsize::new(0);
static mut INTERCEPT_BUF: [u8; INTERCEPT_SIZE] = [0; INTERCEPT_SIZE];
static INTERCEPT_OVERFLOW: AtomicBool = AtomicBool::new(false);

/// Start capturing all `write_byte` output into an internal buffer instead of
/// writing to the UART hardware.  Resets the buffer each call.
pub fn intercept_begin() {
    INTERCEPT_LEN.store(0, Ordering::Relaxed);
    INTERCEPT_OVERFLOW.store(false, Ordering::Relaxed);
    INTERCEPT_ACTIVE.store(true, Ordering::Release);
}

/// Stop capturing.  Returns a reference to the bytes captured since the last
/// `intercept_begin()`.  Valid until the next `intercept_begin()` call.
pub fn intercept_end() -> &'static [u8] {
    INTERCEPT_ACTIVE.store(false, Ordering::Release);
    let mut len = INTERCEPT_LEN.load(Ordering::Relaxed);
    // Safety: single-threaded cooperative kernel; no interrupt or other task accesses
    // INTERCEPT_BUF concurrently. `len` is bounded by INTERCEPT_SIZE, which is the
    // allocated array length, so the slice is always in-bounds.
    unsafe {
        // A line that reached the buffer in pieces is masked here, whole
        // (2026-12-30; `write_line` / `write` mask what comes in one call).
        let buf = &mut *core::ptr::addr_of_mut!(INTERCEPT_BUF);
        if let Some(m) = crate::kernel::console_line::mask_wifi_password(&buf[..len]) {
            len = m.len().min(INTERCEPT_SIZE);
            buf[..len].copy_from_slice(&m[..len]);
            INTERCEPT_LEN.store(len, Ordering::Relaxed);
        }
        &buf[..len]
    }
}

/// Returns `true` if bytes were silently dropped since the last [`intercept_begin`]
/// call because the intercept buffer was full.
pub fn intercept_overflowed() -> bool {
    INTERCEPT_OVERFLOW.load(Ordering::Relaxed)
}

/// Returns `true` if the UART intercept is currently active.
pub fn is_intercept_active() -> bool {
    INTERCEPT_ACTIVE.load(Ordering::Relaxed)
}

/// Nested-capture support: the intercept buffer is a single global, so it
/// cannot be re-armed (`intercept_begin`/`intercept_end`) by a caller that
/// runs underneath an already-active outer intercept (e.g. `dag run`
/// invoked from an SSH exec channel, the console tool-call path, or the
/// agent-os-cmd python bridge — all of which intercept the whole
/// sub-command's output themselves). Doing so would wipe the outer
/// capture's buffered bytes and then deactivate capture out from under it.
/// These two functions let a nested reader observe only the bytes
/// produced since a mark point, without touching `INTERCEPT_ACTIVE` or
/// resetting the buffer, so the outer intercept stays intact.
///
/// Returns the current captured length if the intercept is active
/// (usable as a delta marker for `intercept_slice_since`), else `0`.
pub fn intercept_mark() -> usize {
    if INTERCEPT_ACTIVE.load(Ordering::Relaxed) {
        INTERCEPT_LEN.load(Ordering::Relaxed)
    } else {
        0
    }
}

/// Returns the bytes captured since `mark` (as returned by
/// [`intercept_mark`]), leaving the intercept active and its buffer
/// intact. Valid until the next `intercept_begin()` call. If the
/// intercept is not active, or `mark` is out of range (e.g. the buffer
/// wrapped/overflowed between the mark and this call), returns an empty
/// slice rather than panicking.
pub fn intercept_slice_since(mark: usize) -> &'static [u8] {
    if !INTERCEPT_ACTIVE.load(Ordering::Relaxed) {
        return &[];
    }
    let mut len = INTERCEPT_LEN.load(Ordering::Relaxed);
    if mark > len || len > INTERCEPT_SIZE {
        return &[];
    }
    // Safety: single-threaded cooperative kernel; no interrupt or other task accesses
    // INTERCEPT_BUF concurrently. `mark` and `len` are both bounded by INTERCEPT_SIZE
    // (checked above), so the slice is always in-bounds.
    unsafe {
        // Masked like `intercept_end`: one rule for every reader.
        let buf = &mut *core::ptr::addr_of_mut!(INTERCEPT_BUF);
        if let Some(m) = crate::kernel::console_line::mask_wifi_password(&buf[mark..len]) {
            len = (mark + m.len()).min(INTERCEPT_SIZE);
            buf[mark..len].copy_from_slice(&m[..len - mark]);
            INTERCEPT_LEN.store(len, Ordering::Relaxed);
        }
        &buf[mark..len]
    }
}

/// Drop everything captured since `mark` (from [`intercept_mark`]) while the
/// intercept stays active.  A console pipeline running under an outer capture
/// (SSH exec, agent bridge) uses this to replace a command's raw output with
/// its filtered form.
pub fn intercept_truncate(mark: usize) {
    if INTERCEPT_ACTIVE.load(Ordering::Relaxed) && mark <= INTERCEPT_LEN.load(Ordering::Relaxed) {
        INTERCEPT_LEN.store(mark, Ordering::Relaxed);
    }
}

/// If the intercept was left active by a bug (e.g. an SSH session that failed to
/// call `intercept_end()`), clear it so that subsequent UART writes reach hardware.
/// Returns `true` if a stuck intercept was detected and cleared.
/// Only call this from code that is provably outside any legitimate intercept block
/// (i.e. the local CLI poll path, never from within sshd command execution).
pub fn reset_intercept_if_active() -> bool {
    if INTERCEPT_ACTIVE.load(Ordering::Relaxed) {
        INTERCEPT_ACTIVE.store(false, Ordering::Release);
        INTERCEPT_LEN.store(0, Ordering::Relaxed);
        true
    } else {
        false
    }
}

/// Fast non-blocking RX readiness probe for hot scheduler paths.
/// Returns true when at least one byte is available in the UART RX FIFO.
pub fn rx_ready() -> bool {
    dsb_sy();
    uart_rx_has_data(PL011_BASE)
}

/// Mirror bytes that actually reached the local console into the persistent
/// console tee (`kernel::console_log`, LOG-001 / SOC 2 CC7.2). Skipped while
/// the intercept buffer owns the output — those bytes are SSH/capture-bound
/// and never appear on the local console; SSH sessions are covered by the
/// CLI dispatch audit hook instead. `write_byte` is deliberately NOT teed:
/// it is the keystroke-echo path, and typed input (passwords!) must not
/// reach persistent storage.
fn tee_console(bytes: &[u8]) {
    if INTERCEPT_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    crate::kernel::console_log::tee(bytes);
}

pub struct Uart {
    base: usize,
}

impl Uart {
    pub fn new() -> Self {
        let uart = Self { base: PL011_BASE };
        uart.ensure_initialized();
        uart
    }

    /// A Uart instance intended for use when UART intercept is active.
    /// Output is redirected to the intercept buffer; nothing goes to hardware.
    pub fn new_noop() -> Self {
        Self { base: PL011_BASE }
    }

    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: UART FIFO-polling helper on the serial hot path.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn recover_base(&mut self) -> usize {
        let base = canonical_uart_base(self.base);
        if self.base != base {
            self.base = base;
        }
        base
    }

    fn reg32(&self, offset: usize) -> *mut u32 {
        (canonical_uart_base(self.base) + offset) as *mut u32
    }

    fn ensure_initialized(&self) {
        if UART_INITIALIZED.load(Ordering::Acquire) {
            return;
        }

        // RK3588 UART2 is DesignWare 16550-compatible. Program it explicitly
        // instead of assuming U-Boot left RX/FIFO usable; TX-only inheritance
        // can leave the CLI prompt visible but unable to receive typed bytes.
        #[cfg(feature = "soc-rk3588")]
        unsafe {
            let base = canonical_uart_base(self.base);
            ((base + UART_SRR_16550) as *mut u32).write_volatile(0b111); // UART + RX/TX FIFO reset
            ((base + UART_IER_16550) as *mut u32).write_volatile(0);
            ((base + UART_MCR_16550) as *mut u32).write_volatile(0x03); // DTR | RTS
            ((base + UART_FCR_16550) as *mut u32).write_volatile(0x07); // FIFO enable + clear RX/TX
            ((base + UART_LCR_16550) as *mut u32).write_volatile(0x83); // 8N1 + DLAB
            ((base + UART_DR) as *mut u32).write_volatile(1); // DLL: 24MHz/(16*1)=1.5Mbaud
            ((base + UART_IER_16550) as *mut u32).write_volatile(0); // DLH
            ((base + UART_LCR_16550) as *mut u32).write_volatile(0x03); // 8N1, DLAB=0
            UART_INITIALIZED.store(true, Ordering::Release);
            return;
        }

        #[cfg(not(feature = "soc-rk3588"))]
        {
            // On QEMU virt the PL011 is typically pre-initialized by firmware. If the
            // UART is already enabled, preserve that state and avoid touching the line
            // control / baud registers at all.
            //
            // IMPORTANT: Do NOT write CR=0 (full UART disable) on QEMU — the PL011
            // emulation does not properly restore the RX path after a full
            // disable/re-enable cycle, leaving the flag register (FR) corrupted
            // (RXFE stuck low → read_byte_nonblocking reads garbage forever).
            //
            // Likewise, rewriting LCRH while the firmware-configured UART is already
            // active has proven enough to poison RX on the QEMU virt path.  Only do
            // the explicit setup when the UART is genuinely disabled.
            // Safety: self.reg32(UART_CR) is this UART's control register (PL011 TRM) — read before the enable rewrite.
            let cr = unsafe { self.reg32(UART_CR).read_volatile() };
            let enabled_mask = CR_UARTEN | CR_TXE | CR_RXE;
            if cr & enabled_mask == enabled_mask {
                let desired_cr = (cr | enabled_mask) & !(CR_RTSEN | CR_CTSEN);
                if desired_cr != cr {
                    // Safety: same PL011 window; CR rewrite + ICR interrupt-clear per the TRM.
                    unsafe {
                        self.reg32(UART_CR).write_volatile(desired_cr);
                        self.reg32(UART_ICR).write_volatile(0x07ff);
                    }
                }
                UART_INITIALIZED.store(true, Ordering::Release);
                return;
            }

            #[cfg(not(feature = "qemu_skip_uart_init"))]
            // Safety: same PL011 window — the full reset/enable sequence below per the TRM.
            unsafe {
                self.reg32(UART_ICR).write_volatile(0x07ff);
                self.reg32(UART_IBRD).write_volatile(13);
                self.reg32(UART_FBRD).write_volatile(1);
                self.reg32(UART_LCRH)
                    .write_volatile(LCRH_FEN | LCRH_WLEN_8BIT);
                self.reg32(UART_CR)
                    .write_volatile((cr | CR_UARTEN | CR_TXE | CR_RXE) & !(CR_RTSEN | CR_CTSEN));

                // Drain any spurious bytes from the RX FIFO left over from
                // the reconfiguration.
                for _ in 0..32 {
                    if self.reg32(UART_FR).read_volatile() & FR_RXFE != 0 {
                        break;
                    }
                    let _ = self.reg32(UART_DR).read_volatile();
                }
            }

            UART_INITIALIZED.store(true, Ordering::Release);
        } // end PL011 (QEMU virt) init
    }

    // 2026-10-29 (IEC 62304 §5.5.2): &self is kept on the signature even
    // though the body only uses it for the recursive re-entry — the panic-gate
    // protocol above reads better as a method pair (lock/unlock) and callers
    // already hold a &Uart.
    #[allow(clippy::self_only_used_in_recursion)]
    fn lock_tx(&self) {
        let core_id = crate::arch::aarch64::get_core_id() as usize;
        // Panic gate: while a faulting core holds the UART for its diagnostic
        // dump, every other core blocks here (politely, never force-breaking)
        // so it cannot interleave bytes into the dump.  The panic owner falls
        // straight through to its re-entrant owner path below.
        loop {
            let panic_owner = PANIC_UART_OWNER.load(Ordering::Acquire);
            if panic_owner == UART_TX_NO_OWNER || panic_owner == core_id {
                break;
            }
            core::hint::spin_loop();
        }
        if UART_TX_OWNER.load(Ordering::Acquire) == core_id {
            UART_TX_RECURSION.fetch_add(1, Ordering::Relaxed);
            return;
        }

        // IRQ-safe: mask interrupts before contending for the lock so that once
        // we own it we cannot be preempted mid-write. Saved DAIF is published
        // after we win the lock (below) and restored by the outermost unlock.
        let saved_daif = crate::arch::aarch64::save_and_disable_interrupts();

        let mut spins = 0usize;
        while UART_TX_LOCK
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            // Use spin_loop() (YIELD hint) instead of WFE. Under QEMU TCG
            // thread=multi, WFE sleeps until the next timer tick (~5 ms,
            // potentially much longer under LLM load), so even a single
            // character echo can stall visibly if another core briefly holds
            // the TX lock. spin_loop() yields the host thread briefly without
            // sleeping, matching the fix already applied to the primary core's
            // idle loop in main.rs.
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);

            // Recovery path: if the lock appears wedged for too long, clear the
            // owner metadata and retry.  This favors UART liveness over perfectly
            // ordered logs in pathological fault/re-entry scenarios.
            // Never force-break while a panic dump owns the UART, or a core
            // that slipped past the gate above could steal the lock mid-dump.
            if spins >= UART_TX_LOCK_SPIN_MAX
                && PANIC_UART_OWNER.load(Ordering::Acquire) == UART_TX_NO_OWNER
            {
                UART_TX_RECURSION.store(0, Ordering::Release);
                UART_TX_OWNER.store(UART_TX_NO_OWNER, Ordering::Release);
                UART_TX_LOCK.store(false, Ordering::Release);
                spins = 0;
            }
        }

        UART_TX_OWNER.store(core_id, Ordering::Release);
        UART_TX_RECURSION.store(1, Ordering::Release);
        UART_TX_SAVED_DAIF.store(saved_daif, Ordering::Release);

        // Close the acquire race: a panic dump may have begun *after* we passed
        // the gate above but *before* we won the lock. If so, hand the bus over
        // instead of writing into its dump — release and re-enter (the gate then
        // blocks us until the dump finishes). Bounded re-entry depth (≤2): the
        // second entry parks at the gate and never reaches this point until the
        // panic owner clears.
        let po = PANIC_UART_OWNER.load(Ordering::Acquire);
        if po != UART_TX_NO_OWNER && po != core_id {
            UART_TX_RECURSION.store(0, Ordering::Release);
            UART_TX_OWNER.store(UART_TX_NO_OWNER, Ordering::Release);
            UART_TX_LOCK.store(false, Ordering::Release);
            // Hand the bus to the panic dump: restore our mask before re-entering
            // (the recursive acquire re-masks). Without this the saved DAIF would
            // leak and interrupts would stay masked after we eventually return.
            crate::arch::aarch64::restore_daif(saved_daif);
            self.lock_tx();
        }
    }

    // 2026-10-29 (IEC 62304 §5.5.2): tx-lock state lives in the global `UART_TX_OWNER`; the method shape keeps the lock API symmetric.
    #[allow(clippy::unused_self)]
    fn unlock_tx(&self) {
        let core_id = crate::arch::aarch64::get_core_id() as usize;
        if UART_TX_OWNER.load(Ordering::Acquire) != core_id {
            return;
        }

        let depth = UART_TX_RECURSION.load(Ordering::Relaxed);
        if depth > 1 {
            UART_TX_RECURSION.store(depth - 1, Ordering::Release);
            return;
        }

        let saved_daif = UART_TX_SAVED_DAIF.load(Ordering::Acquire);
        UART_TX_RECURSION.store(0, Ordering::Release);
        UART_TX_OWNER.store(UART_TX_NO_OWNER, Ordering::Release);
        UART_TX_LOCK.store(false, Ordering::Release);
        crate::arch::aarch64::restore_daif(saved_daif);
        // No SEV here: `lock_tx` waits on `spin_loop()`, never WFE
        // (see the deliberate "yield, do not WFE" comment in lock_tx),
        // so there is no parked vCPU to wake. Under HVF, `sev` is a
        // hypervisor-trapping instruction (~µs each), and at one
        // unlock per `uart.write()` / `write_line()` it added up:
        // every streamed-LLM token, every prompt redraw, every boot
        // log line paid a trap for nothing. Removing the SEV does
        // also save spurious wakes of WFE-parked workers and the
        // primary's idle WFI loop (which would observe an event,
        // wake, find nothing to do, and re-park).
    }

    fn write_byte_raw(&mut self, value: u8) {
        // Bounded TX-FIFO wait, structured to avoid the per-spin MMIO
        // trap cost under HVF. The previous implementation re-read FR
        // on every spin iteration; on HVF every PL011 FR read traps to
        // the hypervisor (~5 µs round-trip), so a 4096-iter budget
        // cost up to ~20 ms per byte under back-pressure. With
        // verbose boot logs that turned the boot-to-prompt and any
        // burst-writing hot path into a visible multi-second hang
        // while the FIFO drained 32 bytes at a time.
        //
        // New shape: read FR once, do a BATCH of cheap CPU spins,
        // re-read. We pay at most FIFO_DRAIN_FR_POLLS MMIO traps per
        // byte instead of FIFO_DRAIN_FR_POLLS × FIFO_DRAIN_SPIN_PER_POLL
        // of them.
        //
        // Budget shape (back-of-envelope on Apple Silicon / HVF):
        //   FIFO_DRAIN_SPIN_PER_POLL = 1024 cheap spins ≈ 0.5–1 µs of
        //     pure CPU spin between FR reads (long enough for the host
        //     I/O thread to drain a few bytes; short enough that we
        //     react quickly when drain completes).
        //   FIFO_DRAIN_FR_POLLS = 64 re-reads → at most ~64 × 5 µs
        //     traps + 64 × 1 µs CPU spin ≈ 400 µs total wait per byte.
        //   Cap chosen well below "freeze the vCPU" while leaving the
        //   QEMU I/O thread plenty of time to empty a completely-full
        //   32-byte FIFO. Beyond the budget we drop the byte (the old
        //   failure mode) so a wedged host PTY never freezes us.
        const FIFO_DRAIN_SPIN_PER_POLL: usize = 1024;

        const FIFO_DRAIN_FR_POLLS: usize = 64;

        // Cooperative panic yield: if a trap dump has seized the UART and this
        // core is NOT its owner, drop this byte immediately. This makes an
        // in-flight multi-byte writer yield within ONE byte — the begin_panic
        // grace window alone cannot cover a writer blocked on FIFO backpressure
        // (per-byte), which is what would otherwise let it interleave a few
        // bytes into the dump. Normal path: one relaxed-ish atomic load.
        let po = PANIC_UART_OWNER.load(Ordering::Acquire);
        if po != UART_TX_NO_OWNER && po != crate::arch::aarch64::get_core_id() as usize {
            return;
        }
        // Redirect into the intercept buffer when capture is active.
        if INTERCEPT_ACTIVE.load(Ordering::Relaxed) {
            let pos = INTERCEPT_LEN.load(Ordering::Relaxed);
            if pos < INTERCEPT_SIZE {
                // Safety: pos < INTERCEPT_SIZE bounds-checked above; the intercept buffer is written under the TX path's owner discipline.
                unsafe {
                    INTERCEPT_BUF[pos] = value;
                }
                INTERCEPT_LEN.store(pos + 1, Ordering::Relaxed);
            } else {
                INTERCEPT_OVERFLOW.store(true, Ordering::Relaxed);
            }
            return;
        }
        let base = self.recover_base();
        dsb_sy();
        let mut polls = 0usize;
        // 2026-11-19: on real RK3588 hardware the give-up point is a TIME,
        // not a spin count.  The spin budget above was sized for HVF traps;
        // on silicon its length follows the core clock, which this kernel
        // now raises from 816 to 1800 MHz at the first inference -- the
        // same count is less than half the wall time it was.  One byte
        // leaves the 1.5 Mbaud shifter every 6.7 us, so 2 ms (300 byte
        // times) only expires on a wedged UART.  QEMU keeps the count.
        #[cfg(feature = "soc-rk3588")]
        let give_up_at = crate::arch::aarch64::counter_value()
            .wrapping_add(crate::arch::aarch64::counter_frequency_hz() / 500);
        loop {
            if uart_tx_has_room(base) {
                break;
            }
            polls += 1;
            #[cfg(feature = "soc-rk3588")]
            let expired =
                (crate::arch::aarch64::counter_value().wrapping_sub(give_up_at) as i64) >= 0;
            #[cfg(not(feature = "soc-rk3588"))]
            let expired = polls >= FIFO_DRAIN_FR_POLLS;
            if expired {
                UART_TX_DROPS.fetch_add(1, Ordering::Relaxed);
                return;
            }
            #[cfg(feature = "soc-rk3588")]
            core::hint::spin_loop();
            #[cfg(not(feature = "soc-rk3588"))]
            for _ in 0..FIFO_DRAIN_SPIN_PER_POLL {
                core::hint::spin_loop();
            }
        }
        let _ = polls;

        // Safety: base is the probed UART MMIO window; UART_DR is its data register (PL011 TRM).
        unsafe {
            ((base + UART_DR) as *mut u32).write_volatile(u32::from(value));
        }
        dsb_sy();
        UART_TX_COUNTER.fetch_add(1, Ordering::Relaxed);
    }

    fn write_bytes_raw(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_byte_raw(b);
        }
    }

    pub fn write_byte(&mut self, value: u8) {
        self.lock_tx();
        self.write_byte_raw(value);
        self.unlock_tx();
    }

    pub fn read_byte_nonblocking(&mut self) -> Option<u8> {
        self.ensure_initialized();

        // QEMU on Apple Silicon has previously exhibited stale device-visible state
        // until a full system barrier is issued before polling MMIO-backed input.
        dsb_sy();
        // Probe RX readiness via the chip-specific status reg (PL011 FR.RXFE /
        // 16550 LSR.DR).  Re-sample once after a barrier so a byte arriving
        // between polls (empty→non-empty) is not missed.
        if !uart_rx_has_data(self.base) {
            dsb_sy();
            if !uart_rx_has_data(self.base) {
                return None;
            }
        }

        // Safety: `self.base` is the PL011 MMIO base; UART_DR is within the register map;
        // single-threaded cooperative kernel prevents concurrent access.
        let value = unsafe { self.reg32(UART_DR).read_volatile() };
        dsb_sy();
        UART_RX_COUNTER.fetch_add(1, Ordering::Relaxed);
        // 2026-10-16: the one-shot "uart rx active" notice used to be written
        // straight to the console, landing in the operator's prompt line on the
        // first keystroke (5B). It is now deferred to the kernel log.
        #[cfg(feature = "soc-rk3588")]
        if !UART_RX_FIRST_SEEN.swap(true, Ordering::AcqRel) {
            UART_RX_FIRST_PENDING.store(true, Ordering::Release);
        }
        Some((value & 0xff) as u8)
    }

    /// Drain and discard all bytes currently in the RX FIFO.
    ///
    /// Called before replaying deferred input after a command completes so
    /// that any UART TX bytes that looped back into the RX FIFO (a known
    /// side-effect of `-serial stdio` / socket-bridge paths on some host
    /// configurations) are discarded rather than re-executed as commands.
    pub fn drain_rx(&mut self) {
        self.ensure_initialized();
        // Keep this generous: command output can loop back into RX in large
        // bursts on some host/QEMU serial paths. A small cap (256) leaves a
        // backlog that the CLI consumes slowly (poll budget is 32 bytes),
        // which feels like multi-second prompt-return lag.
        for _ in 0..8192 {
            if self.read_byte_nonblocking().is_none() {
                break;
            }
        }
    }

    pub fn write_line(&mut self, msg: &str) {
        // A Wi-Fi password in a plan or step line is never shown, logged
        // or captured (2026-12-30; `console_line::mask_wifi_password`).
        if let Some(masked) = crate::kernel::console_line::mask_wifi_password(msg.as_bytes()) {
            if let Ok(text) = core::str::from_utf8(&masked) {
                return self.write_line_as_is(text);
            }
        }
        self.write_line_as_is(msg);
    }

    fn write_line_as_is(&mut self, msg: &str) {
        self.lock_tx();
        self.write_bytes_raw(msg.as_bytes());
        self.write_byte_raw(b'\r');
        self.write_byte_raw(b'\n');
        self.unlock_tx();
        tee_console(msg.as_bytes());
        tee_console(b"\n");
    }

    /// Input echo (the operator's own keystrokes redrawn by the line
    /// editor): goes to the wire but is NOT teed to `/var/log/console.log`.
    /// Review 2026-11-16: redraws on backspace/insert/Home/End went through
    /// `write`, the tee's line assembler glued them onto the next output
    /// line, and a typed password (`user ... --by`, `wifi configure`) landed
    /// in the persisted log unredacted.  Plain keystroke echo already uses
    /// the untee'd `write_byte`; this is the multi-byte equivalent.
    pub fn write_echo(&mut self, bytes: &[u8]) {
        self.lock_tx();
        self.write_bytes_raw(bytes);
        self.unlock_tx();
    }

    pub fn write(&mut self, bytes: &[u8]) {
        let masked = crate::kernel::console_line::mask_wifi_password(bytes);
        let bytes = masked.as_deref().unwrap_or(bytes);
        self.lock_tx();
        self.write_bytes_raw(bytes);
        self.unlock_tx();
        tee_console(bytes);
    }

    /// Block until the TX FIFO is fully drained AND the shifter is idle.
    /// Boot code calls this after printing the interactive banner+prompt
    /// so QEMU has definitively observed every byte before the primary
    /// core parks in WFI — otherwise on HVF the FIFO contents can sit
    /// unflushed until the next vCPU wakeup, making the boot look like
    /// it stops one screen short of the prompt. Bounded so a wedged host
    /// PTY can't freeze the kernel.
    pub fn flush_tx(&mut self) {
        // Same batched-spin shape as `write_byte_raw` — see the comment
        // there for the HVF MMIO-trap cost rationale. The budget here
        // is larger (this is a one-time boot drain, not a per-byte
        // hot path) but still finite so a wedged host PTY can't freeze
        // the kernel. Worst case ≈ 4096 × (5 µs trap + 1 µs spin) ≈
        // 25 ms, which is imperceptible at boot but bounded.
        const FLUSH_SPIN_PER_POLL: usize = 1024;
        const FLUSH_FR_POLLS: usize = 4096;
        let base = self.recover_base();
        dsb_sy();
        let mut polls = 0usize;
        loop {
            if uart_tx_idle(base) {
                break;
            }
            polls += 1;
            if polls >= FLUSH_FR_POLLS {
                break;
            }
            for _ in 0..FLUSH_SPIN_PER_POLL {
                core::hint::spin_loop();
            }
        }
        dsb_sy();
    }

    pub fn write_hex_u64(&mut self, value: u64) {
        let hex_chars = b"0123456789ABCDEF";
        let mut buf = [0u8; 16];
        self.lock_tx();
        for i in (0..16).rev() {
            let nibble = ((value >> (i * 4)) & 0xF) as usize;
            let b = hex_chars[nibble];
            buf[15 - i] = b;
            self.write_byte_raw(b);
        }
        self.unlock_tx();
        // Teed like write/write_line so the persisted console transcript
        // keeps numbers, not just their labels (2026-10-23). The tee's line
        // assembler recombines these fragments into the surrounding line.
        tee_console(&buf);
    }

    pub fn write_dec(&mut self, mut value: u32) {
        if value == 0 {
            self.lock_tx();
            self.write_byte_raw(b'0');
            self.unlock_tx();
            tee_console(b"0");
            return;
        }
        let mut buffer = [0u8; 10];
        let mut idx = 0;
        while value > 0 {
            buffer[idx] = (value % 10) as u8 + b'0';
            value /= 10;
            idx += 1;
        }
        let digits = idx;
        self.lock_tx();
        while idx > 0 {
            idx -= 1;
            self.write_byte_raw(buffer[idx]);
        }
        self.unlock_tx();
        // See write_hex_u64: keep digits in the persisted transcript.
        let mut out = [0u8; 10];
        for i in 0..digits {
            out[i] = buffer[digits - 1 - i];
        }
        tee_console(&out[..digits]);
    }
}

impl core::fmt::Write for Uart {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        // 2026-10-16: `write!(uart, "...\n")` emitted a bare LF, so serial
        // terminals stair-stepped every line (mali bring-up on the 5B). Text
        // formatting translates a lone LF to CR LF; the raw `write` path stays
        // byte-exact for binary payloads.
        self.lock_tx();
        let mut prev = 0u8;
        for &b in s.as_bytes() {
            if b == b'\n' && prev != b'\r' {
                self.write_byte_raw(b'\r');
            }
            self.write_byte_raw(b);
            prev = b;
        }
        self.unlock_tx();
        Ok(())
    }
}
