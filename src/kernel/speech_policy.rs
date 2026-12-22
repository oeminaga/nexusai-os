//! Microphone policy glue (2026-12-02): the persisted device master switch
//! `speech ambient on|off` and the one gate every capture path calls.
//! Decision logic is the pure `speech_gate`; this file owns the switch,
//! its file, the audit rows and the operator notices.
//!
//! The switch file `/etc/agentic/speech.conf` is kernel-written only; the
//! value with no file is the production build default
//! `NEXUSAI_SPEECH_AMBIENT_DEFAULT` (`1` = on; anything else / unset = OFF).

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use super::speech_gate::{self, Refusal, Who};

const CONF: &str = "/etc/agentic/speech.conf";
static AMBIENT: AtomicBool = AtomicBool::new(false);
static RESTORED: AtomicBool = AtomicBool::new(false);

/// Production build default (baked by build.rs).
#[must_use]
pub fn build_default() -> bool {
    option_env!("NEXUSAI_SPEECH_AMBIENT_DEFAULT") == Some("1")
}

/// Boot: the saved choice, else the build default.  Called once from main.
pub fn boot_restore() {
    let mut buf = [0u8; 32];
    let saved = super::fs::read_file_path(CONF, &mut buf)
        .ok()
        .and_then(|n| speech_gate::parse_conf(&buf[..n]));
    AMBIENT.store(saved.unwrap_or_else(build_default), Ordering::Release);
    RESTORED.store(true, Ordering::Release);
}

#[must_use]
pub fn ambient_on() -> bool {
    if !RESTORED.load(Ordering::Acquire) {
        return build_default();
    }
    AMBIENT.load(Ordering::Acquire)
}

/// Operator choice: in force now, saved for the next boot, audited as a
/// configuration change.  Returns whether it was saved.  The caller has
/// already refused agent-origin requests.
pub fn set_ambient(on: bool) -> bool {
    AMBIENT.store(on, Ordering::Release);
    RESTORED.store(true, Ordering::Release);
    let _ = super::fs::create_dir_path("/etc/agentic");
    let saved = super::fs::upsert_file_path(CONF, speech_gate::conf_text(on).as_bytes()).is_ok();
    super::audit::audit_log(
        0,
        super::audit::AuditAction::ConfigChange,
        "speech/ambient",
        if saved {
            super::audit::AuditResult::Success
        } else {
            super::audit::AuditResult::Failure
        },
        u32::from(on),
    );
    log(
        if saved {
            super::logging::LogOutcome::Success
        } else {
            super::logging::LogOutcome::Failure
        },
        "console",
        "speech_ambient",
        if on { "on" } else { "off" },
        if saved { "saved" } else { "not-saved" },
    );
    saved
}

fn autonomy_full() -> bool {
    super::agent_control::feature_available()
        && matches!(
            super::agent_control::status().autonomy_mode,
            super::agent_control::AutonomyMode::Full
        )
}

// ── human input + live session (2026-12-02) ────────────────────────────────

/// The push-to-talk token: counter ticks of the last local press by a
/// person (0 = none / used) and its owner (`speech_gate::OWNER_*` or the
/// sandbox script id whose window got the tap).  One-time: the capture it
/// opens consumes it (security review 2026-12-02).
static LAST_HUMAN: AtomicU64 = AtomicU64::new(0);
static PRESS_OWNER: AtomicU32 = AtomicU32::new(speech_gate::OWNER_NONE);
/// Counter ticks the current capture started at (0 = microphone idle).
static MIC_SINCE: AtomicU64 = AtomicU64::new(0);

/// A line typed and submitted on the LOCAL console (the UART/keyboard read
/// loop only — never SSH `RemoteSession`, `script run`, `watch` or an agent
/// line, which all reach `execute_command` too).
pub fn note_console_press() {
    PRESS_OWNER.store(speech_gate::OWNER_CONSOLE, Ordering::Release);
    LAST_HUMAN.store(
        crate::arch::aarch64::counter_value().max(1),
        Ordering::Release,
    );
}

/// A real press / key in a GUI window, owned by the script that runs that
/// window (the console's own when none).
pub fn note_window_press() {
    let id = super::sandbox::current_script();
    let owner = if id == super::sandbox::NO_SCRIPT {
        speech_gate::OWNER_CONSOLE
    } else {
        id
    };
    PRESS_OWNER.store(owner, Ordering::Release);
    LAST_HUMAN.store(
        crate::arch::aarch64::counter_value().max(1),
        Ordering::Release,
    );
}

/// True while any capture is running (drives the taskbar MIC pill).
#[must_use]
pub fn mic_active() -> bool {
    MIC_SINCE.load(Ordering::Acquire) != 0
}

fn log(outcome: super::logging::LogOutcome, actor: &str, action: &str, target: &str, reason: &str) {
    super::logging::log_event(super::logging::LogEvent {
        tick: crate::arch::aarch64::counter_value(),
        category: super::logging::LogCategory::Security,
        actor,
        action,
        target,
        outcome,
        reason,
    });
}

fn actor() -> alloc::string::String {
    if super::python::script_origin_is_agent() {
        alloc::string::String::from("agent")
    } else {
        let id = super::sandbox::current_script();
        if id == super::sandbox::NO_SCRIPT {
            alloc::string::String::from("console")
        } else {
            alloc::format!("script:{id}")
        }
    }
}

/// The gate before any capture starts.
///
/// * `capability` — the caller holds `Microphone` (the Python FFI asks the
///   sandbox; operator console / GUI presses pass `true`);
/// * `ambient_grant` — the caller holds the signed `AmbientListen`;
/// * `pressed` — the request IS a person's press or typed command (console
///   verb, GUI button), so push-to-talk holds by construction.
///
/// A refusal writes a `CapabilityDeny` audit row and a Denied event; an
/// allowed start writes a `DataRead` row, a "`mic_on`" event, the always-on
/// console line and the taskbar MIC pill.  Nothing carries audio or words.
pub fn allow_capture(
    capability: bool,
    ambient_grant: bool,
    pressed: bool,
    resource: &'static str,
) -> Result<(), &'static str> {
    let freq = crate::arch::aarch64::counter_frequency_hz();
    let now = crate::arch::aarch64::counter_value();
    let last = LAST_HUMAN.load(Ordering::Acquire);
    let token_ok = speech_gate::token_matches(
        PRESS_OWNER.load(Ordering::Acquire),
        super::sandbox::current_script(),
    ) && speech_gate::human_recent((last != 0).then_some(last), now, freq);
    let who = Who {
        capability,
        agent: super::python::script_origin_is_agent(),
        autonomy_full: autonomy_full(),
        human_recent: pressed || token_ok,
        ambient_grant,
    };
    let who_name = actor();
    match speech_gate::decide(ambient_on(), who) {
        Ok(()) => {
            // One press opens one capture.
            if !pressed && token_ok {
                LAST_HUMAN.store(0, Ordering::Release);
                PRESS_OWNER.store(speech_gate::OWNER_NONE, Ordering::Release);
            }
            super::audit::audit_log(
                0,
                super::audit::AuditAction::DataRead,
                resource,
                super::audit::AuditResult::Success,
                u32::from(who.agent),
            );
            log(
                super::logging::LogOutcome::Success,
                &who_name,
                "mic_on",
                resource,
                if who.human_recent {
                    "push-to-talk"
                } else {
                    "ambient-grant"
                },
            );
            MIC_SINCE.store(now.max(1), Ordering::Release);
            // Always printed (not a quiet status note): a privacy indicator.
            crate::drivers::uart::Uart::new().write_line("speech: MIC ON");
            super::wm::draw_mic_indicator(true);
            Ok(())
        }
        Err(r) => {
            super::audit::audit_log(
                0,
                super::audit::AuditAction::CapabilityDeny,
                resource,
                super::audit::AuditResult::Denied,
                match r {
                    Refusal::AmbientOff => 1,
                    Refusal::NoCapability => 2,
                    Refusal::AgentNeedsFull => 3,
                    Refusal::NeedsAmbientGrant => 4,
                },
            );
            let reason = match r {
                Refusal::AmbientOff => "switch-off",
                Refusal::NoCapability => "no-microphone-grant",
                Refusal::AgentNeedsFull => "agent-below-full",
                Refusal::NeedsAmbientGrant => "no-ambient-grant",
            };
            log(
                super::logging::LogOutcome::Denied,
                &who_name,
                "mic_refused",
                resource,
                reason,
            );
            Err(r.as_str())
        }
    }
}

/// Capture stopped: duration event, console line, indicator off.
pub fn capture_stopped() {
    let since = MIC_SINCE.swap(0, Ordering::AcqRel);
    if since == 0 {
        return;
    }
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let ms = crate::arch::aarch64::counter_value().wrapping_sub(since) * 1000 / freq;
    let who = actor();
    let dur = alloc::format!("{ms}ms");
    log(
        super::logging::LogOutcome::Info,
        &who,
        "mic_off",
        "speech",
        &dur,
    );
    crate::drivers::uart::Uart::new().write_line("speech: MIC OFF");
    super::wm::draw_mic_indicator(false);
}
