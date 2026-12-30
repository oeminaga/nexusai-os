#![allow(static_mut_refs)]
// This is a bare-metal OS kernel that ships hardware support for many
// platforms simultaneously (RK3588, RPi, AM62x, WiFi, NPU, etc.).
// Most platform code is compiled unconditionally so the compiler can
// type-check it on every build, but only a subset is active for any
// given feature combination.  Suppress the resulting dead_code noise
// crate-wide; genuine logic errors are caught by the warnings below.
#![allow(dead_code, unused_variables, unused_mut, unused_imports)]
// On bare-metal targets (target_os = "none") the crate owns the entire runtime.
// On macOS/Linux host targets the standard prelude is available; these
// attributes would conflict with std.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

extern crate alloc;

mod arch;
// Per-board hardware tables generated from each board's DT (2026-12-16,
// tools/gen_board_desc.py; pure leaf, host-tested).
mod boards;
mod drivers;
mod kernel;

use core::panic::PanicInfo;
use core::sync::atomic::{AtomicU8, Ordering};

// Host-target stub: provides `_main` so the macOS linker is satisfied.
// The binary is never executed on the host; it only needs to link.
#[cfg(not(target_os = "none"))]
fn main() {}
use drivers::npu::NpuDevice;
use kernel::scheduler::TaskContext;

// ── getrandom hook for cryptography support ────────────────────────────────
/// Kernel getrandom hook backing the crypto stack.
///
/// # Safety
/// `dest` must be valid for `len` writable bytes (the customary C ABI
/// contract). Null pointers, zero lengths, and obviously-invalid low
/// virtual addresses are rejected before any write.
#[no_mangle]
pub unsafe extern "C" fn __getrandom_custom(dest: *mut u8, len: usize) -> u32 {
    if dest.is_null() || len == 0 {
        return 0;
    }
    let dest_addr = dest as usize;
    if dest_addr < 0x1000 {
        // Reject obviously-invalid low virtual addresses from foreign callers.
        return 1;
    }

    // Safety: the fn-level # Safety contract — dest names len writable
    // bytes (null/len/low-address rejected above).
    let buf = unsafe { core::slice::from_raw_parts_mut(dest, len) };
    // ENT (gap review 2026-09-29 security-crypto-trust-05/06): the getrandom
    // crate feeds RustCrypto/sunset key generation (SSH host key, x25519
    // kex), so it takes the fail-closed path — POST pass, healthy source,
    // hardware source in HIPAA halt mode — and reports a getrandom-0.2
    // custom error code otherwise.
    match kernel::rng::try_getrandom(buf) {
        Ok(()) => 0,
        Err(e) => kernel::rng::policy::getrandom_error_code(e),
    }
}

/// getrandom 0.4 stable custom backend used by the updated X25519/RSA stack.
/// It has the same fail-closed entropy policy as the 0.2 hook above.
#[no_mangle]
pub unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> Result<(), getrandom_04::Error> {
    if len == 0 {
        return Ok(());
    }
    if dest.is_null() || (dest as usize) < 0x1000 {
        return Err(getrandom_04::Error::new_custom(1));
    }
    let buf = unsafe { core::slice::from_raw_parts_mut(dest, len) };
    kernel::rng::try_getrandom(buf).map_err(|_| getrandom_04::Error::new_custom(1))
}

static mut SECONDARY_BOOT_FLAG: u8 = 0;
const NO_SERVICE_WORKER_CORE: u8 = u8::MAX;
static SERVICE_WORKER_CORE: AtomicU8 = AtomicU8::new(NO_SERVICE_WORKER_CORE);
const NO_AGENT_WORKER_CORE: u8 = u8::MAX;
static AGENT_WORKER_CORE: AtomicU8 = AtomicU8::new(NO_AGENT_WORKER_CORE);

/// SMP diagnostic: each secondary records its raw `MPIDR_EL1` here as it
/// enters `kmain_secondary` (indexed by an atomic counter, so entries never
/// collide even if `get_core_id()` returns the same value for all cores).
/// Dumped by the `smp` CLI verb so the board reports the ACTUAL affinity
/// layout + whether each core registered as an llm worker — resolving the
/// Aff0-vs-Aff1 core-id question with hardware truth instead of a guess.
pub static SECONDARY_MPIDR: [core::sync::atomic::AtomicU64; 8] = [
    core::sync::atomic::AtomicU64::new(u64::MAX),
    core::sync::atomic::AtomicU64::new(u64::MAX),
    core::sync::atomic::AtomicU64::new(u64::MAX),
    core::sync::atomic::AtomicU64::new(u64::MAX),
    core::sync::atomic::AtomicU64::new(u64::MAX),
    core::sync::atomic::AtomicU64::new(u64::MAX),
    core::sync::atomic::AtomicU64::new(u64::MAX),
    core::sync::atomic::AtomicU64::new(u64::MAX),
];
pub static SECONDARY_ENTER_COUNT: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: boot-core release handshake / pre-MMU probe.
#[allow(clippy::inline_always)]
#[inline(always)]
fn boot_sync_release_barrier() {
    // Safety: DMB system barrier, no memory operands (boot-core release handshake ordering).
    unsafe {
        core::arch::asm!("dmb ishst", options(nomem, nostack, preserves_flags));
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: boot-core release handshake / pre-MMU probe.
#[allow(clippy::inline_always)]
#[inline(always)]
fn boot_sync_acquire_barrier() {
    // Safety: DMB system barrier, no memory operands (boot-core acquire ordering).
    unsafe {
        core::arch::asm!("dmb ishld", options(nomem, nostack, preserves_flags));
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: boot-core release handshake / pre-MMU probe.
#[allow(clippy::inline_always)]
#[inline(always)]
fn secondary_boot_released() -> bool {
    // Safety: flag_ptr is the fixed boot-release flag address (shared with boot.S); ldrb read only.
    unsafe {
        let released: u32;
        core::arch::asm!(
            "ldrb {released:w}, [{flag_ptr}]",
            released = out(reg) released,
            flag_ptr = in(reg) core::ptr::addr_of!(SECONDARY_BOOT_FLAG),
            options(readonly, nostack, preserves_flags)
        );
        if released != 0 {
            boot_sync_acquire_barrier();
        }
        released != 0
    }
}

/// Bounded readiness handshake after releasing the secondaries (review
/// platform-boot-time-power-17).  500 ms is ~100x the observed bring-up.
fn report_smp_online(uart: &mut drivers::uart::Uart, started: u32) {
    let freq = arch::aarch64::counter_frequency_hz();
    let deadline = arch::aarch64::counter_value().saturating_add(freq / 2);
    let workers_expected = kernel::llm_workers::assigned_count() as u32;
    while arch::aarch64::counter_value() < deadline {
        let entered = SECONDARY_ENTER_COUNT.load(Ordering::Acquire) as u32;
        if entered >= started && kernel::llm_workers::worker_count() as u32 >= workers_expected {
            break;
        }
        core::hint::spin_loop();
    }
    let health = kernel::smp::SmpHealth {
        started,
        entered: SECONDARY_ENTER_COUNT.load(Ordering::Acquire) as u32,
        workers_expected,
        workers_online: kernel::llm_workers::worker_count() as u32,
    };
    // 2026-10-27 console-notices: the "smp online" summary routes through the
    // status-note gate (log-only by default); the DEGRADED line below stays
    // on UART unconditionally — it is the failure path.
    let mut line = [0u8; 96];
    let mut n = 0usize;
    push_bytes(&mut line, &mut n, b"nexusai: smp online entered=");
    n += fmt_dec(health.entered, &mut line[n..]);
    push_bytes(&mut line, &mut n, b"/");
    n += fmt_dec(health.started, &mut line[n..]);
    push_bytes(&mut line, &mut n, b" workers=");
    n += fmt_dec(health.workers_online, &mut line[n..]);
    push_bytes(&mut line, &mut n, b"/");
    n += fmt_dec(health.workers_expected, &mut line[n..]);
    if let Ok(text) = core::str::from_utf8(&line[..n]) {
        kernel::console_log::status_note(text);
    }
    if health.degraded() {
        uart.write_line("nexusai: smp DEGRADED — a core accepted PSCI CPU_ON but never reached Rust or never registered as an LLM worker; parallel paths use only the cores that did");
        kernel::logging::log_system(
            arch::aarch64::counter_value(),
            "smp-degraded",
            kernel::logging::LogOutcome::Failure,
            "secondary-not-online",
        );
    }
}

// SP1 §3.4: verified release/acquire ordering
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: boot-core release handshake / pre-MMU probe.
#[allow(clippy::inline_always)]
#[inline(always)]
fn release_secondary_boot() {
    // Safety: flag_ptr is the fixed boot-release flag address shared with boot.S; release barrier ran first.
    unsafe {
        boot_sync_release_barrier();
        core::arch::asm!(
            "strb {value:w}, [{flag_ptr}]",
            value = in(reg) 1u32,
            flag_ptr = in(reg) core::ptr::addr_of_mut!(SECONDARY_BOOT_FLAG),
            options(nostack, preserves_flags)
        );
    }
    boot_sync_release_barrier();
    arch::aarch64::signal_event();
}

// boot.S uses ELF-only section syntax; only include it on bare-metal targets.
//
// When the `early-exception-trace` feature is enabled we prepend a tiny
// global_asm! block that defines the GAS symbol `EARLY_EXCEPTION_TRACE`.
// boot.S guards its diagnostic prologue and PL011 helpers with
// `.ifdef EARLY_EXCEPTION_TRACE`, so feature-off builds emit byte-identical
// vectors to the pre-diagnostic kernel (zero runtime cost).
#[cfg(all(target_os = "none", feature = "early-exception-trace"))]
core::arch::global_asm!(".equ EARLY_EXCEPTION_TRACE, 1");
// Tell boot.S which SoC's debug UART to write its raw probes / TRAP dump to:
// RK3588 UART2 @ 0xFEB5_0000 vs QEMU virt PL011 @ 0x0900_0000.  The probe
// register offset (THR/DR = +0x00) is identical, so only the base differs.
#[cfg(all(target_os = "none", feature = "soc-rk3588"))]
core::arch::global_asm!(".equ SOC_RK3588, 1");
#[cfg(all(target_os = "none", not(feature = "soc-rk3588")))]
core::arch::global_asm!(".equ SOC_RK3588, 0");
#[cfg(target_os = "none")]
core::arch::global_asm!(include_str!("boot.S"));
#[cfg(all(target_os = "none", feature = "rtos-el0-test"))]
core::arch::global_asm!(include_str!("kernel/rtos_el0_test.S"));

const LOG_HEARTBEAT_PRIMARY_EVERY: u64 = 1024;
const LOG_HEARTBEAT_SECONDARY_EVERY: u64 = 2048;
const LOG_NPU_HEARTBEAT_EVERY: u64 = 2048;
const LOG_NPU_TELEMETRY_EVERY: u64 = 4096;
const LOG_LLM_HEARTBEAT_EVERY: u64 = 4096;
const LOG_AGENT_HEARTBEAT_EVERY: u64 = 4096;
const SERVICE_IO_LOG_FLUSH_EVERY: u64 = 4;
const SERVICE_IO_LOG_FLUSH_BUDGET: usize = 1;
const SERVICE_IO_LOG_IDLE_SECS: u64 = 2;
const ENABLE_RUNTIME_HEARTBEAT_LOGS: bool = false;
// Flip to `true` for production images (only failure paths print);
// keep `false` during bring-up so operators can see every module
// load and tell silence-from-fast-boot apart from silence-from-hang.
// Under qemu-hvf-smp specifically the silent stretch between TLS
// init and the shell prompt is many seconds (post-MMU storage init
// + scheduler bring-up); without the "loading module ..." lines it
// reads as "stuck there" when it's actually fine.
const QUIET_BOOT_LOGS: bool = false;
const ENABLE_BOOT_VIDEO_AUTOPLAY: bool = false;
const REAL_ONNX_MODEL_BYTES: &[u8] = include_bytes!("../assets/models/test_abs.onnx");
// Generated by build.rs (build_support::raw_demo_video) — see build.rs note 2026-09-29.
const RAW_VIDEO_DEMO_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/video_raw.bin"));

fn append_runtime_log_line(tick: u64, line: &str) {
    if arch::aarch64::get_core_id() != 0 {
        return;
    }
    kernel::logging::log_system(tick, line, kernel::logging::LogOutcome::Info, "scheduler");
}

/// N-2 (2026-11-26): the boot line for a mount that lost data.  Silent for
/// a clean mount, a blank device and a volatile volume.
fn report_fs_mount_outcome_line(uart: &mut drivers::uart::Uart) {
    use kernel::fs::{fs_error_name, mount_outcome, mount_stage_name, MountOutcome};
    match mount_outcome() {
        // Owner decision 2 (2026-11-26): the volume is NOT formatted; the
        // boot runs on the RAM store.  One unconditional line (not behind
        // console notices); the prompt repeats a short reminder.
        MountOutcome::Degraded(f) => {
            uart.write("nexusai: fs: MOUNT FAILED (".as_bytes());
            uart.write(mount_stage_name(f.stage).as_bytes());
            uart.write(": ".as_bytes());
            uart.write(fs_error_name(f.err).as_bytes());
            uart.write_line(if f.existing_volume() {
                ") - existing volume NOT formatted; PERSISTENCE OFF this boot (in-RAM store, changes lost at power-off; OTA refused). Resolve at the local console: `format fs CONFIRM` destroys the volume, or power off and remove the card for recovery"
            } else {
                ") - boot medium unreadable, NOT formatted; PERSISTENCE OFF this boot (in-RAM store, changes lost at power-off; OTA refused). Resolve at the local console: `format fs CONFIRM`, or power off and check the card"
            });
            // `fs salvage` (2026-11-27): where a committed prefix exists
            // (log-replay, migration), say that it can be read back first.
            if matches!(
                f.stage,
                kernel::fs::MountStage::LogReplay | kernel::fs::MountStage::Migration
            ) {
                uart.write_line(
                    "nexusai: fs: the intact part of the volume can be read back first, read-only: `fs salvage status`, then `fs salvage mount CONFIRM` (local console; nothing is written)",
                );
            }
            // degraded-review I-3 (2026-11-27): the first boot of a card
            // that carries data this image's key cannot open.
            if f.stage == kernel::fs::MountStage::ForeignOrRekeyed {
                uart.write_line(
                    "nexusai: fs: the EFS2 region holds data this image's key does not open (a volume from another build host's seed or a re-provisioned image, or a foreign filesystem). Nothing was written. To keep it, boot the image that wrote it, or image the card first; `format fs CONFIRM` starts a fresh volume and destroys it",
                );
            }
        }
        MountOutcome::MountedIncompleteCheckpoint => uart.write_line(
            "nexusai: fs: last log-wrap checkpoint did not finish (power cut or kill) - volume mounted, files may be missing or truncated",
        ),
        // degraded-review m-6 (2026-11-27): the boot medium itself failed.
        MountOutcome::Volatile if kernel::fs::persistence_degraded().is_some() => uart.write_line(
            "nexusai: fs: BOOT MEDIUM FAILED (medium-unavailable) - PERSISTENCE OFF this boot (in-RAM store, changes lost at power-off; OTA refused). Power off and check or replace the card",
        ),
        MountOutcome::RecoveredPreviousGeneration => uart.write_line(
            "nexusai: fs: last log-wrap checkpoint was cut before its first record - previous state recovered, only the operation that started it is lost",
        ),
        _ => {}
    }
    // Owner decision 1 (2026-11-26): the v5 -> v6 in-place migration
    // (metadata keystream fix, P-1).  Printed once, on the boot that did
    // it; counts only.
    if let Some(n) = kernel::fs::migration_report() {
        uart.write_line(&alloc::format!(
            "nexusai: fs: volume migrated in place from on-disk format 5 to {} ({} log records re-encrypted, every other metadata sector zeroed; no file changed)",
            kernel::fs::on_disk_format_version(),
            n
        ));
    }
    // R1 (2026-11-26): a v5 volume left v5 because this boot's image is not
    // confirmed yet.  Reason and counts only — no ids, no names.  Printed
    // on EVERY deferred boot (unconditional, security review): an unknown
    // boot state migrates after `DEFER_BOUND_BOOTS`; a trial that keeps
    // failing to confirm is called out after as many boots.
    if let Some((g, n)) = kernel::fs::migration_deferral() {
        let bound = kernel::fs::DEFER_BOUND_BOOTS;
        match g {
            kernel::fs::V6MigrationGate::DeferUnknown => uart.write_line(&alloc::format!(
                "nexusai: fs: on-disk format 5 kept, v6 migration deferred ({}, boot {n} of {bound}): the boot-control state is unknown; it migrates after {bound} such boots in a row",
                g.reason()
            )),
            _ => uart.write_line(&alloc::format!(
                "nexusai: fs: on-disk format 5 kept, v6 migration deferred ({}, boot {n}): the previous slot's kernel must still mount this volume; it migrates on the first boot after this slot is confirmed",
                g.reason()
            )),
        }
        if g == kernel::fs::V6MigrationGate::DeferProbation && n >= bound {
            uart.write_line(&alloc::format!(
                "nexusai: fs: WARNING the OTA trial slot has not confirmed for {n} boots - the volume stays v5 (metadata leak) until it does; check `ota probation`, confirm or roll back the slot"
            ));
        }
    }
    // Gate review M-4 (2026-11-27): the count is what bounds the deferral;
    // a count that did not land is said, every such boot.
    if kernel::fs::migration_count_write_failed() {
        uart.write_line(
            "nexusai: fs: WARNING the deferred-migration boot count was not written (superblock write failed) - the bound cannot advance",
        );
    }
    if kernel::fs::migration_after_unknown_bound() {
        uart.write_line(&alloc::format!(
            "nexusai: fs: boot-control state unknown for {} boots - migrating to v6 now",
            kernel::fs::DEFER_BOUND_BOOTS
        ));
    }
    // efs2-followup-review F-1/F-4 (2026-11-26): directories an older
    // kernel let `mv` detach from the root are re-attached.  Counts and
    // inode ids ONLY: names can be PHI and this line is tee'd to the
    // persisted console.log (`fs acl set ro /lost+found/`, then `ls`, shows
    // them to the operator).
    let d = kernel::fs::detached_report();
    if d.reattached > 0 || d.still_detached > 0 {
        let mut line = alloc::format!(
            "nexusai: fs: {} detached director{} re-attached under /lost+found (inode",
            d.reattached,
            if d.reattached == 1 { "y" } else { "ies" }
        );
        for id in &d.ids {
            line.push_str(&alloc::format!(" {id}"));
        }
        line.push(')');
        if d.still_detached > 0 {
            line.push_str(&alloc::format!(
                "; {} still detached (unreachable, left out at the next log wrap)",
                d.still_detached
            ));
        }
        uart.write_line(&line);
    }
}

/// N-2 (2026-11-26): the audit row for a mount that lost data, written to
/// the NEW chain right after `audit::init_persist` (the old chain was on the
/// formatted volume, so the resource says it is gone).  `data_hash` = stage
/// << 8 | `FsError` code — no file content.
fn audit_fs_mount_outcome() {
    use kernel::audit::{audit_log, AuditAction, AuditResult};
    use kernel::fs::{mount_outcome, MountOutcome};
    match mount_outcome() {
        // The chain itself is RAM-only now (it lives on the RAM store); the
        // persisted chain is on the untouched volume.
        MountOutcome::Degraded(f) => audit_log(
            0,
            AuditAction::ConfigChange,
            "fs/persistence_off:existing_volume_not_mounted_not_formatted",
            AuditResult::Failure,
            (u32::from(f.stage as u8) << 8) | u32::from(f.err as u8),
        ),
        // degraded-review m-6 (2026-11-27): boot medium failed (RAM store).
        MountOutcome::Volatile if kernel::fs::persistence_degraded().is_some() => audit_log(
            0,
            AuditAction::ConfigChange,
            "fs/persistence_off:boot_medium_unavailable",
            AuditResult::Failure,
            0,
        ),
        MountOutcome::MountedIncompleteCheckpoint => audit_log(
            0,
            AuditAction::DataDelete,
            "fs/mount_after_incomplete_checkpoint:files_may_be_missing",
            AuditResult::Failure,
            0,
        ),
        MountOutcome::RecoveredPreviousGeneration => audit_log(
            0,
            AuditAction::DataDelete,
            "fs/recovered_previous_generation_after_cut_checkpoint",
            AuditResult::Success,
            0,
        ),
        _ => {}
    }
    // Owner decision 1 (2026-11-26): one row for the migration —
    // `data_hash` = from-version << 24 | to-version << 16 | records (capped
    // at 0xFFFF; counts only).
    if let Some(n) = kernel::fs::migration_report() {
        audit_log(
            0,
            AuditAction::ConfigChange,
            "fs/on_disk_format_migrated:metadata_keystream_v5_to_v6",
            AuditResult::Success,
            (5u32 << 24) | (u32::from(kernel::fs::on_disk_format_version()) << 16) | n.min(0xFFFF),
        );
    }
    // R1 (2026-11-26): one row per deferred boot — `data_hash` = 5 << 24 |
    // reason << 8 (1 probation, 2 boot state unknown) | deferred boots.  A
    // trial unconfirmed for `DEFER_BOUND_BOOTS` boots gets a Failure row.
    if let Some((g, n)) = kernel::fs::migration_deferral() {
        let reason = match g {
            kernel::fs::V6MigrationGate::DeferUnknown => 2u32,
            _ => 1,
        };
        audit_log(
            0,
            AuditAction::ConfigChange,
            "fs/on_disk_format_migration_deferred:running_image_unconfirmed",
            AuditResult::Success,
            (5u32 << 24) | (reason << 8) | u32::from(n),
        );
        if g == kernel::fs::V6MigrationGate::DeferProbation && n >= kernel::fs::DEFER_BOUND_BOOTS {
            audit_log(
                0,
                AuditAction::ConfigChange,
                "fs/on_disk_format_migration_deferred:trial_slot_not_confirming",
                AuditResult::Failure,
                (5u32 << 24) | (reason << 8) | u32::from(n),
            );
        }
    }
    if kernel::fs::migration_count_write_failed() {
        audit_log(
            0,
            AuditAction::ConfigChange,
            "fs/on_disk_format_migration_deferred:boot_count_not_written",
            AuditResult::Failure,
            5u32 << 24,
        );
    }
    if kernel::fs::migration_after_unknown_bound() {
        audit_log(
            0,
            AuditAction::ConfigChange,
            "fs/on_disk_format_migration_after_unknown_boot_state_bound",
            AuditResult::Success,
            u32::from(kernel::fs::DEFER_BOUND_BOOTS),
        );
    }
    // F-1/F-4 (2026-11-26): `data_hash` = re-attached << 16 | still
    // detached (counts only: names can be PHI; the UART line names them).
    let d = kernel::fs::detached_report();
    if d.reattached > 0 || d.still_detached > 0 {
        audit_log(
            0,
            AuditAction::DataWrite,
            "fs/detached_directories_reattached_under_lost_found",
            if d.still_detached == 0 {
                AuditResult::Success
            } else {
                AuditResult::Failure
            },
            (d.reattached.min(0xFFFF) << 16) | d.still_detached.min(0xFFFF),
        );
    }
}

/// N-2 (2026-11-26): the matching persisted structured event (after
/// `logging::finish_boot_phase`, so it reaches /var/log/audit.log).
fn log_fs_mount_outcome_event() {
    use kernel::fs::{fs_error_name, mount_outcome, mount_stage_name, MountOutcome};
    let reason = match mount_outcome() {
        MountOutcome::Degraded(f) => alloc::format!(
            "persistence-off-mount-failed-{}-{}-volume-not-formatted",
            mount_stage_name(f.stage),
            fs_error_name(f.err)
        ),
        MountOutcome::MountedIncompleteCheckpoint => {
            alloc::string::String::from("mounted-after-incomplete-checkpoint-files-may-be-missing")
        }
        MountOutcome::RecoveredPreviousGeneration => {
            alloc::string::String::from("recovered-previous-generation-after-cut-checkpoint")
        }
        _ => return,
    };
    kernel::logging::log_security(
        u64::from(kernel::audit::current_tick()),
        "fs",
        "mount",
        "efs2",
        kernel::logging::LogOutcome::Failure,
        &reason,
    );
}

// efs2-review M-4 (2026-11-26): `#[cold]` belongs to `boot_info` (the
// mount-report helpers above were first inserted between them).
#[cold]
fn boot_info(uart: &mut drivers::uart::Uart, line: &str) {
    if !QUIET_BOOT_LOGS {
        // 2026-10-27 console-notices gate: boot progress lines default to the
        // persisted console transcript; `console notices on` (or a build with
        // NEXUSAI_CONSOLE_NOTICES=1) restores UART printing.
        if kernel::console_log::notices_enabled() {
            uart.write_line(line);
        } else {
            kernel::console_log::tee_line(line);
        }
    }
    // Each boot step is proof of progress: pet the watchdog from here as well
    // as from the timer IRQ, which the 5B no-BL31 chain never delivers
    // (2026-10-02 reboot loop; kernel::fault::pet_tick).
    kernel::fault::pet_tick();
}

/// Append bytes to a stack buffer cursor (clamped to capacity). Used to build
/// a single status line without alloc for `console_log::status_note`
/// (console-notices gate, 2026-10-27).
fn push_bytes(buf: &mut [u8], n: &mut usize, s: &[u8]) {
    let room = buf.len().saturating_sub(*n);
    let take = room.min(s.len());
    buf[*n..*n + take].copy_from_slice(&s[..take]);
    *n += take;
}

/// Decode 64 hex chars into 32 bytes for the `NEXUSAI_OTA_TRUSTED_PUBKEY`
/// dev-provisioning path (see the call site near `lock_ota()`).  Returns
/// `None` on any non-hex character or wrong length — a malformed env never
/// partially provisions a key slot.
fn parse_hex_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    for (i, pair) in bytes.chunks_exact(2).enumerate() {
        out[i] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(out)
}

/// Early-boot debug probe: pokes QEMU's PL011 data register (`0x0900_0000`)
/// directly, bypassing the UART driver — used to localise pre-MMU / pre-UART
/// hangs under HVF.  QEMU-ONLY: on RK3588 that address is DRAM *inside the
/// dynamic heap range* (~151 MiB; heap starts ~82 MiB), so the poke would
/// silently scribble 4 bytes over a live heap block.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: boot-core release handshake / pre-MMU probe.
#[allow(clippy::inline_always)]
#[inline(always)]
fn early_boot_probe(c: u8) {
    #[cfg(not(feature = "soc-rk3588"))]
    // Safety: QEMU virt PL011 UARTDR MMIO; unconditionally writable.
    unsafe {
        core::ptr::write_volatile(0x0900_0000 as *mut u32, u32::from(c));
    }
}

#[cold]
fn boot_module_step(uart: &mut drivers::uart::Uart, line: &str, progress: u8) {
    boot_info(uart, line);
    // Render the boot splash. On the native RK3588 path the bring-up owns the VOP2
    // scanout (VOP2_HW_OWNED) and registered the inherited+repointed plane as a
    // direct-handoff FB (see set_native_handoff_fb), so draw_boot_screen takes the
    // handoff path: it writes the boot UI straight into the scanned framebuffer with
    // NO VOP2 reprogramming and NO compositor flush. (The earlier signal drop came
    // from the flush path's native swap touching the VOP2 — the handoff path avoids it
    // entirely.) On other platforms this is the normal software/virtio splash.
    drivers::vga::draw_boot_screen(progress);
}

/// Format a u32 as decimal into a byte buffer, returning the number of bytes written.
fn fmt_dec(mut value: u32, buf: &mut [u8]) -> usize {
    if value == 0 {
        if !buf.is_empty() {
            buf[0] = b'0';
        }
        return 1;
    }
    let mut tmp = [0u8; 10];
    let mut i = 0;
    while value > 0 {
        tmp[i] = b'0' + (value % 10) as u8;
        value /= 10;
        i += 1;
    }
    let len = core::cmp::min(i, buf.len());
    for j in 0..len {
        buf[j] = tmp[i - 1 - j];
    }
    len
}

#[cold]
fn print_boot_logo(uart: &mut drivers::uart::Uart) {
    // Bright-cyan logo matching the CLI banner color (cli.rs
    // CLI_COLOR_BANNER); one SGR span around the whole block keeps the boot
    // transcript greppable -- only the escape bytes are new.
    uart.write(b"\x1b[96m");
    for line in kernel::branding::BOOT_LOGO_LINES {
        uart.write_line(line);
    }
    uart.write(b"\x1b[0m");
}

fn task_heartbeat_primary(context: &mut TaskContext) {
    // Always pulse CoreScheduler heartbeat so the supervisor watchdog can
    // detect a frozen core 0 scheduler.  This must be unconditional — do NOT
    // gate it on ENABLE_RUNTIME_HEARTBEAT_LOGS.
    kernel::supervisor::heartbeat(
        kernel::supervisor::ServiceId::CoreScheduler,
        context.now_ticks,
    );
    // Capture a CPU/NPU utilization snapshot into the metrics ring at this 4 Hz
    // cadence. This is the SOLE producer feeding the ring that the predictive
    // CPU-admission forecaster (`kernel::resource::cpu_forecast`) reads — without
    // it the ring stays empty, the forecast is always 0, and the CPU gates never
    // fire. 16 samples ≈ 4 s of history → ~4 s forecast horizon.
    kernel::metrics::record_snapshot();
    // Telemetry's heartbeat comes from the telemetry work itself (it used to
    // be self-issued by task_supervisor — review core-kernel-v01).
    kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::Telemetry, context.now_ticks);
    if ENABLE_RUNTIME_HEARTBEAT_LOGS
        && context
            .run_count
            .is_multiple_of(LOG_HEARTBEAT_PRIMARY_EVERY)
    {
        append_runtime_log_line(context.now_ticks, "nexusai: scheduler heartbeat primary");
    }
}

fn task_heartbeat_secondary(context: &mut TaskContext) {
    // Per-core liveness only.  Pulsing CoreScheduler from here (the old
    // code) kept core 0 looking alive while it was frozen — review
    // reliability-resilience-v03.  Reachable only with smp-secondary-tasks.
    kernel::supervisor::core_heartbeat(arch::aarch64::get_core_id() as usize, context.now_ticks);
    if ENABLE_RUNTIME_HEARTBEAT_LOGS
        && context
            .run_count
            .is_multiple_of(LOG_HEARTBEAT_SECONDARY_EVERY)
    {
        append_runtime_log_line(context.now_ticks, "nexusai: scheduler heartbeat secondary");
    }
}

fn task_npu_service(context: &mut TaskContext) {
    if kernel::python::interpreter_busy() || kernel::python::foreground_gui_session_active() {
        // Deliberately idle while Python owns the machine: tell the
        // supervisor instead of letting the silence read as a stall (the
        // old fix was to switch the whole stall watchdog off during GUI
        // sessions — review audit-logging-observability-v03).
        kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::NpuRuntime, true);
        return;
    }
    kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::NpuRuntime, false);
    let telemetry_now = drivers::npu::telemetry();
    kernel::metrics::record_npu_sample(
        telemetry_now.inflight_job_id != 0 || telemetry_now.queue_depth > 0,
    );
    // Heartbeat AFTER the work (review core-kernel-v01).
    kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::NpuRuntime, context.now_ticks);
    if drivers::npu::irq_completion_pending() && context.run_count.is_multiple_of(32) {
        append_runtime_log_line(context.now_ticks, "nexusai: npu irq completion signaled");
    }
    if context.run_count.is_multiple_of(LOG_NPU_TELEMETRY_EVERY) {
        let telemetry = drivers::npu::telemetry();
        if telemetry.queue_drops > 0 {
            append_runtime_log_line(context.now_ticks, "nexusai: npu queue drop observed");
        }
        if telemetry.inflight_job_id != 0 {
            append_runtime_log_line(context.now_ticks, "nexusai: npu inflight job active");
        }
        if telemetry.queue_depth > 0 {
            append_runtime_log_line(context.now_ticks, "nexusai: npu queue depth nonzero");
        }
    }
    if ENABLE_RUNTIME_HEARTBEAT_LOGS && context.run_count.is_multiple_of(LOG_NPU_HEARTBEAT_EVERY) {
        append_runtime_log_line(context.now_ticks, "nexusai: npu service heartbeat");
    }
}

fn task_llm_runtime(context: &mut TaskContext) {
    if !kernel::llm_runtime::feature_available() {
        kernel::supervisor::set_state(
            kernel::supervisor::ServiceId::LlmRuntime,
            kernel::supervisor::ServiceState::Stopped,
        );
        return;
    }
    if kernel::python::interpreter_busy() || kernel::python::foreground_gui_session_active() {
        kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::LlmRuntime, true);
        return;
    }
    kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::LlmRuntime, false);

    kernel::llm_runtime::tick(context.now_ticks);
    kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::LlmRuntime, context.now_ticks);
    if arch::aarch64::get_core_id() == 0 {
        let status = kernel::llm_runtime::status();
        if status.enabled && context.run_count.is_multiple_of(LOG_LLM_HEARTBEAT_EVERY) {
            append_runtime_log_line(context.now_ticks, "nexusai: llm runtime heartbeat");
        }
    }
}

fn task_agent_control(context: &mut TaskContext) {
    if !kernel::agent_control::feature_available() {
        kernel::supervisor::set_state(
            kernel::supervisor::ServiceId::AgentControl,
            kernel::supervisor::ServiceState::Stopped,
        );
        return;
    }
    if kernel::python::interpreter_busy() || kernel::python::foreground_gui_session_active() {
        kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::AgentControl, true);
        return;
    }
    kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::AgentControl, false);

    // Hand off to the dedicated agent worker (Core 3) rather than running
    // tick() inline.  request_tick() stores the timestamp, sets an atomic
    // flag, and sends SEV — it returns in nanoseconds so Core 0 never stalls
    // waiting for background jobs, LLM inference, or filesystem workflows.
    // If no agent worker is active (single-core build / fallback) it calls
    // tick() directly so behaviour is unchanged.
    kernel::agent_control::request_tick(context.now_ticks);

    let _ = kernel::firewall::check_and_reload();
    kernel::supervisor::heartbeat(
        kernel::supervisor::ServiceId::AgentControl,
        context.now_ticks,
    );
    let status = kernel::agent_control::status();
    if status.enabled && context.run_count.is_multiple_of(LOG_AGENT_HEARTBEAT_EVERY) {
        append_runtime_log_line(context.now_ticks, "nexusai: agent control heartbeat");
    }
}

/// OTA-5b: health-gated probation tick. Thin wrapper so the scheduler's
/// `TaskFn` signature is satisfied; all the logic lives in
/// `kernel::ota_probation::tick` (I/O glue layer, not pure).
fn task_ota_probation(context: &mut TaskContext) {
    kernel::ota_probation::tick(context);
}

fn task_supervisor(context: &mut TaskContext) {
    // Runs UNCONDITIONALLY (review audit-logging-observability-v03): tick()
    // is lock-free atomics, and the blackout rule inside it already copes
    // with a main loop Python blocked.  Only the log lines below allocate,
    // so only they are gated on the interpreter/GUI state.
    let freq_hz = arch::aarch64::counter_frequency_hz();
    let summary = kernel::supervisor::tick(context.now_ticks, freq_hz);
    if summary.restart_mask != 0 {
        for service in kernel::supervisor::ALL_SERVICES {
            if summary.restart_mask & service.bit() == 0 {
                continue;
            }
            if let Some(hook) = kernel::supervisor::restart_hook(service) {
                if !hook(context.now_ticks) {
                    kernel::supervisor::report_fault(service);
                }
            }
        }
    }
    if summary.escalation {
        // A critical service (listeners, console, core scheduler) is
        // quarantined: the device can no longer do its job.  Defined
        // response = persisted reason + safe reset (review
        // platform-boot-time-power-12, audit-logging-observability-10).
        let mut rec = kernel::fault_policy::ResetRecord::empty(
            kernel::fault_policy::ResetReason::SupervisorEscalation,
        );
        for service in kernel::supervisor::ALL_SERVICES {
            if summary.escalation_mask & service.bit() != 0 {
                rec.set_msg(service.as_str().as_bytes());
                break;
            }
        }
        kernel::fault::safe_reset_with(rec);
    }
    if kernel::python::interpreter_busy() || kernel::python::foreground_gui_session_active() {
        return;
    }
    if summary.stalls_detected > 0 {
        append_runtime_log_line(
            context.now_ticks,
            "nexusai: supervisor stall watchdog triggered",
        );
    }
    if summary.restarted > 0 {
        append_runtime_log_line(
            context.now_ticks,
            "nexusai: supervisor restarted service via hook",
        );
    }
    if summary.newly_quarantined_mask != 0 {
        append_runtime_log_line(
            context.now_ticks,
            "nexusai: supervisor service quarantined (degraded)",
        );
    }
    if summary.blackout_ticks != 0 {
        append_runtime_log_line(
            context.now_ticks,
            "nexusai: supervisor blackout (main loop blocked) — heartbeats rebased",
        );
    }
    if summary.stalled_core_mask != 0 && context.run_count.is_multiple_of(64) {
        append_runtime_log_line(
            context.now_ticks,
            "nexusai: supervisor secondary core stalled",
        );
    }
}

/// Registration of a task the device cannot function without (review
/// core-kernel-v04): failure is a boot fault, not a log line.  The panic
/// resets; if it recurs (deterministic), the boot-loop guard parks the
/// device in safe hold after three attempts.
fn register_mandatory(result: Result<(), ()>, task: &'static str) {
    assert!(
        result.is_ok(),
        "mandatory scheduler task registration failed: {task}"
    );
}

fn io_recently_active(now_ticks: u64, secs: u64) -> bool {
    let hz = arch::aarch64::counter_frequency_hz();
    if hz == 0 || secs == 0 {
        return false;
    }

    kernel::screensaver::recently_active(now_ticks, hz.saturating_mul(secs))
}

fn task_console_io(context: &mut TaskContext) {
    // Service serial CLI first, then poll virtio input, then service any
    // newly-queued keyboard bytes in the same tick. This keeps UART typing
    // responsive even when the GUI devices are producing pointer traffic.
    kernel::cli::poll();
    #[cfg(not(feature = "hvf-runtime"))]
    drivers::virtio_input::poll();
    // Continuous USB-HID polling: drains keyboard/mouse interrupt reports into
    // the same input ring, so a real USB keyboard/mouse works after boot.
    #[cfg(any(
        feature = "usb-host",
        feature = "board-orangepi-5-ultra",
        feature = "board-orangepi-ai-station"
    ))]
    {
        drivers::usb_xhci::poll();
        drivers::usb_ohci::poll();
    }
    kernel::cli::poll();
    console_heartbeat_tick();
    kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::ConsoleIo, context.now_ticks);
}

/// Console-wedge heartbeat (`DigiCyst`, 2026-08-20): every ~10 s prints the
/// input-path vitals so a dead console localizes itself WITHOUT needing
/// input — `rx` advancing while typing means the UART RX path is fine and a
/// CLI gate is stuck (busy/py/gui flags say which); `rx` frozen means the
/// 16550 RX path; the heartbeat itself stopping means the scheduler/task
/// wedged.  Toggle with `console heartbeat [on|off]`; default OFF (noisy) —
/// enable it only when actively debugging a console wedge.
static CONSOLE_HB_ENABLED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static CONSOLE_HB_TICKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn console_heartbeat_set_enabled(enabled: bool) {
    CONSOLE_HB_ENABLED.store(enabled, core::sync::atomic::Ordering::Relaxed);
}

pub fn console_heartbeat_enabled() -> bool {
    CONSOLE_HB_ENABLED.load(core::sync::atomic::Ordering::Relaxed)
}

fn console_heartbeat_tick() {
    if !CONSOLE_HB_ENABLED.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // task_console_io runs at 500 Hz (freq/500); 5000 ticks ≈ 10 s.
    let t = CONSOLE_HB_TICKS
        .fetch_add(1, core::sync::atomic::Ordering::Relaxed)
        .wrapping_add(1);
    if !t.is_multiple_of(5000) {
        return;
    }
    let (busy, py, gui) = kernel::cli::input_gate_state();
    let mut uart = drivers::uart::Uart::new();
    uart.write(b"nexusai: hb rx=");
    uart.write_dec(drivers::uart::rx_counter());
    uart.write(b" busy=");
    uart.write_dec(u32::from(busy));
    uart.write(b" py=");
    uart.write_dec(u32::from(py));
    uart.write(b" gui=");
    uart.write_dec(u32::from(gui));
    uart.write_line("");
}

#[cfg(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
fn warm_usb_input_before_prompt(_uart: &mut drivers::uart::Uart) {
    for _ in 0..128 {
        drivers::usb_xhci::poll();
        drivers::usb_ohci::poll();
        core::hint::spin_loop();
    }
    let (arms, completions, errors, rearms, key_reports, key_diffs, rproto_skips) =
        drivers::usb_xhci::hid_stats();
    // 2026-10-27 console-notices: the one-line warmup summary routes through
    // the status-note gate (log-only by default).
    let mut line = [0u8; 256];
    let mut n = 0usize;
    push_bytes(&mut line, &mut n, b"nexusai: input warmup usb_arms=");
    n += fmt_dec(arms as u32, &mut line[n..]);
    push_bytes(&mut line, &mut n, b" usb_hid=");
    n += fmt_dec(completions as u32, &mut line[n..]);
    push_bytes(&mut line, &mut n, b" usb_err=");
    n += fmt_dec(errors as u32, &mut line[n..]);
    push_bytes(&mut line, &mut n, b" usb_rearm=");
    n += fmt_dec(rearms as u32, &mut line[n..]);
    push_bytes(&mut line, &mut n, b" usb_key_reports=");
    n += fmt_dec(key_reports as u32, &mut line[n..]);
    push_bytes(&mut line, &mut n, b" usb_key_diffs=");
    n += fmt_dec(key_diffs as u32, &mut line[n..]);
    // 2026-10-26: nonzero here means a report-protocol keyboard's reports are
    // being dropped as undecodable — the SET_PROTOCOL fallback is active.
    push_bytes(&mut line, &mut n, b" usb_rproto_drops=");
    n += fmt_dec(rproto_skips as u32, &mut line[n..]);
    if let Ok(text) = core::str::from_utf8(&line[..n]) {
        kernel::console_log::status_note(text);
    }
}

#[cfg(not(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
)))]
fn warm_usb_input_before_prompt(_uart: &mut drivers::uart::Uart) {}

fn task_service_io(context: &mut TaskContext) {
    // Transport + listener servicing lives in kernel::svc (contract C-SVC,
    // 2026-09-29 gap review, core-kernel-02 / reliability-resilience-05).
    // The early return on interpreter_busy / foreground GUI / focused WM
    // window (2026-05-29; the inverted `!= 0` compare of 2026-08-05 froze
    // networking for the whole post-boot life) is gone: while those states
    // hold, core 0 is INSIDE the script / GUI loop / inference, and those
    // paths now call svc::service_pump themselves.  If this task ever runs
    // while one is active, svc_policy downgrades the MainLoop plan to the
    // foreground plan (transport-only SSH, no camstream) instead of skipping
    // every listener.
    kernel::svc::service_pump(kernel::svc::PumpOrigin::MainLoop);

    // Deferred audit logging: drain camstream and net event flags after all
    // pollers have run.  Runs here (at 20 Hz via the scheduler — freq/20, main.rs task registration) instead of
    // the bare spin loop so these allocation-heavy format calls never execute
    // on every spin iteration.
    if let Some((port, st)) = kernel::net::drain_fin_event() {
        let tick = arch::aarch64::counter_value();
        kernel::logging::log_network(
            tick,
            "tcp",
            "fin-received",
            &alloc::format!("port={port} st={st}"),
            kernel::logging::LogOutcome::Info,
            "closed",
        );
    }
    let evts = kernel::camstream::drain_events();
    if evts != 0 {
        let tick = arch::aarch64::counter_value();
        if evts & 0x01 != 0 {
            kernel::logging::log_network(
                tick,
                "camstream",
                "ws-client-connect",
                "ws:9002",
                kernel::logging::LogOutcome::Info,
                "accepted",
            );
        }
        if evts & 0x02 != 0 {
            kernel::logging::log_network(
                tick,
                "camstream",
                "ws-disconnect",
                "ws:9002",
                kernel::logging::LogOutcome::Info,
                "closed",
            );
        }
        if evts & 0x04 != 0 {
            kernel::logging::log_network(
                tick,
                "camstream",
                "ws-handshake",
                "ws:9002",
                kernel::logging::LogOutcome::Success,
                "upgrade-ok",
            );
        }
        if evts & 0x08 != 0 {
            kernel::logging::log_network(
                tick,
                "camstream",
                "ws-first-frame",
                "ws:9002",
                kernel::logging::LogOutcome::Info,
                "streaming",
            );
        }
        if evts & 0x10 != 0 {
            kernel::logging::log_network(
                tick,
                "camstream",
                "udp-resolution",
                "udp:9001",
                kernel::logging::LogOutcome::Info,
                "changed",
            );
        }
        if evts & 0x20 != 0 {
            kernel::logging::log_network(
                tick,
                "camstream",
                "decode-fail",
                "jpeg",
                kernel::logging::LogOutcome::Failure,
                "corrupt-frame",
            );
        }
        if evts & 0x40 != 0 {
            let (fnum, dec, blit, sz) = kernel::camstream::last_cam_stats();
            kernel::logging::log_cam_stats(tick, fnum, dec, blit, sz);
        }
    }

    // Filesystem-backed audit log writes are the worst latency offender in the
    // service path. Flush a single line occasionally, and only while the user
    // has been idle for a short window, so operator input wins over disk I/O.
    //
    // 2026-11-03 (typing-lag fix): the idle test alone was sampled once, then
    // all three synchronous EFS2 writes ran back to back — a key pressed as
    // the flush began waited for every one of them. Re-check for pending
    // console input (UART or USB/virtio keys) before EACH write and leave the
    // rest for the next idle window; nothing is lost, the queues just drain
    // later.
    // Under pressure the queues drain regardless of the idle/typing gates
    // below (2026-11-04): those gates held the drain off for a whole burst
    // and the overflow dropped rows from the persisted audit trail.
    kernel::audit::flush_if_pressured();
    kernel::logging::flush_if_pressured();
    // Interaction log (2026-12-09, UCF LOG-007): close ended network flows
    // once a second and drain early under pressure, same rule as above.
    kernel::interaction_svc::pump();
    if context.run_count.is_multiple_of(SERVICE_IO_LOG_FLUSH_EVERY)
        && !io_recently_active(context.now_ticks, SERVICE_IO_LOG_IDLE_SECS)
    {
        if kernel::cli::console_input_pending() {
            return;
        }
        kernel::logging::flush_pending_limited(SERVICE_IO_LOG_FLUSH_BUDGET);
        if kernel::cli::console_input_pending() {
            return;
        }
        // Same gating applies to the hash-chained audit trail's deferred
        // fs persistence (audit.rs: chain continuity across power cycles).
        kernel::audit::flush_pending(SERVICE_IO_LOG_FLUSH_BUDGET);
        if kernel::cli::console_input_pending() {
            return;
        }
        // … and to the persisted console transcript (console_log.rs, LOG-001).
        kernel::console_log::flush_pending_limited(SERVICE_IO_LOG_FLUSH_BUDGET);
        if kernel::cli::console_input_pending() {
            return;
        }
        // … and to the interaction log (interaction_svc.rs, LOG-007).
        kernel::interaction_svc::flush(kernel::interaction_svc::IDLE_FLUSH_ROWS);
    }
}

fn secondary_service_cpu_mask(core_id: u8) -> Option<kernel::scheduler::CpuMask> {
    match core_id {
        2 => Some(kernel::scheduler::CPU2),
        3 => Some(kernel::scheduler::CPU3),
        _ => None,
    }
}

fn build_secondary_service_scheduler(
    core_id: u8,
    now_ticks: u64,
    freq: u64,
) -> Option<kernel::scheduler::Scheduler<4>> {
    let cpu_mask = secondary_service_cpu_mask(core_id)?;
    let mut scheduler = kernel::scheduler::Scheduler::<4>::new();
    let heartbeat = scheduler
        .add_periodic_on_cpu(
            task_heartbeat_secondary,
            now_ticks,
            freq / 8,
            freq / 2,
            cpu_mask,
            kernel::supervisor::ServiceId::CoreScheduler as u8,
        )
        .is_ok();
    let npu = scheduler
        .add_periodic_on_cpu(
            task_npu_service,
            now_ticks,
            freq / 16,
            freq,
            cpu_mask,
            kernel::supervisor::ServiceId::NpuRuntime as u8,
        )
        .is_ok();
    let llm = scheduler
        .add_periodic_on_cpu(
            task_llm_runtime,
            now_ticks,
            freq / 20,
            freq / 5,
            cpu_mask,
            kernel::supervisor::ServiceId::LlmRuntime as u8,
        )
        .is_ok();

    if heartbeat && npu && llm {
        kernel::supervisor::expect_core_heartbeat(core_id as usize, now_ticks);
        Some(scheduler)
    } else {
        None
    }
}

fn run_secondary_service_worker(core_id: u8) -> ! {
    kernel::interrupts::init_secondary_irq_routing();

    let mut timer = drivers::timer::Timer::new();
    if timer.arm_virtual_tick_unmasked(200).is_err() {
        loop {
            arch::aarch64::wait_for_event();
        }
    }

    let now_ticks = timer.ticks();
    let freq = timer.freq_hz();
    let Some(mut scheduler) = build_secondary_service_scheduler(core_id, now_ticks, freq) else {
        loop {
            arch::aarch64::wait_for_event();
        }
    };

    arch::aarch64::enable_interrupts();

    loop {
        let busy_start = arch::aarch64::counter_value();
        scheduler.dispatch_due_on_cpu(timer.ticks(), core_id);
        let busy_cycles = arch::aarch64::counter_value().wrapping_sub(busy_start);
        kernel::metrics::record_cpu_busy(busy_cycles);
        // Secondary loops run ONLY scheduler dispatch, so the whole busy
        // window is the sched phase (service bodies inside are additionally
        // attributed per owner bucket by the scheduler itself).
        kernel::metrics::record_main_loop_phase(kernel::metrics::PHASE_SCHED, busy_cycles);

        let idle_start = arch::aarch64::counter_value();
        // WFI, not WFE: the event register is sticky-set by SMP atomics
        // from other cores, so WFE returns immediately and burns 100% on
        // every secondary core. WFI parks the vCPU until a real IRQ
        // (the 200 Hz virtual timer above guarantees ≤ 5 ms wake latency).
        arch::aarch64::wait_for_interrupt();
        let idle_cycles = arch::aarch64::counter_value().wrapping_sub(idle_start);
        kernel::metrics::record_cpu_idle(idle_cycles);
    }
}

/// Dedicated agent worker — runs background jobs (workflow, baseline refresh)
/// on its own core so agent work never blocks the UART CLI.
fn run_agent_worker(_core_id: u8) -> ! {
    kernel::interrupts::init_secondary_irq_routing();
    kernel::agent_control::set_agent_worker_active(true);

    let mut timer = drivers::timer::Timer::new();
    // 10 Hz tick — background jobs are infrequent; no need to poll faster
    if timer.arm_virtual_tick_unmasked(10).is_err() {
        kernel::agent_control::set_agent_worker_active(false);
        loop {
            arch::aarch64::wait_for_event();
        }
    }

    arch::aarch64::enable_interrupts();

    loop {
        let now = timer.ticks();
        let busy_start = arch::aarch64::counter_value();
        kernel::agent_control::poll_background_job(now);
        let busy_cycles = arch::aarch64::counter_value().wrapping_sub(busy_start);
        kernel::metrics::record_cpu_busy(busy_cycles);
        // The agent worker's busy window is entirely background-job polling.
        kernel::metrics::record_main_loop_phase(kernel::metrics::PHASE_AGENT, busy_cycles);

        let idle_start = arch::aarch64::counter_value();
        // WFI parks until the next 10 Hz tick — see secondary loop comment.
        arch::aarch64::wait_for_interrupt();
        let idle_cycles = arch::aarch64::counter_value().wrapping_sub(idle_start);
        kernel::metrics::record_cpu_idle(idle_cycles);
    }
}

#[cfg(feature = "boot-widget-capture")]
fn run_boot_widget_capture(uart: &mut drivers::uart::Uart) {
    let mut shell = kernel::cli::RemoteSession::new();
    let commands: &[&[u8]] = &[
        b"echo BOOT_WIDGET_CAPTURE_TABS",
        b"python",
        b"import gui_demo as g",
        b"print('BOOT_WIDGET_TABS_BEGIN')",
        b"print(g.pwa())",
        b"print('BOOT_WIDGET_TABS_DONE')",
        b"print('BOOT_WIDGET_INTERACTIONS_BEGIN')",
        b"print(g.pwi())",
        b"print('BOOT_WIDGET_INTERACTIONS_DONE')",
        b"exit()",
        b"echo BOOT_WIDGET_CAPTURE_RUNTIME",
        b"python",
        b"import gui_demo as g",
        b"print('BOOT_WIDGET_RUNTIME_BEGIN')",
        b"print(g.pwr())",
        b"print('BOOT_WIDGET_RUNTIME_DONE')",
        b"exit()",
        b"echo BOOT_WIDGET_CAPTURE_TAB0",
        b"python",
        b"import gui_demo as g",
        b"print('BOOT_WIDGET_TAB0_BEGIN')",
        b"print(g.pwt(0))",
        b"print('BOOT_WIDGET_TAB0_DONE')",
        b"exit()",
        b"vga dumphex",
        b"echo BOOT_WIDGET_CAPTURE_TAB1",
        b"python",
        b"import gui_demo as g",
        b"print('BOOT_WIDGET_TAB1_BEGIN')",
        b"print(g.pwt(1))",
        b"print('BOOT_WIDGET_TAB1_DONE')",
        b"exit()",
        b"vga dumphex",
        b"echo BOOT_WIDGET_CAPTURE_TAB2",
        b"python",
        b"import gui_demo as g",
        b"print('BOOT_WIDGET_TAB2_BEGIN')",
        b"print(g.pwt(2))",
        b"print('BOOT_WIDGET_TAB2_DONE')",
        b"exit()",
        b"vga dumphex",
        b"echo BOOT_WIDGET_CAPTURE_TAB3",
        b"python",
        b"import gui_demo as g",
        b"print('BOOT_WIDGET_TAB3_BEGIN')",
        b"print(g.pwt(3))",
        b"print('BOOT_WIDGET_TAB3_DONE')",
        b"exit()",
        b"vga dumphex",
        b"echo BOOT_WIDGET_CAPTURE_DIALOG",
        b"python",
        b"import gui_demo as g",
        b"print('BOOT_WIDGET_DIALOG_BEGIN')",
        b"print(g.pwd())",
        b"print('BOOT_WIDGET_DIALOG_DONE')",
        b"exit()",
        b"vga dumphex",
        b"echo BOOT_GUI_WIDGETS_BEGIN",
        b"gui widgets",
        b"echo BOOT_GUI_WIDGETS_DONE",
        b"echo BOOT_WIDGET_CAPTURE_DONE",
        b"shutdown 0",
    ];

    uart.write_line("nexusai: boot widget capture starting");
    for command in commands {
        shell.execute(command, uart);
    }
    uart.write_line("nexusai: boot widget capture scheduled shutdown");
}

#[cfg(not(feature = "boot-widget-capture"))]
fn run_boot_widget_capture(_uart: &mut drivers::uart::Uart) {}

/// Paint 8 vertical color bars into an `w`×`h` XRGB8888 framebuffer at `fb` and
/// flush the data cache so the VOP2 DMA reads coherent pixels.
#[cfg(any(feature = "display-native-rk3588", feature = "display-native-rk3588s"))]
/// Diagnostic: three full-height pure-colour blocks — RED | GREEN | BLUE — to
/// separate a colour/format bug (wrong colours) from a scanout/clock bug (sheared
/// or wavy block boundaries). XRGB8888 little-endian: 0x00RRGGBB.
/// Boot-screen background — a dark near-black so the orange boot progress bar drawn by
/// `draw_boot_screen` reads cleanly on top. XRGB8888, opaque alpha.
const BOOT_BG: u32 = 0xff10_1018;

/// Fill `words` consecutive XRGB8888 pixels at `fb` with a single colour, then flush
/// the D-cache so the VOP2 scanout DMA sees it. Used to clear an inherited framebuffer
/// to the boot background before compositing the boot UI on top.
fn paint_fill(fb: usize, words: usize, color: u32) {
    // Safety: fb is the inherited/allocated framebuffer base and words covers exactly its pixel count (callers pass fb.size/4).
    unsafe {
        let p = fb as *mut u32;
        for i in 0..words {
            p.add(i).write_volatile(color);
        }
    }
    crate::arch::aarch64::flush_data_cache_range(fb, fb + words * 4);
}

fn paint_rgb_blocks(fb: usize, w: usize, h: usize) {
    let third = w / 3;
    // Safety: same framebuffer contract as paint_fill (fb base + w*h words).
    unsafe {
        let p = fb as *mut u32;
        for y in 0..h {
            let row = p.add(y * w);
            for x in 0..w {
                let c: u32 = if x < third {
                    0xffff_0000 // RED   (alpha=0xFF — opaque)
                } else if x < 2 * third {
                    0xff00_ff00 // GREEN (alpha=0xFF — opaque)
                } else {
                    0xff00_00ff // BLUE  (alpha=0xFF — opaque)
                };
                row.add(x).write_volatile(c);
            }
        }
    }
    crate::arch::aarch64::flush_data_cache_range(fb, fb + w * h * 4);
}

fn paint_bars(fb: usize, w: usize, h: usize) {
    const BARS: [u32; 8] = [
        0xffff_ffff,
        0xffff_ff00,
        0xff00_ffff,
        0xff00_ff00,
        0xffff_00ff,
        0xffff_0000,
        0xff00_00ff,
        0xff00_0000,
    ];
    // Safety: same framebuffer contract as paint_fill (fb base + w*h words).
    unsafe {
        let p = fb as *mut u32;
        for y in 0..h {
            let row = p.add(y * w);
            for x in 0..w {
                row.add(x).write_volatile(BARS[x * 8 / w]);
            }
        }
    }
    crate::arch::aarch64::flush_data_cache_range(fb, fb + w * h * 4);
}

/// Board-local-llm ONLY: the crash-free subset of the native HDMI bring-up.
/// Inherits the first-stage skeleton's live scanout plane and repoints it at
/// the kernel's RESERVED framebuffer (`VGA_MMIO_BASE`, protected from the
/// allocator), then registers it as the boot handoff FB.  This fixes three
/// symptoms with one change:
///   1. the logo / `gui run` were invisible — the kernel drew into a buffer
///      the VOP2 wasn't scanning; now it draws into the scanned FB;
///   2. `llm open` made the screen noisy + the picture vanished — the 656 MB
///      model allocation stomped the skeleton's UNPROTECTED scanout buffer;
///      after repointing, scanout lives in the reserved region the frame
///      allocator never hands out, so the load can't touch it;
///   3. no reprogramming of VOP2 timing/overlay/mixer — the ONLY write is a
///      plane framebuffer-address swap (a page-flip), so it cannot reproduce
///      the intermittent modeset crash that got the full bring-up gated.
/// Geometry is validated before the large `paint_fill` so a garbage plane
/// read can't fault or overrun the reserved region.  Returns false (leaving
/// the skeleton's scanout untouched) on no plane / implausible geometry.
#[cfg(all(
    feature = "board-local-llm",
    any(feature = "display-native-rk3588", feature = "display-native-rk3588s")
))]
fn inherit_uboot_plane_for_llm(uart: &mut drivers::uart::Uart) -> bool {
    const FB: usize = crate::kernel::memory::VGA_MMIO_BASE; // 0xE000_0000, reserved
    const FB_END: usize = 0xF000_0000; // end of the reserved scanout region
    let Some(p) = drivers::vop2_rk3588::probe_uboot_plane() else {
        uart.write_line("nexusai: HDMI: no live skeleton plane — leaving first-stage scanout");
        return false;
    };
    // Guard the plane geometry (defends the paint_fill below + the crash).
    if !(320..=4096).contains(&p.width)
        || !(240..=2160).contains(&p.height)
        || p.stride < p.width
        || p.stride > 8192
    {
        uart.write_line("nexusai: HDMI: implausible skeleton plane geometry — leaving scanout");
        return false;
    }
    let draw_w = p.stride.max(p.width);
    let words = draw_w.saturating_mul(p.height);
    if words == 0 || FB.saturating_add(words.saturating_mul(4)) > FB_END {
        uart.write_line("nexusai: HDMI: plane too large for reserved FB — leaving scanout");
        return false;
    }
    uart.write("nexusai: HDMI: inheriting skeleton plane ".as_bytes());
    uart.write_hex_u64(p.width as u64);
    uart.write("x".as_bytes());
    uart.write_hex_u64(p.height as u64);
    uart.write_line(" -> reserved FB @0xE0000000");
    // U-Boot/skeleton already clocked VOP2; enable_vop2 is idempotent.  Bypass
    // the VOP2 IOMMU before repointing so a raw physical FB address isn't
    // IOVA-translated through a stale table (= scanout garbage).
    drivers::cru_rk3588::enable_vop2();
    let _ = drivers::vop2_rk3588::read_and_bypass_iommu();
    // Clear the reserved FB, then swap the plane onto it (page-flip; no
    // timing/overlay/mixer reprogramming).  repoint_plane_fb uses vop2_rk3588's
    // own accessor, so VOP2_HW_OWNED (set earlier) does not block it.
    paint_fill(FB, words, BOOT_BG);
    drivers::vop2_rk3588::repoint_plane_fb(p.yrgb_off, FB);
    drivers::vga::set_native_handoff_fb(FB, p.width, p.height, p.stride);
    drivers::hdmi_hotplug_rk3588::note_committed_mode(0, p.width, p.height);
    uart.write_line("nexusai: HDMI: scanout moved to reserved FB (logo/GUI visible, load-safe)");
    true
}

// 2026-10-28: additionally gated on soc-rk3588 — display-native-rk3588* no
// longer imply soc-rk3588 (QEMU-virt test-vga-cli-rk3588 builds carry the
// backend WITHOUT the board memory map), and this body is nothing but RK3588
// MMIO (CRU/VOP2/HDMI PHY), which is a fatal external abort off-silicon.
#[cfg(all(
    any(feature = "display-native-rk3588", feature = "display-native-rk3588s"),
    feature = "soc-rk3588"
))]
fn bring_up_native_hdmi_early(uart: &mut drivers::uart::Uart) -> bool {
    uart.write_line("nexusai: HDMI native bring-up: single-pass EDID-driven modeset start");

    // Claim VOP2 ownership so the generic/legacy display_rk3588 configurator (used
    // by vga::set_mode / the boot-splash module) cannot clobber our committed
    // config with its wrong register offsets + Cluster-window setup. vop2_rk3588
    // uses its own register accessor, so this does not affect our writes.
    drivers::display_rk3588::VOP2_HW_OWNED.store(true, core::sync::atomic::Ordering::Release);

    // Native scanout FB — must equal memory::VGA_MMIO_BASE / display_rk3588
    // FRAMEBUFFER_BASE (out of the dynamic-heap window so the allocator can't
    // stomp the buffer the VOP2 is actively scanning).
    const FB: usize = crate::kernel::memory::VGA_MMIO_BASE;

    // ── HARMONIZED PRIMARY PATH: inherit Rockchip U-Boot's live display ─────────
    // Rockchip U-Boot's rockchip_vop2.c already brought VP0→HDMI up correctly
    // (timing, overlay layer-mixer, plane alpha, pixel format) and is actively
    // scanning its boot-logo plane to the panel. Inherit that working setup instead
    // of tearing it down and re-running our own modeset (the hand-rolled overlay/
    // mixer is exactly what kept failing): find U-Boot's live plane, paint our
    // framebuffer, and repoint that plane at it — the ONLY VOP2 write is an address
    // swap (identical to a page-flip). No timing / overlay / mixer reprogramming.
    // ONLY if U-Boot handed off with no active plane do we fall through to our own
    // EDID-driven modeset below (the fallback).
    if let Some(p) = drivers::vop2_rk3588::probe_uboot_plane() {
        uart.write("nexusai: HDMI: inheriting U-Boot plane w=0x".as_bytes());
        uart.write_hex_u64(p.width as u64);
        uart.write(" h=0x".as_bytes());
        uart.write_hex_u64(p.height as u64);
        uart.write(" stride=0x".as_bytes());
        uart.write_hex_u64(p.stride as u64);
        uart.write(" yrgb_off=0x".as_bytes());
        uart.write_hex_u64(p.yrgb_off as u64);
        uart.write_line("");
        // Bypass the VOP2 IOMMU BEFORE repointing the framebuffer.
        // U-Boot may leave the IOMMU with paging enabled pointing at a stale
        // page table. A raw physical address like 0xE0000000 then undergoes IOVA
        // translation through that stale table → wrong physical fetch → VOP2
        // reads garbage instead of our pixels (corrupted / crosshatch display).
        // enable_vop2() is idempotent (U-Boot already has VOP2 clocks on).
        // The IOMMU pre-state is logged so the next boot reveals whether paging
        // was the root cause (non-zero DTE_ADDR = stale paging was active).
        drivers::cru_rk3588::enable_vop2();
        let (m0s, m0d, m1s, m1d) = drivers::vop2_rk3588::read_and_bypass_iommu();
        uart.write("nexusai: HDMI: IOMMU pre-bypass mmu0 stat=0x".as_bytes());
        uart.write_hex_u64(m0s as u64);
        uart.write(" dte=0x".as_bytes());
        uart.write_hex_u64(m0d as u64);
        uart.write(" mmu1 stat=0x".as_bytes());
        uart.write_hex_u64(m1s as u64);
        uart.write(" dte=0x".as_bytes());
        uart.write_hex_u64(m1d as u64);
        uart.write_line(" (bit0=paging_en; non-zero dte=stale_table=root_cause)");

        // Clear our buffer BEFORE switching scanout to it (no stale frame, no
        // garbage). Fill stride-wide so every word — including the VIR padding past
        // the visible width — is the boot background (XRGB8888: VIR stride in 4-byte
        // words == pixels). The boot UI is then composited on top by draw_boot_screen.
        let draw_w = if p.stride >= p.width {
            p.stride
        } else {
            p.width
        };
        paint_fill(FB, draw_w * p.height, BOOT_BG);
        drivers::vop2_rk3588::repoint_plane_fb(p.yrgb_off, FB);
        // Register the inherited+repointed plane as a direct-handoff FB so the boot
        // splash (draw_boot_screen) renders straight into the scanned buffer, honouring
        // the plane's stride.
        drivers::vga::set_native_handoff_fb(FB, p.width, p.height, p.stride);
        // Rate unknown for an inherited plane (0 = unknown); geometry is
        // enough for the hotplug latch-miss restore to estimate the clock.
        drivers::hdmi_hotplug_rk3588::note_committed_mode(0, p.width, p.height);
        uart.write_line("nexusai: HDMI: inherited U-Boot display; IOMMU bypassed + FB repointed");
        return true;
    }
    uart.write_line("nexusai: HDMI: no live U-Boot plane — falling back to own modeset");
    // 5 Plus: HDMI TX level shifters (tx_on GPIOs) must be on before HPD/TMDS.
    #[cfg(feature = "board-orangepi-5-plus")]
    drivers::hdmi_hotplug_rk3588::wire_connector_power();

    // ── Stage 0: clocks + DDC/HPD io-path (NO modeset yet) ──────────────────
    // Reparent VP0's dclk onto the hdptx PHY pixel clock now, BEFORE the PHY
    // (re)locks, so the single ROPLL lock epoch is shared by both the VOP2 raster
    // counter and the TMDS serializer (the "reparent-before-lock" coherence fix).
    // enable_vop2()/route_* are idempotent; set_mode re-runs them before it
    // commits, which is harmless and preserves coherence.
    drivers::cru_rk3588::enable_vop2();
    drivers::cru_rk3588::route_dclk_vop0_to_hdmiphy0();
    drivers::cru_rk3588::enable_hdmitx0();
    // Pin the HDPTX0 PHY reference clock to xin24m ÷1 = exactly 24.000 MHz BEFORE
    // the ROPLL locks. The ROPLL math hardcodes FREF=24MHz; if the boot-ROM/U-Boot
    // left PMU_CLKSEL_CON14's mux on ppll or a non-1 divider, FREF is wrong and the
    // PLL locks OFF-frequency → the skew+crawl that no register comparison catches.
    // The `before` value is the smoking gun: bit14=1 (ppll) or bits[13:9]!=0 (div>1)
    // means the reference clock WAS wrong. (See cru_rk3588::pin_hdptx0_ref_24m.)
    {
        let before = drivers::cru_rk3588::pin_hdptx0_ref_24m();
        uart.write("nexusai: HDPTX0 ref-clk PMU_CLKSEL_CON14 before=0x".as_bytes());
        uart.write_hex_u64(before as u64);
        uart.write(" mux=".as_bytes());
        uart.write(if (before >> 14) & 1 == 0 {
            "xin24m".as_bytes()
        } else {
            "ppll(WRONG!)".as_bytes()
        });
        uart.write(" div=".as_bytes());
        uart.write_hex_u64((((before >> 9) & 0x1f) + 1) as u64);
        uart.write_line(" -> pinned to xin24m/1=24MHz");
    }
    // Wire VP0→HDMI0 + the DDC/HPD io-path (SCLIN/SDAIN + SET_HPD_PATH) so the
    // I2C master can reach the monitor. This is the timing-independent routing
    // factored out of set_mode; the modeset itself happens ONCE, below, at the
    // monitor's native rate.
    drivers::vop2_rk3588::init_hdmi0_io_path();
    // Program the HDMI-QP controller (TIMER_BASE_CONFIG0 = ref-clk rate + the
    // MAINUNIT int masks) so the DDC/I2C master is clocked correctly. DDC is I2C +
    // HPD only — it does NOT need the TMDS PHY lanes, so we read EDID BEFORE the
    // PHY lock (standard hotplug-then-modeset ordering).
    drivers::dw_hdmi_qp_rk3588::enable_hdmi_1080p60_regs_only();
    drivers::dw_hdmi_qp_rk3588::i2cm_init_hw();
    uart.write_line("nexusai: HDMI native bring-up: DDC/HPD io-path live, reading EDID...");

    // ── Stage 1: read EDID, decide the ONE mode to bring up ─────────────────
    // SINGLE-PASS: we never bring up a 1080p intermediate. The two-pass
    // 1080p→2160 live re-modeset does NOT commit on RK3588 VOP2 — the new VP
    // timing never latches into the active bank (verified on hardware: even WITH
    // the SRST_D_VOP0 dclk reset the read-back stayed 2200/1125, not 2080/2222).
    // Bring up ONLY the monitor's preferred mode, once, from a freshly-reset VP0 —
    // mainline's single vop2_crtc_atomic_enable architecture.
    let mut edid = [0u8; 256];
    // (target_timing, rate_khz, width, height) — None => fixed 1080p60 fallback.
    let mut native: Option<(drivers::vop2_rk3588::Timing, u32, usize, usize)> = None;
    let mut sink_caps: Option<drivers::dw_hdmi_qp_rk3588::HdmiCaps> = None;
    match drivers::dw_hdmi_qp_rk3588::ddc_read_edid(&mut edid) {
        Ok(n) => {
            uart.write("nexusai: EDID read OK bytes=0x".as_bytes());
            uart.write_hex_u64(n as u64);
            uart.write(" ext_blocks=0x".as_bytes());
            uart.write_hex_u64(edid[126] as u64);
            uart.write(" hdr:".as_bytes());
            for byte in edid.iter().take(8) {
                uart.write(" ".as_bytes());
                uart.write_hex_u64(*byte as u64);
            }
            uart.write_line(" (expect 0 FF FF FF FF FF FF 0)");
            // A later re-probe whose read comes back damaged uses this one.
            drivers::hdmi_hotplug_rk3588::remember_edid(&edid);
            // Identify the sink's HDMI version + limits from the CEA-861 VSDBs so
            // we drive HDMI 1.0/DVI, 1.4, or 2.0 sinks correctly (scrambling only
            // when the sink actually supports SCDC).
            let caps = drivers::dw_hdmi_qp_rk3588::parse_hdmi_caps(&edid);
            sink_caps = Some(caps);
            uart.write("nexusai: sink HDMI: ".as_bytes());
            uart.write(match caps.version {
                drivers::dw_hdmi_qp_rk3588::HdmiVersion::Dvi => "DVI/1.0 (<=165MHz)".as_bytes(),
                drivers::dw_hdmi_qp_rk3588::HdmiVersion::Hdmi14 => "1.4 (<=340MHz)".as_bytes(),
                drivers::dw_hdmi_qp_rk3588::HdmiVersion::Hdmi20 => "2.0 (<=600MHz)".as_bytes(),
            });
            uart.write(" max_tmds_khz=0x".as_bytes());
            uart.write_hex_u64(caps.max_tmds_khz as u64);
            uart.write(" scdc=".as_bytes());
            uart.write(if caps.scdc_present {
                "yes".as_bytes()
            } else {
                "no".as_bytes()
            });
            uart.write(" cea_ext=".as_bytes());
            uart.write(if caps.has_cea_ext {
                "yes".as_bytes()
            } else {
                "no".as_bytes()
            });
            uart.write_line("");
            // Diagnose the CEA extension (block 1) E-DDC segment read — it failed
            // on the 4K sink (ext_blocks=1 yet cea_ext=no), so version detection
            // can't see the HF-VSDB. Report the exact failure + the first bytes.
            if edid[126] != 0 {
                let mut b1 = [0u8; 128];
                uart.write("nexusai: EDID block1 read: ".as_bytes());
                match drivers::dw_hdmi_qp_rk3588::ddc_read_block(1, &mut b1) {
                    Ok(()) => {
                        uart.write("OK tag=0x".as_bytes());
                        uart.write_hex_u64(b1[0] as u64);
                        uart.write(" dtd_off=0x".as_bytes());
                        uart.write_hex_u64(b1[2] as u64);
                    }
                    Err(drivers::dw_hdmi_qp_rk3588::DdcErr::Nack) => uart.write("NACK".as_bytes()),
                    Err(drivers::dw_hdmi_qp_rk3588::DdcErr::Timeout) => {
                        uart.write("TIMEOUT".as_bytes())
                    }
                }
                uart.write_line("");
            }
            let mut b0 = [0u8; 128];
            b0.copy_from_slice(&edid[..128]);
            match drivers::dw_hdmi_qp_rk3588::edid_preferred_dtd(&b0) {
                Some(d) => {
                    uart.write("nexusai: EDID preferred mode: pixclk_khz=0x".as_bytes());
                    uart.write_hex_u64(d.pixclk_khz as u64);
                    uart.write(" hact=0x".as_bytes());
                    uart.write_hex_u64(d.hact as u64);
                    uart.write(" htotal=0x".as_bytes());
                    uart.write_hex_u64(d.htotal as u64);
                    uart.write(" vact=0x".as_bytes());
                    uart.write_hex_u64(d.vact as u64);
                    uart.write(" vtotal=0x".as_bytes());
                    uart.write_hex_u64(d.vtotal as u64);
                    uart.write_line("");
                }
                None => uart.write_line("nexusai: EDID preferred-DTD parse FAILED"),
            }
            // 2026-12-17: the mode is chosen by the output mode policy
            // (`make flash HDMI_MODE=auto|max|preferred|<W>x<H>[@<Hz>]`,
            // default auto = 3840x2160 when offered, else the monitor's
            // first descriptor as before) from
            // every mode the EDID lists - `hdmi_hotplug_rk3588::select_mode`,
            // shared with the re-probe. `None` = fixed CEA 1080p60 below.
            if let Some(d) = drivers::hdmi_hotplug_rk3588::select_mode(&edid, Some(caps), uart) {
                // Pace the GUI render loop to the actual panel: refresh =
                // pixclk / (htotal*vtotal) of the mode we drive (e.g. 277250 kHz
                // / (2080*2222) = 60 Hz for the 1920x2160 panel) - so the frame
                // cap matches the monitor instead of assuming 1080p60.
                let hz = d.refresh_hz();
                if hz != 0 {
                    drivers::vga::set_display_refresh_hz(hz);
                }
                let t = drivers::vop2_rk3588::Timing::from_dtd(
                    d.hact,
                    d.hsync_start,
                    d.hsync_end,
                    d.htotal,
                    d.vact,
                    d.vsync_start,
                    d.vsync_end,
                    d.vtotal,
                    d.hsync_pos,
                    d.vsync_pos,
                );
                uart.write("nexusai: EDID sync: hsync_pos=".as_bytes());
                uart.write(if d.hsync_pos {
                    "1".as_bytes()
                } else {
                    "0".as_bytes()
                });
                uart.write(" vsync_pos=".as_bytes());
                uart.write(if d.vsync_pos {
                    "1".as_bytes()
                } else {
                    "0".as_bytes()
                });
                uart.write(" -> VO1_CON0 sync_pol=0x".as_bytes());
                uart.write_hex_u64(t.sync_pol as u64);
                uart.write_line("");
                native = Some((t, d.pixclk_khz, d.hact as usize, d.vact as usize));
            }
        }
        Err(e) => {
            uart.write("nexusai: EDID read FAILED=".as_bytes());
            uart.write(match e {
                drivers::dw_hdmi_qp_rk3588::DdcErr::Timeout => "TIMEOUT".as_bytes(),
                drivers::dw_hdmi_qp_rk3588::DdcErr::Nack => "NACK".as_bytes(),
            });
            uart.write(" hpd_status1=0x".as_bytes());
            uart.write_hex_u64(drivers::dw_hdmi_qp_rk3588::read_hpd_status1() as u64);
            uart.write(" i2cm_status0(0xf0)=0x".as_bytes());
            uart.write_hex_u64(drivers::dw_hdmi_qp_rk3588::probe_reg(0xf0) as u64);
            uart.write(" mu1_status(0x3020)=0x".as_bytes());
            uart.write_hex_u64(drivers::dw_hdmi_qp_rk3588::probe_reg(0x3020) as u64);
            uart.write_line("");
        }
    }

    // ── Stage 2: ONE PHY lock + ONE modeset at the chosen rate ──────────────
    // highbr = HDMI 2.0 rate (>340 MHz TMDS) → needs scrambling + 1/40 ratio.
    let (disp_w, disp_h, avi_vic, highbr, pix_khz): (usize, usize, u8, bool, u32) = match native {
        Some((t, rate_khz, w, h)) => {
            // HDMI 2.0 (HIGHBR lanes + 1/40 ratio + scrambling) is needed above
            // 340 MHz, but ONLY if the sink supports it. A >340 MHz mode in the
            // sink's own EDID implies HDMI 2.0 by construction; confirm via the
            // parsed SCDC_Present flag, and if the CEA block was unreadable fall
            // back to inferring it from the rate. Never scramble a sink that
            // advertised SCDC=no (a pure HDMI 1.4 sink can't reach >340 anyway).
            let needs_hdmi20 = drivers::hdptx_rk3588::is_hdmi20_rate((rate_khz as u64) * 1000);
            let sink_allows = sink_caps
                .map(|c| c.scdc_present || !c.has_cea_ext)
                .unwrap_or(true);
            let highbr = needs_hdmi20 && sink_allows;
            uart.write(
                "nexusai: HDMI: bringing up monitor NATIVE mode (single-pass), link=".as_bytes(),
            );
            uart.write_line(if highbr {
                "HDMI2.0 >340MHz (HIGHBR+scramble)"
            } else {
                "HDMI1.4 <=340MHz (LOWBR)"
            });
            // 2026-12-18: a 4K-class mode is drawn at half size and enlarged
            // by the main window (`hdmi_hotplug_rk3588::render_source_for`);
            // the diagnostic blocks go into the buffer at the drawn size.
            let src = drivers::hdmi_hotplug_rk3588::render_source_for(w as u32, h as u32);
            let (pw, ph) = src.map_or((w, h), |(sw, sh)| (sw as usize, sh as usize));
            paint_rgb_blocks(FB, pw, ph); // diagnostic: RED|GREEN|BLUE blocks
            let locked = drivers::hdptx_rk3588::enable_tmds_for_rate((rate_khz as u64) * 1000, 8);
            let _ = drivers::vop2_rk3588::set_mode_src(&t, FB, src);
            uart.write(if locked {
                "nexusai: HDMI: NATIVE PHY locked, mux=0x".as_bytes()
            } else {
                "nexusai: HDMI: NATIVE PHY lock FAILED, mux=0x".as_bytes()
            });
            uart.write_hex_u64(drivers::cru_rk3588::dclk_vop0_mux() as u64);
            uart.write_line("");
            // Non-CEA native mode → AVI VIC 0 (do not advertise a 1080p/16:9 format).
            (w, h, 0u8, highbr, rate_khz)
        }
        None => {
            uart.write_line("nexusai: HDMI: no native EDID mode — fixed 1080p60 fallback");
            paint_bars(FB, 1920, 1080);
            let locked = drivers::hdptx_rk3588::enable_tmds_1080p60();
            drivers::vop2_rk3588::set_mode_1080p60(FB);
            uart.write(if locked {
                "nexusai: HDMI: 1080p60 PHY locked, mux=0x".as_bytes()
            } else {
                "nexusai: HDMI: 1080p60 PHY lock FAILED, mux=0x".as_bytes()
            });
            uart.write_hex_u64(drivers::cru_rk3588::dclk_vop0_mux() as u64);
            uart.write_line("");
            (1920usize, 1080usize, 16u8, false, 148_500u32)
        }
    };
    // Tell the hotplug re-probe what we committed so a later live re-modeset
    // that fails to latch can restore the PHY/link to THIS mode.
    drivers::hdmi_hotplug_rk3588::note_committed_mode(pix_khz, disp_w, disp_h);
    // Re-assert the HDMI-QP controller for the committed mode, sending the correct
    // AVI VIC (0 = non-CEA native mode, 16 = CEA 1080p60) and enabling the TMDS
    // scrambler for HDMI-2.0 (>340 MHz) rates.
    drivers::dw_hdmi_qp_rk3588::enable_hdmi_regs_only(avi_vic, highbr);

    // NOTE: we intentionally do NOT pulse the VP0 dclk-domain reset (SRST_D_VOP0)
    // here. Mainline only fires it from vop2_crtc_output_post_enable gated on
    // `!loader_protect` AND surrounded by frame-start waits
    // (vop2_wait_for_fs_by_done_bit_status) so the reset lands on a frame boundary.
    // Our simplified bare-metal flow has no frame-start sync, so pulsing it mid-
    // scanout reset the pixel pipeline and the active region never recovered →
    // BLACK screen (confirmed: the display showed content while this call targeted
    // the wrong, no-op register, and went black once it correctly fired). The VP
    // raster is already committed by set_mode's cfg_done; a fresh single-pass
    // bring-up starts from a clean VP so the post-enable dclk reset is unnecessary.
    uart.write_line("nexusai: HDMI native bring-up: modeset committed");

    // Program the sink SCDC TMDS config to match the link: HDMI 2.0 (>340 MHz,
    // 4K@60) needs 1/40 ratio + scrambling (0x03), <=340 MHz needs 1/10 + no
    // scramble (0x00). Mirrors mainline dw_hdmi_qp_setup. Must agree with the PHY
    // HIGHBR/LOWBR lanes and SCRAMB_CONFIG0 or the link is invalid (no signal).
    {
        let s = drivers::dw_hdmi_qp_rk3588::scdc_force_tmds(highbr);
        uart.write("nexusai: SCDC: supported=".as_bytes());
        uart.write(if s.supported {
            "1".as_bytes()
        } else {
            "0 (HDMI1.4: ratio fixed 1/10)".as_bytes()
        });
        if s.supported {
            uart.write(" TMDS_CONFIG before=0x".as_bytes());
            uart.write_hex_u64(s.before as u64);
            uart.write(" after=0x".as_bytes());
            uart.write_hex_u64(s.after as u64);
            uart.write(" wr=".as_bytes());
            uart.write(match s.wr {
                0 => "OK".as_bytes(),
                1 => "NACK".as_bytes(),
                _ => "TIMEOUT".as_bytes(),
            });
            uart.write(" (bit1=clk-ratio-1/40, bit0=scramble)".as_bytes());
        }
        uart.write_line("");
    }

    // ── Diagnostics: PHY datapath + TX video-monitor + committed VOP2 timing ──
    {
        let (con0, lntop) = drivers::hdptx_rk3588::dump_phy_datapath();
        uart.write("nexusai: HDMI: GRF_HDPTX_CON0=0x".as_bytes());
        uart.write_hex_u64(con0 as u64);
        uart.write(" lntop0200=0x".as_bytes());
        uart.write_hex_u64(lntop as u64);
        uart.write_line(" (CON0 bit0=0 => HDMI datapath)");
        // VIDEO_MONITOR_STATUS = the TX-measured input timing from the VOP. vmon2
        // hi=htotal lo=hactive; for native 2160 expect htotal=0x820(2080)
        // hact=0x780(1920); a 0x898(2200)/0x780 means VP still rasters 1080p timing.
        let qp = drivers::dw_hdmi_qp_rk3588::read_status();
        uart.write("nexusai: HDMI-QP vmon0=0x".as_bytes());
        uart.write_hex_u64(qp.video_monitor_status0 as u64);
        uart.write(" vmon2=0x".as_bytes());
        uart.write_hex_u64(qp.video_monitor_status2 as u64);
        uart.write(" vmon3=0x".as_bytes());
        uart.write_hex_u64(qp.video_monitor_status3 as u64);
        uart.write(" link_cfg0=0x".as_bytes());
        uart.write_hex_u64(qp.link_config0 as u64);
        uart.write_line("");
        // PHY ROPLL CMN snapshot vs Armbian's known-good 277.25 capture. If ANY of
        // these differ, our PHY is at a wrong rate (the shear/flutter). Expected
        // (Armbian): 0x51=0x74 0x55=0x74 0x59=0x11 0x5a=0x10 0x60=0x2D(45)
        // 0x65=0x17(23) 0x6c=0x04 0x70=0x0F(15) 0x86=0x11.
        let cmn = drivers::hdptx_rk3588::phy_cmn_snapshot();
        let labels: [&str; 14] = [
            "0x51_mdiv",
            "0x55_mdivafc",
            "0x59_pdiv",
            "0x5a_sdiv",
            "0x5e_sdmen",
            "0x60_sdmdeno",
            "0x64_sdmsign",
            "0x65_sdmnum",
            "0x69_sdcn",
            "0x6c_sdcnum",
            "0x70_sdcdeno",
            "0x74_ssc",
            "0x86_pcg",
            "grf_status",
        ];
        for (i, v) in cmn.iter().enumerate() {
            uart.write("nexusai: PHY CMN ".as_bytes());
            uart.write(labels[i].as_bytes());
            uart.write("=0x".as_bytes());
            uart.write_hex_u64(*v as u64);
            uart.write_line("");
        }
    }
    // Committed VOP2 state. The KEY check: vp_htotal_hs_end / vp_vtotal_vs_end MUST
    // match the bring-up mode. For native 2160 that is 0x0820.. / 0x08AE..; a stale
    // 0x0898../0x0465.. means the VP timing never latched (the bug we are fixing).
    fn dvreg(uart: &mut drivers::uart::Uart, label: &str, v: u32) {
        uart.write("nexusai: VOP2 ".as_bytes());
        uart.write(label.as_bytes());
        uart.write("=0x".as_bytes());
        uart.write_hex_u64(v as u64);
        uart.write_line("");
    }
    let ps = drivers::vop2_rk3588::probe_state_1080p60();
    dvreg(uart, "cfg_done", ps.cfg_done);
    dvreg(uart, "vp_dsp_ctrl", ps.vp_dsp_ctrl);
    dvreg(uart, "vp_clk_ctrl", ps.vp_clk_ctrl);
    dvreg(uart, "vp_htotal_hs_end", ps.vp_htotal_hs_end);
    dvreg(uart, "vp_vtotal_vs_end", ps.vp_vtotal_vs_end);
    dvreg(uart, "cluster_win0_yrgb_mst", ps.cluster_win0_yrgb_mst);
    dvreg(uart, "cluster_win0_vir", ps.cluster_win0_vir);
    dvreg(uart, "ovl_layer_sel", ps.ovl_layer_sel);
    // ACTIVE Esmart0 window (the one composited): ctrl(bit0=region-en, [5:1]=fmt),
    // YRGB_MST (must = FB 0xE0000000), VIR (stride in DWORDs = width), ACT/DSP_INFO
    // = (h-1)<<16|(w-1), DSP_ST. A black active region with correct VP timing means
    // this window isn't fetching/showing the FB.
    let es = drivers::vop2_rk3588::probe_esmart0();
    dvreg(uart, "esmart0_ctrl", es[0]);
    dvreg(uart, "esmart0_yrgb_mst", es[1]);
    dvreg(uart, "esmart0_vir", es[2]);
    dvreg(uart, "esmart0_act_info", es[3]);
    dvreg(uart, "esmart0_dsp_info", es[4]);
    dvreg(uart, "esmart0_dsp_st", es[5]); // expect 0 (active-relative top-left)
    dvreg(uart, "esmart0_ctrl1", es[6]); // expect 0x7060 (AXI read-IDs)
    dvreg(uart, "esmart0_scl_ctrl", es[7]); // expect 0x44 (scaler datapath on)
    dvreg(uart, "esmart0_ctrl0", es[8]); // expect 0x04 (csc mode)
                                         // Framebuffer read-back: confirm paint_rgb_blocks actually filled the FB the
                                         // window points at. FB[0] should be RED (0x00ff0000), FB[mid] GREEN, FB[end-1]
                                         // BLUE. If these read 0x0, the FB isn't painted (mapping/paint issue, not VOP).
    unsafe {
        let fbp = crate::kernel::memory::VGA_MMIO_BASE as *const u32;
        let px = disp_w.saturating_mul(disp_h);
        dvreg(uart, "fb[0]", fbp.read_volatile());
        dvreg(uart, "fb[mid]", fbp.add(px / 2).read_volatile());
        if px > 0 {
            dvreg(uart, "fb[end]", fbp.add(px - 1).read_volatile());
        }
    }
    // (The overlay/mixer/power-domain/IOMMU read-back instrumentation that lived here
    // was removed once the inherit-U-Boot-plane primary path was proven on hardware —
    // this fallback own-modeset branch is only reached when U-Boot hands off with no
    // active plane, and the diagnostics were specific to debugging that modeset.)

    // Do NOT call vga::set_mode()/draw_boot_screen() here. On RK3588 those route
    // through display_native -> display_rk3588::set_mode, a SEPARATE, generic VOP2
    // configurator that uses WRONG register offsets (it writes VP0 timing to
    // 0xC04/0xC0C — but 0xC0C is actually VP_CLK_CTRL, the dclk divider) and
    // re-enables the Cluster window with stride = width*4. Running it AFTER our
    // careful vop2_rk3588::set_mode CLOBBERED the committed config — corrupting the
    // dclk divider and re-pointing scanout at a mis-strided Cluster window — which
    // is exactly the stride-walk + colour corruption seen on screen (vertical RGB
    // blocks rendered as horizontal mis-coloured stripes). vop2_rk3588 owns the
    // VOP2; leave its committed configuration untouched.
    // Tell the software compositor the real resolution WITHOUT reprogramming the
    // VOP2 (set_native_mode_dims only writes mode_width/height, it does NOT route
    // through display_rk3588). Required so draw_boot_screen()/flush_mmio() use the
    // correct size + stride; leaving mode_width/height at 0 makes draw_boot_screen
    // index by zero and panic, which drops the HDMI signal entirely.
    //
    // 2026-12-16 (Orange Pi 5 Plus, vendor-SPL boot: no U-Boot plane to
    // inherit, so THIS branch is the live one): dims alone left mmio_base
    // unset, so nothing the console drew ever reached the scanned buffer and
    // the monitor showed the pre-boot fill (blue) forever (`vga` printed
    // mmio=0 flush_ok=0). Register the scanned buffer the way the hotplug
    // reprobe's full path does: Esmart0 scans VGA_MMIO_BASE with VIR = hact.
    // 2026-12-18: under a scaled main window the buffer is the DRAWN size
    // (`vop2_rk3588::primary_source`, half a 4K-class mode); the committed
    // mode noted above stays the screen's.
    let (fb_w, fb_h) = drivers::vop2_rk3588::primary_source()
        .map_or((disp_w, disp_h), |(sw, sh)| (sw as usize, sh as usize));
    drivers::vga::set_native_handoff_fb(kernel::memory::VGA_MMIO_BASE, fb_w, fb_h, fb_w);
    uart.write_line(if (fb_w, fb_h) == (disp_w, disp_h) {
        "nexusai: HDMI native bring-up: VOP2 config retained; scanout buffer registered"
    } else {
        "nexusai: HDMI native bring-up: VOP2 config retained; scanout buffer registered at half size (scaled by the display; `hdmi scale off` draws at the mode's size)"
    });
    true
}

#[cfg(not(all(
    any(feature = "display-native-rk3588", feature = "display-native-rk3588s"),
    feature = "soc-rk3588"
)))]
fn bring_up_native_hdmi_early(_uart: &mut drivers::uart::Uart) -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "C" fn kmain_secondary() -> ! {
    // ── HVF SMP correctness invariant ────────────────────────────────────
    // Pre-MMU, HVF on Apple Silicon refuses LDXR / STXR — any atomic op
    // before `vm::bootstrap_secondary()` takes a synchronous abort with
    // DFSC=0x35 and the secondary never reaches Rust again (the VM
    // doesn't even surface the fault syndrome cleanly).  Therefore NO
    // atomic-using code may run before the MMU is on.
    //
    // `Uart::new()` and `write_line` use `UART_INITIALIZED` and
    // `UART_TX_LOCK` (AtomicBool) for their TX-mutex, so the early
    // debug print MUST come after `bootstrap_secondary()`.  The MSR-
    // only steps below (CPACR / DAIF / VBAR writes) are safe pre-MMU
    // because they don't touch memory.
    //
    // Stackless raw-MMIO is acceptable pre-MMU (a `str w3, [x_pl011]`
    // is a plain store, not an exclusive) — drop a single-byte
    // breadcrumb so we can confirm the secondary made it here even
    // when something below blows up.
    #[cfg(feature = "soc-rk3588")]
    unsafe {
        core::ptr::write_volatile(0xFEB5_0000 as *mut u32, b's' as u32);
    }
    #[cfg(not(feature = "soc-rk3588"))]
    // Safety: 0x0900_0000 is the QEMU virt PL011 data register — the pre-driver breadcrumb write (see comment above).
    unsafe {
        core::ptr::write_volatile(0x0900_0000 as *mut u32, u32::from(b's'));
    }

    arch::aarch64::enable_fp_simd();
    arch::aarch64::disable_interrupts();
    kernel::interrupts::install_vectors();

    // Enable MMU (identical mapping to primary).  Uses a plain volatile
    // load to wait for the primary's page-table publication, NOT an
    // atomic load — see the comment at the top of bootstrap_secondary().
    kernel::vm::bootstrap_secondary();
    // FAULT (2026-09-29, APPX core-kernel-v02): take SErrors on this core
    // too, unless one is already latched (see fault::serror_init).
    if !arch::aarch64::serror_pending() {
        arch::aarch64::unmask_serror();
    }

    // MMU is on — atomics are safe from this line forward.
    //
    // NB: there used to be `nexusai: secondary core early boot` and
    // `nexusai: core N mmu enabled` UART writes here.  They were
    // single-core debug aids back when SMP-on-HVF didn't actually
    // bring up secondaries.  Now that HVF SMP works, 7 secondaries
    // simultaneously enter this region within microseconds of each
    // other and all contend for `UART_TX_LOCK` against the primary's
    // boot-message stream AND the operator's prompt echo.  The lock's
    // 1 M-spin recovery clears the deadlock eventually but the
    // resulting starvation makes the shell prompt non-responsive
    // for a noticeable beat after boot — operators reported "I can
    // no longer write in console" symptoms.  The pre-MMU MMIO
    // breadcrumb (write_volatile of 's') already confirms each
    // secondary made it here; reducing UART chatter to one byte
    // per secondary keeps boot diagnostic visible without saturating
    // the lock.

    let core_id = arch::aarch64::get_core_id() as u8;

    // Record the raw MPIDR for the `smp` diagnostic (atomics are safe now —
    // MMU is on).  Slot by arrival order so entries never alias even if
    // every core computes the same core_id.
    {
        let raw: u64;
        // SAFETY: MPIDR_EL1 read, EL1+.
        unsafe {
            core::arch::asm!("mrs {0}, mpidr_el1", out(reg) raw, options(nomem, nostack));
        }
        let slot = SECONDARY_ENTER_COUNT.fetch_add(1, Ordering::AcqRel);
        if slot < SECONDARY_MPIDR.len() {
            SECONDARY_MPIDR[slot].store(raw, Ordering::Release);
        }
    }

    // Wait for primary to set up kernel services
    while !secondary_boot_released() {
        arch::aarch64::wait_for_event();
    }

    // SP1 (AMP): a released secondary runs ONLY the lock-free llm_workers
    // mailbox, the lock-free demo-stream worker (core 1), or parks.
    //
    // demo_stream_worker_loop was re-architected AFTER the SP1 gate
    // (8c5c376d) retired it: it performs zero heap allocations (JPEG
    // decode_into a core-1-only static scratch, so it never touches the
    // MicroPython allocator lock), publishes frames through the
    // DEMO_STREAM_WRITE_SEQ seqlock, and touches no scheduler/Python/GC
    // state — the same lock-free worker class as llm_workers, hence legal
    // under the SP1 invariant. Ungated again 2026-10-28: with core 1 parked,
    // demo:mjpeg had no frame producer at all, `stream_worker_alive()` stayed
    // false, cv2.py never opened the native path, and
    // cv2.probe_demo_mjpeg_progress (make test-gui-python /
    // test_gui_python_frame_progress.expect) could never observe
    // native=True — the whole native-blit path was dead code in default
    // builds.
    //
    // The genuinely single-core-only roles below (boot video autoplay,
    // cooperative service/agent schedulers) still corrupt shared state when
    // run concurrently with the boot CPU, so they remain compiled out unless
    // the `smp-secondary-tasks` feature is enabled (SP2). See
    // docs/superpowers/specs/2026-06-19-kernel-smp-sp1-design.md.
    if core_id == 1 {
        // Boot-video autoplay stays SP2-gated: play_demo() drives the VGA
        // driver and timer directly from a secondary and is not vetted
        // SMP-safe (unlike the lock-free worker loop below).
        #[cfg(feature = "smp-secondary-tasks")]
        if ENABLE_BOOT_VIDEO_AUTOPLAY {
            kernel::video::play_demo();
        }
        kernel::video::demo_stream_worker_loop();
    }

    #[cfg(feature = "smp-secondary-tasks")]
    {
        if SERVICE_WORKER_CORE.load(Ordering::Acquire) == core_id {
            run_secondary_service_worker(core_id);
        }

        if AGENT_WORKER_CORE.load(Ordering::Acquire) == core_id {
            run_agent_worker(core_id);
        }
    }

    // LLM cross-core matvec worker — claims tiles from the global mailbox
    // whenever the primary publishes a job; spins on WFE otherwise. Never
    // returns. This is the only work a secondary does in SP1 (AMP).
    match kernel::smp::secondary_role(
        cfg!(feature = "smp-secondary-tasks"),
        core_id == 1,
        SERVICE_WORKER_CORE.load(Ordering::Acquire) == core_id,
        AGENT_WORKER_CORE.load(Ordering::Acquire) == core_id,
        kernel::llm_workers::is_assigned(core_id) || kernel::llm_workers::is_reserve(core_id),
    ) {
        kernel::smp::SecondaryRole::LlmWorker => kernel::llm_workers::run_worker(core_id),
        kernel::smp::SecondaryRole::Park => { /* fall through to the wfe park loop below */ }
    }

    loop {
        // Secondary cores keep interrupts masked; park them with WFE/SEV
        // rather than WFI so they don't rely on IRQ wakeup semantics.
        arch::aarch64::wait_for_event();
    }
}

// 2026-11-29 (owner decision: never ship single-core, use all cores).
// `single_core` skips the PSCI secondary bring-up; it exists for the
// QEMU/HVF gates (`qemu-hvf`), where one vCPU is a host constraint.  Every
// RK3588 image boots through BL31 and runs all 8 cores, so a board build
// that asks for it is a mistake caught here rather than a slow card.
// 2026-12-19: the simulated Bluetooth controller answers as a radio that
// does not exist; a board image with it would show a sensor that is not
// there.
#[cfg(all(feature = "bt-sim", feature = "soc-rk3588"))]
compile_error!("bt-sim is a QEMU bench feature: a board image uses a real controller (bt-usb)");

#[cfg(all(feature = "single_core", feature = "soc-rk3588"))]
compile_error!(
    "single_core is a QEMU/HVF-only feature: RK3588 board images always run all cores (BL31 + PSCI)"
);

extern "C" {
    fn _start();
}

#[unsafe(no_mangle)]
pub extern "C" fn kmain() -> ! {
    // Save FDT pointer before BSS zero wipes the atomics set by boot.S
    let saved_fdt = kernel::bootinfo::get_fdt_ptr_raw();
    // --- HVF debug probe: '1' fires right before zero_bss ---
    early_boot_probe(b'1');
    arch::aarch64::zero_bss();
    // --- HVF debug probe: '2' fires right after zero_bss ---
    early_boot_probe(b'2');
    // Restore FDT pointer after BSS zero
    if saved_fdt != 0 && saved_fdt != 0xDEAD_BEEF {
        kernel::bootinfo::boot_set_fdt_ptr(saved_fdt);
    }
    arch::aarch64::enable_fp_simd();
    // --- HVF debug probe: '3' fires after enable_fp_simd ---
    early_boot_probe(b'3');
    kernel::cpufeatures::init();
    // --- HVF debug probe: '4' fires after cpufeatures::init ---
    early_boot_probe(b'4');
    arch::aarch64::disable_interrupts();
    kernel::interrupts::install_vectors();
    // --- HVF debug probe: '5' fires after install_vectors ---
    early_boot_probe(b'5');

    // ── MMU on BEFORE the first exclusive (LDXR/STXR) ───────────────────
    // Moved up from below the build banner (2026-07-11, BL31 boot chain):
    // under BL31 the kernel enters EL1 NON-SECURE for the first time on
    // silicon, and the very first `uart.write_line` below takes
    // `UART_TX_LOCK.compare_exchange` — an exclusive to pre-MMU
    // Device-nGnRnE memory, which data-aborts (EC=0x25, the same
    // DFSC=0x35 class the HVF-SMP note below describes); the abort
    // handler's own lock_tx then re-aborts, so the boot dies right after
    // the 'S' breadcrumb with a single TRAP_EC=0x25 marker.  The old
    // direct-jump chain never hit this because the kernel ran at EL3.
    // bootstrap_identity_map's dependencies (BSS, link-time symbols, raw
    // static page-table writes, MSRs) are all satisfied at this point —
    // see the HVF comment below for the original analysis.
    kernel::vm::bootstrap_identity_map();
    early_boot_probe(b'M');

    let mut uart = drivers::uart::Uart::new();
    // --- HVF debug probe: '6' after Uart::new ---
    early_boot_probe(b'6');

    // Build identity FIRST: which kernel is this? (git short hash baked by
    // build.rs; also via `uname -a`.) A stale flash is spotted in one glance
    // at the boot log instead of guessing from behavior.
    uart.write_line(concat!("nexusai: build ", env!("NEXUSAI_BUILD_GIT")));

    // ── HVF SMP fix: MMU on before any LDXR/STXR ────────────────────────
    // Apple HVF tolerates non-exclusive atomics (LDARB/STLRB) on pre-MMU
    // Device memory even with multiple vCPUs, but it REFUSES exclusives
    // (LDXR/STXR — the building blocks of compare_exchange and any other
    // CAS-based primitive) unless the target memory is Normal-Cacheable.
    // With single_core that was always one vCPU and HVF accepted the
    // exclusives anyway; under qemu-hvf-smp the first pre-MMU CAS traps
    // with DFSC=0x35 ("unsupported exclusive/atomic access") and the
    // exception handler — which itself uses UART_TX_LOCK CAS for its
    // diagnostic prologue — recurses until the stack overflows.
    //
    // Diagnosed by the per-step probe band (`a` `p1` `q1` `R1` then
    // immediate XCPT): the trap fires inside the very first
    // `uart.write_line` in the cpu_on loop, specifically at the
    // `UART_TX_LOCK.compare_exchange` in `lock_tx`.
    //
    // Fix: enable the MMU here, BEFORE the cpu_on loop and BEFORE every
    // subsequent atomic op in this function.  bootstrap_identity_map
    // depends only on:
    //   * BSS (zeroed at probe 2)
    //   * link-time symbols (compile-time constants)
    //   * raw pointer writes to static page-table arrays
    //   * MSR setup of MAIR/TCR/TTBR0/SCTLR
    //   * one final non-exclusive `PAGE_TABLES_READY.store(true, Release)`
    // — no heap, no allocator, no scheduler.  Safe to call here.  This
    // also has the side benefit that secondaries see PAGE_TABLES_READY
    // already true when they reach `vm::bootstrap_secondary`, so they
    // never spin in the readiness wait.
    //
    // 2026-07-11: the call itself moved further up, above the first
    // `uart.write_line` — under the BL31 chain (EL1 non-secure) even that
    // first CAS aborts on silicon.  The analysis above still governs.

    // Verify text-tail L3 split: read back descriptor for the first gap page
    // (slot 0xFC = page PA 0x402FC000, inside the NX gap) and print it.
    // Expected: bits 54+53 (UXN+PXN) SET, AF set, valid.  If 0 or missing
    // those bits, the split did not land in RAM or the flush failed.
    {
        let gap_desc = kernel::vm::read_l3_tail_descriptor(0xFC);
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write("L3_GAP_DESC[0xFC]=0x".as_bytes());
        uart.write_hex_u64(gap_desc);
        let uxn = (gap_desc >> 54) & 1;
        let pxn = (gap_desc >> 53) & 1;
        let af = (gap_desc >> 10) & 1;
        let valid = gap_desc & 0x3;
        uart.write(" UXN=".as_bytes());
        uart.write_dec(uxn as u32);
        uart.write(" PXN=".as_bytes());
        uart.write_dec(pxn as u32);
        uart.write(" AF=".as_bytes());
        uart.write_dec(af as u32);
        uart.write(" V=".as_bytes());
        uart.write_dec(valid as u32);
        uart.write_line("");
    }

    // Wake up secondary cores using PSCI
    // Skip on single-core configs or if PSCI is not available (e.g. some HVF configs)
    // Cores 1..3: video / service / agent (existing); cores 4..7: LLM matvec
    // workers (cross-core parallel Q4 matvec dispatch — see kernel/llm_workers.rs).
    early_boot_probe(b'a');
    let boot_cores: u64 = if cfg!(feature = "single_core") { 0 } else { 7 };
    let mut service_worker_core = NO_SERVICE_WORKER_CORE;
    let mut agent_worker_core = NO_AGENT_WORKER_CORE;
    let mut cpu_on_ok: u32 = 0;
    for i in 1..=boot_cores {
        // Probe 'p' + digit of i = "I'm about to call psci::cpu_on for
        // core <i>".  If the next char printed is the bare 'p<i>' with
        // no following 'q<i>', the trap was inside psci::cpu_on (which
        // may use atomics for its SMC plumbing).
        early_boot_probe(b'p');
        early_boot_probe(b'0' + i as u8);
        let entry = _start as *const () as usize as u64;
        // PSCI target_cpu is an MPIDR affinity value.  On RK3588 core i is
        // at MPIDR i<<8 (index in Aff1; cores 0x000/0x100/0x400/... per
        // rk3588-base.dtsi) — NOT the raw i, which targets non-existent
        // MPIDRs so no secondary ever actually started (the whole reason
        // WORKER_COUNT stayed 0).  QEMU-virt uses the raw i (index in Aff0).
        let target = if cfg!(feature = "soc-rk3588") {
            i << 8
        } else {
            i
        };
        let result = kernel::psci::cpu_on(target, entry, 0);
        // Probe 'q' + digit = "psci::cpu_on returned for core <i>".
        early_boot_probe(b'q');
        early_boot_probe(b'0' + i as u8);
        let mut buf = [0u8; 64];
        if let Err(e) = result {
            let prefix = b"nexusai: psci cpu_on failed for core ";
            buf[..prefix.len()].copy_from_slice(prefix);
            let mut pos = prefix.len();
            pos += fmt_dec(i as u32, &mut buf[pos..]);
            let mid = b" error ";
            buf[pos..pos + mid.len()].copy_from_slice(mid);
            pos += mid.len();
            // hex format the error
            let hex = b"0x";
            buf[pos..pos + hex.len()].copy_from_slice(hex);
            pos += hex.len();
            let hex_digits = b"0123456789ABCDEF";
            let ev = e as u64;
            for shift in (0..16).rev() {
                let nibble = ((ev >> (shift * 4)) & 0xF) as usize;
                if pos < buf.len() {
                    buf[pos] = hex_digits[nibble];
                    pos += 1;
                }
            }
            // Probe 'r' + digit = "about to uart.write_line for the
            // failure branch on core <i>".  write_line acquires
            // UART_TX_LOCK via atomic CAS — that's the most likely
            // pre-MMU HVF trap point under qemu-hvf-smp.
            early_boot_probe(b'r');
            early_boot_probe(b'0' + i as u8);
            uart.write_line(
                core::str::from_utf8(&buf[..pos]).unwrap_or("nexusai: psci cpu_on failed"),
            );
        } else {
            let prefix = b"nexusai: psci cpu_on success for core ";
            cpu_on_ok += 1;
            buf[..prefix.len()].copy_from_slice(prefix);
            let mut pos = prefix.len();
            pos += fmt_dec(i as u32, &mut buf[pos..]);
            // Probe 'R' + digit = "about to uart.write_line for the
            // success branch on core <i>".  Same atomic concern as 'r'.
            early_boot_probe(b'R');
            early_boot_probe(b'0' + i as u8);
            uart.write_line(
                core::str::from_utf8(&buf[..pos]).unwrap_or("nexusai: psci cpu_on success"),
            );
            // 2026-11-29 ("use all cores"): cores 2-3 are set aside for the
            // service / agent schedulers only when the feature that starts
            // them is built in.  Without it they used to park for good;
            // they are now reserve LLM workers (out of the pool until
            // `npu pool little on`, see `llm_workers::assign_reserve`).
            let secondary_tasks = cfg!(feature = "smp-secondary-tasks");
            if secondary_tasks && i > 1 && service_worker_core == NO_SERVICE_WORKER_CORE {
                service_worker_core = i as u8;
            } else if secondary_tasks && i > 1 && agent_worker_core == NO_AGENT_WORKER_CORE {
                agent_worker_core = i as u8;
            } else if i == 2 || i == 3 {
                kernel::llm_workers::assign_reserve(i as u8);
            } else if i >= 4 {
                // Cores 4..7 (when present) are dedicated to the LLM
                // cross-core matvec worker pool.  Each one will land in
                // `kernel::llm_workers::run_worker` after MMU bring-up
                // and spin in WFE until the primary publishes a job.
                kernel::llm_workers::assign(i as u8);
            }
        }
    }
    // Probe 'b' = "for loop done, about to atomic-store
    // SERVICE_WORKER_CORE/AGENT_WORKER_CORE".  AtomicU8::store on BSS is
    // a STLRB which HVF may also refuse pre-MMU.
    early_boot_probe(b'b');
    SERVICE_WORKER_CORE.store(service_worker_core, Ordering::Release);
    AGENT_WORKER_CORE.store(agent_worker_core, Ordering::Release);
    // Probe 'c' = "atomic stores done".  If 'c' prints but no later probe
    // does, the trap is in Timer::new() or init_global_backend().
    early_boot_probe(b'c');
    let mut timer = drivers::timer::Timer::new();
    // Probe 'd' = "Timer::new() returned".
    early_boot_probe(b'd');
    let boot_npu = drivers::npu::init_global_backend();
    // --- HVF debug probe: 'A' after init_global_backend ---
    early_boot_probe(b'A');
    kernel::memory::init_dynamic_heap();
    // --- HVF debug probe: 'B' after init_dynamic_heap ---
    early_boot_probe(b'B');
    kernel::allocator::BOOT_ALLOCATOR.init();
    // High-DRAM model region — RE-ENABLED 2026-08-23 (planner-slot M1).
    // The 2026-07-04 corruption (wild free-list pointer, LLM on scalar CPU
    // at 0.11 tok/s) is root-caused to TWO defects, both fixed:
    //   1. MODEL_HEAP spanned the full [4, 16) GiB window on a board with
    //      8 GB fitted — the allocator walked mapped-but-absent DRAM.  The
    //      range is now clamped by `highdram::configured_range()`
    //      (NEXUSAI_RAM_GB build env, default 8) and the vm map is bounded
    //      to the same fitted size.
    //   2. `rknpu::mem::alloc_coherent` allocated through the global
    //      DualHeap, so >=128 MiB DMA staging buffers (1.5B classifier int8
    //      cache ~233 MB) routed high, failed the u32-PA check, and dropped
    //      the NPU offload — it now pins to the low BOOT_ALLOCATOR.
    // Init is additionally gated on a write/readback sweep of the clamped
    // window; on failure the heap stays disabled and everything keeps
    // routing to the proven low-DRAM BOOT_ALLOCATOR (packs that no longer
    // fit OOM cleanly instead of corrupting).
    //
    // NOTE (2026-11-06): deliberately NOT enabled on qemu-hvf — the QEMU
    // `extended-ram` heap already extends past 4 GiB (50% of RAM), so a
    // [4 GiB, fit) MODEL_HEAP would overlap it.  QEMU grows the LOW heap
    // instead (see `memory.rs` extended-ram fallback + the vm.rs L1 blocks).
    #[cfg(all(feature = "soc-rk3588", feature = "npu-high-dram-model-heap"))]
    {
        let mut hd_uart = drivers::uart::Uart::new();
        #[cfg(feature = "soc-rk3588")]
        let ram_gib = {
            // Runtime fitted-RAM detection (2026-10-08): decode the Rockchip
            // DDR blob's sys_reg density words (PMU1GRF os_reg[2..5]) instead of
            // trusting only the NEXUSAI_RAM_GB build env — a 16 GiB board
            // flashed with an 8 GiB image was silently wasting half its DRAM.
            // The env stays as the fallback when the decode is implausible, and
            // the sweep below remains the final gate either way.
            const PMU1GRF_OS_REG2: usize = 0xFD58_A208;
            const PMU1GRF_OS_REG4: usize = 0xFD58_A210;
            let (r2a, r3a, r2b, r3b) = unsafe {
                (
                    (PMU1GRF_OS_REG2 as *const u32).read_volatile(),
                    ((PMU1GRF_OS_REG2 + 4) as *const u32).read_volatile(),
                    (PMU1GRF_OS_REG4 as *const u32).read_volatile(),
                    ((PMU1GRF_OS_REG4 + 4) as *const u32).read_volatile(),
                )
            };
            match kernel::dram_size::detected_ram_gib(r2a, r3a, r2b, r3b) {
                Some(g) => {
                    let mut buf = [0u8; 96];
                    let mut pos = 0usize;
                    let prefix = b"nexusai: dram ";
                    buf[..prefix.len()].copy_from_slice(prefix);
                    pos += prefix.len();
                    pos += fmt_dec(g as u32, &mut buf[pos..]);
                    let suffix = b" GiB detected via PMU1GRF sys_reg";
                    buf[pos..pos + suffix.len()].copy_from_slice(suffix);
                    pos += suffix.len();
                    hd_uart.write_line(
                        core::str::from_utf8(&buf[..pos]).unwrap_or("nexusai: dram detected"),
                    );
                    g
                }
                None => {
                    hd_uart
                        .write_line("nexusai: dram sys_reg decode invalid, using NEXUSAI_RAM_GB");
                    kernel::highdram::configured_ram_gib()
                }
            }
        };
        #[cfg(not(feature = "soc-rk3588"))]
        let ram_gib = kernel::highdram::configured_ram_gib();
        // heap_range_for_ram: ends at the first firmware hole (16+ GB boards).
        match kernel::highdram::heap_range_for_ram(ram_gib << 30) {
            Some((base, end)) => {
                if kernel::memory::sweep_validate_high_dram(base, end) {
                    kernel::allocator::MODEL_HEAP.init_with_range(base, end);
                    kernel::allocator::MODEL_HEAP.set_quiet_oom(true);
                    // Give freed model memory back to the bump tail so the
                    // window defragments on unload instead of needing a
                    // reboot between model switches (2026-11-14).
                    kernel::allocator::MODEL_HEAP.set_reclaim_tail(true);
                    hd_uart.write_line("nexusai: model-heap online (high DRAM, sweep passed)");
                } else {
                    hd_uart.write_line(
                        "nexusai: WARNING model-heap sweep FAILED — high DRAM disabled, low heap only",
                    );
                }
            }
            None => {
                hd_uart.write_line("nexusai: model-heap skipped (no DRAM above 4 GiB configured)");
            }
        }
    }
    // --- HVF debug probe: 'C' after BOOT_ALLOCATOR.init ---
    early_boot_probe(b'C');
    kernel::frame_allocator::PAGE_FRAMES.init();
    // HDMI IN capture ring (2 x 25.3 MiB, 4K-sized) before anything else
    // takes the 256 MiB frame pool below 4 GiB (2026-12-16).
    drivers::camera::hdmi_reserve_ring();
    // --- HVF debug probe: 'D' after PAGE_FRAMES.init ---
    early_boot_probe(b'D');

    let heap = kernel::memory::heap_range();
    let heap_bytes = heap.size_bytes();
    let mut scheduler = kernel::scheduler::Scheduler::<10>::new();
    // --- HVF debug probe: 'E' after Scheduler::new ---
    early_boot_probe(b'E');

    if !QUIET_BOOT_LOGS {
        print_boot_logo(&mut uart);
        // Print device identity (bold name, dim metadata — content unchanged)
        uart.write(b"\x1b[1m");
        uart.write_line(kernel::branding::DEVICE_NAME);
        uart.write(b"\x1b[0m\x1b[2m");
        uart.write_line(kernel::branding::DEVICE_ID);
        uart.write_line(kernel::branding::SERIAL_NUMBER);
        uart.write_line(kernel::branding::FIRMWARE_VERSION);
        // Build identity, so "which build is on the board?" is never a guess.
        uart.write(b"build ");
        uart.write_line(kernel::branding::BUILD_COMMIT);
        uart.write(b"\x1b[0m");
    }
    boot_info(&mut uart, "nexusai: kernel boot start");
    // --- HVF debug probe: 'H' before print_summary ---
    early_boot_probe(b'H');
    // HVF probe: test low-level UART write (bypassing write_line spinlock/intercept_buf)
    // QEMU-only: on RK3588 0x0900_0000 is DRAM inside the heap range (see
    // `early_boot_probe`), not a UART.
    #[cfg(not(feature = "soc-rk3588"))]
    {
        let fr: *const u32 = 0x0900_0018 as *const u32;
        let dr: *mut u32 = 0x0900_0000 as *mut u32;
        for &b in b"UART_OK\r\n" {
            let mut spin = 0u32;
            // Safety: 0x0900_0018 is the QEMU virt PL011 flag register — polled before the UART driver exists.
            while unsafe { core::ptr::read_volatile(fr) } & (1 << 5) != 0 {
                spin = spin.wrapping_add(1);
                if spin > 100_000 {
                    break;
                }
            }
            // Safety: 0x0900_0000 is the QEMU virt PL011 data register — the pre-driver breadcrumb write.
            unsafe {
                core::ptr::write_volatile(dr, u32::from(b));
            }
        }
    }
    // --- HVF debug probe: 'I' after direct UART test ---
    early_boot_probe(b'I');
    boot_info(&mut uart, "nexusai: arm64 + qemu virt baseline online");
    boot_info(&mut uart, "nexusai: cooperative scheduler online");
    boot_info(&mut uart, "nexusai: exception vectors installed");
    // NB: bootstrap_identity_map() used to be called HERE, but it now
    // runs much earlier — right after Uart::new() (probe 'M') — so that
    // every CAS/exclusive in the subsequent boot path (uart.write_line
    // inside the cpu_on loop, heap init, allocator init, scheduler new,
    // etc.) lands on Normal-Cacheable memory.  Apple HVF SMP refuses
    // pre-MMU exclusives even on RAM regions because it treats them as
    // Device-nGnRnE; moving MMU bring-up up front is the architectural
    // fix.  See the comment block right after probe '6' in this function.
    boot_info(
        &mut uart,
        "nexusai: mmu l2 split map + ro/rw/x policy enabled",
    );
    kernel::interrupts::init_irq_routing();
    boot_info(&mut uart, "nexusai: gic irq routing online");

    // Enable peripheral clocks on RK3588 boards before any device probe.
    // Gated on soc-rk3588 (real silicon) since 2026-10-28 — the display-native
    // features no longer imply it (QEMU-virt test-vga-cli-rk3588), and CRU MMIO
    // off-silicon is a fatal external abort.
    #[cfg(feature = "soc-rk3588")]
    {
        drivers::cru_rk3588::enable_all_peripherals();
        boot_info(&mut uart, "nexusai: rk3588 cru peripheral clocks enabled");
    }

    // ── Crypto POST + explicit entropy bring-up (ENT, gap review 2026-09-29
    // security-crypto-trust-05/06/v05) ───────────────────────────────────
    // Placement: after the final MMU policy (the RK3588 TRNG at 0xFE378000
    // lives in the device window) and heap init (the AEAD KATs allocate);
    // BEFORE crypto_backend, keystore, fs, net and sshd — i.e. before
    // anything that generates or wraps a key.  `pre-init-draws=0` in the
    // status line proves nothing drew randomness earlier (make test-rng;
    // host lint rng_init_precedes_every_key_consumer).  HIPAA mode here is
    // the compile-time default (the fs override is read much later), so a
    // HIPAA image without a healthy hardware source or with a failed POST
    // halts exactly like the provisioned-seed gate below; dev images opt
    // out only via NEXUSAI_ENTROPY_GATE=warn or hvf-runtime, and then
    // `security` reports hipaa=no.  UCF RNG-001/002/003.
    {
        match kernel::rng::run_post() {
            Ok(n) => {
                uart.write("crypto-post: pass (".as_bytes());
                uart.write_dec(u32::from(n));
                uart.write("/".as_bytes());
                uart.write_dec(u32::from(kernel::crypto_kat::KAT_COUNT));
                uart.write_line(")");
            }
            Err(id) => {
                uart.write("crypto-post: FAIL ".as_bytes());
                uart.write_line(id);
            }
        }
        let _source = kernel::rng::init_entropy();
        uart.write_line(&kernel::rng::status_line());
        let hipaa = kernel::security_config::CONFIG_MANAGER.config().hipaa_mode;
        match kernel::rng::boot_gate_decision(hipaa) {
            kernel::rng::BootGateDecision::Continue => {}
            kernel::rng::BootGateDecision::ContinueDegraded(e) => {
                uart.write("nexusai: WARNING — entropy gate degraded (".as_bytes());
                uart.write(e.as_str().as_bytes());
                uart.write_line("); long-term keys follow rng::require_healthy — not for PHI");
                kernel::logging::log_security(
                    0,
                    "rng",
                    "entropy-gate",
                    kernel::rng::source().label(),
                    kernel::logging::LogOutcome::Failure,
                    e.as_str(),
                );
            }
            kernel::rng::BootGateDecision::Halt(e) => {
                uart.write(
                    "nexusai: FATAL — HIPAA mode requires a healthy hardware entropy source and a passing crypto self-test ("
                        .as_bytes(),
                );
                uart.write(e.as_str().as_bytes());
                uart.write_line("); halting");
                loop {
                    // Safety: WFE wait in the fail-closed HIPAA halt loop; no memory operands.
                    unsafe {
                        core::arch::asm!("wfe", options(nomem, nostack, preserves_flags));
                    }
                }
            }
        }
    }

    // USB host bring-up: PHYs, read-only DWC3 diagnostic, then xHCI start +
    // HID enumeration (keyboard/mouse feed virtio_input's rings/mouse state).
    // Must run after CRU clocks are enabled (see diagnostic() preconditions).
    // soc-rk3588 gate: usb-host/usb-uvc are default-on features, but every
    // controller base used below is RK3588 MMIO — probing them on QEMU virt
    // would take a data abort (2026-09-24 default-enablement review).
    #[cfg(all(
        any(
            feature = "usb-host",
            feature = "board-orangepi-5-ultra",
            feature = "board-orangepi-ai-station"
        ),
        feature = "soc-rk3588"
    ))]
    {
        // Ungate the USB host clock tree (aclk/hclk roots, per-controller
        // aclk + ref/suspend, host0/1 hclk, usb3otg2). enable_all_peripherals
        // already does this on display-native builds, but a usb-host-only
        // image never calls it — and a clock-gated controller's MMIO can
        // stall the bus (see usb_dwc3::diagnostic's precondition note).
        #[cfg(feature = "soc-rk3588")]
        drivers::cru_rk3588::enable_usb();
        // Power the OTG0 port's GPIO-gated 5 V rail FIRST (Orange Pi 5B
        // vbus_typec) — without it a plugged device isn't even powered, so no
        // amount of PHY/controller bring-up can see it. Early, so the device
        // has its ~100 ms power-up debounce while the PHYs come up.
        #[cfg(all(feature = "board-orangepi-5b", not(feature = "usb-mtp")))]
        drivers::usb2phy_rk3588::enable_otg_vbus(&mut uart);
        // 2026-11-16 (usb-mtp plan 3 Task 2, VBUS rule): on a usb-mtp image
        // the role service owns GPIO3_C0 — it forces the rail OFF, probes the
        // FUSB302 on I2C6 and powers the port only for a confirmed Rd peer
        // (or, controller absent, as before: Fallback).
        #[cfg(all(feature = "board-orangepi-5b", feature = "usb-mtp"))]
        kernel::usb_role_svc::init(&mut uart);
        // Host-port supplies from the board table (2026-12-19, `bt-usb`
        // builds only until a board has shown it): on the Orange Pi 5 Plus
        // this is GPIO3_B7, the power of the on-board hub the M.2 card's
        // Bluetooth half sits behind.  Early, so the hub and the devices on
        // it have their power-up time while the PHYs come up.
        #[cfg(all(feature = "bt-usb", feature = "soc-rk3588"))]
        drivers::usb2phy_rk3588::enable_host_port_supplies(&mut uart);
        // Bring up the RK3588 USB2 PHY (OTG ports) — without it the DWC3
        // controller can't sense a USB2 device (skeleton boot does no USB init;
        // DWC3 init() only clears the UTMI suspend bit, not the PHY GRF state).
        drivers::usb2phy_rk3588::bring_up_otg(&mut uart);
        // Also bring up the HOST-port U2 PHYs (u2phy2/u2phy3) — these serve the
        // BLACK USB2.0 Type-A ports' EHCI/OHCI host pairs. They do NOT serve the
        // blue USB3.0 Type-A port: usb_host2_xhci is SuperSpeed-only on RK3588S
        // (no USB2 PHY — see RK3588_USB_HOST2_XHCI_BASE in kernel/memory.rs).
        drivers::usb2phy_rk3588::bring_up_host(&mut uart);
        // 2026-12-07: the blue USB 3.0 port's SuperSpeed lanes are combphy2;
        // without it host2 never sees any device. Before the diagnostic and
        // any xHCI start, like Linux (PHY init precedes the DWC3 core reset).
        // BOARD-UNVERIFIED.
        #[cfg(feature = "board-orangepi-5b")]
        drivers::combphy_rk3588::hw::bring_up_usb3(&mut uart);
        drivers::usb_dwc3::diagnostic(&mut uart);
        // The 2026-07-03 first-8-core-boot "stack smash" during keyboard
        // enumeration (EC=0x00, LR == ELR == SP+0x910, INSN 0xFFFFFFFF) that
        // got boot-time USB disabled on board-local-llm was NOT a USB bug:
        // that image predated the Aff1 core-id fix (0b11355), so every
        // secondary core read core-id 0, took the primary boot path, and ran
        // on core 0's stack — clobbering it while core 0 sat in the (slow,
        // udelay-heavy) enumeration.  Single-core survived because nothing
        // shared the stack.  With per-core stacks restored, boot-time xHCI
        // start is back on for all images.  active_probe stays off the LLM
        // image purely as a serial-noise diagnostic; `input usb-start`
        // remains as the runtime re-probe verb.
        #[cfg(not(feature = "board-local-llm"))]
        {
            // Active bring-up test: run init() + re-read ports to see
            // whether a plugged-in USB2 device is sensed once the PHY +
            // controller are up.
            drivers::usb_dwc3::active_probe(&mut uart);
        }
        // 2026-10-26 (board-diagnosed intermittent "USB keyboard dead at the
        // CLI prompt"): the LLM image skips active_probe, which on the other
        // images supplies ~1 s of USB settle (300 ms per controller + port
        // resets) between enable_otg_vbus()/the PHY bring-up and the first
        // xHCI port scan. Without it, a keyboard whose VBUS ramp + MCU boot
        // lands its pull-up after the single-shot boot scan is missed at
        // boot. 200 ms here replaces that settle (the hotplug scan, now on a
        // 1 s early-failure cooldown, covers anything slower). Counter-based
        // wait, same mechanism as the drivers' udelay().
        #[cfg(feature = "board-local-llm")]
        {
            let freq = arch::aarch64::counter_frequency_hz();
            if freq > 0 {
                arch::aarch64::wait_cycles(freq / 5);
            }
        }
        // Full xHCI start (rings/scratchpad/RUN) + port reset + Enable Slot
        // on each controller that may have a connected device.
        // usb3-otg0 — on the Orange Pi 5B this is the USB-C port (vendor DT
        // opi5-5.10.dtsi: usbdrd_dwc3_0 <-> usbc0 fusb302, vbus5v0_typec =
        // GPIO3_C0; final-review minor 4, 2026-11-16); on the 5 Ultra the
        // rear USB 3.0 Type-A (usb_dwc3.rs pinout).
        #[cfg(not(all(feature = "board-orangepi-5b", feature = "usb-mtp")))]
        drivers::usb_xhci::start_and_enable_slot(kernel::memory::RK3588_USB3_OTG0_BASE, &mut uart);
        // usb-mtp (2026-11-16): OTG0 xHCI runs only in Host/Fallback; it is
        // started by the role machine's StartHost — here only when init
        // already landed in Fallback (controller absent).
        #[cfg(all(feature = "board-orangepi-5b", feature = "usb-mtp"))]
        kernel::usb_role_svc::boot_host_start(&mut uart);
        // usb3-otg1 (Type-C, host mode) — its u2phy1 PHY is brought up by
        // bring_up_otg() alongside u2phy0.
        drivers::usb_xhci::start_and_enable_slot(kernel::memory::RK3588_USB3_OTG1_BASE, &mut uart);
        // usb-host2 (blue Type-A, FCD00000) — kept for SuperSpeed devices.
        // USB2 (LS/FS/HS) devices in this port are electrically invisible on
        // RK3588S: HOST2 has no USB2 PHY (see RK3588_USB_HOST2_XHCI_BASE),
        // so a keyboard/mouse here never raises a connect event. The start
        // below is a cheap no-connect scan unless a USB3 device is plugged.
        drivers::usb_xhci::start_and_enable_slot(
            kernel::memory::RK3588_USB_HOST2_XHCI_BASE,
            &mut uart,
        );
        // Front (black) USB2.0 Type-A ports — EHCI+OHCI companion pairs the
        // xHCI controllers never see. LS/FS HID (mice, keyboards) enumerate
        // on the OHCI companion; with EHCI left halted (CONFIGFLAG=0) every
        // port routes to OHCI by default.
        drivers::usb_ohci::start_and_enumerate(
            kernel::memory::RK3588_USB2_HOST0_OHCI_BASE,
            &mut uart,
        );
        drivers::usb_ohci::start_and_enumerate(
            kernel::memory::RK3588_USB2_HOST1_OHCI_BASE,
            &mut uart,
        );
    }

    if kernel::allocator::BOOT_ALLOCATOR.alloc(64, 16).is_some() {
        boot_info(&mut uart, "nexusai: boot allocator probe ok");
    } else {
        uart.write_line("nexusai: boot allocator probe failed");
    }

    if heap_bytes > 0 {
        let heap_mb = heap_bytes / (1024 * 1024);
        uart.write_line(&alloc::format!(
            "nexusai: heap {}..{:#x} ({} MB)",
            heap.start,
            heap.end,
            heap_mb
        ));
    }

    let frame_range = kernel::memory::frame_allocator_range();
    if frame_range.size_bytes() > 0 {
        boot_info(&mut uart, "nexusai: page-frame allocator range online");
    }

    if kernel::frame_allocator::PAGE_FRAMES.alloc_frame().is_some() {
        boot_info(&mut uart, "nexusai: page-frame allocator probe ok");
    } else {
        uart.write_line("nexusai: page-frame allocator probe failed");
    }

    // Hardware-enforced kernel-stack guard is installed by
    // `bootstrap_identity_map` before MMU enable; here we only verify it
    // took effect.
    match kernel::vm::verify_stack_guard() {
        Ok(()) => boot_info(&mut uart, "nexusai: kernel stack guard armed"),
        Err(()) => uart.write_line("nexusai: kernel stack guard verification failed"),
    }
    match kernel::vm::ensure_noinit_mapped() {
        Ok(()) => {
            #[cfg(feature = "memory-agent")]
            kernel::memory_agent::mark_fault_ring_ready();
            boot_info(&mut uart, "nexusai: fault ring mapped");
        }
        Err(()) => uart.write_line("nexusai: fault ring mapping failed"),
    }

    #[cfg(feature = "memory-agent")]
    let fault_ring_ready = match kernel::vm::ensure_noinit_mapped() {
        Ok(()) => {
            kernel::memory_agent::mark_fault_ring_ready();
            true
        }
        Err(()) => false,
    };
    #[cfg(not(feature = "memory-agent"))]
    let fault_ring_ready = false;

    boot_info(&mut uart, "nexusai: npu backend");
    uart.write_line(boot_npu.kind);
    if boot_npu.stub_blobs != 0 {
        uart.write_line("nexusai: ============================================================");
        uart.write_line("nexusai: WARNING — rknpu-stub-blobs FEATURE ACTIVE");
        uart.write_line("nexusai:   LLM matvec runs on CPU SDOT; NPU dispatch is disabled.");
        uart.write_line("nexusai:   This build is for CI / build-system tests only.");
        uart.write_line("nexusai:   Re-build without --features rknpu-stub-blobs for production.");
        uart.write_line("nexusai: ============================================================");
    }
    if boot_npu.hw_accel && boot_npu.int8_blobs == 0 {
        uart.write_line("nexusai: WARNING — NPU selected but 0 INT8 blobs bundled; CPU fallback");
    }

    // Bring the NPU power tree up NOW rather than lazily inside the first
    // grouped submit (which is the LLM's first matvec of the boot), and report
    // which islands actually came up.  Cores 1 and 2 sit in the separate
    // PD_NPU1 / PD_NPU2 islands; an MMIO access to an unpowered island does
    // not bus-error, it returns zeros or stalls the AXI fabric, so "which
    // cores are live" is worth knowing at boot instead of inferring it from a
    // bad inference later.  Idempotent and cached — the first grouped submit
    // reuses this mask.
    {
        let mask = drivers::rknpu::job::prime_core_power();
        // SBX-002: an RK3588 image with NPU DMA isolation compiled off
        // (NEXUSAI_IOMMU=0) says so at boot, not only at the first NPU job.
        drivers::rknpu::isolation::report_boot_state();
        boot_info(&mut uart, "nexusai: npu power");
        let mut line = [0u8; 40];
        let mut n = 0usize;
        for core in 0..3usize {
            for b in b"core" {
                line[n] = *b;
                n += 1;
            }
            line[n] = b'0' + core as u8;
            n += 1;
            line[n] = b'=';
            n += 1;
            line[n] = if mask & (1 << core) != 0 { b'1' } else { b'0' };
            n += 1;
            line[n] = b' ';
            n += 1;
        }
        uart.write_line(core::str::from_utf8(&line[..n]).unwrap_or("?"));
        if mask & 0b111 != 0b111 {
            uart.write_line(
                "nexusai: WARNING — not all NPU islands powered; grouped 3-core dispatch will fall back",
            );
        }
    }

    // Report any PCIe-resolved NPU BAR0s.  Operators can confirm the bus
    // enumerator matched Intel VPU / AMD XDNA vendor+device IDs and that
    // the BAR was successfully programmed before the NPU backend was
    // selected.  Zero means "no match" — the NPU backend then falls back
    // to the placeholder MMIO base.
    let intel_bar = drivers::npu::resolved_intel_npu_bar();
    if intel_bar != 0 {
        boot_info(&mut uart, "nexusai: intel npu pcie bar0 resolved");
    }
    let amd_bar = drivers::npu::resolved_amd_xdna_bar();
    if amd_bar != 0 {
        boot_info(&mut uart, "nexusai: amd xdna pcie bar0 resolved");
    }
    let coral_bar = drivers::npu::resolved_coral_bar();
    if coral_bar != 0 {
        boot_info(&mut uart, "nexusai: coral edge tpu pcie bar0 resolved");
    }

    let npu_req = drivers::npu::InferenceRequest {
        model_id: "bootstrap-test-model",
        input: b"nexusai-npu-smoke",
        precision: drivers::npu::TensorPrecision::DEFAULT,
    };
    let npu_smoke_ok = drivers::npu::with_global_backend(|npu| npu.submit(npu_req).is_ok());
    if npu_smoke_ok {
        boot_info(&mut uart, "nexusai: npu submit accepted");
        let poll_result = drivers::npu::with_global_backend(drivers::npu::NpuDevice::poll_complete);
        match poll_result {
            Ok(Some(response)) if response.output_len > 0 => {
                let _ = response.job_id;
                boot_info(&mut uart, "nexusai: npu completion observed");
            }
            Ok(Some(_)) => boot_info(&mut uart, "nexusai: npu completion empty"),
            Ok(None) => boot_info(&mut uart, "nexusai: npu completion pending"),
            Err(()) => uart.write_line("nexusai: npu completion error"),
        }
    } else {
        boot_info(&mut uart, "nexusai: npu submit unavailable");
    }

    // OpenVINO Runtime — log which devices the in-kernel runtime can
    // dispatch to.  Mirrors `ov::Core::get_available_devices()` and
    // gives operators a one-line confirmation that the runtime is up.
    {
        let ov_core = kernel::openvino::Core::new();
        let mut has_cpu = false;
        let mut has_npu = false;
        let mut has_auto = false;
        for d in ov_core.available_devices().iter().flatten() {
            match d {
                kernel::openvino::Device::Cpu => has_cpu = true,
                kernel::openvino::Device::Npu => has_npu = true,
                kernel::openvino::Device::Auto => has_auto = true,
                _ => {}
            }
        }
        if has_npu && has_auto {
            boot_info(&mut uart, "nexusai: openvino runtime CPU+NPU+AUTO");
        } else if has_cpu && has_npu {
            boot_info(&mut uart, "nexusai: openvino runtime CPU+NPU");
        } else if has_cpu {
            boot_info(&mut uart, "nexusai: openvino runtime CPU only");
        } else {
            boot_info(&mut uart, "nexusai: openvino runtime unavailable");
        }
    }

    // 500 Hz primary tick: drives the scheduler's "wake from WFI, poll
    // UART, dispatch due tasks" cadence. 200 Hz capped keystroke→echo
    // latency at 5 ms; 500 Hz drops the worst case to 2 ms — the diff
    // is the floor between "feels typed straight through" and "feels
    // like there's a buffer". Extra hypervisor cost is a few hundred
    // additional vCPU wakes per second, far below idle-CPU noise.
    if timer.arm_virtual_tick_unmasked(500).is_ok() {
        boot_info(&mut uart, "nexusai: virtual timer irq armed (unmasked)");
    } else {
        uart.write_line("nexusai: virtual timer irq arm failed");
    }

    // FAULT (2026-09-29): read back why the previous boot ended (persisted
    // reset record + SoC reset status) before anything can fault again,
    // then mark this boot RUNNING.  Review platform-boot-time-power-v05.
    kernel::fault::boot_init(&mut uart);
    arch::aarch64::enable_interrupts();
    boot_info(&mut uart, "nexusai: interrupts enabled");

    let now_ticks = timer.ticks();
    let freq = arch::aarch64::counter_frequency_hz();

    // Debug: Check if we received FDT pointer from bootloader
    let fdt_ptr = kernel::bootinfo::get_fdt_ptr();
    let fdt_ptr_raw = kernel::bootinfo::get_fdt_ptr_raw();
    if fdt_ptr != 0 {
        boot_info(&mut uart, "nexusai: fdt pointer received from bootloader");
    } else {
        uart.write_line("nexusai: WARNING - no fdt pointer (framebuffer detection will fail)");
        // Also print what we actually received in x0
        if fdt_ptr_raw == 0xDEAD_BEEF {
            uart.write_line("nexusai: ERROR - boot_set_fdt_ptr was never called!");
        } else {
            uart.write_line("nexusai: DEBUG - x0 at boot was 0 (not 0xDEADBEEF)");
        }
    }

    // STABLE-DISPLAY FIX (2026-07-03): on the board-local-llm appliance the
    // crashing native HDMI bring-up is gated off (see below), which used to
    // ALSO leave VOP2_HW_OWNED=false — so the legacy display_rk3588
    // configurator (reached via vga::init / draw_boot_screen ->
    // flush_outputs -> vop2_write) reprogrammed the VOP2 with its wrong
    // register offsets and clobbered the first-stage skeleton's committed,
    // STABLE HDMI scanout → the noisy/unstable screen + disappearing logo.
    // Claim VOP2 ownership BEFORE vga::init so every legacy vop2_write is a
    // no-op and the skeleton's proven scanout config is preserved untouched.
    // The appliance runs on UART; this only affects the HDMI picture.
    #[cfg(feature = "board-local-llm")]
    drivers::display_rk3588::VOP2_HW_OWNED.store(true, core::sync::atomic::Ordering::Release);

    drivers::vga::init();

    #[cfg(feature = "rga-2d")]
    {
        // Bring up RGA2 (PD_VDPU power + clocks + probe). The visible blit selftest
        // runs LATE (after the boot splash) so it isn't overdrawn by the bg fill.
        uart.write_line("rga2: probing PD_VDPU power + clocks...");
        drivers::rga_rk3588::init();
        uart.write_line("rga2: 2D engine bring-up done");
    }

    // Probe Hantro JPEG decode accelerator (emulated in QEMU)
    if drivers::hantro_jpeg::probe() {
        boot_info(&mut uart, "nexusai: hantro jpeg vpu available");
    } else {
        boot_info(&mut uart, "nexusai: hantro jpeg vpu not present");
    }

    // Debug: Check if framebuffer was detected
    let vga_init_status = drivers::vga::status();
    match vga_init_status.backend {
        drivers::vga::VgaBackend::BootHandoff => {
            boot_info(
                &mut uart,
                "nexusai: framebuffer handoff detected and active",
            );
        }
        _ => {
            boot_info(&mut uart, "nexusai: no framebuffer handoff, using fallback");
        }
    }
    // The LLM appliance runs on the UART console and does not need the
    // kernel's native HDMI modeset (the first-stage skeleton already drove
    // HDMI for its color bars).  This native bring-up path intermittently
    // jumps to null (2026-07-03, BL31 SMP boot: EC=0x21 IA_CLASS=
    // sync_external, ELR=0 — a null/corrupted function pointer in the
    // EDID/VOP2 modeset; the flagged "stale IOMMU dte" is the suspected
    // trigger) and can hang boot before the shell.  Skip it on
    // board-local-llm; the display/GUI workstream owns the root cause.
    #[cfg(not(feature = "board-local-llm"))]
    let _native_hdmi_ready = bring_up_native_hdmi_early(&mut uart);
    // On the appliance, run ONLY the crash-free plane-inherit subset: move
    // scanout into the reserved FB so the logo/GUI are visible AND the model
    // load can't stomp the display.  The full EDID modeset (which intermittently
    // jumped to null) stays gated.
    #[cfg(all(
        feature = "board-local-llm",
        any(feature = "display-native-rk3588", feature = "display-native-rk3588s")
    ))]
    let _native_hdmi_ready = inherit_uboot_plane_for_llm(&mut uart);
    #[cfg(all(
        feature = "board-local-llm",
        not(any(feature = "display-native-rk3588", feature = "display-native-rk3588s"))
    ))]
    let _native_hdmi_ready = {
        let _ = &mut uart;
        false
    };
    // Orange Pi 5 Plus second HDMI output (2026-12-16, BOARD-UNVERIFIED):
    // mirror the console HDMI0 now shows onto HDMI TX1 when a monitor is on it.
    // Only after HDMI0 has a live plane (the mirror clones it); with HPD low
    // only TX1 clocks/pins/GRF routing are touched. `hdmi1 on|off|status` at
    // the console.
    #[cfg(all(feature = "board-orangepi-5-plus", feature = "soc-rk3588"))]
    if _native_hdmi_ready {
        let s = drivers::hdmi1_rk3588::bring_up();
        uart.write("nexusai: HDMI1: ".as_bytes());
        uart.write_line(drivers::hdmi1_rk3588::state_text(s));
    }

    // Orange Pi 5 Plus full image (2026-12-19, owner decision): the vendor SPL
    // hands over no plane, so the inherit above found nothing and the screen
    // stayed black until the console prompt.  Set the mode here instead (see
    // `hdmi_hotplug_rk3588::boot_first_probe` for the crash-gate note).
    // After the HDMI1 block on purpose: the second output is not brought up
    // from this path.  BOARD-UNVERIFIED.
    #[cfg(all(
        feature = "board-local-llm",
        feature = "board-orangepi-5-plus",
        not(feature = "board-orangepi-5b"),
        any(feature = "display-native-rk3588", feature = "display-native-rk3588s")
    ))]
    let _native_hdmi_ready =
        _native_hdmi_ready || drivers::hdmi_hotplug_rk3588::boot_first_probe(&mut uart);
    // 2026-12-19: name the boot step that latches an SError (the 5 Plus
    // BL31 panic at the SD clock SMC).
    #[cfg(all(target_os = "none", feature = "soc-rk3588"))]
    if arch::aarch64::serror_pending() {
        uart.write_line("nexusai: serror: pending after display bring-up");
    }

    // Mali-G610 (Valhall CSF) GPU M0 walking-skeleton bring-up + compute self-test.
    // Gated on mali-csf (implies gpu-mali-rk3588) and the bare-metal target.
    // `let _ =` — a GPU bring-up failure must NEVER block boot; the CPU GUI path
    // continues regardless. The on-device boot banner is the M0 Definition of Done.
    #[cfg(all(feature = "mali-csf", target_os = "none"))]
    {
        let _ = drivers::mali::init(&mut uart);
    }
    #[cfg(all(target_os = "none", feature = "soc-rk3588"))]
    if arch::aarch64::serror_pending() {
        uart.write_line("nexusai: serror: pending after gpu bring-up");
    }

    // Initialize virtio-input devices (tablet/keyboard) after VGA so we can set
    // the correct screen size for coordinate mapping.
    //
    // NOTE: under HVF, virtio-input is still skipped. virtio-gpu over the same
    // virtio-mmio transport works under HVF, but `virtio_input::init_mmio_device`
    // currently trips an HVF ISV=0 trap (hvf_handle_exception assertion) — a
    // non-decodable load/store the host can't emulate. Enabling input under HVF
    // is a focused follow-up (localize + rewrite that access HVF-safe); the PCI
    // fallback is already gated off under qemu-hvf so only that fix remains.
    #[cfg(all(not(feature = "hvf-runtime"), not(feature = "soc-rk3588")))]
    {
        let vs = drivers::vga::status();
        drivers::virtio_input::set_screen_size(vs.mode_width, vs.mode_height);
        drivers::virtio_input::init();
        if drivers::virtio_input::is_available() {
            boot_info(&mut uart, "nexusai: virtio-input online");
        }
    }
    #[cfg(feature = "soc-rk3588")]
    boot_info(
        &mut uart,
        "nexusai: virtio-input skipped on RK3588 (USB input path)",
    );
    #[cfg(feature = "hvf-runtime")]
    boot_info(
        &mut uart,
        "nexusai: virtio-input skipped under HVF (MMIO init ISV=0 trap; follow-up)",
    );

    boot_module_step(&mut uart, "nexusai: loading module boot-splash", 5);

    kernel::supervisor::init(now_ticks);
    kernel::supervisor::start_boot_services(now_ticks);
    boot_module_step(&mut uart, "nexusai: loading module supervisor", 15);

    kernel::security::set_secure_boot(true);
    kernel::crypto_backend::init_crypto_backends();

    // RFC 0002 Phase 3 (kernel doorbell) — DEV/TEST key provisioning ONLY.
    //
    // The trusted-key registry ships all-zero (fail-closed;
    // security.rs:18-23): nothing verifies until `provision_trusted_key`
    // fills a slot, and until now that function had no caller.  Production
    // key material MUST arrive via the RFC 0002 Phase 5 eFuse/OTP flow
    // (docs/compliance/KEY_CEREMONY.md), never from the build environment.
    // This block exists so the QEMU/dev delivery path (`ota fetch`,
    // make test-ota-delivery) can exercise real Ed25519 verification: when
    // NEXUSAI_OTA_TRUSTED_PUBKEY (64 hex chars, build.rs passes it through
    // with rerun-if-env-changed) names an Ed25519 PUBLIC key, slot 0xD604 is
    // provisioned with it.  A build WITHOUT the env var keeps the fail-closed
    // all-zero key — verification rejects everything, which is the safe
    // default.  The key VALUE is never hardcoded in source; the repo only
    // carries the public half of the test fixture
    // (tests/fixtures/ota/fixture_ed.pub), whose private half stays
    // uncommitted by design.  Runs BEFORE lock_ota() so the latch semantics
    // are identical for dev and production builds. (KEYS-6: one role per slot; see security.rs)
    //
    // OTA persistent-state HMAC key (trusted slot 0xA501) — derive from the
    // provisioned root seed so /ota/state.bin verifies across reboots.
    // 2026-08-30 board bring-up finding: this slot was NEVER provisioned, so
    // export wrote the state unencrypted/untagged (the `if let Some(key)` in
    // ota::export_persistent_state silently skipped) and import then rejected
    // it with NoUsableKey on every subsequent boot — OTA state never
    // persisted anywhere.  Seed-derived derivation keeps it stable per
    // device; with an ephemeral root the slot stays zeroed and OTA state
    // remains fail-closed (non-persistent), matching the HIPAA gate below.
    {
        use kernel::security::{KeyAlgorithm, KeyRole};
        // KEYS-6 (2026-09-29 gap review [security-crypto-trust-02]): every
        // DEV/TEST public key lands in the slot of exactly ONE role.
        let role_pubkeys: [(Option<&str>, KeyRole, u32, &str); 7] = [
            (
                option_env!("NEXUSAI_OTA_TRUSTED_PUBKEY"),
                KeyRole::OtaVerify,
                kernel::security::SLOT_OTA_VERIFY_ED25519,
                "NEXUSAI_OTA_TRUSTED_PUBKEY",
            ),
            (
                option_env!("NEXUSAI_PIN_VERIFY_PUBKEY"),
                KeyRole::PinManifestVerify,
                kernel::security::SLOT_PIN_MANIFEST_VERIFY,
                "NEXUSAI_PIN_VERIFY_PUBKEY",
            ),
            (
                option_env!("NEXUSAI_SSH_ADMIN_PUBKEY"),
                KeyRole::SshAdminPubkey,
                kernel::security::SLOT_SSH_ADMIN_PUBKEY,
                "NEXUSAI_SSH_ADMIN_PUBKEY",
            ),
            (
                option_env!("NEXUSAI_CONF_VERIFY_PUBKEY"),
                KeyRole::ConfigVerify,
                kernel::security::SLOT_CONFIG_VERIFY,
                "NEXUSAI_CONF_VERIFY_PUBKEY",
            ),
            (
                option_env!("NEXUSAI_MIOT_CA_PUBKEY"),
                KeyRole::MiotCaVerify,
                kernel::security::SLOT_MIOT_CA_VERIFY,
                "NEXUSAI_MIOT_CA_PUBKEY",
            ),
            (
                option_env!("NEXUSAI_MGMT_VERIFY_PUBKEY"),
                KeyRole::ManagementVerify,
                kernel::security::SLOT_MANAGEMENT_VERIFY,
                "NEXUSAI_MGMT_VERIFY_PUBKEY",
            ),
            (
                option_env!("NEXUSAI_MGMT_NEXT_PUBKEY"),
                KeyRole::ManagementVerifyNext,
                kernel::security::SLOT_MANAGEMENT_VERIFY_NEXT,
                "NEXUSAI_MGMT_NEXT_PUBKEY",
            ),
        ];
        for (hex, role, slot, env_name) in role_pubkeys {
            let Some(hex) = hex else { continue };
            match parse_hex_32(hex) {
                Some(material) => match kernel::security::provision_trusted_key(
                    role,
                    slot,
                    KeyAlgorithm::Ed25519,
                    &material,
                ) {
                    Ok(()) => uart.write_line(&alloc::format!(
                        "key-role {} provisioned (slot 0x{:04x}, build env)",
                        role.label(),
                        slot
                    )),
                    Err(e) => uart.write_line(&alloc::format!(
                        "key-role {} provisioning REFUSED: {:?}",
                        role.label(),
                        e
                    )),
                },
                None => {
                    uart.write_line(&alloc::format!("{env_name}: malformed (need 64 hex chars)"));
                }
            }
        }

        // Seed-derived HMAC roles.  0xA501: 2026-08-30 board bring-up finding —
        // this slot was NEVER provisioned, so OTA state never persisted
        // (export skipped the tag, import rejected with NoUsableKey).  0xA510
        // (KEYS-6): the SSH policy/authkeys HMAC key, previously the 0xD604
        // bytes.  With an ephemeral root both stay zero and the dependent
        // persistence stays fail-closed, matching the HIPAA seed gate below.
        if kernel::key_hierarchy::require_provisioned_seed().is_ok() {
            let derived: [(&[u8], KeyRole, u32); 2] = [
                (
                    b"nexusai-ota-persist-hmac-v1",
                    KeyRole::OtaStateHmac,
                    kernel::security::SLOT_OTA_STATE_HMAC,
                ),
                (
                    b"nexusai-ssh-policy-hmac-v1",
                    KeyRole::SshPolicyHmac,
                    kernel::security::SLOT_SSH_POLICY_HMAC,
                ),
            ];
            for (label, role, slot) in derived {
                let mut material = kernel::key_hierarchy::derive_key_32(label);
                let result = kernel::security::provision_trusted_key(
                    role,
                    slot,
                    KeyAlgorithm::HmacSha256,
                    &material,
                );
                material.fill(0);
                match result {
                    Ok(()) => boot_info(
                        &mut uart,
                        &alloc::format!("nexusai: {} key provisioned (seed-derived)", role.label()),
                    ),
                    Err(_) => uart.write_line(&alloc::format!(
                        "nexusai: {} key provisioning REFUSED",
                        role.label()
                    )),
                }
            }
        }
    }

    // Role-scoped ML-DSA-65 trust anchors for OTA, signed configuration,
    // pin/MIoT files, network policy and sandbox manifests. DEV/TEST build
    // paths; production anchors come from the RFC 0002 OTP ceremony.
    let pq_anchors = [
        (
            kernel::branding::OTA_MLDSA65_PUBKEY,
            kernel::security::KeyRole::OtaVerify,
            "NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH",
        ),
        (
            kernel::branding::PIN_MLDSA65_PUBKEY,
            kernel::security::KeyRole::PinManifestVerify,
            "NEXUSAI_PIN_MLDSA65_PUBKEY_PATH",
        ),
        (
            kernel::branding::CONF_MLDSA65_PUBKEY,
            kernel::security::KeyRole::ConfigVerify,
            "NEXUSAI_CONF_MLDSA65_PUBKEY_PATH",
        ),
        (
            kernel::branding::MIOT_MLDSA65_PUBKEY,
            kernel::security::KeyRole::MiotCaVerify,
            "NEXUSAI_MIOT_MLDSA65_PUBKEY_PATH",
        ),
        (
            kernel::branding::NETPOLICY_MLDSA65_PUBKEY,
            kernel::security::KeyRole::NetPolicyVerify,
            "NEXUSAI_NETPOLICY_MLDSA65_PUBKEY_PATH",
        ),
        (
            kernel::branding::SANDBOX_MLDSA65_PUBKEY,
            kernel::security::KeyRole::SandboxManifestVerify,
            "NEXUSAI_SANDBOX_MLDSA65_PUBKEY_PATH",
        ),
        (
            kernel::branding::SSH_ADMIN_MLDSA65_PUBKEY,
            kernel::security::KeyRole::SshAdminPubkey,
            "NEXUSAI_SSH_ADMIN_MLDSA65_PUBKEY_PATH",
        ),
        (
            kernel::branding::MGMT_MLDSA65_PUBKEY,
            kernel::security::KeyRole::ManagementVerify,
            "NEXUSAI_MGMT_MLDSA65_PUBKEY_PATH",
        ),
        (
            kernel::branding::MGMT_NEXT_MLDSA65_PUBKEY,
            kernel::security::KeyRole::ManagementVerifyNext,
            "NEXUSAI_MGMT_NEXT_MLDSA65_PUBKEY_PATH",
        ),
    ];
    for (pk, role, env_name) in pq_anchors {
        if let Some(pk) = pk {
            let slot = role.pq_anchor_slot().expect("PQ role has an anchor");
            match kernel::security::provision_pq_anchor(
                role,
                slot,
                kernel::security::KeyAlgorithm::MlDsa65,
                pk,
            ) {
                Ok(()) => uart.write_line(&alloc::format!(
                    "key-role {} provisioned (slot {slot:#x}, ml-dsa-65, build env)",
                    role.label()
                )),
                Err(e) => uart.write_line(&alloc::format!(
                    "key-role {} ml-dsa-65 provisioning REFUSED ({env_name}): {e:?}",
                    role.label()
                )),
            }
        }
    }

    // RFC 0002 Phase 4: latch the OTA verifier slots now that the boot-time
    // registrations are done — nothing post-boot may install a verifier.
    kernel::ota::lock_ota();

    // RFC 0002 Phase 4: decode the first stage's measured-boot handoff
    // (RK3588 only — QEMU virt has no skeleton, so the magic check fails and
    // PCRs stay zeroed, matching prior behaviour).  Only the BL31-resident
    // flag is consumed here, because the fault path below may need it.  The
    // PCR extends are DEFERRED until after `audit::init_persist`: every
    // extend writes an audit record, and a record logged before the
    // persisted seed is adopted links to a zero genesis, breaking the
    // cross-boot chain on every board boot (gap review 2026-10-10, N2).
    // `measured_handoff_is_v1` (OTA-4b): whether the handoff block decoded
    // as `HANDOFF_VERSION_V1` rather than the current `HANDOFF_VERSION` —
    // `decode()` itself accepts both but doesn't report which it parsed
    // (measurement.rs says v1 bytes are a strict subset of v2's layout, so
    // no field ever needs to move), so this is read directly off the raw
    // block's format_version byte (offset 4) rather than widening
    // `MeasurementHandoff`'s field set, which would also break the literal
    // construction in boot/rk3588-skeleton/src/main.rs (out of scope for
    // this task). `ota_boot_reconcile::BootedSlot::is_v1_handoff` needs
    // this to know whether the probation/rollback/fallback/bcb_invalid
    // bits are meaningful.
    #[cfg(all(target_os = "none", feature = "soc-rk3588"))]
    let measured_handoff_is_v1: bool;
    #[cfg(all(target_os = "none", feature = "soc-rk3588"))]
    let measured_handoff: Option<kernel::boot_measurement::MeasurementHandoff> = {
        let block = unsafe {
            core::ptr::read_volatile(
                kernel::boot_measurement::MEASUREMENT_HANDOFF_ADDR as *const [u8; 128],
            )
        };
        measured_handoff_is_v1 = block[4] == kernel::boot_measurement::HANDOFF_VERSION_V1;
        match kernel::boot_measurement::MeasurementHandoff::decode(&block) {
            Ok(handoff) => {
                // FAULT: PSCI is only usable when BL31 is resident; the
                // image-orangepi-5b-llm chain has no EL3 runtime.
                kernel::fault::set_bl31_resident(handoff.bl31_present);
                Some(handoff)
            }
            Err(_) => {
                boot_info(
                    &mut uart,
                    "nexusai: no measured-boot handoff (legacy first stage)",
                );
                None
            }
        }
    };

    if kernel::security_config::init_vault_from_device_root().is_err() {
        uart.write_line("nexusai: secure vault init failed");
    }

    // ── CRITICAL #2: provisioned-seed gate ─────────────────────────────────
    //
    // `key_hierarchy::require_provisioned_seed` returns `Err` if the boot
    // path fell back to an ephemeral random root key (which would make
    // every previously-wrapped blob un-unwrappable across reboots).  In
    // HIPAA mode we fail-closed; outside HIPAA we audit-warn but
    // continue, matching the historical behaviour for dev images.
    if let Ok(()) = kernel::key_hierarchy::require_provisioned_seed() {
        boot_info(&mut uart, "nexusai: provisioned root seed verified");
    }
    // `device-seed` strategy (2026-12-21): say where this card's root came
    // from - unconditionally, a refused seed is not a notice.
    if let Some(note) = kernel::key_hierarchy::device_seed_note() {
        uart.write_line(note);
    }
    if kernel::key_hierarchy::root_key_source()
        == kernel::key_hierarchy::RootKeySource::ProvisionedSeed
    {
    } else {
        let cfg = kernel::security_config::CONFIG_MANAGER.config();
        if cfg.hipaa_mode {
            // HIPAA fail-closed: refuse to continue boot.  The
            // device cannot legally process PHI without a
            // provisioned-seed root because every wrapped key is
            // ephemeral.  Halt with a clear UART message so the
            // operator can re-image with a provisioning seed.
            uart.write_line(
                "nexusai: FATAL — HIPAA mode requires a provisioned root seed; halting",
            );
            // FAULT (2026-09-29, review platform-boot-time-power-19): a
            // defined safe hold — reason persisted (a later warm reset
            // still explains itself), watchdog petted, status repeated
            // every 30 s — instead of a bare wfe.  A reset cannot help:
            // the seed is baked into the image.
            kernel::fault::safe_hold(kernel::fault_policy::HoldCause::SeedGate);
        } else {
            uart.write_line(
                "nexusai: WARNING — root key is ephemeral-random; wrapped blobs will not survive reboot",
            );
        }
    }

    // ── CRITICAL #3: lock the keystore registration window ────────────────
    //
    // Once the legitimate (software stand-in / hardware-rooted) backend
    // is installed, freeze the registration so a malicious late caller
    // cannot install a logging shim.  Idempotent.
    kernel::keystore::register_default_software_backend();
    kernel::keystore::lock_keystore();
    boot_module_step(&mut uart, "nexusai: loading module security", 25);

    // Diagnostic: are the live GiB-0 page tables intact ENTERING fs::init? An
    // invalid L2 entry here means a boot/module-path corruptor (not fs::init);
    // all-valid means the corruption happens DURING fs::init (format / a
    // concurrent core). See vm::l2_low_device_audit.
    #[cfg(feature = "soc-rk3588")]
    {
        let (inv, first) = kernel::vm::l2_low_device_audit();
        uart.write("nexusai: L2_LOW_DEVICE audit pre-fs invalid=".as_bytes());
        uart.write_hex_u64(inv as u64);
        uart.write(" first_idx=".as_bytes());
        uart.write_hex_u64(first as u64);
        uart.write_line("");
    }

    kernel::fs::init();
    boot_module_step(&mut uart, "nexusai: loading module filesystem", 35);

    let discovered_storage = kernel::storage::probe_hardware();
    // R1 (owner decision, 2026-11-26): the EFS2 v5 -> v6 migration waits
    // until the running image is CONFIRMED.  Whether it is must be known
    // BEFORE the mount, and the kernel's own OTA view (`/ota/state.bin`)
    // lives inside the volume — so decide from what lives outside it: the
    // boot-control block (raw sectors on the boot medium, the same read the
    // OTA-4b reconcile below does) and the first stage's measured-boot
    // handoff.  Pure decision: `ota_boot_reconcile::fs_migration_gate`.
    // No BCB (QEMU, a directly flashed image, first boot) = Allow, as before.
    {
        #[cfg(all(target_os = "none", feature = "soc-rk3588"))]
        let early_booted = measured_handoff.map(|h| kernel::ota_boot_reconcile::BootedSlot {
            slot: h.booted_slot,
            rolled_back: h.rolled_back,
            fallback: h.fallback,
            bcb_invalid: h.bcb_invalid,
            is_v1_handoff: measured_handoff_is_v1,
        });
        #[cfg(not(all(target_os = "none", feature = "soc-rk3588")))]
        let early_booted: Option<kernel::ota_boot_reconcile::BootedSlot> = None;
        // Gate review I-2 (2026-11-27): one retry on an unreadable BCB.
        let early_bcb = kernel::ota_doorbell::read_bcb_for_migration_gate().bcb();
        let gate = kernel::ota_boot_reconcile::fs_migration_gate(early_bcb, early_booted);
        // M-3: the probation count is keyed to this trial.
        kernel::fs::set_v6_trial_tag(kernel::ota_boot_reconcile::fs_trial_tag(early_bcb));
        kernel::fs::set_v6_migration_gate(match gate {
            kernel::ota_boot_reconcile::FsMigrationGate::Allow => {
                kernel::fs::V6MigrationGate::Allow
            }
            kernel::ota_boot_reconcile::FsMigrationGate::DeferProbation => {
                kernel::fs::V6MigrationGate::DeferProbation
            }
            kernel::ota_boot_reconcile::FsMigrationGate::DeferUnknown => {
                kernel::fs::V6MigrationGate::DeferUnknown
            }
        });
    }
    // Backend preference: virtio-blk (QEMU), then the boot microSD via the
    // DWMMC controller (RK3588 boards, FS region at fs::FS_SD_BASE_LBA = 4 GiB),
    // then the in-RAM persistent stub.
    let backend = kernel::fs::select_storage_backend(kernel::fs::StorageBackendKind::VirtioBlk);
    #[cfg(feature = "blk-tf-sdmmc")]
    let backend = backend.or_else(|_| {
        let attempt = kernel::fs::select_storage_backend(kernel::fs::StorageBackendKind::DwmmcSd);
        if attempt.is_ok() {
            // Mounted (or reformatted) the on-card FS — log the key
            // persistence mode so the UART transcript shows whether the FS
            // can survive a reboot (HMAC verifies only under
            // provisioned-hmac).
            boot_info(&mut uart, kernel::fs::key_persistence_boot_note());
        }
        attempt
    });
    let _ = backend.or_else(|_| {
        kernel::fs::select_storage_backend(kernel::fs::StorageBackendKind::PersistentStub)
    });
    // N-2 (2026-11-26): a mount failure of an EXISTING volume formats it
    // (policy unchanged, pending a product decision) — and used to print
    // nothing, so the audit chain, cert state and monotonic counter vanished
    // silently.  One unconditional UART line (NOT behind console notices;
    // the UART path also tees it into /var/log/console.log), then an audit
    // row once the chain is up and a structured event after boot.
    report_fs_mount_outcome_line(&mut uart);
    // EFS2 volume summary: backend + capacity + key persistence, so the
    // UART transcript shows what the volume is and whether it survives
    // reboot.
    {
        let (files_u, cap, used_u, total_bytes) = kernel::fs::capacity_summary();
        let _ = (files_u, cap, used_u);
        uart.write("nexusai: fs volume capacity_mib=".as_bytes());
        uart.write_dec(u32::try_from(total_bytes / 1_048_576).unwrap_or(u32::MAX));
        uart.write_line("");
    }
    boot_module_step(&mut uart, "nexusai: loading module storage", 45);
    if discovered_storage > 0 {
        boot_info(&mut uart, "nexusai: pci storage inventory online");
    }
    if kernel::fs::is_encrypted() {
        boot_info(&mut uart, "nexusai: fs encryption active");
        boot_info(&mut uart, kernel::fs::key_persistence_boot_note());
    }

    // Adopt any cross-boot audit chain seed and arm the deferred flusher
    // (HIPAA §164.312(b): the audit trail must survive power-cut).  Runs
    // right after fs::init and BEFORE the time service: init_boot writes the
    // boot's first audit record (TIME_SET), which must link to the persisted
    // seed, not zeros (review 2026-09-29, TIME Important 1).
    kernel::audit::init_persist();
    audit_fs_mount_outcome();
    boot_info(&mut uart, "nexusai: audit chain persistence online");

    // RFC 0002 Phase 4 (deferred from above): PCR1 = BL31 image hash,
    // PCR2 = kernel image hash, PCR3 = digest of slot/flags/boot-counter.
    // Runs only now that the audit seed is adopted, so the extend records
    // link to the previous boot's tail (gap review 2026-10-10, N2).
    #[cfg(all(target_os = "none", feature = "soc-rk3588"))]
    if let Some(handoff) = measured_handoff {
        if handoff.bl31_present {
            let _ = kernel::attestation::extend(1, &handoff.bl31_sha256);
        }
        let _ = kernel::attestation::extend(2, &handoff.kernel_sha256);
        let mut meta = [0u8; 8];
        meta[0] = handoff.booted_slot;
        meta[1] = handoff.signatures_verified as u8;
        meta[2..6].copy_from_slice(&handoff.boot_counter.to_le_bytes());
        let meta_hash = kernel::crypto::sha256(&meta);
        let _ = kernel::attestation::extend(3, &meta_hash);
        boot_info(
            &mut uart,
            "nexusai: measured-boot handoff consumed into PCR1-3",
        );
    }

    // Wall clock (UCF TIME-001): adopt the persisted time floor and seed from
    // the board RTC before the first persisted log/audit line, so records from
    // here on carry calendar time or an explicit "unset" — never a fabricated
    // date (gap review 2026-09-29, platform-boot-time-power-01).
    let time_report = kernel::time_service::init_boot();
    boot_info(
        &mut uart,
        kernel::time_service::boot_report_line(&time_report).as_str(),
    );
    kernel::logging::init();
    kernel::console_log::init();
    // Interaction log (UCF LOG-007): continue the file's chain from the
    // last line the previous boot wrote.
    kernel::interaction_svc::init();
    boot_info(&mut uart, "nexusai: logging service online");

    // AI memory KV store — load the encrypted on-disk blob into RAM so
    // persisted facts survive across reboots.  Must run AFTER
    // `security_config::init_vault_from_device_root()` (its AES-GCM key
    // is HKDF-derived from the vault root) and AFTER `fs::init()`
    // (it reads `/var/ai-memory.enc` via the kernel FS).  A missing
    // blob is the expected first-boot state and treated as "empty
    // store" — only a crypto/disk failure here surfaces.
    match kernel::ai_memory::init() {
        Ok(()) => boot_info(&mut uart, "nexusai: ai-memory service online"),
        Err(_) => boot_info(
            &mut uart,
            "nexusai: ai-memory service skipped (vault not initialised or fs unavailable)",
        ),
    }

    // Memory Agent — EARLY boot-state rotation only: bump the persisted boot_id
    // and re-anchor the `.noinit` ring shadows (RING_HEAD/RING_DROPPED) BEFORE
    // any fault this boot can be recorded, so a new record stamps the right
    // boot_id and appends after survivors instead of clobbering slot 0.
    // Diagnosis of surviving fault records is now driven by the Recovery Engine's
    // poll_kernel_fault (cli::poll); the old scan_and_queue_pending auto-queue
    // has been retired.
    #[cfg(feature = "memory-agent")]
    if fault_ring_ready {
        kernel::memory_agent::init_boot_state();
    }

    // FAULT: audit why the previous boot ended (reset record + reset status
    // + pending memory-agent fault records).
    kernel::fault::emit_boot_audit(&mut uart, timer.ticks());

    // Autonomous OS-manager agent — restores persisted enable /
    // interval state from AI memory (defaults to disabled).  The
    // tick itself fires from the CLI idle loop; this call only
    // populates the in-RAM config snapshot.
    kernel::autonomous::init();
    boot_info(
        &mut uart,
        "nexusai: autonomous agent registered (off by default)",
    );

    boot_info(&mut uart, "nexusai: ops-bundle loader starting");
    kernel::ops_bundle::load_from_fat();
    boot_info(&mut uart, "nexusai: ops-bundle loader online");
    // KEYS-6: ops-bundle trust anchors are the final boot-time registrations.
    // Latch only after that loader: locking earlier made every ML-DSA ops key
    // unusable even though its classical sibling loaded successfully.
    kernel::security::lock_registry();
    // Wasm app store roots (2026-11-04, feature wasm-apps): /opt/nxapps and
    // /sandbox exist before any operator copies an app in.
    #[cfg(feature = "wasm-apps")]
    {
        kernel::wasm_app::boot_init();
        // After the ops bundle set the sandbox trust anchor (SBX-001).
        kernel::wasm_app::boot_install_manifests();
    }
    // Signed Python apps (2026-12-24), in every build.
    kernel::app_identity::boot_install_manifests();
    // Example apps (2026-12-12, feature example-apps): after the app store
    // roots exist; writes only what is absent.
    #[cfg(feature = "example-apps")]
    kernel::example_apps::boot_seed();
    // The signed Bluetooth policy (2026-12-29), before the report names it.
    #[cfg(feature = "bluetooth")]
    kernel::bt_policy::boot_load();
    // Device management (2026-12-13): the profile delivery folder.
    kernel::mdm_svc::boot_init();

    let monotonic_backend = arch::monotonic::init_auto();
    let monotonic_floor = arch::monotonic::load_counter();
    boot_module_step(&mut uart, "nexusai: loading module monotonic", 55);

    boot_info(&mut uart, "nexusai: init supervisor online");
    #[cfg(feature = "fault-injection")]
    boot_info(
        &mut uart,
        "nexusai: fault-injection build (test only — never ship)",
    );
    boot_info(&mut uart, "nexusai: filesystem initialized");
    // Load the Unicode (GNU Unifont BMP) glyph blob so the display can render
    // non-ASCII text (CJK, Cyrillic, Greek, accented Latin) for LLM output.
    // Best-effort: absent font just leaves non-ASCII as missing-glyph boxes.
    // 2026-10-27 (W7.20): the soc-rk3588 skip is gone — the gate had no
    // documented reason and left board builds unable to render non-ASCII.
    // Board verification is pending: if the ~2 MB heap load or boot time is a
    // problem on silicon, fall back to a --ranges subset blob.  A missing
    // chunk set is safe either way — font::glyph_for_char falls back to the
    // .notdef box, so boot is unaffected.
    if kernel::unifont::load_from_fs() {
        boot_info(&mut uart, "nexusai: unicode font loaded (unifont BMP)");
    }
    // Font library (2026-11-28): embedded + /system/fonts packs, then the
    // persisted UI font.  A family that did not survive the reboot (per-boot
    // FS key on the boards) is said once here and the GUI stays on builtin.
    if let Some(note) = kernel::font_cli::boot_init() {
        kernel::console_log::status_note(&note);
    }
    // Bluetooth (2026-12-19): off unless an Admin saved `bt on` or the
    // image was built with it on.
    #[cfg(feature = "bluetooth")]
    if let Some(note) = kernel::bt_svc::boot_init() {
        kernel::console_log::status_note(note);
    }
    if drivers::vga::status().mmio_enabled {
        boot_info(&mut uart, "nexusai: vga mmio output enabled");
    } else {
        boot_info(&mut uart, "nexusai: vga framebuffer ready (software mode)");
    }
    let vga_status = drivers::vga::status();
    if vga_status.last_flush_ok {
        uart.write_line("nexusai: display output active");
    } else {
        uart.write_line("nexusai: display output is not active");
        uart.write_line("nexusai: virtio-gpu init status");
        uart.write_line(drivers::display_virtio_gpu::last_init_status_label());
    }
    match vga_status.backend {
        drivers::vga::VgaBackend::Software => uart.write_line("nexusai: display backend software"),
        drivers::vga::VgaBackend::BootHandoff => {
            uart.write_line("nexusai: display backend boot-handoff");
        }
        drivers::vga::VgaBackend::VirtioGpu => {
            uart.write_line("nexusai: display backend virtio-gpu");
            let three_d_status = drivers::display_virtio_gpu::last_3d_feature_status();
            match three_d_status {
                drivers::display_virtio_gpu::ThreeDFeatureStatus::Unavailable => {
                    uart.write_line("nexusai: virtio-gpu 3d feature status: unavailable");
                }
                drivers::display_virtio_gpu::ThreeDFeatureStatus::Virgl => {
                    uart.write_line("nexusai: virtio-gpu 3d feature status: virgl");
                }
                drivers::display_virtio_gpu::ThreeDFeatureStatus::VirglContextInit => {
                    uart.write_line("nexusai: virtio-gpu 3d feature status: virgl+context-init");
                }
            }
            if drivers::display_virtio_gpu::driver_supports_3d_resource_pipeline() {
                uart.write_line("nexusai: virgl HW 3D render path ready");
            } else if drivers::display_virtio_gpu::driver_supports_3d_submission() {
                uart.write_line("nexusai: virgl host probe OK, resource pipeline not ready");
            } else if three_d_status
                == drivers::display_virtio_gpu::ThreeDFeatureStatus::Unavailable
            {
                uart.write_line(
                    "nexusai: virgl not advertised by this QEMU build (expected unless run-virgl); continuing with 2D virtio-gpu by default",
                );
            } else {
                uart.write_line("nexusai: virtio-gpu 3d submission probe failed or unavailable");
            }
        }
        drivers::vga::VgaBackend::NativeRaspberryPi => {
            uart.write_line("nexusai: display backend native-rpi");
        }
        drivers::vga::VgaBackend::NativeRk3588 => {
            uart.write_line("nexusai: display backend native-rk3588");
        }
        drivers::vga::VgaBackend::NativeTiAm62x => {
            uart.write_line("nexusai: display backend native-ti-am62x");
        }
    }
    match vga_status.backend {
        drivers::vga::VgaBackend::Software => {
            boot_info(&mut uart, "nexusai: display backend software");
        }
        drivers::vga::VgaBackend::BootHandoff => {
            boot_info(&mut uart, "nexusai: display backend boot-handoff");
        }
        drivers::vga::VgaBackend::VirtioGpu => {
            boot_info(&mut uart, "nexusai: display backend virtio-gpu");
        }
        drivers::vga::VgaBackend::NativeRaspberryPi => {
            boot_info(&mut uart, "nexusai: display backend native-rpi");
        }
        drivers::vga::VgaBackend::NativeRk3588 => {
            boot_info(&mut uart, "nexusai: display backend native-rk3588");
        }
        drivers::vga::VgaBackend::NativeTiAm62x => {
            boot_info(&mut uart, "nexusai: display backend native-ti-am62x");
        }
    }
    if vga_status.mode_width > 0 && vga_status.mode_height > 0 {
        boot_info(&mut uart, "nexusai: display mode configured");
    }
    #[cfg(any(feature = "display-native-rk3588", feature = "display-native-rk3588s"))]
    {
        uart.write_line(if _native_hdmi_ready {
            "nexusai: HDMI native bring-up: already active before services"
        } else {
            "nexusai: HDMI native bring-up: early attempt did not lock"
        });
    }
    if kernel::memory::ENFORCE_VGA_ACCELERATION && !vga_status.accelerated_scanout {
        uart.write_line("nexusai: FATAL - hardware acceleration required but unavailable");
        uart.write_line("nexusai: hint - run with a virtio/native accelerated display backend");
        loop {
            crate::arch::aarch64::wait_for_event();
        }
    }
    if let Ok(kind) = kernel::fs::storage_backend() {
        match kind {
            kernel::fs::StorageBackendKind::Ram => boot_info(&mut uart, "nexusai: fs backend ram"),
            kernel::fs::StorageBackendKind::PersistentStub => {
                boot_info(&mut uart, "nexusai: fs backend persistent-stub");
            }
            kernel::fs::StorageBackendKind::VirtioBlk => {
                boot_info(&mut uart, "nexusai: fs backend virtio-blk");
            }
            #[cfg(feature = "blk-tf-sdmmc")]
            kernel::fs::StorageBackendKind::DwmmcSd => {
                boot_info(&mut uart, "nexusai: fs backend dwmmc-sd")
            }
        }
        // OTA-5b FsPersistent criterion: NOT reported here (review,
        // 2026-10-10) — this runs long before `ota_probation::start()`
        // does (that only happens once `BootVerdict::Probation` is
        // reconciled, well below), and `report()` is a no-op while the
        // probation `STATE` is still `None`. `start()` re-derives this
        // same signal itself via `fs::storage_backend()` once it actually
        // has state to report into; see its body for the real report
        // call. `kind` is intentionally unused for this criterion now.
        let _ = kind;
    }
    match monotonic_backend {
        arch::monotonic::BackendKind::TpmProfile => {
            boot_info(&mut uart, "nexusai: monotonic backend tpm-profile");
        }
        arch::monotonic::BackendKind::SecureElementProfile => boot_info(
            &mut uart,
            "nexusai: monotonic backend secure-element-profile",
        ),
        arch::monotonic::BackendKind::EfuseProfile => {
            boot_info(&mut uart, "nexusai: monotonic backend efuse-profile");
        }
        arch::monotonic::BackendKind::Custom => {
            boot_info(&mut uart, "nexusai: monotonic backend custom");
        }
        arch::monotonic::BackendKind::Simulated => {
            boot_info(&mut uart, "nexusai: monotonic backend simulated");
        }
    }
    if monotonic_floor > 0 {
        boot_info(&mut uart, "nexusai: monotonic counter floor loaded");
    } else {
        boot_info(&mut uart, "nexusai: monotonic counter at genesis");
    }
    boot_module_step(&mut uart, "nexusai: loading module ssh-policy", 65);

    let fs_root = kernel::fs::ROOT_INODE;
    if kernel::fs::create_dir_path("/etc").is_ok() {
        boot_info(&mut uart, "nexusai: fs created /etc");
    } else {
        uart.write_line("nexusai: fs failed creating /etc");
    }

    // 2026-12-17 (5 Plus first boot; the operator answered "???"): a MISSING
    // signed manifest is the normal state of a card nobody has provisioned,
    // yet it printed `pin table invalid` / `revoke table invalid` - the same
    // words as a manifest that exists and fails to read, parse or verify.
    // The posture is unchanged and identical in both cases (the loaders have
    // already cleared the table and forced strict pinning, so no mTLS client
    // is accepted until a signed manifest or a trust bundle grants one); only
    // the words now say which, and a real failure names its reason.  The
    // `Ok(0)` line used to say "permissive mode", which a loaded manifest
    // never is: the loader forces strict on success as well.  Both missing
    // cases keep their security-log row (reason `*-absent`, not `invalid-*`).
    match kernel::tls::load_client_cert_pins_from_fs() {
        Ok(0) => boot_info(
            &mut uart,
            "nexusai: tls client pin table empty (signed; no pinned client - only a trust bundle can admit one)",
        ),
        Ok(n) => {
            if n > 0 {
                boot_info(&mut uart, "nexusai: tls client pin table loaded");
            }
        }
        Err(kernel::tls::PIN_MANIFEST_MISSING) => {
            uart.write_line(
                "nexusai: tls client pin table: none configured (no mTLS client accepted until a trust bundle or signed pin manifest grants one)",
            );
            kernel::logging::log_security(
                timer.ticks(),
                "tls",
                "client-pin-load",
                kernel::tls::CLIENT_CERT_PIN_PATH,
                kernel::logging::LogOutcome::Failure,
                "pin-file-absent",
            );
        }
        Err(reason) => {
            uart.write_line(&alloc::format!(
                "nexusai: tls client pin table invalid ({reason})"
            ));
            kernel::logging::log_security(
                timer.ticks(),
                "tls",
                "client-pin-load",
                kernel::tls::CLIENT_CERT_PIN_PATH,
                kernel::logging::LogOutcome::Failure,
                "invalid-pin-file",
            );
        }
    }

    match kernel::tls::load_revoked_client_certs_from_fs() {
        Ok(0) => boot_info(&mut uart, "nexusai: tls client revoke table empty"),
        Ok(_) => boot_info(&mut uart, "nexusai: tls client revoke table loaded"),
        Err(kernel::tls::REVOKE_MANIFEST_MISSING) => {
            uart.write_line(
                "nexusai: tls client revoke table: none configured (local revocation list empty)",
            );
            kernel::logging::log_security(
                timer.ticks(),
                "tls",
                "client-revoke-load",
                kernel::tls::CLIENT_CERT_REVOKE_PATH,
                kernel::logging::LogOutcome::Failure,
                "revoke-file-absent",
            );
        }
        Err(reason) => {
            uart.write_line(&alloc::format!(
                "nexusai: tls client revoke table invalid ({reason})"
            ));
            kernel::logging::log_security(
                timer.ticks(),
                "tls",
                "client-revoke-load",
                kernel::tls::CLIENT_CERT_REVOKE_PATH,
                kernel::logging::LogOutcome::Failure,
                "invalid-revoke-file",
            );
        }
    }

    match kernel::session::load_cert_scope_policies_from_fs() {
        Ok(0) => boot_info(&mut uart, "nexusai: zt scope policy empty"),
        Ok(_) => boot_info(&mut uart, "nexusai: zt scope policy loaded"),
        Err(reason) => {
            uart.write_line(&alloc::format!("zt-scopes: REJECTED {reason}"));
            kernel::logging::log_security(
                timer.ticks(),
                "zt",
                "scope-policy-load",
                kernel::session::CERT_SCOPE_POLICY_PATH,
                kernel::logging::LogOutcome::Failure,
                "invalid-scope-policy-file",
            );
        }
    }

    // Per-image HIPAA-mode override — KEYS-10: applied only on
    // dev-config-overrides builds; refused and audited otherwise.
    match kernel::security_config::apply_hipaa_mode_override_from_fs() {
        kernel::security_config::HipaaOverride::Absent => {}
        kernel::security_config::HipaaOverride::Malformed => {
            uart.write_line("hipaa-mode override IGNORED: malformed file");
        }
        kernel::security_config::HipaaOverride::IgnoredNotDevBuild(_) => {
            uart.write_line("hipaa-mode override IGNORED: build lacks dev-config-overrides");
        }
        kernel::security_config::HipaaOverride::Applied(true) => {
            uart.write_line("hipaa-mode override applied (=on)");
        }
        kernel::security_config::HipaaOverride::Applied(false) => {
            uart.write_line("hipaa-mode override applied (=off) - DEV BUILD, not for clinical use");
        }
    }

    // Server-cert pin registry: strict mode at boot in every compliance
    // mode (2026-12-06).  Strict-mode → outbound TLS rejects any handshake
    // whose hostname has neither a leaf pin nor a CA trust anchor.  This is the
    // production posture: each remote endpoint MUST be pinned at
    // provisioning time before TLS will accept its certificate.
    kernel::server_pin::SERVER_PIN_REGISTRY.init_strict_from_security_config();
    // Pins / CA anchors baked into the image (`make flash SERVER_PINS=…
    // SERVER_ANCHORS=…`, 2026-12-06) go in first, so the pin file can only
    // add to them.
    let (baked, baked_failed) = kernel::server_pin::apply_baked();
    if baked + baked_failed > 0 {
        uart.write_line(&alloc::format!(
            "server-pins: baked installed={baked} failed={baked_failed}"
        ));
    }
    // Then read `/etc/agentic/server-pins.conf` (if present) and
    // populate the registry from the staged file.  The file may also
    // contain a `strict on|off` directive that overrides the default.
    // Missing file is OK — boot proceeds; outbound calls then fail
    // closed in strict mode (HIPAA) or pass with a warning otherwise.
    match kernel::server_pin::load_pin_file_from_fs() {
        Ok(report) => {
            if report.installed + report.failed + report.strict_lines + report.strict_refused > 0 {
                uart.write_line(&alloc::format!(
                    "server-pins: applied installed={} failed={} strict_lines={}",
                    report.installed,
                    report.failed,
                    report.strict_lines
                ));
            }
            if report.strict_refused > 0 {
                uart.write_line("server-pins: strict-off directive refused (hipaa_mode on)");
            }
            if report.failed > 0 {
                uart.write_line("nexusai: server-pin file had failed lines - see audit log");
            }
        }
        Err(reason) => {
            uart.write_line(&alloc::format!(
                "server-pins: REJECTED {} (file ignored; strict pinning follows hipaa_mode)",
                reason.as_str()
            ));
            kernel::logging::log_security(
                timer.ticks(),
                "server-pin",
                "pin-file-load",
                kernel::server_pin::PIN_FILE_PATH,
                kernel::logging::LogOutcome::Denied,
                reason.as_str(),
            );
        }
    }
    // Pins typed at the console before the restart (2026-12-28).
    match kernel::server_pin::restore_saved() {
        Ok((0, 0)) => {}
        Ok((installed, failed)) => uart.write_line(&alloc::format!(
            "server-pins: saved installed={installed} failed={failed}"
        )),
        Err(()) if kernel::server_pin::saved_list_out_of_reach() => uart.write_line(
            "server-pins: storage is not mounted, a revocation may be missing: outbound TLS is refused until it mounts again",
        ),
        Err(()) => uart.write_line(
            "server-pins: the saved list could not be restored, a revocation may be missing: outbound TLS is refused until `server-pin reset-saved`",
        ),
    }
    let strict = kernel::server_pin::SERVER_PIN_REGISTRY.strict_mode();
    boot_info(
        &mut uart,
        if !strict {
            // Only a `strict off` line in the pin file gets here, and only
            // with HIPAA mode off.
            "nexusai: server-pin permissive mode (pin file: strict off) - unconfigured servers are NOT authenticated"
        } else if kernel::security_config::config().hipaa_mode {
            "nexusai: server-pin strict mode enabled (HIPAA)"
        } else {
            "nexusai: server-pin strict mode enabled"
        },
    );

    // Load persisted device certificate (if present) before TLS services start.
    kernel::miot::init_cert_from_fs();
    if kernel::miot::get_active_cert_pem().is_some() {
        boot_info(&mut uart, "nexusai: miot device cert loaded from fs");
    } else {
        boot_info(
            &mut uart,
            "nexusai: miot device cert absent (provisioned identity cert is served)",
        );
    }
    // KEYS-5 (2026-09-29 gap review [security-crypto-trust-v01/-03]): load
    // the provisioned TLS server identity before any TLS listener starts.
    // No identity ⇒ every TLS listener refuses the handshake (there is no
    // synthetic fallback any more).  uart.write_line (not boot_info) so the
    // QEMU tests can always grep it.
    let tls_identity = kernel::device_identity::init();
    if tls_identity == kernel::device_identity::TlsIdentityStatus::Ready {
        let scheme = kernel::device_identity::scheme().unwrap_or([0, 0]);
        uart.write_line(&alloc::format!(
            "tls-identity: ready scheme={}",
            kernel::identity_material::scheme_label(scheme)
        ));
    } else {
        // 2026-12-17: `not-provisioned` is the normal state of every image
        // `make flash` builds - the identity is build-time only (branding
        // `tls_key_pem` / `tls_cert_pem` or the env overrides) and no board
        // recipe embeds one - so that case says how to get one, in the words
        // `servers diagnose` already uses.  The other labels are faults in
        // material that WAS embedded and keep the bare line.  The prefix is
        // unchanged: tools/qemu_harness/scenarios/cli.py greps
        // `tls-identity: not-provisioned`.
        let next_step = if tls_identity
            == kernel::device_identity::TlsIdentityStatus::NotProvisioned
        {
            " (none built in: rebuild with NEXUSAI_TLS_KEY_PEM_PATH + NEXUSAI_TLS_CERT_PEM_PATH, docs/security/KEY_ROLES.md)"
        } else {
            ""
        };
        uart.write_line(&alloc::format!(
            "tls-identity: {} - TLS listeners will refuse handshakes{}",
            tls_identity.label(),
            next_step
        ));
        kernel::logging::log_security(
            timer.ticks(),
            "tls",
            "identity-load",
            "branding",
            kernel::logging::LogOutcome::Failure,
            tls_identity.label(),
        );
    }

    if kernel::ssh::load_policy_from_fs().is_ok() {
        boot_info(&mut uart, "nexusai: ssh policy loaded");
    }
    // KEYS-7 (2026-09-29): authorized keys saved with `ssh auth save` were
    // never reloaded at boot; they are now, and only if the HMAC verifies.
    if kernel::ssh::load_authorized_ed25519_from_fs().is_ok() {
        boot_info(
            &mut uart,
            "nexusai: ssh authorized keys loaded (hmac verified)",
        );
    }

    if kernel::fs::upsert_file_path("/etc/nexusai.conf", b"mode=production\ntelemetry=enabled\n")
        .is_ok()
    {
        boot_info(&mut uart, "nexusai: fs config seeded");
    } else {
        uart.write_line("nexusai: fs config seed failed");
    }
    // Agentic data (spec 2026-10-11 §8): overlay the compiled-in seed
    // (tools, skills, planner templates, router.json — built from
    // `.agents/nexusai/`) onto /etc/agentic, then load the tool/skill
    // registry from that tree.  Replaces the 2026-08-28 starter-skill
    // seeding and the custom-tool loader: built-ins and operator tools are
    // now the same kind of file.  Boards wipe the FS every boot, so the
    // seed must run before anything plans; operator edits (files whose
    // `.seed-shas` marker line no longer matches) are kept, never clobbered.
    // Printed with uart.write_line (not boot_info) so the QEMU scenarios
    // can always grep both lines.  A registry load failure must NOT halt
    // boot: it is reported and the console runs with no planner tools
    // (every plan then fails with a visible reason) until the operator
    // repairs the file with `agent tool|skill ...`.
    boot_module_step(&mut uart, "nexusai: installing agentic seed", 74);
    {
        let (written, refreshed, kept, failed) =
            kernel::agentic_seed::install_all(kernel::agent_registry::ROOT);
        // ~100 file + marker writes: count them as boot progress for the
        // watchdog like any other boot step (see boot_info).
        kernel::fault::pet_tick();
        uart.write_line(&alloc::format!(
            "nexusai: agentic seed written={written} refreshed={refreshed} kept={kept} failed={failed}"
        ));
        match kernel::agent_registry::load_from_fs(kernel::agent_registry::ROOT) {
            Ok((tools, skills)) => uart.write_line(&alloc::format!(
                "nexusai: agent registry {tools} tools {skills} skills"
            )),
            Err(reason) => {
                uart.write_line(&alloc::format!("nexusai: agent registry FAILED: {reason}"));
                if let Some(detail) = kernel::agent_registry::last_load_error() {
                    uart.write_line(&alloc::format!("nexusai: agent registry   {detail}"));
                }
            }
        }
    }
    // Device users (2026-11-15, USB MTP export spec §0): restore the
    // persisted users into rbac + step_up after the seed created /etc/agentic.
    // Fails closed — a corrupt store loads zero users and says so.
    // lab-no-mfa (2026-11-23): never silent — the operator must see that
    // sign-in codes are not checked on this image.
    if kernel::user_store::LAB_NO_MFA {
        uart.write_line(
            "user store: WARNING lab build - MFA codes are NOT checked (any 6 digits pass; lab-no-mfa)",
        );
    }
    match kernel::user_store::load() {
        Ok(kernel::user_store::LoadOutcome::None) => uart.write_line("user store: none"),
        Ok(kernel::user_store::LoadOutcome::Loaded(n)) => {
            uart.write_line(&alloc::format!("user store: {n} users loaded"));
        }
        Err(_) => uart.write_line("user store: corrupt, 0 users loaded"),
    }
    // Also restores / adopts the renewed TLS identity certificate (Plan D
    // Task 3): it MUST stay after `device_identity::init` above and before the
    // sshd/https/grpc/medical listener inits, so no listener ever serves a
    // handshake with the pre-renewal certificate after a reboot.
    #[cfg(feature = "cert-bundle")]
    kernel::cert_bundle_svc::boot_restore(&mut uart);
    // Redundancy group (2026-12-09): before the listeners start, so a
    // standby never serves them even for the first seconds after boot.
    #[cfg(feature = "redundancy-group")]
    kernel::group_svc::boot_init();
    // USB recording export (2026-11-16, feature usb-mtp): settings +
    // manifest; prints "usb export: sharing <on/off>, mode <m>, N exported".
    #[cfg(feature = "usb-mtp")]
    kernel::usb_export::load(&mut uart);
    // Header I2C/SPI buses (2026-11-04): re-apply the operator's persisted
    // `bus enable` set right after the agentic overlay (the conf lives under
    // /etc/agentic and is not seed data, so the overlay never touches it).
    // Kernel-internal, audited per bus as `hw_bus/boot`; a corrupt file or a
    // failed bring-up leaves that bus off with a status note, never halts
    // boot.  No-op off the Orange Pi 5B (empty bus table) and on a fresh
    // install (no file).  SOC 2 CC8.1.
    kernel::hw_bus::boot_reapply();
    // Signed driver packages (2026-12-02): after the sandbox trust anchor
    // and enabled-bus policy are live, restore the same signed EL0 or native
    // modules an operator installed. PnP then probes only signed bus/address
    // scopes; an unsigned package never runs during discovery.
    #[cfg(feature = "driver-modules")]
    {
        let _ = kernel::fs::create_dir_path("/opt/nxdrivers");
        let (installed, failed) = kernel::driver_service::restore();
        if installed + failed > 0 {
            kernel::console_log::status_note(&alloc::format!(
                "nexusai: drivers restored={installed} failed={failed}"
            ));
        }
    }
    // Operator-connected sensor (2026-11-30): reconnect the saved binding,
    // only when the same sensor answers.  Audited `medical/sources`; a bad
    // file or a missing sensor is a status note, never a halted boot.
    if let Some(note) = kernel::sensor_svc::boot_restore() {
        kernel::console_log::status_note(&note);
    }
    // Microphone master switch (2026-12-02): saved operator choice, else the
    // production build default (OFF unless NEXUSAI_SPEECH_AMBIENT_DEFAULT=1).
    kernel::speech_policy::boot_restore();
    // Medical message channels (2026-12-06): the operator's saved per-listener
    // switch; missing or cut short = all off.
    kernel::med_chan_svc::boot_restore();
    // Remote medical servers (2026-12-23): servers, switch and keys; a file
    // that does not read = switched off.
    #[cfg(feature = "medical-remote")]
    if let Some(note) = kernel::med_remote_svc::boot_restore() {
        kernel::console_log::status_note(note);
    }
    // Destinations for results (2026-12-23): the same rule, own files.
    #[cfg(feature = "medical-send")]
    if let Some(note) = kernel::med_send_svc::boot_restore() {
        kernel::console_log::status_note(note);
    }
    // Approved apps (2026-12-24): a list that does not read approves nobody.
    #[cfg(feature = "medical-remote")]
    if let Some(note) = kernel::med_app_svc::boot_restore() {
        kernel::console_log::status_note(note);
    }
    // Their calls of the last hour: a restart is no new allowance.
    #[cfg(feature = "medical-remote")]
    if let Some(note) = kernel::med_app_svc::limits_restore() {
        kernel::console_log::status_note(note);
    }
    boot_module_step(&mut uart, "nexusai: loading module config", 75);

    if kernel::fs::create_dir_path("/models").is_ok() {
        boot_info(&mut uart, "nexusai: fs created /models");
    }
    if kernel::fs::create_dir_path("/assets").is_ok() {
        boot_info(&mut uart, "nexusai: fs created /assets");
    }
    if kernel::fs::create_file_path("/models/test_abs.onnx", REAL_ONNX_MODEL_BYTES).is_ok() {
        boot_info(&mut uart, "nexusai: fs real onnx model installed");
    }
    if kernel::fs::create_file_path("/assets/video_raw.bin", RAW_VIDEO_DEMO_BYTES).is_ok() {
        boot_info(&mut uart, "nexusai: fs raw video demo installed");
    }
    if kernel::fs::create_ai_blob_path("/models/npu.plan", 4096).is_ok() {
        boot_info(&mut uart, "nexusai: fs ai blob preallocated");
        let chunk_batch = [
            kernel::fs::AiChunkWrite {
                offset: 0,
                data: b"MODELHDRv1",
            },
            kernel::fs::AiChunkWrite {
                offset: 1024,
                data: b"LAYER_CHUNK_A",
            },
        ];
        let _ = kernel::fs::write_file_chunks_path("/models/npu.plan", &chunk_batch);
        let mut model_probe = [0u8; 16];
        if kernel::fs::read_file_chunk_path("/models/npu.plan", 1024, &mut model_probe).is_ok() {
            boot_info(&mut uart, "nexusai: fs ai chunk io ok");
        }
    }
    boot_module_step(&mut uart, "nexusai: loading module ai-runtime", 85);
    boot_info(&mut uart, "nexusai: ai-runtime entered");

    // Board local-LLM bring-up: the QEMU-staged /etc/agentic/*.conf lives in
    // the QEMU virtio image, not on the board's microSD, so it is not present
    // here regardless of backend.  Seed a local LLM config into the board FS
    // (ephemeral stub or persistent DwmmcSd, depending on build) pointing at
    // the model blob written to the boot microSD at LBA
    // `kernel::llm_engine::BOARD_DISK_BLOB_LBA_STR` by `make image-orangepi-5b-llm`
    // (both come from the same build-time `NEXUSAI_LLM_DISK_BLOB_LBA`), so the
    // local model auto-registers and (via the DWMMC disk-blob read routing)
    // auto-loads at boot.  No SD writes beyond the normal FS metadata persist
    // are performed by this seeding.
    #[cfg(feature = "board-local-llm")]
    {
        boot_info(&mut uart, "nexusai: board llm seed start");
        boot_info(
            &mut uart,
            "nexusai: board llm seed deferred until runtime init",
        );
    }

    boot_info(&mut uart, "nexusai: llm runtime bootstrap start");
    kernel::llm_runtime::init(now_ticks);
    boot_info(&mut uart, "nexusai: llm runtime bootstrap initialized");
    if kernel::llm_runtime::feature_available() {
        boot_info(&mut uart, "nexusai: llm engine init");
        kernel::llm_engine::init();
        boot_info(&mut uart, "nexusai: llm runtime loading persisted state");
        if kernel::llm_runtime::init_persistent_state(now_ticks) {
            boot_info(
                &mut uart,
                "nexusai: llm runtime state restored from persistent config",
            );
        } else {
            uart.write_line("nexusai: llm runtime state using boot defaults");
        }

        #[cfg(feature = "board-local-llm")]
        {
            boot_info(&mut uart, "nexusai: board llm volatile seed apply");
            boot_info(
                &mut uart,
                "nexusai: board llm streamed disk-blob path active",
            );
            // Residency policy by heap topology (2026-09-28): without the
            // high-DRAM model heap, Qwen2.5-1.5B cannot fit the low ~3 GiB
            // heap (1.06 GiB pack + ~1.5 GiB INT8 NPU staging + KV), so
            // permit bounded SD-backed paging instead of rejecting the
            // model before the console becomes usable.  WITH the model
            // heap online (sweep passed), the pack routes above 4 GiB and
            // CAN be fully resident — keep the require-resident default so
            // the 1.5B stops paging.  A failed sweep falls back to paging.
            //
            // MoE override (2026-11-06): OLMoE-1B-7B's pack is 4.03 GiB —
            // 31 MiB past the 8 GB board's 4.00 GiB high-DRAM window even
            // before KV — so it can NEVER be resident there, and the MoE
            // image builds with NEXUSAI_LLM_RESIDENT=allow to keep the
            // streamed path deliberate instead of an open() error.
            if option_env!("NEXUSAI_LLM_RESIDENT") == Some("allow") {
                kernel::llm_engine::set_require_resident_weights(false);
            }
            #[cfg(not(feature = "npu-high-dram-model-heap"))]
            kernel::llm_engine::set_require_resident_weights(false);
            #[cfg(feature = "npu-high-dram-model-heap")]
            if !kernel::allocator::MODEL_HEAP.is_initialized() {
                kernel::llm_engine::set_require_resident_weights(false);
            }
            // Runtime is initialized now, so volatile API calls are accepted.
            let enabled = kernel::llm_runtime::set_enabled(true, now_ticks);
            let mode = kernel::llm_runtime::set_mode(
                kernel::llm_runtime::RuntimeMode::Interactive,
                now_ticks,
            );
            let profile = kernel::llm_runtime::set_profile(
                kernel::llm_runtime::ModelProfile::Small,
                now_ticks,
            );
            // Seed the budget UP to the kernel default only — this block runs
            // every boot AFTER llm.conf loads, and the old unconditional
            // 2048 stomped operator-persisted values (board 2026-08-23: a
            // saved 3072 kept reverting, pushing the 1.07 GiB qwen pack out
            // of residency into 0.14 tok/s SD paging).  Never lower.
            let seed_mb = (kernel::llm_runtime::DEFAULT_MEMORY_BUDGET_BYTES / (1024 * 1024)) as u32;
            let cur_mb = (kernel::llm_runtime::memory_budget_bytes() / (1024 * 1024)) as u32;
            let budget = if cur_mb < seed_mb {
                kernel::llm_runtime::set_memory_budget_mb(seed_mb, now_ticks)
            } else {
                true
            };
            // Context window: seed UP to the board default only, same
            // discipline as the memory budget above — this runs every boot
            // AFTER llm.conf loads, and an unconditional write here was the
            // 2026-08-23 stomp class.  Raised 2048 -> 3072 on 2026-10-19
            // together with CONSOLE_PLAN_LOCAL_MAX_TOKENS 512 -> 1024 (the
            // router's 1900-token prompt budget + 1024 output = 2924 fits;
            // KV cost +57 MiB on the 1.5B, budgeted).  A persisted
            // `context_tokens` above the seed survives.
            // Raised 3072 -> 4096 on 2026-12-05 (owner decision, plan bench):
            // the plan prompt gained the numbered action list and the 2048-token
            // input ceiling forced clause cuts.  KV cost on the 1.5B: 176 ->
            // 235 MiB per resident model (primary and coder), planner about a
            // third more.  Board-unverified: watch MODEL_HEAP headroom at boot.
            // MoE-primary images bake NEXUSAI_LLM_BOOT_CTX=2048 (2026-11-11):
            // the Q3S pack + no-GQA KV at 3072 overruns the 4 GiB window.
            let boot_ctx: u32 = option_env!("NEXUSAI_LLM_BOOT_CTX")
                .and_then(|s| s.parse().ok())
                .unwrap_or(4096);
            let context = if kernel::llm_runtime::max_context_tokens() < boot_ctx {
                kernel::llm_runtime::set_context_tokens(boot_ctx, now_ticks)
            } else {
                true
            };
            // Primary slot selection (2026-11-06): NEXUSAI_LLM_PRIMARY_SLOT
            // picks which seeded slot boots as the live console model —
            // default 0 (dense primary).  The unified MoE image can bake 2
            // to boot straight into OLMoE.  Slot 2 only exists when the
            // build baked NEXUSAI_LLM_MOE_BLOB_LBA; an invalid/absent value
            // keeps slot 0 (the dense fast path is always the safe default).
            let primary_slot: usize = match option_env!("NEXUSAI_LLM_PRIMARY_SLOT") {
                Some("2") if !kernel::llm_engine::BOARD_MOE_BLOB_LBA_STR.is_empty() => 2,
                Some("3") if !kernel::llm_engine::BOARD_MOE2_BLOB_LBA_STR.is_empty() => 3,
                Some("4") if !kernel::llm_engine::BOARD_MOE3_BLOB_LBA_STR.is_empty() => 4,
                #[cfg(feature = "board-orangepi-5-plus")]
                Some("5") if !kernel::llm_engine::BOARD_QWEN3_BLOB_LBA_STR.is_empty() => 5,
                _ => 0,
            };
            let registered = kernel::llm_runtime::register_model_volatile(
                0,
                kernel::llm_engine::BOARD_DISK_BLOB_PATH,
                kernel::llm_runtime::ModelProfile::Small,
                4096,
                now_ticks,
            );
            // MoE slot (2026-11-06, unified image-orangepi-5b-moe): when the
            // build baked NEXUSAI_LLM_MOE_BLOB_LBA, register the MoE pack as
            // slot 2 BEFORE the primary selection below so the
            // NEXUSAI_LLM_PRIMARY_SLOT=2 knob can boot straight into it.
            // Never auto-selected by default; the operator picks it with
            // `llm model select 2 && llm open selected` — a 4.3 GB streamed
            // load is a deliberate act.
            if !kernel::llm_engine::BOARD_MOE_BLOB_LBA_STR.is_empty() {
                let moe_registered = kernel::llm_runtime::register_model_volatile(
                    2,
                    kernel::llm_engine::BOARD_MOE_BLOB_PATH,
                    kernel::llm_runtime::ModelProfile::Small,
                    4096,
                    now_ticks,
                );
                if !moe_registered {
                    uart.write_line("nexusai: board llm moe slot seed failed (slot 2)");
                }
            }
            // Extra MoE quant slots (2026-11-11): Q3S at slot 3, Q4 at
            // slot 4 when the image build staged them — same
            // registered-never-selected contract as slot 2.  The registry
            // cap must cover slot 4 (it did not until 2026-12-17: the Q4
            // pack was staged but never registered).
            const _: () = assert!(kernel::llm_runtime::MAX_MODEL_SLOTS > 4);
            for (slot, lba_str, path) in [
                (
                    3,
                    kernel::llm_engine::BOARD_MOE2_BLOB_LBA_STR,
                    kernel::llm_engine::BOARD_MOE2_BLOB_PATH,
                ),
                (
                    4,
                    kernel::llm_engine::BOARD_MOE3_BLOB_LBA_STR,
                    kernel::llm_engine::BOARD_MOE3_BLOB_PATH,
                ),
            ] {
                if !lba_str.is_empty() {
                    let ok = kernel::llm_runtime::register_model_volatile(
                        slot,
                        path,
                        kernel::llm_runtime::ModelProfile::Small,
                        4096,
                        now_ticks,
                    );
                    if !ok {
                        uart.write_line(&alloc::format!(
                            "nexusai: board llm moe slot seed failed (slot {slot}, {path})"
                        ));
                    }
                }
            }
            // Qwen3-4B at slot 5 (2026-12-19, owner: Orange Pi 5 Plus only).
            // A 2.85 GiB dense pack that runs CPU-only; the 5B's 8 GB cannot
            // hold it beside the primary, so no other board registers it even
            // if a build bakes the LBA.  Registered, not selected:
            // `llm model select 5 && llm open selected`.
            #[cfg(feature = "board-orangepi-5-plus")]
            if !kernel::llm_engine::BOARD_QWEN3_BLOB_LBA_STR.is_empty() {
                const _: () = assert!(kernel::llm_runtime::MAX_MODEL_SLOTS > 5);
                let ok = kernel::llm_runtime::register_model_volatile(
                    5,
                    kernel::llm_engine::BOARD_QWEN3_BLOB_PATH,
                    kernel::llm_runtime::ModelProfile::Small,
                    4096,
                    now_ticks,
                );
                if !ok {
                    uart.write_line("nexusai: board llm qwen3 slot seed failed (slot 5)");
                }
            }
            // BitNet 2B (ternary weights) at slot 6 (2026-12-23, Orange Pi 5
            // Plus full card).  Its layers run on the CPU.  Registered, not
            // selected: `llm model select 6 && llm open selected`.
            #[cfg(feature = "board-orangepi-5-plus")]
            if !kernel::llm_engine::BOARD_BITNET_BLOB_LBA_STR.is_empty() {
                const _: () = assert!(kernel::llm_runtime::MAX_MODEL_SLOTS > 6);
                let ok = kernel::llm_runtime::register_model_volatile(
                    6,
                    kernel::llm_engine::BOARD_BITNET_BLOB_PATH,
                    kernel::llm_runtime::ModelProfile::Small,
                    4096,
                    now_ticks,
                );
                if !ok {
                    uart.write_line("nexusai: board llm bitnet slot seed failed (slot 6)");
                }
            }
            let selected = kernel::llm_runtime::select_model_volatile(primary_slot, now_ticks);
            // Slot 1 = planner pack (Qwen2.5-0.5B), staged by
            // `make image-orangepi-5b-llm` at ORANGEPI5B_PLANNER_LBA when the
            // pack exists.  Registration is metadata only: nothing is read
            // from the SD until a load, and a slot whose blob was never
            // staged fails there with a parse error rather than loading
            // anything wrong.  Deliberately NOT selected as the primary —
            // this slot only ever authors plans.  Since 2026-09-26 the
            // planner slot itself is auto-selected below when the blob is
            // present and the operator never configured one, so the manual
            // `llm planner select 1` step is obsolete on these images.
            let planner_registered = kernel::llm_runtime::register_model_volatile(
                1,
                kernel::llm_engine::BOARD_PLANNER_BLOB_PATH,
                kernel::llm_runtime::ModelProfile::Small,
                4096,
                now_ticks,
            );
            if !planner_registered {
                uart.write_line("nexusai: board llm planner slot seed failed (slot 1)");
            }
            // Planner auto-select (2026-09-26): `llm planner select 1` is
            // obsolete on planner-bearing images.  When the operator has
            // never configured a planner slot (no `planner_model=` key in
            // the persisted registry) and the staged 0.5B blob is actually
            // on disk, select slot 1 VOLATILELY so the boot autoload below
            // picks it up with zero operator steps.  An explicit choice of a
            // SLOT persists the key and is never overridden here.
            //
            // Image default wins at boot (2026-12-12, owner: "do that by
            // default"): a saved `planner_model=none` no longer keeps the
            // planner out of a planner-bearing image.  Board 2026-12-12: the
            // card carried a "none" from an earlier session across reflashes
            // (EFS2 is never formatted), boot skipped the planner without a
            // word, and every GUI request lost the gate ("no planner-0.5B is
            // loaded").  `llm planner none` still clears it for the running
            // session; a single-model card is a build choice (MOE_PLANNER=0
            // bakes no planner LBA, so the blob check below fails).  A saved
            // choice of another SLOT is still respected.  Both skips now
            // print their reason - they were silent.
            if planner_registered && kernel::llm_runtime::planner_model_slot().is_none() {
                let saved_none = kernel::llm_runtime::planner_slot_was_configured();
                if !kernel::llm_engine::disk_blob_present(
                    kernel::llm_engine::BOARD_PLANNER_BLOB_PATH,
                ) {
                    // Quiet on a single-model build (no planner LBA baked).
                    if !kernel::llm_engine::BOARD_PLANNER_BLOB_LBA_STR.is_empty() {
                        uart.write_line(
                            "nexusai: planner NOT selected: no readable 0.5B pack at the baked LBA (llm planner select 1 after checking the card)",
                        );
                    }
                } else if kernel::llm_runtime::set_planner_model_slot_volatile(Some(1), now_ticks) {
                    if saved_none {
                        uart.write_line(
                            "nexusai: planner slot 1 selected (image default; the saved 'planner none' is ignored at boot - llm planner none clears it for this session)",
                        );
                    } else {
                        boot_info(
                            &mut uart,
                            "nexusai: planner slot 1 auto-selected (staged 0.5B blob)",
                        );
                    }
                } else {
                    uart.write_line("nexusai: planner NOT selected: slot 1 select failed");
                }
            }
            if enabled && mode && profile && budget && context && registered && selected {
                boot_info(
                    &mut uart,
                    "nexusai: seeded board llm runtime (volatile disk-blob)",
                );
            } else {
                uart.write_line("nexusai: board llm runtime seed failed");
            }
        }

        let llm_status = kernel::llm_runtime::status();
        let llm_needed_recovery = !llm_status.enabled
            || llm_status.mode != kernel::llm_runtime::RuntimeMode::Interactive
            || llm_status.selected_model_slot.is_none();
        boot_info(
            &mut uart,
            "nexusai: llm runtime checking autoboot readiness",
        );
        // Always run the idempotent check.  Besides recovering a missing
        // selection, it repairs stale persisted quantisation settings (INT4 /
        // auto) even when the rest of the runtime was already enabled.
        if kernel::llm_runtime::ensure_autoboot_ready(now_ticks) && llm_needed_recovery {
            boot_info(
                &mut uart,
                "nexusai: llm runtime recovered from staged model pack",
            );
        }

        let llm_status = kernel::llm_runtime::status();
        if llm_status.enabled && kernel::llm_runtime::should_eager_load_selected_model() {
            // Surface progress before the (potentially multi-second) eager
            // weight load. Without this line the boot log goes silent here
            // and reads as a hang under qemu-hvf-smp, where model decode +
            // dequant of a Q4 model can take 5–30s depending on size.
            boot_info(&mut uart, "nexusai: loading selected model...");
            let load_start = now_ticks;
            // Stream phase markers as the load progresses so a slow disk read
            // or weight dequant is visible on the UART instead of looking like
            // a hang. We can't borrow `uart` inside the closure (we still hold
            // `&mut uart` outside), so each phase writes through the raw
            // PL011 register directly via `Uart::new()`, which is a zero-cost
            // wrapper over the MMIO base.
            // One renderer for every model load: the same single-line bar
            // the `llm open` / `llm setup` console paths draw (see
            // `kernel::cli::LlmLoadProgress`).  The boot path used to
            // hand-roll its own, which printed raw item counts —
            // `parse-tokenizer-pieces (76288/151936 items)` — and carried a
            // second copy of the CR/CRLF line-sealing rules to keep in sync.
            //
            // `uart` is borrowed mutably out here, so each callback writes
            // through a fresh `Uart::new()`: a zero-cost wrapper over the
            // PL011 MMIO base, exactly as the hand-rolled version did.
            let mut progress = kernel::cli::LlmLoadProgress::with_tag(b"nexusai: ");
            let mut phase_cb = |phase: &str, done: u64, total: u64| {
                if QUIET_BOOT_LOGS {
                    return;
                }
                progress.render(&mut drivers::uart::Uart::new(), phase, done, total);
            };
            let load_result =
                kernel::llm_engine::load_selected_model_with_progress(now_ticks, &mut phase_cb);
            // Release the closure's borrow of `progress` before sealing the
            // in-place line, so the result lines below start at column 0.
            let _ = phase_cb;
            progress.finish(&mut drivers::uart::Uart::new());
            if let Ok(()) = load_result {
                let elapsed = timer.ticks().saturating_sub(load_start);
                let secs = elapsed / freq.max(1);
                let mut msg = [0u8; 96];
                let mut n = 0;
                let prefix = b"nexusai: llm selected model auto-loaded (";
                for &b in prefix {
                    if n < msg.len() {
                        msg[n] = b;
                        n += 1;
                    }
                }
                n += fmt_dec(secs as u32, &mut msg[n..]);
                let suffix = b"s)";
                for &b in suffix {
                    if n < msg.len() {
                        msg[n] = b;
                        n += 1;
                    }
                }
                if let Ok(s) = core::str::from_utf8(&msg[..n]) {
                    boot_info(&mut uart, s);
                }
                // Pay the INT8/NPU weight staging + BOS KV row inside the
                // boot window, as the console `llm open` / `llm setup`
                // paths do.  The boot auto-load was the ONE load path that
                // skipped it, so a board that came up with its model
                // auto-loaded left staging to the first inference -- the
                // first token's matvecs ran a colder path than every token
                // after it, and the first reply after boot came out as
                // junk while every later one was fine (board 2026-09-21:
                // `llm infer 100 hello` -> "UGCNServer.ugc.noscript()",
                // then "hello." on every repeat).
                kernel::cli::warmup_llm_npu_caches(
                    &mut drivers::uart::Uart::new(),
                    b"nexusai: ",
                    now_ticks,
                );
            } else {
                boot_info(
                    &mut uart,
                    "nexusai: selected model load failed; trying autoboot fallback...",
                );
                let recovered = kernel::llm_runtime::register_model(
                    0,
                    kernel::llm_runtime::AUTOBOOT_MODEL_PATH,
                    kernel::llm_runtime::ModelProfile::Small,
                    kernel::llm_runtime::DEFAULT_CONTEXT_TOKENS,
                    now_ticks,
                ) && kernel::llm_runtime::select_model(0, now_ticks)
                    && kernel::llm_engine::load_selected_model(now_ticks).is_ok();
                if recovered {
                    boot_info(
                        &mut uart,
                        "nexusai: llm selected model recovered via autoboot model",
                    );
                } else {
                    boot_info(
                        &mut uart,
                        "nexusai: llm selected model auto-load unavailable (no usable persisted/autoboot model in image)",
                    );
                }
            }
        } else if llm_status.enabled {
            boot_info(&mut uart, "nexusai: llm selected model eager-load skipped");
        }

        // Planner autoload (2026-09-26): when the operator configured a
        // planner slot (the 0.5B plan author), load + warm it inside the
        // boot window too.  Without this, the FIRST plan turn paid the
        // planner pack read + parse + NPU staging mid-session
        // (`console_plan_local_ready`'s lazy load) — minutes of silence on
        // board, right where the operator is waiting on a plan.
        if kernel::llm_runtime::status().enabled
            && kernel::llm_runtime::planner_model_slot().is_some()
            && !kernel::llm_engine::planner_model_loaded()
        {
            boot_info(&mut uart, "nexusai: loading planner model...");
            let planner_start = now_ticks;
            let mut progress = kernel::cli::LlmLoadProgress::with_tag(b"nexusai: ");
            let mut phase_cb = |phase: &str, done: u64, total: u64| {
                if QUIET_BOOT_LOGS {
                    return;
                }
                progress.render(&mut drivers::uart::Uart::new(), phase, done, total);
            };
            let planner_result = kernel::llm_engine::load_planner_model_resident_with_progress(
                now_ticks,
                &mut phase_cb,
            );
            let _ = phase_cb;
            progress.finish(&mut drivers::uart::Uart::new());
            match planner_result {
                Ok(()) => {
                    let elapsed = timer.ticks().saturating_sub(planner_start);
                    let secs = elapsed / freq.max(1);
                    let mut msg = [0u8; 96];
                    let mut n = 0;
                    let prefix = b"nexusai: llm planner model auto-loaded resident (";
                    for &b in prefix {
                        if n < msg.len() {
                            msg[n] = b;
                            n += 1;
                        }
                    }
                    n += fmt_dec(secs as u32, &mut msg[n..]);
                    let suffix = b"s)";
                    for &b in suffix {
                        if n < msg.len() {
                            msg[n] = b;
                            n += 1;
                        }
                    }
                    if let Ok(s) = core::str::from_utf8(&msg[..n]) {
                        boot_info(&mut uart, s);
                    }
                    // Same cold-staging motivation as the primary warmup
                    // above: stage the planner's NPU caches now, not on the
                    // first plan turn — WITH the w-stage progress + Ctrl-C
                    // the primary path has (2026-10-02: the silent
                    // `warmup_planner` was the same freeze-invisible class).
                    kernel::cli::warmup_planner_npu_caches(&mut uart, b"nexusai: ", now_ticks);
                    // The plan-prefix prewarm runs at console init
                    // (cli.rs, gated by `agent plan-prewarm`, default OFF,
                    // with the heartbeat + cancel) and otherwise on
                    // planner-open / first plan turn (warm-on-open, cli.rs
                    // `agent plan-prewarm-open`, default ON 2026-10-05):
                    // this path used to prewarm here too, and any prompt
                    // drift between the two sites (e.g. starter-skill
                    // seeding in between) made the second warm a full
                    // SILENT cold prefill that read as a boot freeze
                    // (board 2026-10-02).
                }
                Err(_) => {
                    // Loud, deliberate (2026-09-28): a paged planner would
                    // silently re-introduce the SD-streaming cost the slot
                    // exists to remove, so resident-or-fail.
                    boot_info(
                        &mut uart,
                        "nexusai: llm planner model NOT fully resident — planner unavailable, planning uses paged primary",
                    );
                }
            }
        }

        // Coder slot autoload (2026-11-29): when the image baked a coder
        // pack LBA and the blob is really on the card, park it now so the
        // first script / GUI request does not pay a 1.1 GiB SD read
        // mid-session.  Only beside a loaded primary - with none, synthesis
        // has no model to fall back to and the operator has other problems.
        if kernel::llm_runtime::status().enabled
            && !kernel::llm_engine::BOARD_CODER_BLOB_LBA_STR.is_empty()
            && kernel::llm_engine::is_loaded()
            && !kernel::llm_engine::coder_model_loaded()
            && kernel::llm_engine::disk_blob_present(kernel::llm_engine::BOARD_CODER_BLOB_PATH)
        {
            boot_info(&mut uart, "nexusai: loading coder model...");
            let _ = kernel::cli::coder_slot_open(
                &mut uart,
                kernel::llm_engine::BOARD_CODER_BLOB_PATH,
                now_ticks,
                b"nexusai: ",
            );
        }

        if kernel::llm_runtime::status().enabled {
            boot_info(&mut uart, "nexusai: llm runtime scaffold available");
        } else {
            boot_info(
                &mut uart,
                "nexusai: llm runtime scaffold available (boot-disabled)",
            );
        }
    } else {
        kernel::supervisor::set_state(
            kernel::supervisor::ServiceId::LlmRuntime,
            kernel::supervisor::ServiceState::Stopped,
        );
        boot_info(
            &mut uart,
            "nexusai: llm runtime scaffold disabled at compile time",
        );
    }

    kernel::firewall::load_ssh_allow();
    if kernel::firewall::load_rules().is_ok() {
        boot_info(
            &mut uart,
            "nexusai: firewall policy restored from persistent config",
        );
    }

    kernel::agent_control::init(now_ticks);
    if kernel::agent_control::feature_available() {
        if kernel::agent_control::init_persistent_state(now_ticks) {
            boot_info(
                &mut uart,
                "nexusai: agent control state restored from persistent config",
            );
        } else {
            uart.write_line("nexusai: agent control state using boot defaults");
        }
        if kernel::agent_control::status().enabled {
            boot_info(&mut uart, "nexusai: agent control active");
        } else {
            boot_info(&mut uart, "nexusai: agent control available (inactive)");
        }
    } else {
        kernel::supervisor::set_state(
            kernel::supervisor::ServiceId::AgentControl,
            kernel::supervisor::ServiceState::Stopped,
        );
        boot_info(
            &mut uart,
            "nexusai: agent control scaffold disabled at compile time",
        );
    }

    // KernelFault diagnosis is now driven by the Recovery Engine's poll_kernel_fault
    // (cli::poll), not an auto-queued background job. init_boot_state still runs early.

    // ── RAG index auto-load ──────────────────────────────────────────────────
    // Silently attempt to restore the persisted retrieval index. If the index
    // does not exist yet (first boot, or never saved) the call returns false
    // and we proceed without one — `rag build` can populate it later.
    if kernel::rag::load_index() {
        boot_info(
            &mut uart,
            "nexusai: rag index restored from persistent store",
        );
    }

    // On-device handbook (2026-09-06): when the RAG store is empty (first
    // boot, ephemeral per-boot-key FS, `rag clear`), index the compiled-in
    // handbook topics so `handbook search` / `rag answer` / chat auto-RAG
    // work out of the box.  No-op when a saved index was just restored.
    if kernel::handbook::ensure_indexed() {
        boot_info(&mut uart, "nexusai: on-device handbook indexed");
    }

    let mut config_buf = [0u8; 128];
    if let Ok(len) = kernel::fs::read_file_path("/etc/nexusai.conf", &mut config_buf) {
        if len > 0 {
            boot_info(&mut uart, "nexusai: fs read config ok");
        }
    } else {
        uart.write_line("nexusai: fs read config failed");
    }

    if kernel::fs::rename_path("/etc/nexusai.conf", "/etc/nexusai.active.conf").is_ok() {
        boot_info(&mut uart, "nexusai: fs rename path ok");
        let _ = kernel::fs::rename_path("/etc/nexusai.active.conf", "/etc/nexusai.conf");
    }

    if kernel::fs::create_file_path("/etc/obsolete.tmp", b"deprecated=1\n").is_ok()
        && kernel::fs::delete_path("/etc/obsolete.tmp").is_ok()
    {
        boot_info(&mut uart, "nexusai: fs delete path ok");
    }

    if let Ok(Some(_)) = kernel::fs::resolve_path("/etc///nexusai.conf") {
        boot_info(&mut uart, "nexusai: fs absolute lookup ok");
    }

    let mut entries = [kernel::fs::DirListEntry::empty(); 8];
    match kernel::fs::list_dir(fs_root, &mut entries) {
        Ok(count) if count > 0 => boot_info(&mut uart, "nexusai: fs root listing ok"),
        Ok(_) => boot_info(&mut uart, "nexusai: fs root listing empty"),
        Err(_) => uart.write_line("nexusai: fs root listing failed"),
    }

    let (inode_used, inode_cap, block_used, block_cap) = kernel::fs::capacity_summary();
    if inode_used > 0 && inode_cap > 0 && block_used > 0 && block_cap > 0 {
        boot_info(&mut uart, "nexusai: fs capacity telemetry online");
    }

    kernel::ota::init_boot(kernel::ota::Slot::A);

    // The previous demo flow (`demo_sign_hmac_sha256` + verify + stage_candidate
    // + mark_pending_boot + confirm_boot_success driven from a hardcoded payload)
    // was removed: `demo_sign_hmac_sha256` was a public signing oracle and
    // staging without a real image bypassed the new image_sha256 binding. Real
    // OTA flow is driven by an authenticated channel that supplies both the
    // signed manifest and the image bytes; that path lives outside the boot
    // sequence.
    let ota_after_confirm = kernel::ota::snapshot();
    if matches!(ota_after_confirm.stage, kernel::ota::OtaStage::Confirmed) {
        boot_info(&mut uart, "nexusai: ota slot confirmed");
    }
    if matches!(ota_after_confirm.active_slot, kernel::ota::Slot::B) {
        boot_info(&mut uart, "nexusai: ota active slot switched");
    }
    if matches!(ota_after_confirm.candidate_slot, kernel::ota::Slot::A) {
        boot_info(&mut uart, "nexusai: ota candidate slot rotated");
    }
    if ota_after_confirm.last_confirmed_manifest_version > 0 {
        boot_info(&mut uart, "nexusai: ota manifest version pinned");
    }

    // OTA-5b OtaStatePersisted criterion: whether THIS boot's own
    // /ota/state.bin write below (restore-path migration, reset-to-defaults,
    // or first-ever init) succeeded. Reported once `ota_probation::start`
    // runs (below, after boot-verdict reconciliation) — recorded here as a
    // local since `start()` hasn't initialized the probation state yet at
    // this point in the boot sequence.
    let mut ota_state_persisted_this_boot = true;
    if kernel::fs::create_dir_path("/ota").is_ok() {
        let mut persisted = [0u8; kernel::ota::PERSISTENT_STATE_BYTES];
        let mut persist_reason: Option<&str> = None;

        match kernel::fs::read_file_path("/ota/state.bin", &mut persisted) {
            Ok(len) if len == kernel::ota::PERSISTENT_STATE_BYTES => {
                if kernel::ota::import_persistent_state(&persisted) {
                    boot_info(&mut uart, "nexusai: ota state restored");
                    if kernel::ota::persistence_migration_required() {
                        let migrated = kernel::ota::export_persistent_state();
                        if kernel::fs::upsert_file_path("/ota/state.bin", &migrated).is_ok() {
                            boot_info(&mut uart, "nexusai: ota state key migration complete");
                        } else {
                            uart.write_line("nexusai: ota state key migration failed");
                            ota_state_persisted_this_boot = false;
                        }
                    }
                } else {
                    uart.write_line("nexusai: ota state restore failed");
                    if matches!(
                        kernel::ota::last_persistence_import_error(),
                        kernel::ota::PersistenceImportError::HintedKeyRevoked
                    ) {
                        uart.write_line("nexusai: ota restore blocked by revoked key");
                        kernel::supervisor::report_fault(kernel::supervisor::ServiceId::OtaManager);
                    } else if matches!(
                        kernel::ota::last_persistence_import_error(),
                        kernel::ota::PersistenceImportError::ReplayDetected
                    ) {
                        uart.write_line("nexusai: ota restore replay detected");
                        kernel::supervisor::report_fault(kernel::supervisor::ServiceId::OtaManager);
                    }
                    persist_reason = Some("nexusai: ota state reset to boot defaults");
                }
            }
            Ok(_) => {
                uart.write_line("nexusai: ota state restore failed");
                persist_reason = Some("nexusai: ota state reset to boot defaults");
            }
            Err(_) => {
                persist_reason = Some("nexusai: ota state initialized");
            }
        }

        if let Some(reason) = persist_reason {
            let ota_state = kernel::ota::export_persistent_state();
            if kernel::fs::upsert_file_path("/ota/state.bin", &ota_state).is_ok() {
                boot_info(&mut uart, reason);
            } else {
                uart.write_line("nexusai: ota state persist failed");
                ota_state_persisted_this_boot = false;
            }
        }
    } else {
        ota_state_persisted_this_boot = false;
    }

    // ── OTA-4b: BCB reconciliation before any confirm ──────────────────────
    //
    // RFC 0002 Phase 3/4 (kernel doorbell + boot-control block): the old
    // flow confirmed unconditionally whenever the imported stage was
    // PendingBoot, with no cross-check against the BCB the first-stage
    // skeleton actually booted from — so a `NotChosen` (nothing ever
    // decremented tries) or `PendingUnknownToKernel` BCB state would get
    // silently promoted. `ota_boot_reconcile::reconcile_on_medium()`
    // (OTA-4a's pure `reconcile()` plus the present-medium refinement from
    // the final whole-branch review) is the pure arbiter;
    // `ota::adopt_boot_verdict` applies its effects, reports whether a
    // confirm path may run this boot, and whether it mutated state that
    // must be persisted below.
    #[cfg(all(target_os = "none", feature = "soc-rk3588"))]
    let ota_measured_handoff = measured_handoff;
    #[cfg(all(target_os = "none", feature = "soc-rk3588"))]
    let ota_measured_is_v1 = measured_handoff_is_v1;
    #[cfg(not(all(target_os = "none", feature = "soc-rk3588")))]
    let ota_measured_handoff: Option<kernel::boot_measurement::MeasurementHandoff> = None;
    #[cfg(not(all(target_os = "none", feature = "soc-rk3588")))]
    let ota_measured_is_v1: bool = false;

    let booted_slot = ota_measured_handoff.map(|h| kernel::ota_boot_reconcile::BootedSlot {
        slot: h.booted_slot,
        rolled_back: h.rolled_back,
        fallback: h.fallback,
        bcb_invalid: h.bcb_invalid,
        is_v1_handoff: ota_measured_is_v1,
    });
    let bcb_for_reconcile = kernel::ota_doorbell::read_bcb_for_reconcile();
    let ota_snapshot_for_reconcile = kernel::ota::snapshot();
    let kernel_view = kernel::ota_boot_reconcile::KernelView {
        is_pending_boot: matches!(
            ota_snapshot_for_reconcile.stage,
            kernel::ota::OtaStage::PendingBoot
        ),
        active_slot: ota_snapshot_for_reconcile.active_slot as u8,
        candidate_slot: ota_snapshot_for_reconcile.candidate_slot as u8,
        pending_version: ota_snapshot_for_reconcile.pending_manifest_version,
        min_accepted_manifest_version: ota_snapshot_for_reconcile.min_accepted_manifest_version,
    };
    let boot_verdict = kernel::ota_boot_reconcile::reconcile_on_medium(
        kernel_view,
        bcb_for_reconcile.bcb(),
        booted_slot,
        bcb_for_reconcile.medium_present(),
    );
    let adopt_outcome = kernel::ota::adopt_boot_verdict(&boot_verdict);
    // efs2 gate review I-2/I-3 (2026-11-27): the migration gate was decided
    // before the mount from the BCB + handoff only.  Now the kernel's own
    // state is in: a pending or possibly running trial takes this boot out of
    // the "boot state unknown" count (so no trial boot reaches the bound and
    // migrates) and refuses `fs migrate CONFIRM`.  Only when no trial is
    // known is the operator pointed at the verb.
    if kernel::ota_boot_reconcile::trial_may_be_running(kernel_view.is_pending_boot, boot_verdict) {
        match kernel::fs::note_ota_trial_pending() {
            Ok(true) => uart.write_line(
                "nexusai: fs: an OTA trial is pending - this boot does not count toward the v6 migration bound",
            ),
            Ok(false) => {}
            Err(()) => uart.write_line(
                "nexusai: fs: WARNING an OTA trial is pending but the deferred-migration count write failed",
            ),
        }
    } else if matches!(
        kernel::fs::migration_deferral(),
        Some((kernel::fs::V6MigrationGate::DeferUnknown, _))
    ) {
        uart.write_line(
            "nexusai: fs: no OTA trial is pending - a local operator may ask for the v6 migration at the next boot with `fs migrate CONFIRM`",
        );
    }

    // Stable, single-line, grep-friendly UART report for every one of the
    // nine verdicts — printed unconditionally (simpler than splitting
    // print-vs-audit on the same exemption list; see the audit call just
    // below for the two verdicts that skip the audit record).
    match boot_verdict {
        kernel::ota_boot_reconcile::BootVerdict::Normal => {
            uart.write_line("nexusai: ota verdict=normal");
        }
        kernel::ota_boot_reconcile::BootVerdict::Probation {
            slot,
            version,
            tries_left,
        } => {
            uart.write(b"nexusai: ota verdict=probation slot=");
            uart.write_dec(u32::from(slot));
            uart.write(b" version=");
            uart.write_dec(version);
            uart.write(b" tries_left=");
            uart.write_dec(u32::from(tries_left));
            uart.write_line("");
        }
        kernel::ota_boot_reconcile::BootVerdict::RolledBack {
            active,
            abandoned_slot,
            abandoned_version,
            cause,
        } => {
            let cause_label = match cause {
                kernel::ota_boot_reconcile::RollbackCause::TriesExhausted => "tries_exhausted",
                kernel::ota_boot_reconcile::RollbackCause::Fallback => "fallback",
                kernel::ota_boot_reconcile::RollbackCause::BcbReportedRollback => {
                    "bcb_reported_rollback"
                }
            };
            uart.write(b"nexusai: ota verdict=rolled_back active=");
            uart.write_dec(u32::from(active));
            uart.write(b" abandoned_slot=");
            uart.write_dec(u32::from(abandoned_slot));
            uart.write(b" abandoned_version=");
            uart.write_dec(abandoned_version);
            uart.write(alloc::format!(" cause={cause_label}").as_bytes());
            uart.write_line("");
            uart.write_line("nexusai: WARNING — ota candidate rolled back, floor not raised");
        }
        kernel::ota_boot_reconcile::BootVerdict::StagedNotArmed => {
            uart.write_line("nexusai: ota verdict=staged_not_armed");
        }
        kernel::ota_boot_reconcile::BootVerdict::Adopted { active, floor } => {
            uart.write(b"nexusai: ota verdict=adopted active=");
            uart.write_dec(u32::from(active));
            uart.write(b" floor=");
            uart.write_dec(floor);
            uart.write_line("");
        }
        kernel::ota_boot_reconcile::BootVerdict::PendingUnknownToKernel => {
            uart.write_line("nexusai: ota verdict=pending_unknown_to_kernel");
        }
        kernel::ota_boot_reconcile::BootVerdict::NotChosen => {
            uart.write_line("nexusai: ota verdict=not_chosen");
        }
        kernel::ota_boot_reconcile::BootVerdict::BcbInvalid => {
            uart.write_line("nexusai: ota verdict=bcb_invalid");
            kernel::ota_doorbell::report_bcb_invalid(&mut uart, bcb_for_reconcile);
        }
        kernel::ota_boot_reconcile::BootVerdict::NoMedium => {
            uart.write_line("nexusai: ota verdict=no_medium");
        }
    }
    // C2 (final whole-branch review, 2026-10-10): these three verdicts can
    // never reach a confirm, so `adopt_boot_verdict` cancels a stale
    // PendingBoot instead of leaving it persisted to wedge every later
    // `ota install`/`ota fetch`.
    if adopt_outcome.state_changed
        && matches!(
            boot_verdict,
            kernel::ota_boot_reconcile::BootVerdict::StagedNotArmed
                | kernel::ota_boot_reconcile::BootVerdict::NotChosen
                | kernel::ota_boot_reconcile::BootVerdict::BcbInvalid
        )
    {
        uart.write_line("nexusai: ota stale pending boot cancelled (candidate never armed)");
    }
    // Audit every verdict except the two "nothing happened" cases
    // (Normal/NoMedium) per the plan's own ask — a clean steady-state boot
    // or a disk-less legacy QEMU boot need no audit record here. The
    // record's data_hash encodes the verdict, its rollback cause, slot,
    // tries and version (`ota_boot_reconcile::audit_code`, I4) so the
    // chain distinguishes a rollback from an adoption from a cancel.
    if !matches!(
        boot_verdict,
        kernel::ota_boot_reconcile::BootVerdict::Normal
            | kernel::ota_boot_reconcile::BootVerdict::NoMedium
    ) {
        kernel::ota_doorbell::audit_boot_verdict(
            kernel::audit::AuditResult::Success,
            kernel::ota_boot_reconcile::audit_code(boot_verdict),
        );
    }

    // `adopt_boot_verdict` reports whether it mutated ota.rs state in RAM
    // (Adopted: floor/slots; RolledBack: trigger_rollback; StagedNotArmed/
    // NotChosen/BcbInvalid: a cancelled PendingBoot); persist that before
    // anything that could reboot, reusing the same /ota/state.bin pattern
    // used throughout this function.
    if adopt_outcome.state_changed {
        let adopted_state = kernel::ota::export_persistent_state();
        if kernel::fs::upsert_file_path("/ota/state.bin", &adopted_state).is_ok() {
            boot_info(&mut uart, "nexusai: ota adopted state persisted");
        } else {
            uart.write_line("nexusai: ota adopted state persist failed");
        }
    }

    // RFC 0002 Phase 3 (kernel doorbell) / OTA-5b: a confirm path runs
    // only for the two verdicts `adopt_boot_verdict` reports as
    // `AdoptAction::ConfirmAsBefore`. `Probation` goes through the health
    // gate (`ota_probation::start`): `task_ota_probation` (registered
    // below, near `task_supervisor`) confirms once the required criteria
    // (`ota_required_mask`) have been continuously satisfied for the
    // stable window, or rejects (BCB abandon + reset) on deadline /
    // operator-mode timeout. `NoMedium` (legacy disk-less QEMU) confirms
    // immediately through `confirm_pending_boot()`: there is no BCB to
    // track tries against and no other slot to roll back to, so there is
    // nothing a health gate could act on. `reconcile_on_medium` already
    // turned a PendingBoot over a PRESENT but unreadable BCB into
    // `BcbInvalid`, so this arm is truly disk-less only.
    match boot_verdict {
        kernel::ota_boot_reconcile::BootVerdict::Probation {
            slot,
            version,
            tries_left,
        } => {
            kernel::ota_probation::start(slot, version, tries_left);
            kernel::ota_probation::report(
                kernel::ota_health::Criterion::OTA_STATE_PERSISTED,
                ota_state_persisted_this_boot,
            );
            boot_info(
                &mut uart,
                "nexusai: ota probation started (health-gated confirm)",
            );
        }
        kernel::ota_boot_reconcile::BootVerdict::NoMedium => {
            match kernel::ota_doorbell::confirm_pending_boot() {
                kernel::ota_doorbell::ConfirmOutcome::Confirmed => {
                    boot_info(&mut uart, "nexusai: ota pending boot confirmed");
                }
                // Gate review M-1 (2026-11-27): no BCB on a NoMedium boot gated
                // the EFS2 migration, so nothing to lift; say the BCB part.
                kernel::ota_doorbell::ConfirmOutcome::ConfirmedBcbNotWritten => {
                    uart.write_line(
                        "nexusai: ota pending boot confirmed (boot-control block not updated)",
                    );
                }
                kernel::ota_doorbell::ConfirmOutcome::Rejected => {
                    uart.write_line("nexusai: ota boot confirm rejected");
                    kernel::supervisor::report_fault(kernel::supervisor::ServiceId::OtaManager);
                }
                kernel::ota_doorbell::ConfirmOutcome::PersistFailed => {
                    uart.write_line("nexusai: ota confirm persist failed");
                    kernel::supervisor::report_fault(kernel::supervisor::ServiceId::OtaManager);
                }
                kernel::ota_doorbell::ConfirmOutcome::NotPending => {}
            }
        }
        _ => {}
    }
    // OtaManager's boot-time heartbeat is now issued every tick by
    // `task_ota_probation` (registered below) instead of once here —
    // a real periodic task running IS the liveness signal; the old
    // one-shot self-issued heartbeat is removed.

    if kernel::ota::last_accepted_persistence_sequence() > 0 {
        boot_info(&mut uart, "nexusai: ota state sequence accepted");
    }
    if arch::monotonic::load_counter()
        >= u64::from(kernel::ota::last_accepted_persistence_sequence())
    {
        boot_info(&mut uart, "nexusai: ota monotonic policy active");
    }

    if kernel::security::secure_boot_enabled() {
        boot_info(&mut uart, "nexusai: secure boot policy active");
    }
    if matches!(ota_after_confirm.last_error, kernel::ota::OtaError::None) {
        boot_info(&mut uart, "nexusai: ota status clean");
    } else {
        uart.write_line("nexusai: ota status requires attention");
        kernel::supervisor::report_fault(kernel::supervisor::ServiceId::OtaManager);
    }
    boot_module_step(&mut uart, "nexusai: loading module scheduler", 95);

    // ── Console I/O MUST be slot 0 so it always fires first in every ──────
    // dispatch_due sweep, before any heavy task (agent/supervisor/service)
    // can block.  This is the primary guard against "console goes quiet
    // after a period" — even if task_agent_control stalls for 50 ms the
    // very next dispatch already drains UART and keyboard input.
    #[cfg(not(feature = "splash_screen_only"))]
    register_mandatory(
        // freq / 500 = 2 ms, matching the primary virtual-timer rate so
        // console I/O fires on every wake instead of every other wake.
        scheduler.add_periodic_on_cpu(
            task_console_io,
            now_ticks,
            0,
            freq / 500,
            kernel::scheduler::CPU0,
            kernel::supervisor::ServiceId::ConsoleIo as u8,
        ),
        "task_console_io",
    );
    // Owner = CoreScheduler: this task also heartbeats Telemetry, so the
    // telemetry service row shows no dedicated CPU/MEM of its own — its
    // (tiny) work is folded into the core-scheduler bucket.
    register_mandatory(
        scheduler.add_periodic(
            task_heartbeat_primary,
            now_ticks,
            0,
            freq / 4,
            kernel::supervisor::ServiceId::CoreScheduler as u8,
        ),
        "task_heartbeat_primary",
    );
    if service_worker_core == NO_SERVICE_WORKER_CORE {
        if scheduler
            .add_periodic(
                task_npu_service,
                now_ticks,
                freq / 16,
                freq,
                kernel::supervisor::ServiceId::NpuRuntime as u8,
            )
            .is_err()
        {
            uart.write_line("nexusai: scheduler add failed (task_npu_service)");
        }
        if scheduler
            .add_periodic(
                task_llm_runtime,
                now_ticks,
                freq / 20,
                freq / 5,
                kernel::supervisor::ServiceId::LlmRuntime as u8,
            )
            .is_err()
        {
            uart.write_line("nexusai: scheduler add failed (task_llm_runtime)");
        }
    }
    // Agent control: 1 s period (1 Hz).  All workflows have minimum intervals
    // of 15–60 seconds, so 1 Hz is sufficient and reduces contention with the
    // interactive console path on core 0.
    if scheduler
        .add_periodic(
            task_agent_control,
            now_ticks,
            freq / 6,
            freq,
            kernel::supervisor::ServiceId::AgentControl as u8,
        )
        .is_err()
    {
        uart.write_line("nexusai: scheduler add failed (task_agent_control)");
    }
    // task_supervisor is the watchdog itself, not a service row: its time
    // and allocations go to the unattributed kernel bucket.
    register_mandatory(
        scheduler.add_periodic(
            task_supervisor,
            now_ticks,
            freq / 10,
            freq / 10,
            kernel::allocator::OWNER_UNATTRIBUTED,
        ),
        "task_supervisor",
    );
    // OTA-5b: ungated, ~1 Hz, same reasoning as task_supervisor above —
    // `ota_probation::tick` is lock-free atomics plus a `spin::Mutex` held
    // only for the short state read/update, never Python/GUI-gated.
    register_mandatory(
        scheduler.add_periodic(
            task_ota_probation,
            now_ticks,
            freq / 8,
            freq,
            kernel::supervisor::ServiceId::OtaManager as u8,
        ),
        "task_ota_probation",
    );
    #[cfg(not(feature = "splash_screen_only"))]
    register_mandatory(
        scheduler.add_periodic_on_cpu(
            task_service_io,
            now_ticks,
            // 20 Hz, not 100 Hz: with the gui_active_window guard fixed
            // (2026-08-05) these pollers actually run headless, and at 100 Hz
            // their combined rounds held the idle CPU-busy metric near 85%,
            // which kept the predictive admission gate (resource.rs) closed
            // for background workflows and model (re)loads forever.  50 ms
            // granularity is plenty for SSH/HTTPS/gRPC service loops.
            freq / 20,
            freq / 20,
            kernel::scheduler::CPU0,
            kernel::supervisor::ServiceId::ServiceIo as u8,
        ),
        "task_service_io",
    );

    boot_module_step(&mut uart, "nexusai: boot modules loaded", 100);

    #[cfg(feature = "rga-2d")]
    {
        // Silent off-screen RGA2 blit self-check (on-screen color bars were
        // visually validated 2026-06-15 and retired so boots stay clean).
        let ok = drivers::vga::rga_blit_selfcheck();
        uart.write_line(if ok {
            "rga2: blit self-check OK (HW BITBLT verified)"
        } else {
            "rga2: blit self-check FAILED"
        });
        let sok = drivers::vga::rga_scale_selfcheck();
        uart.write_line(if sok {
            "rga2: scale self-check OK (HW 2x downscale verified)"
        } else {
            "rga2: scale self-check FAILED"
        });
        let cok = drivers::vga::rga_csc_selfcheck();
        uart.write_line(if cok {
            "rga2: csc self-check OK (HW NV12->RGB verified)"
        } else {
            "rga2: csc self-check FAILED"
        });
    }

    #[cfg(feature = "rkvdec")]
    {
        match drivers::rkvdec::init() {
            Some(id) => {
                uart.write(b"rkvdec0: bring-up OK, hw-id=0x");
                uart.write_hex_u64(id as u64);
                uart.write_line("");
                // Phase 1c: decode the bundled golden IDR and CRC vs the vector.
                drivers::rkvdec::decode_golden_idr(&mut uart);
            }
            None => uart.write_line("rkvdec0: bring-up FAILED"),
        }
    }

    #[cfg(all(
        feature = "hdmi-rx",
        feature = "rga-2d",
        feature = "soc-rk3588",
        not(feature = "display-native-rk3588s")
    ))]
    {
        // Capture one HDMI-RX frame -> RGA scale/convert -> panel. Full-RK3588
        // only (no HDMI-in on RK3588S/5B), so this is BOOT-UNVERIFIED there.
        if drivers::hdmi_rx_rk3588::boot_source_absent() {
            kernel::console_log::status_note(
                "video: no HDMI source (+5 V absent) - preview skipped, the receiver starts at the prompt",
            );
        } else if drivers::video_source::hdmi_rx_show_frame() {
            uart.write_line("video: HDMI-RX frame shown via RGA");
        } else {
            uart.write_line("video: no HDMI input / capture failed");
        }
    }

    #[cfg(feature = "splash_screen_only")]
    boot_info(&mut uart, "nexusai: splash-screen-only mode (CLI disabled, run without splash_screen_only feature for interactive console)");

    #[cfg(not(feature = "splash_screen_only"))]
    run_boot_widget_capture(&mut uart);

    // Bring up the network stack and SSH daemon if a NIC is present.  The
    // IPv4 policy (DHCP, persisted static config, QEMU-only SLiRP fallback)
    // lives in kernel::netcfg; until 2026-09 this block adopted 10.0.2.15 on
    // every board whose DHCP was slow (gap review networking-13).
    let net_t0 = arch::aarch64::counter_value();
    // RK3588 + net-gmac-rk3588 (Orange Pi 5B): the onboard GMAC1 + RTL8211F is
    // the NIC (clocks/pinmux/GRF/PHY-reset were programmed by
    // cru_rk3588::enable_all_peripherals → enable_gmac1, which is a hard
    // prerequisite — GMAC MMIO with gated clocks stalls the bus).
    // Orange Pi 5 Plus (2026-12-16): the two RTL8125B on PCIe x1 + the
    // RTL8852BE Wi-Fi (`net::dual_nic`). Until this date the 5 Plus fell
    // into the skip below, so the Ethernet driver never ran (board: `net
    // status` showed both ports "not probed").
    #[cfg(all(
        feature = "soc-rk3588",
        any(feature = "net-gmac-rk3588", feature = "board-orangepi-5-plus")
    ))]
    let net_up = kernel::net::init([0, 0, 0, 0]);
    // On real RK3588 silicon without the GMAC feature the virtio-net probe
    // targets QEMU-virt MMIO addresses that don't exist on the board and
    // fault/hang. Skip it; all net services below live in this `if`, so they
    // are correctly skipped when net is down.
    #[cfg(all(
        feature = "soc-rk3588",
        not(any(feature = "net-gmac-rk3588", feature = "board-orangepi-5-plus"))
    ))]
    let net_up = {
        boot_info(
            &mut uart,
            "nexusai: net virtio probe skipped on rk3588 (no QEMU virtio)",
        );
        false
    };
    #[cfg(not(feature = "soc-rk3588"))]
    let net_up = kernel::net::init([0, 0, 0, 0]);
    // OTA-5b NetDriverUp criterion: NIC driver PROBE success, not a DHCP
    // lease (decision: an unplugged cable must not roll back a good image —
    // DHCP timing/lease is a separate, much flakier signal than "the driver
    // itself came up").
    kernel::ota_probation::report(kernel::ota_health::Criterion::NET_DRIVER_UP, net_up);
    let net_t1 = arch::aarch64::counter_value();
    if net_up {
        // Before the address: DHCP waits for the link this join brings up.
        kernel::wifi_svc::boot_restore();
        let net_ip = kernel::netcfg::boot_bring_up();
        // Where the silent part of the boot goes (2026-12-27).
        let per_ms = (arch::aarch64::counter_frequency_hz() / 1000).max(1);
        kernel::console_log::status_note(&alloc::format!(
            "nexusai: boot: network drivers {} ms, address {} ms",
            net_t1.wrapping_sub(net_t0) / per_ms,
            arch::aarch64::counter_value().wrapping_sub(net_t1) / per_ms
        ));
        kernel::cli::emit_background_line("nexusai: net::init OK, priming ARP");
        // Default-allow the cloud LLM provider hostnames in NetPolicy at boot
        // so a fresh deployment can reach the configured endpoint without
        // installing a signed allow-list manifest first. Operators who need
        // tighter isolation should still install a signed manifest, which
        // atomically replaces this default-list.
        for host in &[
            "my-azure-resource.cognitiveservices.azure.com",
            "api.openai.com",
            "api.anthropic.com",
            // NTP servers (kept in sync with NTP_SERVERS in kernel::ntp).
            // Without these entries the DNS layer rejects lookups under
            // NET-001 and `time sync` fails with "DNS resolution failed".
            "pool.ntp.org",
            "time.google.com",
            "time.cloudflare.com",
        ] {
            let _ = kernel::net_policy::NET_POLICY.add_allow_host(host);
        }
        boot_info(
            &mut uart,
            "nexusai: default LLM + NTP hosts added to NetPolicy allow-list",
        );
        // Prime the default gateway's ARP entry (whatever DHCP/static
        // installed) before SSHD starts, so the first outbound flow does not
        // wait on ARP.
        kernel::net::send_gratuitous_arp();
        boot_info(&mut uart, "nexusai: ARP sent, starting sshd::init");
        if kernel::sshd::init() {
            let sshd_status = kernel::sshd::status();
            kernel::ota_probation::report(
                kernel::ota_health::Criterion::SSHD_LISTENING,
                sshd_status.listening,
            );
            if sshd_status.listening {
                boot_info(&mut uart, "nexusai: sshd initialized on port 22");
            } else {
                boot_info(
                    &mut uart,
                    "nexusai: sshd initialized (listener gated by SSH key policy)",
                );
            }
            let ssh_detail = alloc::format!(
                "net={}.{}.{}.{}",
                net_ip[0],
                net_ip[1],
                net_ip[2],
                net_ip[3]
            );
            kernel::logging::log_network(
                timer.ticks(),
                "sshd",
                if sshd_status.listening {
                    "service-listening"
                } else {
                    "service-gated"
                },
                if sshd_status.listening {
                    "0.0.0.0:22"
                } else {
                    "0.0.0.0:0"
                },
                if sshd_status.listening {
                    kernel::logging::LogOutcome::Success
                } else {
                    kernel::logging::LogOutcome::Info
                },
                if sshd_status.listening {
                    ssh_detail.as_str()
                } else {
                    "ssh-key-policy-gated"
                },
            );
        } else {
            kernel::ota_probation::report(kernel::ota_health::Criterion::SSHD_LISTENING, false);
            kernel::logging::log_network(
                timer.ticks(),
                "sshd",
                "service-init",
                "0.0.0.0:22",
                kernel::logging::LogOutcome::Failure,
                "init-failed",
            );
        }
        if kernel::grpc::init() {
            kernel::logging::log_network(
                timer.ticks(),
                "grpc",
                "service-listening",
                "0.0.0.0:50051",
                kernel::logging::LogOutcome::Success,
                "tls13-enabled",
            );
        } else {
            kernel::logging::log_network(
                timer.ticks(),
                "grpc",
                "service-init",
                "0.0.0.0:50051",
                kernel::logging::LogOutcome::Failure,
                "init-failed",
            );
        }
        if kernel::https::init() {
            kernel::logging::log_network(
                timer.ticks(),
                "https",
                "service-listening",
                "0.0.0.0:8443",
                kernel::logging::LogOutcome::Success,
                "tls13-enabled",
            );
            // FHIR REST routes only exist in medical builds; the HTTPS server
            // itself stays up either way.
            #[cfg(feature = "fhir-r4")]
            if kernel::fhir::register_https_routes().is_ok() {
                kernel::logging::log_network(
                    timer.ticks(),
                    "fhir",
                    "service-routes",
                    "/fhir/metadata,/fhir/DeviceDefinition,/fhir/DeviceDefinition/$validate,/fhir/StructureDefinition,/fhir/$graphql",
                    kernel::logging::LogOutcome::Success,
                    "registered",
                );
                // Patient data shaped to US Core; its own scope bit.
                #[cfg(feature = "mllp")]
                {
                    let ok = kernel::fhir_uscore_svc::register().is_ok();
                    kernel::logging::log_network(
                        timer.ticks(),
                        "fhir",
                        "service-routes",
                        "/fhir/Patient,/fhir/Encounter,/fhir/Observation,/fhir/ServiceRequest",
                        if ok {
                            kernel::logging::LogOutcome::Success
                        } else {
                            kernel::logging::LogOutcome::Failure
                        },
                        if ok { "registered" } else { "register-failed" },
                    );
                }
            } else {
                kernel::logging::log_network(
                    timer.ticks(),
                    "fhir",
                    "service-routes",
                    "https-route-registration",
                    kernel::logging::LogOutcome::Failure,
                    "register-failed",
                );
            }
        } else {
            kernel::logging::log_network(
                timer.ticks(),
                "https",
                "service-init",
                "0.0.0.0:8443",
                kernel::logging::LogOutcome::Failure,
                "init-failed",
            );
        }
        // OTA-5b MedicalListenersBound criterion: AND of whichever of the
        // three listeners below are actually compiled in (a feature that
        // isn't compiled contributes nothing — it was never "required" by
        // `ota_probation::required_mask`'s matching cfg gate).
        #[allow(unused_mut)]
        let mut medical_listeners_ok = true;
        // MLLP listener (HL7 v2 inbound, port 2575).  TLS-only + mTLS —
        // mllpd::init() probes the HIPAA plaintext gate and always enforces
        // transport security regardless of mode.
        #[cfg(feature = "mllp")]
        if kernel::mllpd::init() {
            kernel::logging::log_network(
                timer.ticks(),
                "mllpd",
                "service-listening",
                "0.0.0.0:2575",
                kernel::logging::LogOutcome::Success,
                "tls13-mtls-required",
            );
        } else {
            medical_listeners_ok = false;
            kernel::logging::log_network(
                timer.ticks(),
                "mllpd",
                "service-init",
                "0.0.0.0:2575",
                kernel::logging::LogOutcome::Failure,
                "init-failed",
            );
        }
        // DICOM SCP listener (DIMSE C-ECHO/C-STORE inbound, port 11112).
        // TLS-only + mTLS by construction — dicom_scp carries no plaintext
        // code path (HIPAA §164.312(e)(1), PS3.15 §B.1).
        #[cfg(feature = "dicom")]
        if kernel::dicom_scp::init() {
            kernel::logging::log_network(
                timer.ticks(),
                "dicomscp",
                "service-listening",
                "0.0.0.0:11112",
                kernel::logging::LogOutcome::Success,
                "tls13-mtls-required",
            );
        } else {
            medical_listeners_ok = false;
            kernel::logging::log_network(
                timer.ticks(),
                "dicomscp",
                "service-init",
                "0.0.0.0:11112",
                kernel::logging::LogOutcome::Failure,
                "init-failed",
            );
        }
        // ISO/IEEE 11073-20601 manager (PHD inbound, port 11073).
        // TLS-only + mTLS by construction — the NexusAI 20601-over-TLS/TCP
        // binding carries no plaintext code path (HIPAA §164.312(e)(1)).
        #[cfg(feature = "ieee-11073")]
        if kernel::ieee11073d::init() {
            kernel::logging::log_network(
                timer.ticks(),
                "ieee11073d",
                "service-listening",
                "0.0.0.0:11073",
                kernel::logging::LogOutcome::Success,
                "tls13-mtls-required",
            );
        } else {
            medical_listeners_ok = false;
            kernel::logging::log_network(
                timer.ticks(),
                "ieee11073d",
                "service-init",
                "0.0.0.0:11073",
                kernel::logging::LogOutcome::Failure,
                "init-failed",
            );
        }
        kernel::ota_probation::report(
            kernel::ota_health::Criterion::MEDICAL_LISTENERS_BOUND,
            medical_listeners_ok,
        );
        kernel::camstream::init();
    } else {
        kernel::logging::log_network(
            timer.ticks(),
            "virtio-net",
            "service-init",
            "network",
            kernel::logging::LogOutcome::Denied,
            "device-not-found",
        );
    }

    // ── Cellular modem (SIM / eSIM) ──────────────────────────────────────
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    {
        match drivers::cellular_modem::init() {
            Ok(()) => {
                boot_info(&mut uart, "nexusai: cellular modem init OK");
                drivers::cellular_modem::print_status();
            }
            Err(e) => {
                boot_info(&mut uart, "nexusai: cellular modem init failed");
                uart.write(b"[modem] ");
                uart.write(e.as_bytes());
                uart.write(b"\r\n");
            }
        }
    }

    // Play raw video demo on secondary core (Core 1) to unblock the scheduler here
    // kernel::video::play_demo();

    if boot_cores > 0 {
        release_secondary_boot();
        if service_worker_core == NO_SERVICE_WORKER_CORE {
            boot_info(&mut uart, "nexusai: secondary video core released");
        } else if agent_worker_core == NO_AGENT_WORKER_CORE {
            boot_info(&mut uart, "nexusai: secondary service worker released");
        } else {
            boot_info(&mut uart, "nexusai: service + agent workers released");
        }
        report_smp_online(&mut uart, cpu_on_ok);
        // A boot auto-loaded model warmed up before the workers existed, so
        // its load-time pool parity probe skipped; run it now that they are
        // online (2026-11-17; see `console_pool_parity_probe`).
        kernel::cli::console_pool_parity_probe();
        kernel::cli::console_prefill_pipeline_recheck(&mut uart);
    }

    kernel::logging::log_system(
        timer.ticks(),
        "scheduler-loop-active",
        kernel::logging::LogOutcome::Info,
        "core-0",
    );

    kernel::logging::finish_boot_phase();
    // The console tee may now use its heap queue; drains the static
    // early-boot ring (driver/storage bring-up output) into it first.
    kernel::console_log::finish_boot_phase();

    // Boot-time audit-chain integrity evidence (UCF LOG-003): verify the
    // persisted segment against its seed sidecar and log the verdict.  Must
    // run after finish_boot_phase so the line is persisted, not ring-only.
    kernel::audit::log_boot_chain_verdict();
    log_fs_mount_outcome_event();

    // Drain all boot-time log entries to disk before showing the interactive
    // prompt.  Each entry requires ~1 538 virtio-blk writes (data + 768
    // metadata sectors), which in QEMU TCG takes ~30-50 µs per write.
    // Without this pre-flush the first flush_pending() call in the hot main
    // loop would block for ~230-280 ms, making typed characters appear only
    // after a visible delay.  The blocking happens here during boot where it
    // is invisible to the user.
    for _ in 0..16 {
        kernel::logging::flush_pending();
        kernel::console_log::flush_pending_limited(8);
    }
    kernel::interaction_svc::flush(64);
    // efs2-review M-3 (2026-11-26): only now that the mount-report audit
    // row (written right after audit::init_persist) is flushed to the chain
    // file may the "checkpoint open" superblock flag be cleared — a reset
    // before this point repeats the report next boot instead of losing it.
    kernel::audit::flush_pending(kernel::audit::PENDING_CAP);
    // degraded-review m-2 (2026-11-27): `flush_pending` gives up silently
    // (full volume, re-entrancy); acknowledge only when the queue really
    // drained and nothing was dropped, else the report repeats next boot.
    if kernel::audit::pending_rows() == 0 && kernel::audit::persist_dropped_count() == 0 {
        kernel::fs::acknowledge_mount_report();
    }

    warm_usb_input_before_prompt(&mut uart);

    // Now that all boot-time service initialization and direct UART writes have
    // completed, print the one-time CLI banner and initial interactive prompt.
    // Showing the prompt earlier makes the console look ready while sshd/grpc/
    // https init is still emitting output, which makes the first typed bytes
    // appear to vanish or arrive late.
    #[cfg(not(feature = "splash_screen_only"))]
    kernel::cli::init();
    // Drain the PL011 TX FIFO so the banner + interactive prompt are out
    // on the wire BEFORE the primary parks in WFI. Without this, under
    // HVF the FIFO contents could sit unsent until the user typed
    // something (which produced the "boot stops, must press Enter to
    // see the prompt" symptom).
    {
        let mut flush_uart = drivers::uart::Uart::new();
        flush_uart.flush_tx();
    }

    // Optional persistent login screen (parked feature; deferred). Off by default —
    // enable the `login-screen` feature to draw a NexusAI/DigiCyst login screen as
    // the last paint. Default boot leaves the clean static logo (from the boot
    // splash's single overwrite) on the panel. Credential entry would be a follow-up.
    #[cfg(feature = "login-screen")]
    drivers::vga::draw_login_screen();

    // FAULT: kmain is done; from here the watchdog is petted only while the
    // loop below keeps completing iterations (MAIN_LOOP_STALL_SECS).
    kernel::fault::end_boot_phase(timer.ticks());
    loop {
        if kernel::interrupts::take_timer_tick() {
            scheduler.request_preempt();
        }

        let busy_start = arch::aarch64::counter_value();
        kernel::fault::note_main_loop_progress(busy_start);
        // Phase attribution (2026-10-27): the busy window covers far more
        // than dispatched service tasks (USB/CLI/agent hooks, process
        // management, IRQ latency), so each phase accumulates its own cycles
        // for the htop "CPU split" line; the residual stays as other/irq.
        let mut phase_start = busy_start;
        // Minimal direct console poll in the spin loop.  Most interactive
        // servicing now occurs in `task_console_io` (200 Hz) and cooperative
        // scheduler yields, which avoids repeatedly scanning input buffers on
        // every tight loop iteration when the console is idle.
        #[cfg(any(
            feature = "usb-host",
            feature = "board-orangepi-5-ultra",
            feature = "board-orangepi-ai-station"
        ))]
        {
            // 2026-10-29: gate the spin-loop poll to ~2 kHz.  Ungated it ran a
            // cache invalidate (xHCI event head) + HcInterruptStatus read and
            // a per-ED flush (OHCI) on EVERY iteration -- the 23% "usb" slice
            // of the htop CPU split on an IDLE keyboard.  A boot-protocol
            // keyboard reports every >= 1 ms, and task_console_io still polls
            // at 500 Hz, so 500 us loses nothing.
            static USB_NEXT_POLL: core::sync::atomic::AtomicU64 =
                core::sync::atomic::AtomicU64::new(0);
            let t = arch::aarch64::counter_value();
            if t >= USB_NEXT_POLL.load(core::sync::atomic::Ordering::Relaxed) {
                USB_NEXT_POLL.store(
                    t + arch::aarch64::counter_frequency_hz() / 2000,
                    core::sync::atomic::Ordering::Relaxed,
                );
                drivers::usb_xhci::poll();
                drivers::usb_ohci::poll();
            }
            let now = arch::aarch64::counter_value();
            kernel::metrics::record_main_loop_phase(
                kernel::metrics::PHASE_USB,
                now.wrapping_sub(phase_start),
            );
            phase_start = now;
        }
        // Wi-Fi scan / join (2026-12-19): the 20 Hz service task is too slow
        // for the radio's RX ring while replies are awaited, so poll the
        // network about every millisecond until the station is connected or
        // has given up.  One atomic load otherwise.
        #[cfg(feature = "wifi-rtl8852be")]
        if drivers::wifi_net::join_active() {
            static WIFI_NEXT_POLL: core::sync::atomic::AtomicU64 =
                core::sync::atomic::AtomicU64::new(0);
            let t = arch::aarch64::counter_value();
            if t >= WIFI_NEXT_POLL.load(core::sync::atomic::Ordering::Relaxed) {
                WIFI_NEXT_POLL.store(
                    t + arch::aarch64::counter_frequency_hz() / 1000,
                    core::sync::atomic::Ordering::Relaxed,
                );
                kernel::net::poll();
            }
        }
        // No command runs here.  Not in `cli::poll()`: a wait of an SSH
        // command calls that in the middle of its line (2026-12-24).
        kernel::private_line::reset();
        kernel::cli::poll();
        {
            let now = arch::aarch64::counter_value();
            kernel::metrics::record_main_loop_phase(
                kernel::metrics::PHASE_CLI,
                now.wrapping_sub(phase_start),
            );
            phase_start = now;
        }
        // USB recording export (2026-11-16, usb-mtp plan 3 Task 4): the
        // automatic-logoff check (HIPAA §164.312(a)(2)(iii)) also runs with
        // no PC operation in flight; `tick` rate-limits itself to 1 s.
        // Every board incl. QEMU.  Not under any USB pump: it takes the
        // usb_export lock.
        #[cfg(feature = "usb-mtp")]
        kernel::usb_export::tick();
        // Trust-bundle check-in (Plan D Task 2, 2026-11-26): boot attempt once
        // the network has an address, then every 6 h with capped back-off.
        // A no-op unless NEXUSAI_CERT_SYNC_HOST was baked in; skips itself
        // while Python / a GUI / a command owns the loop.  Core 0 only (the
        // ML-DSA verify needs this stack).
        #[cfg(feature = "cert-bundle")]
        kernel::cert_bundle_svc::tick();
        // Zero-trust bundle policy (2026-12-01, Task 5): while the trust
        // bundle is past not_after but inside the 7-day grace, warn on the
        // console at most once an hour (rate-limited inside `tick`).
        #[cfg(feature = "cert-bundle")]
        if let Some(note) = kernel::zt_bundle::tick(kernel::wallclock::now_unix_secs()) {
            uart.write_line("");
            uart.write_line(&note);
        }
        // Operator-connected sensors (2026-11-30): a sensor that was just
        // plugged in is announced here, on the console, not from the pump.
        // This is a question to the operator (confirm or cancel), so it is
        // printed regardless of `console notices`.
        if let Some(note) = kernel::sensor_svc::take_notice() {
            uart.write_line("");
            uart.write_line(&note);
        }
        // Bluetooth (2026-12-19): a link that ended, a device asking to be
        // paired, a saved pairing the device no longer accepts.
        #[cfg(feature = "bluetooth")]
        while let Some(note) = kernel::bt_svc::take_notice() {
            uart.write_line("");
            uart.write_line(&note);
        }
        // A `wifi connect` whose wait was skipped or ended by a key
        // (2026-12-28): saved here once the join worked.
        if let Some(saved) = kernel::wifi_svc::save_if_joined() {
            if saved == kernel::wifi_svc::Saved::Yes {
                kernel::console_log::status_note(saved.line());
            } else {
                uart.write_line("");
                uart.write_line(saved.line());
            }
        }
        // Background `shot` / `rec screen` results (2026-11-30): the verb
        // returned at once so the console stayed usable; say when it ends.
        while let Some(note) = kernel::screen_capture::take_notice() {
            uart.write_line("");
            uart.write_line(&note);
        }
        // Detection's HDMI stream stopped (2026-12-16): said once here, not
        // from the pump; `detect status` keeps showing `src=lost`.
        if let Some(note) = kernel::det_svc::take_notice() {
            uart.write_line("");
            uart.write_line(note);
        }
        // Screensaver on the idle logo screen (2026-12-06): until now only
        // the WM run loop drew it, so an idle board never showed one.
        // Self-throttled; a foreground GUI is never covered.
        kernel::screensaver::idle_tick();
        // The idle screen of a device locked by its management (2026-12-25).
        kernel::lock_screen::tick();

        // Autonomous OS-manager agent — idle hook.  No-op when disabled
        // (default).  When enabled, the agent's own interval gate keeps
        // the actual cycle frequency low (every `interval_secs` seconds);
        // this call is just the dispatch point.  The cycle takes the LLM
        // engine lock so it cannot collide with an operator chat in
        // flight — a chat that's currently inferring causes this to
        // skip until the engine is idle.
        if !kernel::python::interpreter_busy()
            && !kernel::python::foreground_gui_session_active()
            && !kernel::mdm_svc::locked()
        {
            // Not before the boot integrity check of the packs (2026-12-27).
            if !kernel::llm_engine::packs_unchecked() {
                kernel::autonomous::tick_if_due(busy_start);
            }
        }
        {
            let now = arch::aarch64::counter_value();
            kernel::metrics::record_main_loop_phase(
                kernel::metrics::PHASE_AGENT,
                now.wrapping_sub(phase_start),
            );
            phase_start = now;
        }

        if scheduler.preempt_requested() {
            scheduler.clear_preempt();
            // Cache now_ticks once — avoids two separate counter-register reads
            // (one for heartbeat, one for dispatch_due).
            let now_ticks = timer.ticks();
            kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::CoreScheduler, now_ticks);
            scheduler.dispatch_due(now_ticks);
            {
                let now = arch::aarch64::counter_value();
                kernel::metrics::record_main_loop_phase(
                    kernel::metrics::PHASE_SCHED,
                    now.wrapping_sub(phase_start),
                );
                phase_start = now;
            }

            // ── Process dispatch (round-robin) ──────────────────────────
            // After cooperative tasks have run, give the next user-space
            // process a time slice.
            //
            // SECURITY (ordering): switch TTBR0 OFF the just-run / dying
            // address space BEFORE reaping zombies.  `reap_zombies` reclaims a
            // zombie's L1/L2/L3 page-table frames back to the allocator, and
            // reaping while TTBR0_EL1 still points at that table is a
            // use-after-free / stale-TLB hazard (a freed-then-reused frame is
            // still walked by the MMU).  Pick the successor (or the kernel's
            // own table when no process is ready) and switch first, then reap.
            match kernel::process::schedule_next() {
                Some(ttbr0) => kernel::process::switch_address_space(ttbr0),
                None => {
                    // No ready process.  If we're currently parked on a USER
                    // address space (a process that just ran / exited), switch
                    // to the kernel table before reaping so we never free a
                    // live TTBR0.  Guarded on `current_pid() != PID_KERNEL` so
                    // the common idle path — already on the kernel space —
                    // takes NO extra TTBR0 reload / TLB flush per tick.
                    if kernel::process::current_pid() != kernel::process::PID_KERNEL {
                        kernel::process::switch_address_space(kernel::vm::kernel_ttbr0());
                    }
                }
            }
            kernel::process::reap_zombies();
            // The process (if any) resumes via ERET from the SVC handler on its
            // next syscall or timer IRQ; its saved registers are already in the
            // process table.
            {
                let now = arch::aarch64::counter_value();
                kernel::metrics::record_main_loop_phase(
                    kernel::metrics::PHASE_PROC,
                    now.wrapping_sub(phase_start),
                );
                phase_start = now;
            }
        }

        // Scheduled `reboot` / `shutdown` deadlines.  The hardware watchdog
        // is NOT petted here — kernel::fault pets it from the timer IRQ,
        // gated on main-loop progress (FAULT 2026-09-29).
        kernel::power::poll();
        kernel::metrics::record_main_loop_phase(
            kernel::metrics::PHASE_POWER,
            arch::aarch64::counter_value().wrapping_sub(phase_start),
        );

        // Single contiguous busy measurement — avoids attributing interrupt
        // latency between the old fragmented segments to busy time.
        let busy_cycles = arch::aarch64::counter_value().wrapping_sub(busy_start);
        kernel::metrics::record_cpu_busy(busy_cycles);

        let idle_start = arch::aarch64::counter_value();
        // Use polling loop instead of WFI to avoid stalling when timer IRQ
        // is not yet firing.  Check the virtual timer status bit directly.
        if timer.virtual_tick_pending() {
            kernel::interrupts::signal_timer_tick();
            timer.rearm_virtual_tick();
        } else if drivers::uart::rx_ready() {
            // UART has pending bytes: spin for another iteration so that
            // cli::poll() (called at the top of the loop) drains them
            // immediately without sleeping.  In QEMU TCG mode the UART does
            // not generate a dedicated RX interrupt, so WFE would leave the
            // core parked until the next virtual-timer tick (~5 ms nominal,
            // potentially much longer under load).  Skipping WFE here is the
            // primary fix for the "console freezes for a period after idle"
            // symptom reported on TCG paths.
        } else {
            // Idle: park the vCPU on WFI so the host thread sleeps until
            // the next interrupt instead of burning 100% CPU spinning.
            // WFE was unsafe here because AArch64's event register is
            // sticky-set by SMP atomics / SEV from other cores, so it
            // returns immediately and we never actually idle. WFI ignores
            // the event register and only wakes on a real IRQ; the 200 Hz
            // virtual timer above guarantees wake latency ≤ 5 ms, which
            // keeps UART responsiveness imperceptible — much better than
            // the previous spin_loop() that pinned the host core at 100%
            // under HVF (and showed up as the bulk of the reported 700%
            // idle CPU usage with SMP).
            if cfg!(feature = "board-orangepi-5b") {
                // On RK3588 bring-up builds UART RX is still polled, not a
                // reliable wake IRQ source. Avoid parking the primary core
                // where typed bytes cannot wake cli::poll().
                core::hint::spin_loop();
            } else {
                arch::aarch64::wait_for_interrupt();
            }
        }
        let idle_cycles = arch::aarch64::counter_value().wrapping_sub(idle_start);
        kernel::metrics::record_cpu_idle(idle_cycles);
    }
}

#[cfg(target_os = "none")]
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // Raw, core::fmt-free breadcrumb FIRST. The formatter in
    // kernel::fault::on_panic is allocation-free, but this raw byte still
    // proves the handler was entered even if the UART lock is wedged.
    #[cfg(feature = "soc-rk3588")]
    unsafe {
        core::ptr::write_volatile(0xFEB5_0000 as *mut u32, b'P' as u32);
    }
    // FAULT (2026-09-29): allocation-free formatting, persisted reset record,
    // safe reset (review core-kernel-03/v03, reliability-resilience-02,
    // audit-logging-observability-09).  The audit entry is written on the
    // NEXT boot from the persisted record (fault::emit_boot_audit) — the old
    // log_security() here was queued and never flushed.
    kernel::fault::on_panic(info)
}
