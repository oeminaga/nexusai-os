//! Capability bitset + script registry (UCF SBX-001).
//!
//! ## Design
//!
//! - `Capability` is a small enum (≤ 32 variants) so the active set fits in a
//!   `u32` bitset.  This keeps the per-script footprint at 8 bytes
//!   (`script_id` + bitset) and lets `check()` run in `O(MAX_SCRIPTS)` bounded
//!   lookup without allocation.
//! - `CapabilitySet` exposes the usual `add`/`remove`/`contains`/`contains_all`
//!   superset operators.  `from_iter` is a builder for unit tests and the
//!   future signed-manifest installer.
//! - The script registry is a fixed-size array (`MAX_SCRIPTS = 64`) protected
//!   by an `AtomicBool` spinlock — same pattern as `auth::session::SESSION_TABLE`.
//!   The registry deliberately performs **no allocation**; the bare-metal target
//!   has no global allocator on the slow path.
//!
//! ## Trust model (security review CRITICAL #7 / #8)
//!
//! - The active script identity is held in a kernel-private `CURRENT_SCRIPT`
//!   cell that the script loader sets on Python entry and clears on return.
//!   `check(cap)` reads from this cell — callers (FFI thunks) cannot pass an
//!   arbitrary `script_id` and impersonate a more-privileged script.
//! - `register_script` / `revoke_script` are `pub(crate)` so only kernel-side
//!   loader code can mutate the registry.  The eventual signed-manifest
//!   installer (`sandbox::manifest`, deferred) will be the only caller; it
//!   will verify an Ed25519 signature over `(script_id, caps, version,
//!   source_hash)` against a build-time kernel public key, monotonically
//!   reject lower versions, and emit `AuditAction::ConfigChange` on success.
//!
//! ## Foundation only
//!
//! This commit establishes the data structures + identity binding.  The
//! `MicroPython` FFI bridge (`micropython_port/nexusai_mp.c`) will call into
//! `check(cap)` before privileged ops, and the script loader will gate Python
//! entry on `set_current_script(id)`, in a follow-up commit.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use sha2::Digest;

/// Maximum number of scripts that can be registered concurrently.
pub const MAX_SCRIPTS: usize = 64;

/// Opaque script identifier.  `0` is reserved (used as the empty-slot sentinel
/// and as the "no current script" marker on `CURRENT_SCRIPT`).
pub type ScriptId = u32;

/// Sentinel meaning "no script is currently executing".
pub const NO_SCRIPT: ScriptId = 0;

// `capability.rs` is path-mounted directly into host tests, so the parent
// `sandbox` module constant is not available there. Keep a local fallback that
// matches `sandbox::DEFAULT_SCRIPT_ID` for test builds while still using the
// parent constant in production.
#[cfg(test)]
const DEFAULT_SCRIPT_ID_COMPAT: ScriptId = 1;
#[cfg(not(test))]
const DEFAULT_SCRIPT_ID_COMPAT: ScriptId = super::DEFAULT_SCRIPT_ID;

/// Capability tags that may be granted to a script.
///
/// The numeric `repr(u8)` values double as bit indices into `CapabilitySet`.
/// Adding a new variant requires the index to stay below 32 (a compile-time
/// check below enforces this).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Capability {
    /// Outbound network calls (webhook, HTTP client).
    NetworkOut = 0,
    /// Accept inbound connections (server bind/listen/accept).
    NetworkIn = 1,
    /// Read from the file system.
    FsRead = 2,
    /// Write to the file system.
    FsWrite = 3,
    /// Read PHI-classified data.
    PhiRead = 4,
    /// Emit PHI-classified data.
    PhiWrite = 5,
    /// Privileged: export wrapped key material.
    KeyExport = 6,
    /// Append to the audit log.
    AuditWrite = 7,
    /// Modify RBAC configuration.
    RbacChange = 8,
    /// Use a hardware header bus (I2C / SPI) through the `machine` module
    /// (2026-11-04).  The capability says "may use a bus at all"; the
    /// operator's `bus enable` decides WHICH bus, kernel-owned buses are
    /// refused at every layer, and agent-origin scripts are additionally
    /// gated by the autonomy tier in `hw_bus_ffi`.  SOC 2 CC6.1.
    HwBus = 9,
    /// Capture audio from the microphone (2026-12-02, speech strategy).  The
    /// console script set holds it; any other app only through a signed
    /// NSMF grant.  The device master switch `speech ambient on|off`
    /// (`speech_policy`) is checked first, and agent-started scripts also
    /// need autonomy Full (`speech_gate::decide`).  SOC 2 CC6.1, HIPAA
    /// 164.312(a) (audio may carry PHI).
    Microphone = 10,
    /// Continuous ("ambient") listening (2026-12-02): capture that starts
    /// without a person's key press or tap within `speech_gate::
    /// HUMAN_WINDOW_S`.  Never in the console script set — only through a
    /// signed NSMF grant.  Needs `Microphone` and the device switch too.
    AmbientListen = 11,
    /// Read from / send on a medical listener's message channel
    /// (2026-12-06, `mllp.open()` / `ieee11073.open()` / `dicom.open()`).
    /// The capability says "may use a channel at all"; the operator's
    /// `medstream enable <listener>` (Admin sign-in, local console, default
    /// off) decides WHICH listener, and agent-origin scripts are refused
    /// outright in `med_chan_svc`.  The `HwBus` pattern.  Deliberately not
    /// `PhiRead`/`PhiWrite`: putting those in the console set would open
    /// every other PHI-gated FFI call too.  SOC 2 CC6.1, HIPAA 164.312(a).
    MedStream = 12,
    /// Use the Bluetooth radio from a script (2026-12-19, `bluetooth`
    /// module: scan, connect, GATT read / write / notifications).  The
    /// capability says "may use the radio at all"; the Admin's `bt on`
    /// (default off) is the device switch, pairing stays an Admin act at
    /// the console, and agent-origin scripts are refused outright in
    /// `bt_ffi`.  The `HwBus` pattern: the console script set holds it, any
    /// other app only through a signed NSMF grant.  SOC 2 CC6.1.
    Bluetooth = 13,
    /// Ask about patients on a hospital's record server that an Admin
    /// approved for this app (2026-12-24, `medical app allow`).  This
    /// one and the next two come ONLY from a signed manifest and never
    /// belong in the console script set: that set runs what any operator or
    /// the agent types.  HIPAA 164.312(a)(1), SOC 2 CC6.1.
    RecordsAsk = 14,
    /// Propose measured results for sending to a hospital; a clinician
    /// releases them (2026-12-24).
    ResultsSend = 15,
    /// Send without a person's yes where an Admin allowed it for that server
    /// (2026-12-24).  A right of its own: neither includes the other.
    ResultsUnattended = 16,
    /// Read raw records of a hospital's server (`fhir.remote_*`,
    /// `hl7.remote_patients`) that an Admin approved for this app (owner
    /// decision, 2026-12-24).  Not part of `RecordsAsk`, whose answers are
    /// checked by the device; from a signed manifest only, like those three.
    RecordsSearch = 17,
    /// Manage Bluetooth from an app (owner decision, 2026-12-30: "app full
    /// access to Bluetooth and Wi-Fi"): switch the radio, pair, answer a
    /// pairing's digits, forget a pairing (`bluetooth.on|off|pair|forget`).
    /// The console script set holds it; a signed app needs the grant
    /// (`bluetooth-manage`).  Agent-origin scripts are refused in `bt_ffi`
    /// whatever they hold, and a signed Bluetooth policy of the site still
    /// decides (an app counts as staff, never as the Admin).  SOC 2 CC6.1.
    BluetoothManage = 18,
    /// Join, leave, save and forget a Wi-Fi network from an app (same
    /// decision, `wlan`).  Before it a join needed `RbacChange`, which no
    /// console script holds.  Console script set + signed grant (`wifi`);
    /// agent-origin scripts are refused in the `_wlan` natives.  SOC 2 CC6.1.
    Wifi = 19,
    /// Start and stop the real-time detector from an app with the app's own
    /// models (owner decision, 2027-01-01: "make them part of python (in the
    /// same app)"; `cv2.detect_on|detect_off`).  Before it only a person at
    /// the local console started detection.  Console script set + signed
    /// grant (`detect`); agent-origin scripts are refused in
    /// `img_ffi::nexusai_det_on` whatever they hold, an app stops only the
    /// session it started, and that session ends with the app.  Every start
    /// is a DETECT audit row with the model's hash.  SOC 2 CC6.1.
    Detect = 20,
}

// Compile-time guard: every Capability variant must fit in the u32 bitset.
const _: () = assert!((Capability::Detect as u8) < 32);

impl Capability {
    /// Bit index for the bitset.
    #[inline]
    const fn bit(self) -> u32 {
        1u32 << (self as u8)
    }
}

/// Errors produced by the script registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// All `MAX_SCRIPTS` slots are occupied.
    RegistryFull,
    /// A script with the same `ScriptId` is already registered.
    DuplicateId,
    /// `script_id == 0` is reserved as the empty-slot sentinel.
    InvalidId,
}

/// Capability bitset (≤ 32 capabilities).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapabilitySet(u32);

impl CapabilitySet {
    /// Empty capability set — denies everything.
    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Set with all currently-defined capabilities granted.  **Test-only**:
    /// production code must never grant blanket capabilities — the signed
    /// manifest installer will emit a precise set per script.
    #[cfg(test)]
    pub const fn all() -> Self {
        Self(
            Capability::NetworkOut.bit()
                | Capability::NetworkIn.bit()
                | Capability::FsRead.bit()
                | Capability::FsWrite.bit()
                | Capability::PhiRead.bit()
                | Capability::PhiWrite.bit()
                | Capability::KeyExport.bit()
                | Capability::AuditWrite.bit()
                | Capability::RbacChange.bit()
                | Capability::HwBus.bit()
                | Capability::Microphone.bit()
                | Capability::AmbientListen.bit()
                | Capability::MedStream.bit()
                | Capability::Bluetooth.bit()
                | Capability::RecordsAsk.bit()
                | Capability::ResultsSend.bit()
                | Capability::ResultsUnattended.bit()
                | Capability::RecordsSearch.bit()
                | Capability::BluetoothManage.bit()
                | Capability::Wifi.bit()
                | Capability::Detect.bit(),
        )
    }

    /// Construct a set from any iterator of capabilities.
    pub fn from_iter<I: IntoIterator<Item = Capability>>(iter: I) -> Self {
        let mut s = Self::empty();
        for cap in iter {
            s.add(cap);
        }
        s
    }

    /// Grant `cap`.
    #[inline]
    pub fn add(&mut self, cap: Capability) {
        self.0 |= cap.bit();
    }

    /// Revoke `cap`.
    #[inline]
    pub fn remove(&mut self, cap: Capability) {
        self.0 &= !cap.bit();
    }

    /// `true` if `cap` is granted.
    #[inline]
    pub fn contains(self, cap: Capability) -> bool {
        (self.0 & cap.bit()) != 0
    }

    /// `true` if every capability granted by `other` is also granted by `self`.
    #[inline]
    pub fn contains_all(self, other: CapabilitySet) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Raw bitset representation.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Construct from a raw bitset, masking off any reserved bits to defend
    /// against forward-compat capability creep — bits not corresponding to a
    /// known `Capability` variant are silently dropped.
    #[inline]
    pub const fn from_bits(bits: u32) -> Self {
        const VALID_MASK: u32 = Capability::NetworkOut.bit()
            | Capability::NetworkIn.bit()
            | Capability::FsRead.bit()
            | Capability::FsWrite.bit()
            | Capability::PhiRead.bit()
            | Capability::PhiWrite.bit()
            | Capability::KeyExport.bit()
            | Capability::AuditWrite.bit()
            | Capability::RbacChange.bit()
            | Capability::HwBus.bit()
            | Capability::Microphone.bit()
            | Capability::AmbientListen.bit()
            | Capability::MedStream.bit()
            | Capability::Bluetooth.bit()
            | Capability::RecordsAsk.bit()
            | Capability::ResultsSend.bit()
            | Capability::ResultsUnattended.bit()
            | Capability::RecordsSearch.bit()
            | Capability::BluetoothManage.bit()
            | Capability::Wifi.bit()
            | Capability::Detect.bit();
        Self(bits & VALID_MASK)
    }
}

// ---------------------------------------------------------------------------
// Script registry
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Slot {
    occupied: bool,
    script_id: ScriptId,
    caps: CapabilitySet,
    /// SHA-256 of the Python source bytes (or `.mpy` bytecode bytes) this
    /// script registration is bound to.
    ///
    /// MUST match SHA-256 of the script source bytes.  Verified in
    /// `verify_source_hash` immediately before `set_current_script`.  An
    /// all-zero value is treated as a sentinel meaning "no source binding
    /// established" and `verify_source_hash` will refuse to bind, rejecting
    /// registrations that were created without a manifest-supplied hash.
    source_hash: [u8; 32],
}

impl Slot {
    const fn empty() -> Self {
        Self {
            occupied: false,
            script_id: NO_SCRIPT,
            caps: CapabilitySet::empty(),
            source_hash: [0u8; 32],
        }
    }
}

struct Registry {
    slots: UnsafeCell<[Slot; MAX_SCRIPTS]>,
    lock: AtomicBool,
}

// SAFETY: every access to `slots` happens under `lock`; closures handed to
// `with_slots` must not retain references into the protected memory after
// the closure returns.
unsafe impl Sync for Registry {}

impl Registry {
    const fn new() -> Self {
        const EMPTY: Slot = Slot::empty();
        Self {
            slots: UnsafeCell::new([EMPTY; MAX_SCRIPTS]),
            lock: AtomicBool::new(false),
        }
    }

    #[inline]
    fn acquire(&self) {
        while self
            .lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    #[inline]
    fn release(&self) {
        self.lock.store(false, Ordering::Release);
    }

    fn with_slots<R>(&self, f: impl FnOnce(&mut [Slot; MAX_SCRIPTS]) -> R) -> R {
        self.acquire();
        // SAFETY: spinlock held — no other accessor sees the slots.
        let r = f(unsafe { &mut *self.slots.get() });
        self.release();
        r
    }
}

static REGISTRY: Registry = Registry::new();

/// Identity of the script whose code is currently executing on this CPU.
///
/// Must be set by the kernel-side script loader on entry into Python code
/// and cleared on return (the loader, never the script itself, is the only
/// privileged producer).  `check(cap)` reads from this cell — FFI thunks
/// must never accept a `script_id` argument from Python.
///
/// NOTE: bare-metal kernel is single-CPU during script execution today; once
/// SMP support lands, this must become a per-CPU cell.
static CURRENT_SCRIPT: AtomicU32 = AtomicU32::new(NO_SCRIPT);

/// Set the active script identity for this CPU.  Intended for the kernel
/// script loader only.
pub fn set_current_script(script_id: ScriptId) {
    CURRENT_SCRIPT.store(script_id, Ordering::Release);
}

/// Clear the active script identity.  Pair with `set_current_script` on
/// every Python entry/exit boundary.
pub fn clear_current_script() {
    CURRENT_SCRIPT.store(NO_SCRIPT, Ordering::Release);
}

/// Read the current script identity (debug / audit emission helper).
#[inline]
pub fn current_script() -> ScriptId {
    CURRENT_SCRIPT.load(Ordering::Acquire)
}

/// Register `script_id` with the supplied `caps` and **no** source
/// binding.  Equivalent to `register_script_with_hash(id, caps, [0u8; 32])`.
///
/// `pub(crate)` — only the kernel-side script loader (the future signed-
/// manifest installer in `sandbox::manifest`) is permitted to call this.
/// FFI thunks have no path to invoke it.
///
/// Returns `InvalidId` for `script_id == 0` (the empty-slot sentinel),
/// `DuplicateId` if a slot already holds the same id, or `RegistryFull`
/// when no vacant slots remain.
///
/// **Note**: a slot registered with no source binding (all-zero hash) cannot
/// pass `verify_source_hash` — `register_script` is therefore only suitable
/// for the canonical CLI/REPL script identity (`DEFAULT_SCRIPT_ID`), which
/// runs trusted in-tree code that bypasses the manifest verification path.
/// All manifest-supplied registrations must use `register_script_with_hash`.
pub(crate) fn register_script(script_id: ScriptId, caps: CapabilitySet) -> Result<(), Error> {
    register_script_with_hash(script_id, caps, [0u8; 32])
}

/// Register `script_id` with the supplied `caps` and `source_hash`
/// (SHA-256 of the script source bytes).
///
/// The `source_hash` is later compared against the SHA-256 of the actually-
/// loaded script bytes by `verify_source_hash`.  This is the binding that
/// prevents a stolen signed manifest from being attached to an arbitrary
/// Python script — see SBX-001 sandbox-bypass mitigation.
///
/// `pub(crate)` — only `sandbox::manifest::install` is permitted to call
/// this.
pub(crate) fn register_script_with_hash(
    script_id: ScriptId,
    caps: CapabilitySet,
    source_hash: [u8; 32],
) -> Result<(), Error> {
    if script_id == NO_SCRIPT {
        return Err(Error::InvalidId);
    }
    REGISTRY.with_slots(|slots| {
        // Reject duplicates first.
        for slot in slots.iter() {
            if slot.occupied && slot.script_id == script_id {
                return Err(Error::DuplicateId);
            }
        }
        for slot in slots.iter_mut() {
            if !slot.occupied {
                slot.occupied = true;
                slot.script_id = script_id;
                slot.caps = caps;
                slot.source_hash = source_hash;
                return Ok(());
            }
        }
        Err(Error::RegistryFull)
    })
}

/// Capability check for the **currently-executing script** (read from
/// `CURRENT_SCRIPT`).  Default-deny: returns `false` if no script is active,
/// the active script is not registered, or its capability set does not
/// contain `requested`.
///
/// This is the public entry point for FFI thunks — they pass only the
/// requested capability; identity is read from kernel-private state.
/// Whether `script_id` currently holds a registry slot (2026-11-04: the Wasm
/// app installer refuses an app manifest whose id another grant owns, since
/// `manifest::install` would otherwise `revoke_script` that grant).
pub fn is_registered(script_id: ScriptId) -> bool {
    if script_id == NO_SCRIPT {
        return false;
    }
    REGISTRY.with_slots(|slots| slots.iter().any(|s| s.occupied && s.script_id == script_id))
}

pub fn check(requested: Capability) -> bool {
    let script_id = current_script();
    if script_id == NO_SCRIPT {
        return false;
    }
    check_for_script(script_id, requested)
}

/// Capability check that additionally emits an `AuditAction::CapabilityDeny`
/// entry on rejection.  The deny event records `data_hash = script_id` so
/// off-device analysis can attribute denied attempts to a specific identity
/// without ever logging the requested data payload.  Equal ones in a loop are
/// counted (`refusal_svc`).
///
/// Returns `true` on allow (no audit emission), `false` on deny.
pub fn check_or_audit(requested: Capability, resource: &'static str) -> bool {
    if check(requested) {
        return true;
    }
    #[cfg(not(test))]
    {
        crate::kernel::refusal_svc::refused(
            0,
            crate::kernel::audit::AuditAction::CapabilityDeny,
            resource,
            current_script(),
        );
    }
    let _ = resource; // silence unused warning under cfg(test)
    false
}

/// Capability check for an explicit `script_id` — used by the kernel-side
/// script loader when validating a script other than the currently-active
/// one (e.g. during preflight checks).  `pub(crate)` to keep FFI from
/// passing arbitrary identities.
pub(crate) fn check_for_script(script_id: ScriptId, requested: Capability) -> bool {
    if script_id == NO_SCRIPT {
        return false;
    }
    REGISTRY.with_slots(|slots| {
        for slot in slots.iter() {
            if slot.occupied && slot.script_id == script_id {
                return slot.caps.contains(requested);
            }
        }
        if script_id == DEFAULT_SCRIPT_ID_COMPAT {
            // Fallback for the (never-registered) canonical CLI/REPL
            // identity — this is the set that actually decides device
            // behaviour, so it MUST stay in lockstep with
            // `sandbox::register_default_script`.  2026-10-26: gained
            // FsWrite (script writes are scoped by the operator FS ACL —
            // fs_acl::write_allowed in the python.rs FFI) and NetworkOut
            // (documented since 2026-09-11 in register_default_script but
            // missing here, so `_llm.chat` from scripts silently denied).
            // 2026-11-04: gained HwBus (`machine.I2C`/`SPI`; which bus is the
            // operator's `bus enable`, agent scripts are autonomy-tier gated
            // in hw_bus_ffi) — see the rationale in register_default_script.
            // 2026-12-06: gained MedStream (medical listener message
            // channels; which listener is the operator's `medstream enable`,
            // agent-origin scripts are refused in med_chan_svc).  QEMU found
            // the lockstep gap: open() answered EPERM with the switch on.
            let default_caps = CapabilitySet::from_bits(
                Capability::FsRead.bit()
                    | Capability::FsWrite.bit()
                    | Capability::AuditWrite.bit()
                    | Capability::NetworkOut.bit()
                    | Capability::HwBus.bit()
                    | Capability::Microphone.bit()
                    | Capability::MedStream.bit()
                    | Capability::Bluetooth.bit()
                    // 2026-12-30: in lockstep with register_default_script.
                    | Capability::BluetoothManage.bit()
                    | Capability::Wifi.bit()
                    // 2027-01-01: in lockstep with register_default_script.
                    | Capability::Detect.bit(),
            );
            return default_caps.contains(requested);
        }
        false
    })
}

/// Remove a script from the registry (no-op if it wasn't present).
///
/// `pub(crate)` — paired with `register_script`, only the kernel loader.
pub(crate) fn revoke_script(script_id: ScriptId) {
    REGISTRY.with_slots(|slots| {
        for slot in slots.iter_mut() {
            if slot.occupied && slot.script_id == script_id {
                *slot = Slot::empty();
                return;
            }
        }
    });
}

/// Verify that the SHA-256 of `source` matches the `source_hash` recorded
/// when the script was registered (via `sandbox::manifest::install`).
///
/// **Required call site**: the script loader MUST invoke this between
/// `sandbox::manifest::install(manifest_bytes)` and
/// `set_current_script(script_id)` — i.e. immediately after a manifest is
/// installed and immediately before the corresponding script is allowed to
/// execute under that identity.  Without this gate, an attacker who steals
/// a signed manifest can attach it to ANY Python script and run that script
/// with the granted capabilities.
///
/// The loader currently lives in `kernel::python::Python::execute_script`,
/// which today runs every CLI/REPL script under `DEFAULT_SCRIPT_ID` (a
/// hash-less, trusted-in-tree identity registered via `register_script`).
/// When per-script signed-manifest loading is wired up (replacing
/// `DEFAULT_SCRIPT_ID` with a per-manifest identity), the loader must
/// install the manifest, call `verify_source_hash(script_id, source)`, and
/// only on `Ok(())` proceed to `set_current_script(script_id)`.
///
/// Errors:
/// - `"sandbox: unknown script_id"` — no slot registered.
/// - `"sandbox: source_hash unverified"` — slot was registered without a
///   source binding (sentinel all-zero hash).  This deliberately rejects
///   `register_script` (no-hash) registrations — they may not run signed
///   manifests' identities.
/// - `"sandbox: source_hash mismatch"` — actual SHA-256 of `source` does
///   not match the registered hash.
///
/// On error, callers should additionally emit an `AuditAction::CapabilityDeny`
/// entry with `resource = "sandbox_source_mismatch"` and
/// `data_hash = crc32(script_id_bytes)` before refusing to run.
pub fn verify_source_hash(script_id: ScriptId, source: &[u8]) -> Result<(), &'static str> {
    if script_id == NO_SCRIPT {
        return Err("sandbox: unknown script_id");
    }
    let registered = REGISTRY.with_slots(|slots| {
        for slot in slots.iter() {
            if slot.occupied && slot.script_id == script_id {
                return Some(slot.source_hash);
            }
        }
        None
    });
    let Some(registered) = registered else {
        return Err("sandbox: unknown script_id");
    };
    // All-zero is the sentinel for "no source binding established".  Refuse
    // to bind a source against an unhashed slot — manifest-issued slots
    // always carry a non-zero SHA-256 (collision resistance gives effectively
    // zero false-positive rate on the all-zero sentinel).
    if registered == [0u8; 32] {
        return Err("sandbox: source_hash unverified");
    }
    // Use sha2 directly rather than `crate::kernel::crypto::sha256` so
    // this module can be `#[path]`-mounted in host tests (the test
    // crate doesn't have a `kernel::crypto` module to resolve against).
    // The kernel-side defensive pointer check in `crypto::sha256` isn't
    // needed here — `source` is a typed Rust slice, not an FFI pointer.
    let actual: [u8; 32] = {
        use sha2::Digest;
        let mut h = sha2::Sha256::new();
        h.update(source);
        let r = h.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&r);
        out
    };
    // Constant-time comparison would be ideal but unnecessary here — the
    // attacker controls the `source` they ship and can already compute its
    // hash; there is no secret to leak via timing.
    if actual.as_slice() != registered.as_slice() {
        return Err("sandbox: source_hash mismatch");
    }
    Ok(())
}

/// Test-only helper — drops every entry in the registry and clears the
/// active-script cell.
#[cfg(test)]
pub fn clear_registry_for_tests() {
    REGISTRY.with_slots(|slots| {
        for slot in slots.iter_mut() {
            *slot = Slot::empty();
        }
    });
    clear_current_script();
}

// ---------------------------------------------------------------------------
// Tests (host-runnable counterparts live in tests/kernel_unit_tests.rs).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_set_round_trip() {
        let mut s = CapabilitySet::empty();
        assert!(!s.contains(Capability::NetworkOut));
        s.add(Capability::NetworkOut);
        s.add(Capability::FsRead);
        assert!(s.contains(Capability::NetworkOut));
        assert!(s.contains(Capability::FsRead));
        assert!(!s.contains(Capability::FsWrite));
        s.remove(Capability::NetworkOut);
        assert!(!s.contains(Capability::NetworkOut));
        assert!(s.contains(Capability::FsRead));
    }

    #[test]
    fn capability_set_contains_all() {
        let parent = CapabilitySet::from_iter([
            Capability::NetworkOut,
            Capability::FsRead,
            Capability::PhiRead,
        ]);
        let child = CapabilitySet::from_iter([Capability::FsRead]);
        assert!(parent.contains_all(child));
        assert!(!child.contains_all(parent));
        assert!(CapabilitySet::all().contains_all(parent));
    }

    #[test]
    fn from_bits_masks_reserved() {
        // All-ones must round-trip to the well-defined set, dropping bits
        // 12..31 (forward-compat capability creep defence).
        assert_eq!(CapabilitySet::from_bits(u32::MAX), CapabilitySet::all());
    }

    #[test]
    fn register_rejects_zero_id() {
        assert_eq!(
            register_script(NO_SCRIPT, CapabilitySet::empty()),
            Err(Error::InvalidId)
        );
    }
}
