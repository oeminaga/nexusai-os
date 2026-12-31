//! Pure fault-response policy (FAULT workstream, 2026-09-29).
//!
//! Every decision the fault path makes — how a reset reason is encoded into
//! the scratch word that survives a warm reset, how the next boot classifies
//! what happened, when a run of fault resets is a boot loop, when the
//! hardware watchdog may be petted, when a cross-core job is dead — is plain
//! arithmetic here: NO MMIO, NO asm!, NO `crate::` imports, so
//! `tests/kernel_unit_tests.rs` mounts this exact file via `#[path]`.  The
//! hardware half lives in `kernel::fault` and `drivers::wdt`.
//!
//! Why: docs/OS_GAP_REVIEW_2026-09-29.md [core-kernel-03] (no defined fault
//! response), [platform-boot-time-power-06/v05] (panics spin forever; no
//! reset-cause evidence).  Risk control for `RISK_FILE_14971.md` H-03 measure 2
//! (watchdog + crash capture + reboot) and IEC 62304 §9 problem-resolution
//! evidence (UCF AVL-001).

/// Why the kernel reset.  Persisted BEFORE the reset (except `Watchdog`,
/// which the next boot infers from hardware evidence + the RUNNING marker).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetReason {
    /// Rust panic, including allocation failure (the stable `no_std` default
    /// alloc-error handler panics).
    Panic = 1,
    /// Fatal synchronous exception or `SError` on any core.
    FatalTrap = 2,
    /// Hardware watchdog expiry.
    Watchdog = 3,
    /// A critical supervised service was quarantined, or a cross-core job
    /// stalled past `PARALLEL_STALL_SECS`.
    SupervisorEscalation = 4,
    /// `reboot` from the console / SSH.
    Operator = 5,
    /// OTA rollback (C-FAULT consumer: OTA workstream).
    OtaRollback = 6,
    /// HIPAA provisioned-seed gate refused boot (safe hold, recorded so a
    /// later warm reset still explains itself).
    SeedGate = 7,
}

impl ResetReason {
    pub const fn code(self) -> u8 {
        self as u8
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Panic),
            2 => Some(Self::FatalTrap),
            3 => Some(Self::Watchdog),
            4 => Some(Self::SupervisorEscalation),
            5 => Some(Self::Operator),
            6 => Some(Self::OtaRollback),
            7 => Some(Self::SeedGate),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Panic => "panic",
            Self::FatalTrap => "fatal-trap",
            Self::Watchdog => "watchdog",
            Self::SupervisorEscalation => "supervisor-escalation",
            Self::Operator => "operator",
            Self::OtaRollback => "ota-rollback",
            Self::SeedGate => "seed-gate",
        }
    }

    /// Counts toward the boot-loop streak.
    pub const fn is_fault(self) -> bool {
        matches!(
            self,
            Self::Panic | Self::FatalTrap | Self::Watchdog | Self::SupervisorEscalation
        )
    }
}

/// Upper 16 bits of every scratch word we write ("NX").
pub const SCRATCH_MAGIC: u32 = 0x4E58;
/// State byte meaning "kernel booted and is running; no reason persisted".
pub const SCRATCH_RUNNING: u8 = 0xA5;

/// The 32-bit word that survives a warm reset (`PMU1GRF_OS_REG7` on RK3588,
/// `.noinit` everywhere): magic[31:16] | state[15:8] | fault streak[7:0].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScratchWord {
    /// `None` = RUNNING marker.
    pub reason: Option<ResetReason>,
    pub streak: u8,
}

impl ScratchWord {
    pub const fn running(streak: u8) -> Self {
        Self {
            reason: None,
            streak,
        }
    }

    pub const fn encode(self) -> u32 {
        let state = match self.reason {
            Some(r) => r.code(),
            None => SCRATCH_RUNNING,
        };
        (SCRATCH_MAGIC << 16) | ((state as u32) << 8) | self.streak as u32
    }

    pub const fn decode(word: u32) -> Option<Self> {
        if word >> 16 != SCRATCH_MAGIC {
            return None;
        }
        let state = ((word >> 8) & 0xFF) as u8;
        let streak = (word & 0xFF) as u8;
        if state == SCRATCH_RUNNING {
            return Some(Self {
                reason: None,
                streak,
            });
        }
        match ResetReason::from_code(state) {
            Some(r) => Some(Self {
                reason: Some(r),
                streak,
            }),
            None => None,
        }
    }
}

/// What the `SoC` itself says about the last reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HwResetEvidence {
    pub watchdog: bool,
    pub thermal: bool,
    pub soft_global: bool,
}

/// Decode RK3588 `CRU_GLB_RST_ST` (`0xFD7C_0000` + 0xC04; offset from Linux
/// drivers/clk/rockchip/clk.h `RK3588_GLB_RST_ST` and TF-A
/// plat/rockchip/rk3588/drivers/soc/soc.h `CRU_GLB_RST_ST`).  Bit meanings
/// follow U-Boot arch/arm/include/asm/arch-rockchip/cru.h (FST/SND global
/// soft reset = bits 0/1, TSADC = 2/3, WDT = 4/5).  That header is shared by
/// older Rockchip `SoCs` and is NOT RK3588-TRM-confirmed: board-verify (Board
/// batch A3/A5 print the raw value next to the decoded cause).
pub const fn decode_glb_rst_st(v: u32) -> HwResetEvidence {
    HwResetEvidence {
        watchdog: v & 0b11_0000 != 0,
        thermal: v & 0b1100 != 0,
        soft_global: v & 0b11 != 0,
    }
}

/// What the previous boot ended with, as this boot concludes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootCause {
    /// No valid scratch word and no hardware evidence.
    ColdPowerOn,
    /// A software-persisted reason, or a watchdog seen in hardware.
    Reset(ResetReason),
    /// RUNNING marker survived but nothing explains the reset (brown-out,
    /// external reset line, a BL31 panic's own soft reset).
    UnexpectedReset,
    /// TSADC over-temperature global reset.
    ThermalReset,
}

impl BootCause {
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::ColdPowerOn => 0,
            Self::Reset(r) => r.code(),
            Self::UnexpectedReset => 0x80,
            Self::ThermalReset => 0x81,
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            0x80 => Self::UnexpectedReset,
            0x81 => Self::ThermalReset,
            other => match ResetReason::from_code(other) {
                Some(r) => Self::Reset(r),
                None => Self::ColdPowerOn,
            },
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ColdPowerOn => "cold-power-on",
            Self::Reset(r) => r.as_str(),
            Self::UnexpectedReset => "unexpected-reset",
            Self::ThermalReset => "thermal-reset",
        }
    }

    pub const fn is_fault(self) -> bool {
        match self {
            Self::ColdPowerOn => false,
            Self::Reset(r) => r.is_fault(),
            Self::UnexpectedReset | Self::ThermalReset => true,
        }
    }
}

/// One plain line for a reset nothing explains (2026-12-31, 5 Plus on a
/// normal USB plug: reset loop at varying points of the model load, line
/// cut mid-print, no panic and no watchdog).  The kernel cannot measure
/// the input on these boards, so it can only say it afterwards; a supply
/// that drops far enough to lose the scratch word reads as a cold
/// power-on and gets no line.
pub const fn power_hint(cause: BootCause) -> Option<&'static str> {
    match cause {
        BootCause::UnexpectedReset => Some(
            "nexusai: the last boot was reset from outside the kernel (no panic, no watchdog). Most often the power supply: use the supply the board is rated for (Orange Pi 5 / 5 Plus: 5 V 4 A) and a short cable",
        ),
        _ => None,
    }
}

/// Classify the previous boot.  A software-persisted reason always wins:
/// the watchdog may legitimately expire while `safe_reset` is running.
pub fn classify_boot(scratch: Option<ScratchWord>, hw: HwResetEvidence) -> BootCause {
    match scratch {
        Some(ScratchWord {
            reason: Some(r), ..
        }) => BootCause::Reset(r),
        Some(ScratchWord { reason: None, .. }) => {
            if hw.watchdog {
                BootCause::Reset(ResetReason::Watchdog)
            } else if hw.thermal {
                BootCause::ThermalReset
            } else {
                BootCause::UnexpectedReset
            }
        }
        None => {
            if hw.watchdog {
                BootCause::Reset(ResetReason::Watchdog)
            } else if hw.thermal {
                BootCause::ThermalReset
            } else {
                BootCause::ColdPowerOn
            }
        }
    }
}

/// Consecutive fault resets at which the boot enters safe hold instead of
/// starting services again (Task 8; review platform-boot-time-power-19
/// "watchdog-reset with a boot-loop cap").
///
/// MUST stay above the skeleton's OTA probation tries (bootctl.rs
/// `TRIES_DEFAULT` = 3; pinned by `fault_policy_boot_loop_outlasts_ota_tries`).
/// At 3 (the original value) a candidate slot that faulted on all three
/// probation boots left streak=3, so the known-good slot the skeleton
/// rolled back to was parked in SAFE-HOLD with services off — the boot-loop
/// guard defeated OTA self-recovery (FAULT final review C1, 2026-09-30).
/// `TRIES_DEFAULT` + 2: the rollback boot runs; two more faults on the
/// known-good slot still converge to safe hold.
pub const BOOT_LOOP_LIMIT: u8 = 5;

pub fn next_streak(prev: Option<ScratchWord>, cause: BootCause) -> u8 {
    let prev_streak = match prev {
        Some(w) => w.streak,
        None => 0,
    };
    if cause.is_fault() {
        prev_streak.saturating_add(1)
    } else {
        0
    }
}

pub const fn boot_loop_tripped(streak: u8) -> bool {
    streak >= BOOT_LOOP_LIMIT
}

/// Streak to persist for a fault on THIS boot (FAULT final review I1).
/// Before `boot_init` has run, the live streak is still 0, so an early
/// fault would persist 0 forever and a deterministic early-boot failure
/// would reset in a loop without ever reaching safe hold.  Derive it the
/// way `boot_init` would have: classify the previous boot from the
/// persisted word + reset evidence and continue its streak.
pub fn streak_at_fault(
    boot_init_done: bool,
    live_streak: u8,
    prev: Option<ScratchWord>,
    hw: HwResetEvidence,
) -> u8 {
    if boot_init_done {
        live_streak
    } else {
        next_streak(prev, classify_boot(prev, hw))
    }
}

/// Why the kernel parks in a defined safe hold instead of resetting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldCause {
    /// HIPAA mode without a provisioned root seed: deterministic, a reset
    /// cannot fix it.
    SeedGate,
    /// `BOOT_LOOP_LIMIT` consecutive fault resets.
    BootLoop { last: BootCause, streak: u8 },
}

impl HoldCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SeedGate => "seed-gate",
            Self::BootLoop { .. } => "boot-loop",
        }
    }
}

// ── Reset record (.noinit detail, 128 bytes) ─────────────────────────────
pub const RECORD_BYTES: usize = 128;
pub const RECORD_MSG_BYTES: usize = 64;
pub const RECORD_CHECK_OFFSET: usize = 124;
/// "NXRR" little-endian.
pub const RECORD_MAGIC: u32 = 0x5252_584E;
pub const RECORD_VERSION: u16 = 1;

/// FNV-1a 32.  Integrity against torn writes and power-on garbage, not a
/// security MAC: the record carries no secret and is advisory evidence.
pub fn fnv1a32(bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Detail that rides along with the scratch word.  Layout (LE):
/// 0 magic u32 | 4 version u16 | 6 reason u8 | 7 core u8 | 8 esr u64 |
/// 16 elr u64 | 24 far u64 | 32 line u32 | 36 `file_hash` u32 | 40 `msg_len` u8 |
/// 41..105 msg | 105..124 zero | 124 fnv1a32(bytes[0..124]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetRecord {
    pub reason: ResetReason,
    pub core: u8,
    pub esr: u64,
    pub elr: u64,
    pub far: u64,
    pub line: u32,
    pub file_hash: u32,
    msg: [u8; RECORD_MSG_BYTES],
    msg_len: u8,
}

impl ResetRecord {
    pub const fn empty(reason: ResetReason) -> Self {
        Self {
            reason,
            core: 0,
            esr: 0,
            elr: 0,
            far: 0,
            line: 0,
            file_hash: 0,
            msg: [0; RECORD_MSG_BYTES],
            msg_len: 0,
        }
    }

    /// Store up to `RECORD_MSG_BYTES` of `text` (truncating, never failing).
    pub fn set_msg(&mut self, text: &[u8]) {
        let n = text.len().min(RECORD_MSG_BYTES);
        self.msg = [0; RECORD_MSG_BYTES];
        self.msg[..n].copy_from_slice(&text[..n]);
        self.msg_len = n as u8;
    }

    pub fn msg(&self) -> &[u8] {
        &self.msg[..self.msg_len as usize]
    }

    pub fn encode(&self) -> [u8; RECORD_BYTES] {
        let mut b = [0u8; RECORD_BYTES];
        b[0..4].copy_from_slice(&RECORD_MAGIC.to_le_bytes());
        b[4..6].copy_from_slice(&RECORD_VERSION.to_le_bytes());
        b[6] = self.reason.code();
        b[7] = self.core;
        b[8..16].copy_from_slice(&self.esr.to_le_bytes());
        b[16..24].copy_from_slice(&self.elr.to_le_bytes());
        b[24..32].copy_from_slice(&self.far.to_le_bytes());
        b[32..36].copy_from_slice(&self.line.to_le_bytes());
        b[36..40].copy_from_slice(&self.file_hash.to_le_bytes());
        b[40] = self.msg_len;
        b[41..41 + RECORD_MSG_BYTES].copy_from_slice(&self.msg);
        let sum = fnv1a32(&b[..RECORD_CHECK_OFFSET]);
        b[RECORD_CHECK_OFFSET..RECORD_BYTES].copy_from_slice(&sum.to_le_bytes());
        b
    }

    pub fn decode(b: &[u8; RECORD_BYTES]) -> Option<Self> {
        let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let u64_at = |o: usize| {
            let mut w = [0u8; 8];
            w.copy_from_slice(&b[o..o + 8]);
            u64::from_le_bytes(w)
        };
        if u32_at(0) != RECORD_MAGIC || u16::from_le_bytes([b[4], b[5]]) != RECORD_VERSION {
            return None;
        }
        if u32_at(RECORD_CHECK_OFFSET) != fnv1a32(&b[..RECORD_CHECK_OFFSET]) {
            return None;
        }
        let reason = ResetReason::from_code(b[6])?;
        let msg_len = b[40];
        if msg_len as usize > RECORD_MSG_BYTES {
            return None;
        }
        let mut msg = [0u8; RECORD_MSG_BYTES];
        msg.copy_from_slice(&b[41..41 + RECORD_MSG_BYTES]);
        Some(Self {
            reason,
            core: b[7],
            esr: u64_at(8),
            elr: u64_at(16),
            far: u64_at(24),
            line: u32_at(32),
            file_hash: u32_at(36),
            msg,
            msg_len,
        })
    }
}

// ── Watchdog policy (Task 2) ─────────────────────────────────────────────

/// Hardware watchdog timeout the kernel programs (RK3588: TOP 13 = 22.4 s;
/// QEMU i6300esb: two 10 s stages).
pub const WATCHDOG_TIMEOUT_MS: u32 = 20_000;
/// Longest a single main-loop iteration may take before the IRQ-side petter
/// stops petting.  Covers `llm open` of a 1.5B pack (~17 s at 70 MB/s),
/// inference (12-15 s) and OTA writes (~60 s).  Owner decision #3.
pub const MAIN_LOOP_STALL_SECS: u64 = 180;
/// Boot (kmain until the main loop) budget, incl. an LLM auto-load.
pub const BOOT_PHASE_MAX_SECS: u64 = 300;
/// Uptime after which the boot-loop streak is cleared.
pub const HEALTHY_UPTIME_SECS: u64 = 300;
/// At most one pet MMIO sequence per second from the 500 Hz timer IRQ.
pub const PET_INTERVAL_MS: u64 = 1_000;
/// A `parallel_for` waiting this long on live workers is a stalled core
/// (NPU AXI stall class, review drivers-hardware-v02): escalate.
pub const PARALLEL_STALL_SECS: u64 = 30;

/// Healthy-uptime streak clear (FAULT final review I2).  Evaluated from
/// the timer IRQ, not only the main loop: a foreground Python/GUI session
/// blocks the loop for days by design, and "being petted for
/// `HEALTHY_UPTIME_SECS`" is the proof of health either way.
pub fn healthy_clear_due(
    boot_phase: bool,
    decision: PetDecision,
    uptime_ticks: u64,
    freq_hz: u64,
) -> bool {
    !boot_phase
        && decision == PetDecision::Pet
        && freq_hz != 0
        && uptime_ticks >= HEALTHY_UPTIME_SECS.saturating_mul(freq_hz)
}

/// Who proved progress when the main loop could not (C-SVC mapping).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressSource {
    ServicePump = 1,
    PythonVmHook = 2,
    InferenceCallback = 3,
    GuiEventLoop = 4,
    /// A long, self-reporting operation outside the service pump: LLM pack
    /// load progress, OTA transfer (FAULT final review I3).
    LongOperation = 5,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PetDecision {
    Pet = 0,
    HoldMainLoopStalled = 1,
    HoldBootOverrun = 2,
    HoldResetInProgress = 3,
}

impl PetDecision {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::HoldMainLoopStalled,
            2 => Self::HoldBootOverrun,
            3 => Self::HoldResetInProgress,
            _ => Self::Pet,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pet => "pet",
            Self::HoldMainLoopStalled => "hold-main-loop-stalled",
            Self::HoldBootOverrun => "hold-boot-overrun",
            Self::HoldResetInProgress => "hold-reset-in-progress",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PetInputs {
    pub now: u64,
    pub freq_hz: u64,
    pub boot_phase: bool,
    pub boot_start: u64,
    pub last_main_loop: u64,
    pub last_checkpoint: Option<u64>,
    pub python_busy: bool,
    pub interim_python_ok: bool,
    pub reset_in_progress: bool,
    pub stall_secs: u64,
}

/// "Petted only from a verified-healthy heartbeat" (review core-kernel-03):
/// the IRQ-side petter asks this every second.  `saturating_sub` makes a
/// stamp that lies ahead of `now` count as fresh.
pub fn pet_decision(i: &PetInputs) -> PetDecision {
    if i.reset_in_progress {
        return PetDecision::HoldResetInProgress;
    }
    let window = |secs: u64| secs.saturating_mul(i.freq_hz);
    if i.boot_phase {
        if i.now.saturating_sub(i.boot_start) <= window(BOOT_PHASE_MAX_SECS) {
            return PetDecision::Pet;
        }
        // Past the budget: only a long boot step that keeps proving progress
        // (LLM auto-load of a large model reports load checkpoints) is still
        // petted; 300 s is the no-progress cap, not a hard boot deadline
        // (FAULT final review I3 — a model-size change must not turn every
        // boot into a watchdog reset and then a safe hold).
        if let Some(cp) = i.last_checkpoint {
            if i.now.saturating_sub(cp) <= window(i.stall_secs) {
                return PetDecision::Pet;
            }
        }
        return PetDecision::HoldBootOverrun;
    }
    let stall = window(i.stall_secs);
    if i.now.saturating_sub(i.last_main_loop) <= stall {
        return PetDecision::Pet;
    }
    if let Some(cp) = i.last_checkpoint {
        if i.now.saturating_sub(cp) <= stall {
            return PetDecision::Pet;
        }
    }
    if i.python_busy && i.interim_python_ok {
        return PetDecision::Pet;
    }
    PetDecision::HoldMainLoopStalled
}

/// i6300esb 1 kHz-scale tick: (1 << 15) * 30 ns (QEMU `hw/watchdog/wdt_i6300esb.c`
/// `i6300esb_restart_timer`).
pub const ESB_TICK_NS: u64 = 983_040;

pub fn esb_preload_for_stage_ms(ms: u32) -> u32 {
    let p = (u64::from(ms) * 1_000_000).div_ceil(ESB_TICK_NS);
    if p == 0 {
        1
    } else if p > 0xF_FFFF {
        0xF_FFFF
    } else {
        p as u32
    }
}

/// Total expiry time of the two-stage i6300esb with both stages = `preload`.
pub fn esb_total_ms(preload: u32) -> u32 {
    ((u64::from(preload) * ESB_TICK_NS * 2) / 1_000_000) as u32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerWait {
    Done,
    Wait,
    AbandonDeadWorkers,
    Stalled,
}

/// `parallel_for` tile wait (review reliability-resilience-10).
pub fn worker_wait_verdict(
    completed: usize,
    total: usize,
    dead_workers: usize,
    waited_ticks: u64,
    stall_ticks: u64,
) -> WorkerWait {
    if completed >= total {
        WorkerWait::Done
    } else if dead_workers > 0 {
        WorkerWait::AbandonDeadWorkers
    } else if waited_ticks >= stall_ticks {
        WorkerWait::Stalled
    } else {
        WorkerWait::Wait
    }
}

/// `in_flight` drain: each dead core can hold at most one claim forever.
pub fn drain_verdict(
    in_flight: usize,
    dead_workers: usize,
    waited_ticks: u64,
    stall_ticks: u64,
) -> WorkerWait {
    if in_flight <= dead_workers {
        WorkerWait::Done
    } else if waited_ticks >= stall_ticks {
        WorkerWait::Stalled
    } else {
        WorkerWait::Wait
    }
}

/// Fixed-capacity `core::fmt::Write` sink for the panic path: formatting a
/// `PanicInfo` into it never touches the heap, so a panic raised while the
/// allocator lock is held (or an allocation failure) cannot hang or recurse
/// in the formatter (review core-kernel-v03, APPX core-kernel-v04).
pub struct StackText<const N: usize> {
    buf: [u8; N],
    len: usize,
    truncated: bool,
}

impl<const N: usize> StackText<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
            truncated: false,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }
}

impl<const N: usize> core::fmt::Write for StackText<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let room = N - self.len;
        let take = s.len().min(room);
        self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        if take < s.len() {
            self.truncated = true;
        }
        Ok(())
    }
}
