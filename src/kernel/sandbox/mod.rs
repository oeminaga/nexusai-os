//! `MicroPython` capability sandbox foundation (UCF SBX-001).
//!
//! Each Python script runs with a capability bitset declared at script-load
//! time. Kernel-side FFI thunks call `check(cap)` before any privileged op;
//! `check` reads the active script identity from `CURRENT_SCRIPT`, set by
//! the script loader on Python entry — never accepted from FFI arguments.
//!
//! Frameworks: SOC2 CC6.1, ISO 27001 A.8.22 + A.8.31, IEC 81001-5-1 §5.4.1,
//!             FDA premarket §VI.D.

pub mod capability;
pub mod manifest;
pub use capability::{
    check, check_or_audit, clear_current_script, current_script, set_current_script,
    verify_source_hash, Capability, CapabilitySet, ScriptId, NO_SCRIPT,
};
pub use manifest::{install as install_manifest, set_manifest_pubkey, ManifestError};

/// Canonical script id used by the CLI loader before the signed-manifest
/// installer (Wave D) issues per-script identities.  All Python execution
/// driven by the `python run` / REPL paths runs under this id.
pub const DEFAULT_SCRIPT_ID: ScriptId = 1;

/// Boot-time helper: register the canonical CLI script with a default
/// capability set.  Idempotent — duplicate registration is reported as
/// `Err(DuplicateId)` and silently absorbed since boot replay is benign.
pub fn register_default_script() {
    // Default caps: hashed-only audit egress, plus NetworkOut (2026-09-11)
    // so `_llm.chat` / `_llm.vision_chat` / `_agent.ask` are reachable from
    // Python scripts and generated GUI apps — the operator asked for
    // GUI/Python ↔ LLM interop.  The compensating control is the autonomy
    // gate in python.rs (`ffi_llm_autonomy_allows`): those FFIs only execute
    // while agent autonomy is Staged or Full, so an operator can still cut
    // script→LLM access at runtime by dropping to Advisory/Off.  Per-script
    // granularity still requires a signed manifest (Wave D).
    //
    // FsRead + FsWrite (2026-10-26, OS_GAP_REVIEW_2026-09-29 #5086 decision):
    // console scripts could never write at all — every device-side save path
    // (text_save, pip installs, `_os.write_text`, the synthesis echo/save
    // template) died with EIO.  The capability now says "may write at all";
    // the OPERATOR FS ACL (fs_write_policy/fs_acl) says WHERE — every
    // mutation-class python FFI consults `fs_acl::write_allowed` and the
    // read FFI `fs_acl::read_allowed`, with denials audited.  Paths outside
    // the ACL rw set (/var, /rec, /sandbox, /opt/nxskills, /videos) stay
    // read-only for scripts exactly as they are for the console verbs.
    //
    // HwBus (2026-11-04, I2C/SPI app access spec "Permissions and audit"):
    // the `machine.I2C` / `machine.SPI` shim must work from console scripts
    // and generated apps, which all run under this one set.  Same layering as
    // FsWrite: the capability says "may use a hardware bus at all"; the
    // OPERATOR's audited `bus enable` decides WHICH header bus (all off by
    // default, kernel-owned PMIC/RTC/codec buses refused at every layer in
    // `hw_bus_policy`); and for agent-origin scripts the autonomy tier
    // decides WHAT (open/read = Staged, any write / SPI transfer = Full,
    // checked in `hw_bus_ffi`).  Agent scripts run under this same set, so
    // the tier check is the agent-specific control.  Each open writes one
    // HW_BUS_ACCESS audit row.  SOC 2 CC6.1, ISO 14971 (wrong-device write).
    let caps = capability::CapabilitySet::from_iter([
        capability::Capability::FsRead,
        capability::Capability::FsWrite,
        capability::Capability::AuditWrite,
        capability::Capability::NetworkOut,
        capability::Capability::HwBus,
        // Microphone (2026-12-02): operator-run Python may record; the
        // device master switch `speech ambient` (off by default) is the
        // control, agent-started scripts need autonomy Full, and apps
        // outside this set need a signed manifest grant.
        capability::Capability::Microphone,
        // MedStream (2026-12-06): operator-run Python may open a medical
        // listener's message channel.  The control is the operator's
        // per-listener switch `medstream enable` (default off, Admin
        // sign-in on the local console); agent-origin scripts are refused
        // in `med_chan_svc` whatever the tier.  Every open / refusal is a
        // MED_STREAM audit row.  SOC 2 CC6.1, HIPAA 164.312(a)(1), (b).
        capability::Capability::MedStream,
        // Bluetooth (2026-12-19): operator-run Python may use the radio
        // while Bluetooth is switched on (default off); agent-origin
        // scripts are refused in `bt_ffi` whatever the tier.  SOC 2 CC6.1.
        capability::Capability::Bluetooth,
        // Owner decision 2026-12-30 ("app full access to Bluetooth and
        // Wi-Fi"): operator-run Python may also switch the radio, pair and
        // forget, and join / save / forget a Wi-Fi network.  Agent-origin
        // scripts stay refused in `bt_ffi` and the `_wlan` natives, and a
        // signed Bluetooth policy still decides.  Every act is audited.
        capability::Capability::BluetoothManage,
        capability::Capability::Wifi,
        // Owner decision 2027-01-01: operator-run Python may start the
        // real-time detector with its own models (`cv2.detect_on`).
        // Agent-origin scripts stay refused in `img_ffi`; every start is a
        // DETECT audit row with the model's hash.
        capability::Capability::Detect,
    ]);
    let _ = capability::register_script(DEFAULT_SCRIPT_ID, caps);
}

/// Lazy idempotent guard: ensure the default CLI script is registered.
/// Used by `execute_script` / `execute_repl_line` so the CLI doesn't have
/// to wire `register_default_script` into a separate boot stage.
pub fn ensure_default_script_registered() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    if REGISTERED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        register_default_script();
    }
}

// register_script / revoke_script are intentionally NOT re-exported — they
// are `pub(crate)` and only the kernel-side script loader (the future
// signed-manifest installer) is permitted to call them.
