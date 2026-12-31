//! Verified per-hospital certificate trust bundles (NXCB0001, 2026-11-24).
//!
//! `tests/real_modules.rs` mounts the pure helpers and the load path with the
//! in-memory FS/ACL shims; production signature verification stays core-0 only.
//! Bundle and state files are kernel-written only. The operator path is gated
//! for reads, while these internal writes deliberately bypass the operator ACL.
//!
//! Two ways in, ONE acceptance path (Plan D Task 2, 2026-11-26): `cert load
//! <path>` (offline file) and the online check-in `cert sync` / the 6-hourly
//! schedule both hand their bytes to `accept_bytes`, which runs the same
//! verify -> state file -> bundle file -> install -> clock floor sequence.
//! The check-in's transport (mTLS to a pinned, allow-listed host) is only
//! transport; the bundle signature is the trust (spec call 2).  Host tests
//! inject the HTTP layer through `sync_via` (no network, no replica).

use nxcert_bundle::{State, Version, FUTURE_SLACK_S};

// Safety-display guard (2026-11-26, Plan D fix3 review m-4).  `cert-bundle`
// is a DEFAULT feature, so every `safety-link` build carries the online
// check-in too.  Today the only safety-link transport is the QEMU bench
// (`safety-link-qemu`); a board build with `safety-link` would be the first
// with a real MCU behind the display, and two parts of a check-in cannot be
// bounded against the MCU's ~2 s display-failure threshold yet: the DNS wait
// for a named host (ARP up to 1.5 s + 2 s per server, not abortable) and the
// verify + install after the fetch (ML-DSA-65 verify, no pump runs there).
// Before lifting this: make both abortable or pumped (or move the check-in
// off the display core) and measure them on the board.  Until then such a
// build does not compile, and every other safety-link build without the
// bench transport refuses SCHEDULED check-ins at run time
// (`SCHEDULED_SYNC_REFUSED_ON_THIS_BUILD`, a boot note and `cert status`).
#[cfg(all(
    feature = "safety-link",
    any(
        feature = "soc-rk3588",
        feature = "board-orangepi-5b",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "board-orangepi-5-plus",
        feature = "board-raspberry-pi",
        feature = "board-arduino-ventuno-q",
        feature = "board-ti-am62x",
        feature = "board-local-llm"
    )
))]
compile_error!(
    "cert-bundle (default) + safety-link on a board: the scheduled cert check-in cannot yet be \
     bounded against the safety MCU's display-failure threshold (see cert_bundle_svc.rs); \
     build with --no-default-features or without safety-link"
);

/// Scheduled check-ins are hard-refused on a `safety-link` build that has no
/// QEMU bench transport (see the guard above).  Operator `cert sync` and
/// offline `cert load` still work: the operator chose the wait.
pub const SCHEDULED_SYNC_REFUSED_ON_THIS_BUILD: bool = cfg!(all(
    feature = "safety-link",
    not(feature = "safety-link-qemu")
));

/// seq (8) + revokes_below (4) + min_version (1: 1 = v1, 2 = v2) + flags (1).
/// A legacy 12-byte file (written before v2 bundles) decodes as
/// `min_version = V1`; a legacy 13-byte file (before the flags byte) decodes
/// with every flag clear.  13-byte states never shipped (only on the unmerged
/// feat/zt-bundle-policy branch), so no latch migration from min_version.
pub const STATE_BYTES: usize = 14;
const LEGACY_STATE_BYTES: usize = 12;
const V2_STATE_BYTES: usize = 13;
/// Final review I1/I2 (2026-12-01): the "ever active" latch.  Set the first
/// time an ACTIVE bundle client policy (>= 1 client or >= 1 revoked fp) is
/// installed, never cleared by any bundle.  While set the board never hands
/// mTLS back to the legacy pins (spec ruling #3: the cutover happens once):
/// an inactive policy is an empty allowlist, a missing bundle is deny-all.
pub const FLAG_EVER_ACTIVE: u8 = 1;

pub fn next_floor(issued_at: u64, now: Option<u64>) -> Option<u64> {
    match now {
        None => Some(issued_at),
        Some(now) if issued_at <= now.saturating_add(FUTURE_SLACK_S) => Some(issued_at),
        Some(_) => None,
    }
}

pub fn encode_state(state: State, ever_active: bool) -> [u8; STATE_BYTES] {
    let mut bytes = [0u8; STATE_BYTES];
    bytes[..8].copy_from_slice(&state.seq.to_le_bytes());
    bytes[8..12].copy_from_slice(&state.revokes_below.to_le_bytes());
    bytes[12] = match state.min_version {
        Version::V1 => 1,
        Version::V2 => 2,
    };
    bytes[13] = if ever_active { FLAG_EVER_ACTIVE } else { 0 };
    bytes
}

/// The state and the ever-active latch.  Unknown flag bits are refused
/// (malformed), so a future flag is never silently dropped.
pub fn decode_state_full(bytes: &[u8]) -> Option<(State, bool)> {
    let min_version = match bytes.len() {
        LEGACY_STATE_BYTES => Version::V1,
        V2_STATE_BYTES | STATE_BYTES => match *bytes.get(12)? {
            1 => Version::V1,
            2 => Version::V2,
            _ => return None,
        },
        _ => return None,
    };
    let ever_active = match bytes.get(13) {
        None => false,
        Some(0) => false,
        Some(&FLAG_EVER_ACTIVE) => true,
        Some(_) => return None,
    };
    let seq = u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
    let revokes_below = u32::from_le_bytes(bytes.get(8..12)?.try_into().ok()?);
    Some((
        State {
            seq,
            revokes_below,
            min_version,
        },
        ever_active,
    ))
}

pub fn decode_state(bytes: &[u8]) -> Option<State> {
    decode_state_full(bytes).map(|(state, _)| state)
}

mod service {
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::fmt::Write as _;

    use core::sync::atomic::{AtomicBool, Ordering};
    #[cfg(not(test))]
    use ed25519_dalek::{Signature, VerifyingKey};
    use nxcert_bundle::{
        parse, verify, Kind, Parsed, Pinned, Refusal, RootKey, SigVerify, State, Verified, Version,
        MAX_FILE,
    };
    use spin::Mutex;

    use super::{decode_state, decode_state_full, encode_state, next_floor, STATE_BYTES};
    use crate::drivers::uart::Uart;
    use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
    use crate::kernel::cert_sync_policy::{self as policy, Deferral, Outcome, Schedule, SyncState};
    use crate::kernel::fs::{self, FsError};
    #[cfg(not(test))]
    use crate::kernel::pqc_sig;
    use crate::kernel::{branding, crypto, fs_acl, wallclock};

    const BUNDLE_PATH: &str = "/etc/agentic/cert_bundle.bin";
    const STATE_PATH: &str = "/etc/agentic/cert_bundle.state";

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Recipient {
        pub name: String,
        pub kind: Kind,
        pub cert_der: Vec<u8>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Summary {
        pub seq: u64,
        pub recipients: usize,
        pub not_after: u64,
        /// The bundle's `issued_at` (owner decision 3, 2026-11-26: the
        /// expiry warning window is a share of the issued lifetime).
        pub issued_at: u64,
        /// False when the verified bundle is active in RAM but its file
        /// write failed (N-1, 2026-11-26): it is enforced now, a reboot
        /// fails closed until a check-in or `cert load` stores it.
        pub persisted: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum LoadError {
        NotProvisioned,
        Read,
        Refused(Refusal),
        Store,
        /// Another acceptance (load or sync) is running; nothing touched.
        Busy,
    }

    impl LoadError {
        pub fn label(self) -> &'static str {
            match self {
                Self::NotProvisioned => "not-provisioned",
                Self::Read => "read",
                Self::Refused(refusal) => refusal.label(),
                Self::Store => "store",
                Self::Busy => "busy",
            }
        }
    }

    /// Where accepted bytes came from.  Informational only (`cert status`):
    /// both origins pass exactly the same checks.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Origin {
        File,
        Sync,
    }

    struct Active {
        file: Vec<u8>,
        state: State,
        /// `None` = restored from the stored bundle at boot.
        origin: Option<Origin>,
        /// The bundle file on disk holds these bytes (N-1, 2026-11-26).
        persisted: bool,
    }

    static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

    /// An acceptance whose `install` found ACTIVE busy (final review m-1,
    /// N-1, 2026-11-26).  Every ACTIVE reader promotes it first
    /// (`promote_pending`), so the verified bundle takes effect at the next
    /// access instead of waiting for a check-in to notice the torn state.
    /// A later successful install or `clear_active` drops it.
    static PENDING: Mutex<Option<Active>> = Mutex::new(None);

    /// One audit row per streak of "active but not persisted" (N-1): set
    /// by the first unpersisted install, cleared once the file is written.
    static UNPERSISTED_AUDITED: AtomicBool = AtomicBool::new(false);

    fn promote_pending() {
        let Some(mut pending) = PENDING.try_lock() else {
            return;
        };
        if pending.is_none() {
            return;
        }
        if let Some(mut active) = ACTIVE.try_lock() {
            // efs2-followup-review F-8 (2026-11-26): promote only a NEWER
            // bundle.  `install` clears PENDING with a try_lock; if that
            // failed, a later install of seq N+1 left the parked seq N
            // behind, and promoting it here would have rolled ACTIVE back.
            let newer = match (pending.as_ref(), active.as_ref()) {
                (Some(p), Some(a)) => p.state.seq > a.state.seq,
                _ => true,
            };
            if newer {
                *active = pending.take();
                active_changed();
            } else {
                *pending = None;
            }
        }
    }

    struct KernelSig;

    impl SigVerify for KernelSig {
        fn ed25519(&self, pk: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
            #[cfg(not(test))]
            {
                let Ok(key) = VerifyingKey::from_bytes(pk) else {
                    return false;
                };
                key.verify_strict(msg, &Signature::from_bytes(sig)).is_ok()
            }
            #[cfg(test)]
            {
                // Structural fixtures carry zero signatures; a signature
                // starting 0xBD ("bad") is the host tests' stand-in for one
                // that fails, so refusals still travel the real path.
                let _ = (pk, msg);
                sig[0] != 0xBD
            }
        }

        fn mldsa65(&self, pk: &[u8; 1952], msg: &[u8], sig: &[u8; 3309]) -> bool {
            #[cfg(not(test))]
            {
                pqc_sig::verify_mldsa65(pk, msg, sig)
            }
            #[cfg(test)]
            {
                // Path/ACL host tests use structural fixtures; the crate's
                // real-signature suite covers both cryptographic algorithms.
                let _ = (pk, msg);
                sig[0] != 0xBD
            }
        }
    }

    fn audit(result: AuditResult, label: &str) {
        audit_log(
            u32::MAX,
            AuditAction::ConfigChange,
            "cert_bundle",
            result,
            crypto::crc32(label.as_bytes()),
        );
        // LOG-003's hash chain and log show event's structured tail are
        // separate sinks; the 2026-11-24 QEMU gate requires both to carry the
        // same accept/refusal evidence.
        let outcome = match result {
            AuditResult::Success => crate::kernel::logging::LogOutcome::Success,
            AuditResult::Failure => crate::kernel::logging::LogOutcome::Failure,
            AuditResult::Denied => crate::kernel::logging::LogOutcome::Denied,
        };
        crate::kernel::logging::log_security(
            u64::from(crate::kernel::audit::current_tick()),
            "cert",
            "config-change",
            "cert_bundle",
            outcome,
            label,
        );
    }

    fn hex_digit(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    fn provisioned_id(text: Option<&str>) -> Option<[u8; 16]> {
        let bytes = text?.as_bytes();
        if bytes.len() != 32 {
            return None;
        }
        let mut id = [0u8; 16];
        for (index, out) in id.iter_mut().enumerate() {
            let high = hex_digit(*bytes.get(index * 2)?)?;
            let low = hex_digit(*bytes.get(index * 2 + 1)?)?;
            *out = (high << 4) | low;
        }
        Some(id)
    }

    /// `provisioned()` is `None`: the boot line and the `cert status` line.
    /// 2026-12-17 (5 Plus first boot; the operator answered "???"): this is
    /// the normal state of every image `make flash` builds - the bundle root
    /// public keys and the tenant/group ids are build inputs (build.rs) that
    /// no board recipe sets - so the line names them instead of leaving the
    /// operator to guess.  A malformed value never gets here: build.rs
    /// refuses it, so `None` only ever means "not all four were given".
    const NOT_PROVISIONED_LINE: &str = "cert: not provisioned (no trust-bundle root built in: NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH, NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH, NEXUSAI_CERT_TENANT, NEXUSAI_CERT_GROUP)";

    /// The root built in is the LAB example (`make cert-example`): anybody
    /// with the build machine's `.state/cert-example` can sign a bundle this
    /// device accepts.  Said at every boot and in `cert status`, on the UART
    /// itself (never behind `console notices`); the tag in brackets is the
    /// text the flash tool looks for in an image (build.rs).
    fn write_lab_root_warning(uart: &mut Uart) {
        if let Some(marker) = branding::CERT_ROOT_LAB_MARKER {
            uart.write_line(&alloc::format!(
                "cert: WARNING lab example trust-bundle root built in [{marker}]: its private key is on the build machine; not for a device in use"
            ));
        }
    }

    fn provisioned() -> Option<(RootKey<'static>, Pinned)> {
        let ed25519: &[u8; 32] = branding::CERT_ROOT_ED25519_PUBKEY?.try_into().ok()?;
        let mldsa65: &[u8; 1952] = branding::CERT_ROOT_MLDSA65_PUBKEY?.try_into().ok()?;
        Some((
            RootKey { ed25519, mldsa65 },
            Pinned {
                tenant: provisioned_id(branding::CERT_TENANT)?,
                group: provisioned_id(branding::CERT_GROUP)?,
            },
        ))
    }

    fn verify_file<'a>(
        file: &'a [u8],
        state: &State,
        now: Option<u64>,
    ) -> Result<Verified<'a>, LoadError> {
        let (root, pin) = provisioned().ok_or(LoadError::NotProvisioned)?;
        // T2 stack-budget ruling: verify reconstructs a ~512 KiB message (MAX_FILE
        // is 524_288 since v2; was ~262 KiB) and the ML-DSA wrapper adds
        // ~75 KiB.  Core 0 only (4 MiB stack), never a secondary core (1 MiB
        // stacks): that caller rule is now load-bearing.  Since fix round 2 a scheduled check-in also runs it
        // from a foreground app's GUI idle doze (a deeper frame), but only
        // behind the measured stack gate (`gui_idle_tick`,
        // `cert_sync_policy::gui_stack_verdict`, fix round 3 review m-G).
        verify(&KernelSig, file, &root, &pin, state, now).map_err(LoadError::Refused)
    }

    fn read_bounded(path: &str) -> Result<Vec<u8>, LoadError> {
        let (_, size) = fs::stat_path(path).map_err(|_| LoadError::Read)?;
        let size = usize::try_from(size).map_err(|_| LoadError::Refused(Refusal::TooLarge))?;
        if size > MAX_FILE {
            return Err(LoadError::Refused(Refusal::TooLarge));
        }
        let mut file = alloc::vec![0u8; size];
        match fs::read_file_path(path, &mut file) {
            Ok(read) => {
                file.truncate(read);
                Ok(file)
            }
            Err(FsError::BufferTooSmall) => Err(LoadError::Refused(Refusal::TooLarge)),
            Err(_) => Err(LoadError::Read),
        }
    }

    fn state_for_load() -> Result<State, LoadError> {
        let mut bytes = [0u8; STATE_BYTES + 1];
        match fs::read_file_path(STATE_PATH, &mut bytes) {
            Ok(read) => decode_state(bytes.get(..read).ok_or(LoadError::Read)?)
                .ok_or(LoadError::Refused(Refusal::Malformed)),
            Err(FsError::NotFound) => Ok(State {
                seq: 0,
                revokes_below: 0,
                min_version: Version::V1,
            }),
            Err(FsError::BufferTooSmall) => Err(LoadError::Refused(Refusal::Malformed)),
            Err(_) => Err(LoadError::Read),
        }
    }

    fn stored_state() -> Result<State, LoadError> {
        let mut bytes = [0u8; STATE_BYTES + 1];
        match fs::read_file_path(STATE_PATH, &mut bytes) {
            Ok(read) => decode_state(bytes.get(..read).ok_or(LoadError::Read)?)
                .ok_or(LoadError::Refused(Refusal::Malformed)),
            Err(FsError::BufferTooSmall) => Err(LoadError::Refused(Refusal::Malformed)),
            Err(_) => Err(LoadError::Read),
        }
    }

    /// ACTIVE could not be read because its lock is held (core 0 only, so
    /// by a caller further up this stack).
    struct ActiveBusy;

    /// The seq of the bundle in RAM: `Ok(None)` = no bundle, `Err` = the
    /// lock is busy.  Review B7-1 (2026-11-26): busy used to read as "none",
    /// so a busy lock looked TORN — a spurious `cert status` line, and a
    /// check-in re-accepting the current seq N with `after=N-1` (a second
    /// "installed seq N" audit row).  Callers now tell the two apart.
    fn active_seq() -> Result<Option<u64>, ActiveBusy> {
        promote_pending();
        ACTIVE
            .try_lock()
            .map(|active| active.as_ref().map(|active| active.state.seq))
            .ok_or(ActiveBusy)
    }

    /// The state the next acceptance is verified against, and whether the
    /// stored state is TORN.
    ///
    /// Final review I-1 (2026-11-26): `accept_bytes` writes the state file
    /// (seq N) before the bundle file, so a full volume, an I/O error or a
    /// power cut between the two writes — or an `install` that could not
    /// take the lock after both — leaves state N while the bundle on disk
    /// and in RAM is N-1 (or none; after a reboot `boot_inner` refuses the
    /// N-1 file as a rollback).  Asking the service `after=N` then answers
    /// 204 forever and an offline `cert load` of seq N is a rollback too: the
    /// board could never recover online.  So when no ACTIVE bundle carries the
    /// stored seq, verification runs against `seq - 1` (the same check
    /// `boot_inner` applies to the stored pair): seq N itself — or anything
    /// newer — is accepted again, nothing older ever is, and
    /// `revokes_below` never goes down.  The check-in then asks
    /// `after=N-1`, which the service answers with its latest bundle.
    ///
    /// A BUSY ACTIVE lock is not evidence of a torn pair (B7-1): the
    /// relaxation is skipped and the stored state is used as is (the
    /// strict, fail-safe choice — at worst one check-in answers 204).
    fn acceptance_state() -> Result<(State, bool), LoadError> {
        let stored = state_for_load()?;
        let torn = match active_seq() {
            Ok(active) => active != Some(stored.seq),
            Err(ActiveBusy) => false,
        };
        if stored.seq > 0 && torn {
            return Ok((
                State {
                    seq: stored.seq - 1,
                    revokes_below: stored.revokes_below,
                    min_version: stored.min_version,
                },
                true,
            ));
        }
        Ok((stored, false))
    }

    fn summary(verified: &Verified<'_>) -> Summary {
        Summary {
            seq: verified.parsed.body.seq,
            recipients: verified.parsed.body.recipients().count(),
            not_after: verified.parsed.body.not_after,
            issued_at: verified.parsed.body.issued_at,
            persisted: true,
        }
    }

    /// Make a VERIFIED bundle the active one.  ACTIVE busy -> parked in
    /// PENDING, promoted at the next access (m-1 / N-1, 2026-11-26);
    /// `Store` only when both locks are held.
    fn install(
        file: Vec<u8>,
        state: State,
        origin: Option<Origin>,
        persisted: bool,
    ) -> Result<(), LoadError> {
        let entry = Active {
            file,
            state,
            origin,
            persisted,
        };
        if let Some(mut active) = ACTIVE.try_lock() {
            *active = Some(entry);
            active_changed();
            if let Some(mut pending) = PENDING.try_lock() {
                *pending = None;
            }
            return Ok(());
        }
        let mut pending = PENDING.try_lock().ok_or(LoadError::Store)?;
        *pending = Some(entry);
        Ok(())
    }

    /// N-1 streak bookkeeping after an install: one `installed-not-
    /// persisted` row when a streak starts, one `persisted` row when it ends.
    fn note_persisted(persisted: bool, seq: u64) {
        if persisted {
            if UNPERSISTED_AUDITED.swap(false, Ordering::AcqRel) {
                audit(AuditResult::Success, &alloc::format!("persisted:{seq}"));
            }
        } else if !UNPERSISTED_AUDITED.swap(true, Ordering::AcqRel) {
            audit(
                AuditResult::Failure,
                &alloc::format!("installed-not-persisted:{seq}"),
            );
        }
    }

    /// N-1 (2026-11-26): an active bundle whose file write failed is
    /// written again at the start of every acceptance and check-in, so the
    /// disk heals once space is free without the service re-sending it
    /// (RAM already holds seq N, so the check-in asks `after=N` -> 204).
    fn repair_unpersisted() {
        promote_pending();
        let (file, seq) = {
            let Some(active) = ACTIVE.try_lock() else {
                return;
            };
            match active.as_ref() {
                Some(active) if !active.persisted => (active.file.clone(), active.state.seq),
                _ => return,
            }
        };
        // The state file already says `seq` (it was written first), so
        // only the bundle file is missing.
        if fs::upsert_file_path(BUNDLE_PATH, &file).is_err() {
            return;
        }
        if let Some(mut active) = ACTIVE.try_lock() {
            if let Some(active) = active.as_mut() {
                if active.state.seq == seq {
                    active.persisted = true;
                }
            }
        }
        note_persisted(true, seq);
    }

    /// One acceptance at a time.  Both callers run on core 0, but the
    /// check-in's poll loop pumps the console, so a nested acceptance must
    /// be refused (`Busy`), never interleaved with a half-written state.
    static ACCEPTING: AtomicBool = AtomicBool::new(false);

    struct AcceptGuard;

    impl AcceptGuard {
        fn try_enter() -> Option<Self> {
            ACCEPTING
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
                .then_some(Self)
        }
    }

    impl Drop for AcceptGuard {
        fn drop(&mut self) {
            ACCEPTING.store(false, Ordering::Release);
        }
    }

    /// THE acceptance path for bundle bytes from any origin (Plan D Global
    /// Constraint "one acceptance path"): size bound, provisioned root and
    /// tenant/group pins, stored state, clock rules (`nxcert_bundle::verify`),
    /// then state-first persistence, install and clock floor.  Nothing is
    /// written, installed or floored unless verify accepted the bytes.
    /// Core-0 only (ML-DSA verify stack budget, see `verify_file`).
    pub fn accept_bytes(file: Vec<u8>, origin: Origin) -> Result<Summary, LoadError> {
        let _guard = AcceptGuard::try_enter().ok_or(LoadError::Busy)?;
        provisioned().ok_or(LoadError::NotProvisioned)?;
        if file.len() > MAX_FILE {
            return Err(LoadError::Refused(Refusal::TooLarge));
        }
        repair_unpersisted();
        // Torn state (I-1): verified against `seq - 1`, see `acceptance_state`.
        let (stored, _torn) = acceptance_state()?;
        let now = wallclock::now_unix_secs();
        let verified = verify_file(&file, &stored, now)?;
        let result = summary(&verified);
        let next_state = verified.next_state;
        let issued_at = verified.parsed.body.issued_at;

        // State first is intentional: after a power cut, boot accepts only the
        // bundle whose seq equals the new state, never the older bundle.
        //
        // N-1 (2026-11-26): once verify accepted the bytes AND the state
        // write landed, the bundle is installed in RAM whatever happens to
        // the bundle-file write.  A full data area fails the ~15 KiB bundle
        // write on every retry while the 12-byte inline state write still
        // succeeds, and RAM used to keep seq N-1 — USB certificate-mode
        // exports kept wrapping keys to a workstation seq N revoked for as
        // long as the volume stayed full.  Now seq N is enforced at once,
        // `cert status` says it is not persisted, `repair_unpersisted`
        // retries the file, and a reboot before that fails closed (boot
        // refuses the N-1 file against state N; the torn-state recovery of
        // review I-1 then re-fetches seq N).
        // I1 (security review 2026-12-01): the ever-active latch is decided
        // BEFORE the state write and persisted in that same write, so seq N
        // and a first-time latch land atomically (a failed write fails the
        // acceptance with `Store`, as before).  It survives every acceptance.
        let zt_policy = zt_policy_of(&file);
        let latch = stored_latch()
            || crate::kernel::zt_bundle::ever_active()
            || zt_policy
                .as_ref()
                .is_some_and(|(p, _)| crate::kernel::zt_bundle::policy_is_active(p));
        fs::upsert_file_path(STATE_PATH, &encode_state(next_state, latch))
            .map_err(|_| LoadError::Store)?;
        if latch {
            crate::kernel::zt_bundle::set_ever_active(true);
        }
        let persisted = fs::upsert_file_path(BUNDLE_PATH, &file).is_ok();
        // F-8 (2026-11-26): the streak bookkeeping follows the DISK, so it
        // runs even when `install` fails (`Store`: both locks held) — the
        // state file already says seq N, and a missing bundle file is the
        // streak start the audit row exists for.
        let installed = install(file, next_state, Some(origin), persisted);
        // Fix round 1: the state file already says seq N and the bytes are
        // verified, so the client policy of seq N is enforced even when the
        // RAM bundle install hit `Store` (a revocation must not wait).
        install_zt(zt_policy);
        note_persisted(persisted, result.seq);
        installed?;
        let result = Summary {
            persisted,
            ..result
        };
        if let Some(floor) = next_floor(issued_at, now) {
            wallclock::raise_floor(floor);
        }
        // Only now, from the bundle just VERIFIED and installed (both
        // origins): a renewed identity certificate for this board.
        adopt_identity(false);
        Ok(result)
    }

    /// Plan D Task 3 (2026-11-26): offer this board's renewed identity
    /// certificate from the ACTIVE (verified) bundle to `device_identity`,
    /// which owns every rule (same key, strictly later notAfter, not expired,
    /// audit once).  The serial is `branding::CERT_BOARD_SERIAL`
    /// (`NEXUSAI_CERT_BOARD_SERIAL`, the certsvc enrolment serial); absent =
    /// renewal off.  Another board's entry is never looked at.
    static RENEWAL_WAITS_FOR_CLOCK: AtomicBool = AtomicBool::new(false);

    fn adopt_identity(at_boot: bool) {
        use crate::kernel::device_identity::{self, AdoptOutcome};
        let Some(serial) = branding::CERT_BOARD_SERIAL else {
            return;
        };
        let Some(der) = identity_for(serial) else {
            return;
        };
        // At boot the signed bundle's entry beats the unsigned overlay file
        // when they differ; afterwards only a strictly later one is adopted.
        let outcome = if at_boot {
            device_identity::adopt_renewed_from_boot_bundle(&der)
        } else {
            device_identity::adopt_renewed(&der)
        };
        // Review m-J (fix round 3): a newer certificate held back by an
        // unset clock is shown in `cert status` instead of vanishing.
        RENEWAL_WAITS_FOR_CLOCK.store(
            matches!(outcome, AdoptOutcome::ClockUnset),
            Ordering::Release,
        );
        #[cfg(not(test))]
        if let AdoptOutcome::Adopted { not_after }
        | AdoptOutcome::AdoptedNotPersisted { not_after } = outcome
        {
            crate::kernel::console_log::status_note(&alloc::format!(
                "cert: identity certificate renewed, valid until {}",
                iso(not_after)
            ));
        }
        #[cfg(test)]
        let _: AdoptOutcome = outcome;
    }

    fn load_inner(path: &str) -> Result<Summary, LoadError> {
        provisioned().ok_or(LoadError::NotProvisioned)?;
        let file = read_bounded(path)?;
        accept_bytes(file, Origin::File)
    }

    fn canonical_load_path(path: &str) -> Result<String, LoadError> {
        let mut normalized = [0u8; fs::MAX_PATH_LEN];
        let len = fs::normalize_path(path, &mut normalized).map_err(|_| LoadError::Read)?;
        core::str::from_utf8(&normalized[..len])
            .map(String::from)
            .map_err(|_| LoadError::Read)
    }

    pub fn load_file(path: &str) -> Result<Summary, LoadError> {
        // EFS2 collapses repeated slashes. Use its canonical path for the ACL
        // decision AND the subsequent stat/read, never the operator's raw text.
        let path = match canonical_load_path(path) {
            Ok(path) => path,
            Err(error) => {
                audit(AuditResult::Denied, error.label());
                return Err(error);
            }
        };
        if !fs_acl::read_allowed(&path) {
            audit(AuditResult::Denied, "acl-denied");
            return Err(LoadError::Read);
        }
        let result = load_inner(&path);
        match result {
            Ok(_) => audit(AuditResult::Success, "loaded"),
            Err(error) => audit(AuditResult::Denied, error.label()),
        }
        result
    }

    fn with_parsed<R>(default: R, f: impl FnOnce(Parsed<'_>) -> R) -> R {
        promote_pending();
        let Some(active) = ACTIVE.try_lock() else {
            return default;
        };
        let Some(active) = active.as_ref() else {
            return default;
        };
        match parse(&active.file) {
            Ok(parsed) => f(parsed),
            Err(_) => default,
        }
    }

    pub fn recipients() -> Vec<Recipient> {
        with_parsed(Vec::new(), |parsed| {
            parsed
                .body
                .recipients()
                .map(|recipient| Recipient {
                    name: String::from(recipient.name),
                    kind: recipient.kind,
                    cert_der: recipient.der.to_vec(),
                })
                .collect()
        })
    }

    pub fn revoked_serials() -> Vec<Vec<u8>> {
        with_parsed(Vec::new(), |parsed| {
            parsed.body.revoked().map(<[u8]>::to_vec).collect()
        })
    }

    pub fn issuing_cas() -> Vec<Vec<u8>> {
        with_parsed(Vec::new(), |parsed| {
            parsed.body.ca().map(<[u8]>::to_vec).collect()
        })
    }

    pub fn identity_for(serial: &str) -> Option<Vec<u8>> {
        with_parsed(None, |parsed| {
            parsed
                .body
                .identities()
                .find(|(candidate, _)| *candidate == serial)
                .map(|(_, der)| der.to_vec())
        })
    }

    pub fn bundle_valid_now() -> bool {
        let now = wallclock::now_unix_secs();
        with_parsed(false, |parsed| {
            now.is_none_or(|now| now < parsed.body.not_after)
        })
    }

    fn clear_active() {
        *PENDING.lock() = None;
        *ACTIVE.lock() = None;
        active_changed();
        crate::kernel::zt_bundle::clear();
        // Fix round 1 (B), keyed on the ever-active latch since final review
        // I2 (2026-12-01): once a bundle client policy was ENFORCED a missing /
        // refused bundle must not hand mTLS back to the legacy pins: deny
        // every client until a valid bundle is accepted.  A tenant that only
        // ever had v2 bundles without clients (legacy pins still deciding)
        // keeps the legacy fallback.  An unreadable / malformed state file
        // counts as latched (fail closed) unless absent.
        // Task 5 fix: the deny-all status / refusal lines name the last
        // accepted seq from the persisted state (never a made-up 0).
        let stored = stored_state_full();
        crate::kernel::zt_bundle::set_seq_known(stored.as_ref().ok().map(|(s, _)| s.seq));
        // One fail-closed rule for the latch (2026-12-01 push review): a
        // state file that exists but cannot be read, or whose stat itself
        // fails, counts as latched — only a missing file is unlatched.
        let latched = stored_latch();
        crate::kernel::zt_bundle::set_ever_active(latched);
        if latched {
            crate::kernel::zt_bundle::install_deny_all();
        }
    }

    /// The ever-active latch on disk.  Fails CLOSED (security review
    /// 2026-12-01): a state file that exists but is unreadable or malformed
    /// reads as latched, so no caller ever writes latch=false over it.  Only
    /// an absent file is unlatched.
    pub fn stored_latch() -> bool {
        match stored_state_full() {
            Ok((_, latch)) => latch,
            Err(LoadError::Read) => !matches!(fs::stat_path(STATE_PATH), Err(FsError::NotFound)),
            Err(_) => true,
        }
    }

    fn stored_state_full() -> Result<(State, bool), LoadError> {
        let mut bytes = [0u8; STATE_BYTES + 1];
        match fs::read_file_path(STATE_PATH, &mut bytes) {
            Ok(read) => decode_state_full(bytes.get(..read).ok_or(LoadError::Read)?)
                .ok_or(LoadError::Refused(Refusal::Malformed)),
            Err(FsError::BufferTooSmall) => Err(LoadError::Refused(Refusal::Malformed)),
            Err(_) => Err(LoadError::Read),
        }
    }

    /// I1: set the latch the first time an active policy is installed
    /// (persisted once; a write failure is audited and retried at the next
    /// install — RAM is latched regardless).
    fn latch_ever_active(policy: &crate::kernel::zt_policy::BundlePolicy) {
        use crate::kernel::zt_bundle;
        let stored = stored_state_full();
        let on_disk = stored.as_ref().is_ok_and(|(_, latch)| *latch);
        let latch = on_disk || zt_bundle::ever_active() || zt_bundle::policy_is_active(policy);
        zt_bundle::set_ever_active(latch);
        if latch && !on_disk {
            // Never skip silently: an unreadable state cannot be rewritten
            // safely, so audit it and keep the RAM latch; the next install
            // retries.
            let persisted = match stored {
                Ok((state, _)) => {
                    fs::upsert_file_path(STATE_PATH, &encode_state(state, true)).is_ok()
                }
                Err(_) => false,
            };
            if !persisted {
                audit(AuditResult::Failure, "zt-latch-persist");
            }
        }
    }

    /// 2026-12-01 (zero-trust bundle policy): the mTLS client policy layer of
    /// a VERIFIED bundle file (callers pass only bytes `verify` accepted).
    /// A v1 bundle maps to an inactive layer: the legacy tables keep deciding.
    /// Task 5: the bundle seq rides along for the `zt` refusal / status lines.
    fn zt_policy_of(file: &[u8]) -> Option<(crate::kernel::zt_policy::BundlePolicy, u64)> {
        use crate::kernel::zt_bundle;
        parse(file).ok().map(|parsed| {
            (
                zt_bundle::policy_from_parsed(&parsed, zt_bundle::subject_hash),
                parsed.body.seq,
            )
        })
    }

    /// Fix round 1: a re-parse that diverges from verify (unreachable for
    /// verified bytes) must not swap in an inactive layer, which would hand
    /// the verdict back to the legacy tables; keep the previous policy.
    fn install_zt(policy: Option<(crate::kernel::zt_policy::BundlePolicy, u64)>) {
        match policy {
            Some((policy, seq)) => {
                latch_ever_active(&policy);
                crate::kernel::zt_bundle::set_seq(seq);
                crate::kernel::zt_bundle::install(policy);
            }
            None => audit(AuditResult::Failure, "zt-policy-reparse"),
        }
    }

    // ── Online check-in (`cert sync`, Plan D Task 2, 2026-11-26) ───────────

    /// Configured check-in destination (build env via `branding`, validated
    /// in build.rs: a host always comes with its leaf pin).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct SyncTarget {
        pub host: &'static str,
        pub port: u16,
        /// SHA-256 of the service leaf certificate DER
        /// (`server_pin::ServerPinKind::LeafCertSha256`).
        pub pin: [u8; 32],
    }

    /// What the transport delivered: an HTTP status and the (capped) body.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HttpReply {
        pub status: u16,
        pub body: Vec<u8>,
    }

    /// Transport failure classes — each is its own audit label.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum FetchError {
        /// No interface or no IPv4 address yet.
        NoNetwork,
        /// Host not allow-listed, no pin registered, or resolved IP refused.
        Policy,
        Dns,
        Tcp,
        /// Handshake failed: pin mismatch, unsupported server, timeout.
        Tls,
        /// Established, then closed with no (or a truncated) HTTP response.
        /// A server that refuses OUR certificate (certsvc's
        /// `certificate_revoked` for a revoked board) looks like this or, now
        /// that protected alerts reach the TLS client (2026-11-26, review
        /// I-C), like `Tls`; "Established" is never acceptance.
        Closed,
        /// Response larger than the cap; cut off, not buffered.
        Oversize,
        /// Wall-clock budget exceeded.
        Aborted,
        Oom,
        Internal,
        Cancelled,
    }

    impl FetchError {
        pub const fn label(self) -> &'static str {
            match self {
                Self::NoNetwork => "no-network",
                Self::Policy => "policy-denied",
                Self::Dns => "dns",
                Self::Tcp => "tcp-connect",
                Self::Tls => "tls-handshake",
                Self::Closed => "closed-no-response",
                Self::Oversize => "too-large",
                Self::Aborted => "timeout",
                Self::Oom => "oom",
                Self::Internal => "internal",
                Self::Cancelled => "cancelled",
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SyncResult {
        Installed(Summary),
        UpToDate,
        NotYet,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SyncError {
        NotConfigured,
        /// The device identity is not Ready: no connection is attempted
        /// (an mTLS check-in without a certificate can only be refused).
        IdentityNotReady,
        /// A check-in is already running.
        Busy,
        Fetch(FetchError),
        /// The service answered with a non-bundle status.
        Status(Outcome),
        /// The acceptance path (or local state) refused; nothing changed.
        Refused(LoadError),
    }

    impl SyncError {
        fn state(self) -> SyncState {
            match self {
                Self::NotConfigured => SyncState::Failed("not-configured"),
                Self::IdentityNotReady => SyncState::Failed("identity-not-ready"),
                Self::Busy => SyncState::Failed("busy"),
                Self::Fetch(error) => SyncState::Failed(error.label()),
                Self::Status(outcome @ (Outcome::Refused | Outcome::BadRequest)) => {
                    SyncState::Refused(outcome.label())
                }
                Self::Status(outcome) => SyncState::Failed(outcome.label()),
                Self::Refused(error) => SyncState::Refused(error.label()),
            }
        }

        pub fn label(self) -> &'static str {
            match self.state() {
                SyncState::Refused(label) | SyncState::Failed(label) => label,
                _ => "internal",
            }
        }
    }

    impl SyncResult {
        fn state(self) -> SyncState {
            match self {
                Self::Installed(summary) => SyncState::Installed(summary.seq),
                Self::UpToDate => SyncState::UpToDate,
                Self::NotYet => SyncState::NotYet,
            }
        }
    }

    /// Raw-response cap handed to `https_client`: a whole bundle plus room
    /// for the status line and headers.  The body itself is re-checked
    /// against `MAX_FILE` by `accept_bytes`.
    pub const SYNC_RESPONSE_CAP: usize = MAX_FILE + 8 * 1024;

    pub fn configured_target() -> Option<SyncTarget> {
        Some(SyncTarget {
            host: branding::CERT_SYNC_HOST?,
            port: branding::CERT_SYNC_PORT,
            pin: branding::CERT_SYNC_PIN_SHA256?,
        })
    }

    pub fn identity_ready() -> bool {
        // `scheme()` is `Some` only while the identity status is Ready.
        crate::kernel::device_identity::scheme().is_some()
    }

    /// A check-in never starts while one is running (tick path: no blocking
    /// lock anywhere).  Shared with the management check-in (`mdm_sync`).
    static SYNC_RUNNING: AtomicBool = AtomicBool::new(false);

    pub struct SyncGuard;

    impl SyncGuard {
        pub fn try_enter() -> Option<Self> {
            SYNC_RUNNING
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
                .then_some(Self)
        }
    }

    impl Drop for SyncGuard {
        fn drop(&mut self) {
            SYNC_RUNNING.store(false, Ordering::Release);
        }
    }

    /// The check-in with an injectable transport (host tests pass a closure;
    /// the kernel passes `https_fetch`).  Order: configured -> provisioned ->
    /// identity Ready -> one at a time -> stored seq -> GET
    /// `?after=<seq>` -> classify -> `accept_bytes(.., Origin::Sync)`.
    /// Every failure returns before anything is written.
    pub fn sync_via(
        target: Option<&SyncTarget>,
        identity_ready: bool,
        fetch: &mut dyn FnMut(&SyncTarget, &str) -> Result<HttpReply, FetchError>,
    ) -> Result<SyncResult, SyncError> {
        let target = target.ok_or(SyncError::NotConfigured)?;
        provisioned().ok_or(SyncError::Refused(LoadError::NotProvisioned))?;
        if !identity_ready {
            return Err(SyncError::IdentityNotReady);
        }
        let _running = SyncGuard::try_enter().ok_or(SyncError::Busy)?;
        // Review N-5 (fix round 2, 2026-11-26): re-offer the ACTIVE bundle's
        // entry for this board BEFORE every attempt, not only after a 204.
        // An overlay dropped at boot (expired / not yet valid by a wrong or
        // unset clock) otherwise left the board presenting a certificate
        // certsvc refuses, so no 204 ever came and nothing healed until the
        // next reboot.  Silent when nothing changes (NotNewer).
        adopt_identity(false);
        // N-1: an active bundle the last acceptance could not store is
        // written again first (the service will not re-send it).
        repair_unpersisted();
        // Torn state (final review I-1): ask for `after=<stored seq - 1>` so
        // the service re-sends seq N instead of answering 204 forever.
        let (stored, _torn) = acceptance_state().map_err(SyncError::Refused)?;
        let path = policy::request_path(stored.seq);
        let reply = fetch(target, &path).map_err(SyncError::Fetch)?;
        // Belt and braces: the transport already capped the raw response;
        // a body over MAX_FILE is refused here without parsing it.
        if reply.body.len() > MAX_FILE {
            return Err(SyncError::Fetch(FetchError::Oversize));
        }
        match policy::classify(reply.status, reply.body.len()) {
            // `x-nxcb-*` headers are never consulted: seq, expiry and
            // everything else come from the VERIFIED bundle only.
            Outcome::Bundle => accept_bytes(reply.body, Origin::Sync)
                .map(SyncResult::Installed)
                .map_err(SyncError::Refused),
            Outcome::UpToDate => {
                // Re-offer the ACTIVE bundle's entry for this board (Task 3
                // review m2): a renewal refused as not yet valid becomes
                // adoptable with time, without waiting for a new bundle.
                // Silent when nothing changed (NotNewer).
                adopt_identity(false);
                Ok(SyncResult::UpToDate)
            }
            Outcome::NotYet => Ok(SyncResult::NotYet),
            outcome => Err(SyncError::Status(outcome)),
        }
    }

    /// Who started a check-in: scheduled ones follow the state-change audit
    /// rule, operator-run `cert sync` is audited every time (like `cert load`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Trigger {
        Scheduled,
        Operator,
    }

    struct SyncTrack {
        schedule: Schedule,
        /// Last result, monotonic second and wall clock (if set) it ended.
        last: Option<(SyncState, u64, Option<u64>)>,
        /// Last result written to the audit chain (state-change rule).
        last_audited: Option<SyncState>,
        /// Bounded deferral of a due scheduled attempt (review I-1).
        deferral: Deferral,
        /// Monotonic second of the last SUCCESSFUL check-in this boot
        /// (re-review N-1, 2026-11-27: the early expiry warning needs to
        /// know whether a check-in can still renew the bundle).
        last_success_s: Option<u64>,
    }

    static TRACK: Mutex<SyncTrack> = Mutex::new(SyncTrack {
        schedule: Schedule::new(),
        last: None,
        last_audited: None,
        deferral: Deferral::new(),
        last_success_s: None,
    });

    fn audit_sync(state: SyncState) {
        match state {
            SyncState::Installed(seq) => {
                audit(
                    AuditResult::Success,
                    &alloc::format!("sync-installed:{seq}"),
                );
            }
            SyncState::UpToDate => audit(AuditResult::Success, "sync-up-to-date"),
            SyncState::NotYet => audit(AuditResult::Success, "sync-no-bundle-yet"),
            SyncState::Refused(label) => {
                audit(AuditResult::Denied, &alloc::format!("sync-refused:{label}"));
            }
            SyncState::Failed(label) => {
                audit(AuditResult::Failure, &alloc::format!("sync-failed:{label}"));
            }
        }
    }

    /// Record one finished check-in: schedule, status, audit row.
    fn record(trigger: Trigger, state: SyncState, now_s: u64) {
        // A refused `Busy` changes nothing (the running check-in records),
        // and neither does a `cert load` holding the acceptance path at that
        // moment (review M2): no back-off step, no refusal row — the next
        // tick simply tries again.
        if state == SyncState::Failed("busy") || state == SyncState::Refused("busy") {
            return;
        }
        let audit_now = {
            let Some(mut track) = TRACK.try_lock() else {
                // Only reachable if a nested caller holds it; never block.
                audit_sync(state);
                return;
            };
            match state {
                SyncState::Installed(_) | SyncState::UpToDate | SyncState::NotYet => {
                    track.schedule.on_success(now_s);
                    track.last_success_s = Some(now_s);
                }
                // Not configured: nothing to schedule.
                SyncState::Failed("not-configured") => {}
                // Operator Ctrl-C / Ctrl-X: one retry interval, no escalation.
                SyncState::Failed("cancelled") => track.schedule.on_cancel(now_s),
                _ => track.schedule.on_failure(now_s),
            }
            track.last = Some((state, now_s, wallclock::now_unix_secs()));
            let audit_now =
                trigger == Trigger::Operator || policy::should_audit(track.last_audited, state);
            if audit_now {
                track.last_audited = Some(state);
            }
            audit_now
        };
        if audit_now {
            audit_sync(state);
        }
    }

    fn run_sync(
        trigger: Trigger,
        target: Option<&SyncTarget>,
        identity_ready: bool,
        fetch: &mut dyn FnMut(&SyncTarget, &str) -> Result<HttpReply, FetchError>,
    ) -> Result<SyncResult, SyncError> {
        let result = sync_via(target, identity_ready, fetch);
        let state = match &result {
            Ok(done) => done.state(),
            Err(error) => error.state(),
        };
        record(trigger, state, wallclock::monotonic_secs());
        result
    }

    /// Host-test seam over `run_sync` (schedule + audit bookkeeping with an
    /// injected transport).  Not used by the kernel.
    #[cfg(test)]
    pub fn run_sync_for_test(
        trigger: Trigger,
        target: Option<&SyncTarget>,
        identity_ready: bool,
        fetch: &mut dyn FnMut(&SyncTarget, &str) -> Result<HttpReply, FetchError>,
    ) -> Result<SyncResult, SyncError> {
        run_sync(trigger, target, identity_ready, fetch)
    }

    #[cfg(test)]
    pub fn next_sync_due_for_test() -> Option<u64> {
        TRACK.lock().schedule.next_due()
    }

    /// Host-test seam: hold the ACTIVE lock (install's try_lock then fails
    /// after both files were written — final review m-1).
    #[cfg(test)]
    pub fn hold_active_for_test() -> Option<impl Sized> {
        ACTIVE.try_lock()
    }

    /// Host-test seam: hold the PENDING lock (install's clear then fails —
    /// efs2-followup-review F-8).
    #[cfg(test)]
    pub fn hold_pending_for_test() -> Option<impl Sized> {
        PENDING.try_lock()
    }

    /// Host-test seam: hold the acceptance path as a running `cert load`.
    #[cfg(test)]
    pub fn hold_acceptance_for_test() -> Option<impl Drop> {
        AcceptGuard::try_enter()
    }

    #[cfg(test)]
    pub fn reset_sync_for_test() {
        *TRACK.lock() = SyncTrack {
            schedule: Schedule::new(),
            last: None,
            last_audited: None,
            deferral: Deferral::new(),
            last_success_s: None,
        };
    }

    /// Operator / boot check-in with the build-configured destination and
    /// the real transport.  Core 0 only (ML-DSA verify stack budget).
    pub fn sync_now() -> Result<SyncResult, SyncError> {
        run_sync(
            Trigger::Operator,
            configured_target().as_ref(),
            identity_ready(),
            &mut |target, path| https_fetch(target, path, OPERATOR_BUDGET_MS, false),
        )
    }

    #[cfg(test)]
    fn https_fetch(
        _target: &SyncTarget,
        _path: &str,
        _budget_ms: u64,
        _scheduled: bool,
    ) -> Result<HttpReply, FetchError> {
        // Host tests never touch a network; they inject through `sync_via`.
        Err(FetchError::NoNetwork)
    }

    /// Wall-clock budget for an operator-run `cert sync`, on top of the
    /// per-phase deadlines inside `https_client` (handshake 10 s, response
    /// 30 s).  The operator asked for it and can Ctrl-C it.
    pub const OPERATOR_BUDGET_MS: u64 = 45_000;
    /// Budget for an UNREQUESTED scheduled check-in (review I2): it holds the
    /// console, so it is cut short.  15 s covers a LAN check-in (normally
    /// < 1 s) and a slow WAN round trip with ample margin.  Since fix round 2
    /// (2026-11-26, review m-2) the TCP connect wait and the handshake loop
    /// honour the abort flag too, so the budget bounds the whole attempt
    /// (plus DNS for a named host).  A board whose service needs longer
    /// still gets it from `cert sync`.
    pub const SCHEDULED_BUDGET_MS: u64 = 15_000;

    #[cfg(not(test))]
    fn https_fetch(
        target: &SyncTarget,
        path: &str,
        budget_ms: u64,
        scheduled: bool,
    ) -> Result<HttpReply, FetchError> {
        let ask = Ask {
            path,
            post: None,
            cap: SYNC_RESPONSE_CAP,
        };
        exchange(target, &ask, budget_ms, scheduled)
    }

    /// One request to the check-in host.
    #[cfg(not(test))]
    pub struct Ask<'a> {
        pub path: &'a str,
        /// `Some`: a POST with this text.
        pub post: Option<&'a str>,
        /// Of the raw response.
        pub cap: usize,
    }

    #[cfg(not(test))]
    pub fn exchange(
        target: &SyncTarget,
        ask: &Ask<'_>,
        budget_ms: u64,
        scheduled: bool,
    ) -> Result<HttpReply, FetchError> {
        use crate::kernel::https_client::{self as https, CloudClientError, CloudRequest};
        use crate::kernel::net_policy::NET_POLICY;
        use crate::kernel::server_pin::SERVER_PIN_REGISTRY;

        if !has_address() {
            return Err(FetchError::NoNetwork);
        }
        // Review Focus 5 / M1: never dial the check-in host unless it is
        // allow-listed AND pinned right now — with a pin entry present the
        // registry can only answer match or mismatch, so the permissive
        // "unpinned" branch is unreachable for this host (and the TLS client
        // independently withholds the identity unless the pin matched).
        if !NET_POLICY.is_allowed(target.host) || !SERVER_PIN_REGISTRY.has_pin_for_host(target.host)
        {
            return Err(FetchError::Policy);
        }
        let ip = match parse_ipv4(target.host) {
            Some(ip) => ip,
            None => crate::kernel::dns::resolve(target.host).ok_or(FetchError::Dns)?,
        };
        if !NET_POLICY.is_ip_allowed(ip) {
            return Err(FetchError::Policy);
        }
        // Review m-F (fix round 3): a safety display that came up during DNS
        // ends a scheduled run before the TLS client holds the core.
        if scheduled && safety_display_active() {
            return Err(FetchError::Aborted);
        }
        let headers: [(&str, &str); 1] = [match ask.post {
            None => ("Accept", "application/octet-stream"),
            Some(_) => ("Content-Type", "text/plain; charset=utf-8"),
        }];
        let request = CloudRequest {
            method: if ask.post.is_some() { b"POST" } else { b"GET" },
            host: target.host,
            path: ask.path,
            headers: &headers,
            body: ask.post.unwrap_or("").as_bytes(),
        };
        let opts = https::ConnectOptions::mtls(target.port).with_max_response(ask.cap);
        let start = wallclock::monotonic_ms();
        let mut cancelled = false;
        https::clear_abort_request();
        let result = https::https_request_with_options_and_progress(
            ip,
            &request,
            opts,
            policy::HANDSHAKE_MAX_POLLS,
            policy::RESPONSE_IDLE_MAX_POLLS,
            || {
                // Review I1: abortable the way every other `https_client`
                // user is — Ctrl-C / Ctrl-X from the console or a keyboard.
                // An operator `cert sync` is a typed command (other bytes
                // are discarded, as during any long command); a SCHEDULED
                // run nobody asked for keeps every other byte for replay
                // (fix round 2, review I-1 / N-2: `cli` background-input
                // mode).  The flag is honoured by the TCP connect wait, the
                // handshake loop (fix round 2, m-2) and the send / response
                // loops, so a cancel lands within one poll pass.
                let cancel = if scheduled {
                    crate::kernel::cli::background_cancel_requested(&mut Uart::new())
                } else {
                    crate::kernel::cli::cooperative_busy_check_cancel(&mut Uart::new())
                };
                if !cancelled && cancel {
                    cancelled = true;
                    https::request_abort();
                }
                if wallclock::monotonic_ms().saturating_sub(start) >= budget_ms {
                    https::request_abort();
                }
                // Review m-F (fix round 3): `safety_link_svc::tick` keeps
                // running inside the client's pumps, so an MCU session can
                // come up mid-run.  The run gives up within one poll pass,
                // long before the MCU's 2 s display-failure deadline.
                if scheduled && safety_display_active() {
                    https::request_abort();
                }
            },
        );
        https::clear_abort_request();
        // Review m3: the handshake loop ignores the abort flag, so a Ctrl-C
        // during it surfaces as a handshake/deadline error.  Whatever the
        // error, a cancelled attempt is `cancelled` (one retry interval, no
        // back-off doubling — `Schedule::on_cancel`), never `tls`.
        let error = match result {
            Ok(response) => {
                return Ok(HttpReply {
                    status: response.status,
                    body: response.body,
                })
            }
            // Non-2xx arrives as an error; its body is irrelevant here.
            Err(CloudClientError::HttpError(status)) => {
                return Ok(HttpReply {
                    status,
                    body: Vec::new(),
                })
            }
            Err(CloudClientError::NoNetwork) => FetchError::NoNetwork,
            Err(CloudClientError::PolicyDenied) => FetchError::Policy,
            Err(CloudClientError::TcpConnect | CloudClientError::ProxyConnect) => FetchError::Tcp,
            Err(CloudClientError::TlsRequired | CloudClientError::EchRejected) => FetchError::Tls,
            // A truncated 2xx (review I-C) is a connection that ended
            // early, like a malformed one.
            Err(CloudClientError::ParseError | CloudClientError::Truncated) => FetchError::Closed,
            Err(CloudClientError::BufferOverflow) => FetchError::Oversize,
            Err(CloudClientError::Aborted) => FetchError::Aborted,
            Err(CloudClientError::Oom) => FetchError::Oom,
            Err(CloudClientError::Internal) => FetchError::Internal,
        };
        Err(cancelled_fetch_error(error, cancelled))
    }

    /// The fetch error an attempt reports: `Cancelled` whenever the operator
    /// cancelled it, whatever the transport said (review m3).
    pub fn cancelled_fetch_error(error: FetchError, cancelled: bool) -> FetchError {
        if cancelled {
            FetchError::Cancelled
        } else {
            error
        }
    }

    #[cfg(not(test))]
    pub fn has_address() -> bool {
        crate::kernel::net::is_up() && crate::kernel::net::ipv4_config().addr != [0; 4]
    }

    /// Dotted-quad IPv4 literal (the e2e reaches certsvc at `10.0.2.2`).
    fn parse_ipv4(text: &str) -> Option<[u8; 4]> {
        let mut out = [0u8; 4];
        let mut parts = text.split('.');
        for byte in &mut out {
            let part = parts.next()?;
            if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *byte = part.parse::<u8>().ok()?;
        }
        parts.next().is_none().then_some(out)
    }

    /// Boot: allow-list the check-in host and install its leaf pin.  An IPv4
    /// literal also gets a /32 CIDR, because `is_ip_allowed` refuses private
    /// ranges by default and the literal IS the address dialled (no DNS, so
    /// no rebinding to guard against).  A DNS name gets no CIDR: its resolved
    /// address must pass the normal private-range policy.  A failed
    /// registration is audited; `https_fetch` then refuses with `Policy`.
    #[cfg(not(test))]
    fn register_sync_destination(uart: &mut Uart) {
        use crate::kernel::net_policy::NET_POLICY;
        use crate::kernel::server_pin::{ServerPinError, ServerPinKind, SERVER_PIN_REGISTRY};

        let Some(target) = configured_target() else {
            return;
        };
        let mut ok = allow_list_sync_destination(&target);
        ok &= matches!(
            SERVER_PIN_REGISTRY.install(target.host, ServerPinKind::LeafCertSha256, target.pin),
            Ok(()) | Err(ServerPinError::DuplicatePin)
        );
        if ok {
            uart.write_line(&alloc::format!(
                "cert: sync host {}:{} (pinned)",
                target.host,
                target.port
            ));
            if super::SCHEDULED_SYNC_REFUSED_ON_THIS_BUILD {
                crate::kernel::console_log::status_note(
                    "cert: scheduled check-ins off on this build (safety-link without the bench transport)",
                );
            }
        } else {
            audit(AuditResult::Failure, "sync-register-failed");
            uart.write_line("cert: sync host registration failed (sync disabled)");
        }
    }

    /// The allow-list half of the registration (host + IPv4-literal /32).
    #[cfg(not(test))]
    fn allow_list_sync_destination(target: &SyncTarget) -> bool {
        use crate::kernel::net_policy::NET_POLICY;
        let mut ok = NET_POLICY.add_allow_host(target.host).is_ok();
        if let Some(ip) = parse_ipv4(target.host) {
            let cidr = alloc::format!("{}.{}.{}.{}/32", ip[0], ip[1], ip[2], ip[3]);
            ok &= NET_POLICY.add_allow_cidr(&cidr).is_ok();
        }
        ok
    }

    /// Review M3: a signed net-policy manifest install REPLACES the
    /// allow-list (`net_policy::manifest` -> `replace_atomic`), which would
    /// drop the check-in host until reboot.  `ops_bundle` calls this right
    /// after a successful install to re-add it.  The pin registry is not
    /// touched by a manifest install, and `https_fetch` still refuses unless
    /// the host is allow-listed AND strictly pinned at call time.  The
    /// build-provisioned check-in destination is deliberately authoritative
    /// over the operator manifest for this one host (cost if wrong: a
    /// manifest cannot revoke egress to the certificate service; rebuild
    /// without `NEXUSAI_CERT_SYNC_HOST` to disable it).
    #[cfg(not(test))]
    pub fn reassert_sync_destination() {
        let Some(target) = configured_target() else {
            return;
        };
        if !allow_list_sync_destination(&target) {
            audit(AuditResult::Failure, "sync-register-failed");
        }
    }

    /// One-shot UART line printed by `cli`'s background-input mode the first
    /// time a byte arrives while a scheduled check-in holds core 0, whatever
    /// the `console notices` setting (fix round 2, review I-1 / N-2): the
    /// run is otherwise silent on a quiet product console, and a frozen echo
    /// with no explanation reads as a hung board.  The bytes are kept and
    /// replayed afterwards, so the line says so.
    const BACKGROUND_NOTICE: &str =
        "cert: background check-in running; typed input is kept (Ctrl-C cancels)";

    /// Stack measurement of the last scheduled check-in (`cert status`).
    #[derive(Clone, Copy)]
    #[cfg_attr(test, allow(dead_code))]
    struct StackSample {
        site: &'static str,
        headroom: usize,
        peak: usize,
    }

    static LAST_STACK: Mutex<Option<StackSample>> = Mutex::new(None);
    /// Deepest peak any scheduled run of this boot measured (fix round 3,
    /// review I-B: round 2 kept only the LAST sample).  Feeds
    /// `cert_sync_policy::gui_stack_need`.
    #[cfg_attr(test, allow(dead_code))]
    static MAX_STACK_PEAK: core::sync::atomic::AtomicUsize =
        core::sync::atomic::AtomicUsize::new(0);
    /// A run used more than 75 % of its headroom: the GUI site is off until
    /// reboot (review I-B), said once and audited once.
    #[cfg_attr(test, allow(dead_code))]
    static GUI_STACK_LATCHED: AtomicBool = AtomicBool::new(false);

    /// Core-0 stack measurement for scheduled check-ins (fix round 2,
    /// review N-1; fix round 3, review I-B, 2026-11-26).  Before every
    /// scheduled run the unused stack below the caller is painted, and
    /// afterwards the lowest overwritten word gives that run's peak.  What
    /// the measurement is used for: the deepest peak of the boot
    /// (`MAX_STACK_PEAK`, the first main-loop run calibrates it, every later
    /// run can only raise it) sets the headroom the GUI idle site needs
    /// (twice it, never below `GUI_STACK_FLOOR_BYTES`), and any run deeper
    /// than 75 % of its own headroom latches the GUI site off.  What it is
    /// NOT: a guard.  Below core 0's stack lie the spare slot and core 7's
    /// stack with no guard page between them (`boot.S`), and the paint cannot
    /// see below `bottom`; the gate keeps runs far from it, nothing catches
    /// one that gets there.  IRQ frames taken during the run are counted too
    /// (conservative).  Where the round-2 "1571 KiB" went: 1552 KiB was
    /// `sshd::set_listen_port`'s prologue probing its `TcpServer` temporary
    /// on every sshd poll from the client wait's service pump (fixed in
    /// `sshd.rs`); the check-in's own deepest frames are the ML-DSA verify
    /// (`VerifyingKey::decode` 84 KiB, `mldsa65_verify` 59 KiB, ~36 KiB
    /// `verify_with_context`, llvm-objdump, dev profile).
    ///
    /// Deliberate exception to Plan D's "no `unsafe` beyond what the touched
    /// modules already had" (final review m-9, ruled and reviewed
    /// 2026-11-26): this module is the only `unsafe` in the service — inline
    /// `asm!` for the stack pointer and volatile reads/writes of core 0's OWN
    /// unused stack between `bottom` and the current frame.  It is
    /// measurement only (no decision reads memory it did not paint), bounded
    /// to that range, and never runs off core 0.
    #[cfg(not(test))]
    mod stack_probe {
        use crate::kernel::boot_stack_layout::{
            PRIMARY_STACK_BYTES, SECONDARY_SLOTS, SECONDARY_STACK_BYTES,
        };

        extern "C" {
            static __boot_stack_start: u8;
        }

        const PAINT: u64 = 0xC3C3_5A5A_C3C3_5A5A;
        /// Left unpainted under the painter's own frame.
        const GUARD: usize = 4096;

        /// Core 0's stack: [start + 8 MiB, start + 12 MiB) (`boot.S`,
        /// `boot_stack_layout.rs`).
        fn range() -> (usize, usize) {
            // Only the linker symbol's address is taken (no read).
            let start = core::ptr::addr_of!(__boot_stack_start) as usize;
            let bottom = start + SECONDARY_SLOTS * SECONDARY_STACK_BYTES;
            (bottom, bottom + PRIMARY_STACK_BYTES)
        }

        #[inline]
        fn sp() -> usize {
            let sp: usize;
            // SAFETY: reads the stack pointer; no memory access.
            unsafe { core::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack)) };
            sp
        }

        /// Bytes of core-0 stack below the current frame (0 off core 0's
        /// stack, so a nested site refuses).
        #[inline]
        pub fn headroom() -> usize {
            let (bottom, top) = range();
            let sp = sp();
            if sp <= bottom || sp > top {
                0
            } else {
                sp - bottom
            }
        }

        /// Paint [bottom, sp - GUARD) and return the caller's SP, or `None`
        /// when not on core 0's stack.
        #[inline(never)]
        pub fn paint() -> Option<usize> {
            let (bottom, top) = range();
            let sp = sp();
            if sp <= bottom + GUARD || sp > top {
                return None;
            }
            let end = (sp - GUARD) & !7;
            let mut at = bottom;
            while at < end {
                // SAFETY: [bottom, end) is core 0's own stack BELOW the
                // live frame (AArch64 has no red zone): no live data.
                unsafe { core::ptr::write_volatile(at as *mut u64, PAINT) };
                at += 8;
            }
            Some(sp)
        }

        /// Deepest use since `paint` returned `start_sp`.
        pub fn peak_since(start_sp: usize) -> usize {
            let (bottom, _) = range();
            let mut at = bottom;
            // SAFETY: reads core 0's own stack below the live frame.
            while at < start_sp && unsafe { core::ptr::read_volatile(at as *const u64) } == PAINT {
                at += 8;
            }
            start_sp.saturating_sub(at)
        }
    }

    /// Seconds since the last key, pointer event or console byte.
    #[cfg(not(test))]
    fn input_idle_secs() -> u64 {
        let now = crate::arch::aarch64::counter_value();
        let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
        let last = crate::kernel::screensaver::last_activity_ticks()
            .max(crate::drivers::virtio_input::last_input_ticks());
        if last == 0 {
            return u64::MAX;
        }
        now.saturating_sub(last) / freq
    }

    /// Hard gate (fix round 2, review N-2): the safety MCU watches the
    /// monitoring screen and raises a display-failure alarm 2 s after it
    /// stops; a blocking check-in must never cause that.  Fix round 3
    /// (review m-F): `ever_up()` too — once an MCU session has existed this
    /// boot the board IS a monitor, and a session re-handshaking after an MCU
    /// restart must not let a check-in start that the session then comes up
    /// under.  A session that comes up for the first time mid-run is caught by
    /// the scheduled run's progress callback (`https_fetch`): it aborts within
    /// one poll pass.  What remains unbounded by that: DNS for a named host
    /// (re-checked right after it) and the verify + install after the fetch
    /// (no pump runs there; milliseconds in QEMU, not board-measured).
    ///
    /// Final wave (2026-11-26, fix3 review m-4): those two windows are why a
    /// board build with `safety-link` does not compile and every safety-link
    /// build without the QEMU bench transport refuses scheduled check-ins
    /// outright (`SCHEDULED_SYNC_REFUSED_ON_THIS_BUILD`, guard at the top of
    /// this file).  This gate then only matters on the bench build.
    #[cfg(not(test))]
    fn safety_display_active() -> bool {
        #[cfg(feature = "safety-link")]
        {
            crate::kernel::safety_link_svc::device_active()
                || crate::kernel::safety_link_svc::ever_up()
        }
        #[cfg(not(feature = "safety-link"))]
        {
            false
        }
    }

    /// Live content on screen right now (fix round 3, review I-A): the
    /// `live_content` stamps of the frame loops, audio recording, and the
    /// app's do-not-interrupt switch.
    #[cfg(not(test))]
    fn live_now() -> Option<policy::LiveContent> {
        use crate::kernel::live_content::{self, Kind};
        if live_content::do_not_interrupt() {
            return Some(policy::LiveContent::DoNotInterrupt);
        }
        // 3 = Recording (`audio_es8316::audio_state_code`).
        if crate::drivers::audio_es8316::audio_state_code() == 3 {
            return Some(policy::LiveContent::Recording);
        }
        live_content::fresh().map(|kind| match kind {
            Kind::Medical => policy::LiveContent::Medical,
            Kind::Video => policy::LiveContent::Video,
            Kind::UsbShare => policy::LiveContent::UsbShare,
        })
    }

    /// Owner decision 3 (2026-11-26): the expiry watch of the active trust
    /// bundle, evaluated from every site that runs on core 0 (main loop, GUI
    /// idle point, nested pumps — a kiosk never reaches the main loop) at
    /// most once a minute, whether or not a check-in target is configured
    /// (review I-1).  Decisions are the pure `cert_sync_policy` leaf's; this
    /// only gathers inputs and emits.  `.1` = monotonic second of the last
    /// evaluation.
    #[cfg(not(test))]
    static EXPIRY: Mutex<(policy::ExpiryWatch, u64)> = Mutex::new((policy::ExpiryWatch::new(), 0));

    /// `(epoch, seq, not_after, issued_at)` of the active bundle, re-parsed
    /// only when the active bundle changes (review M-6: `usb_refresh` asks
    /// every second).  Re-review N-3 (2026-11-27): keyed on `ACTIVE_EPOCH`,
    /// not the seq alone — a different bundle with the same seq (a RAM-only
    /// install, `clear_active` then a reload) must not reuse the old times —
    /// and cleared explicitly by `active_changed`.
    static BUNDLE_TIMES: Mutex<Option<(u64, u64, u64, u64)>> = Mutex::new(None);

    /// Bumped on every change of ACTIVE (install, promotion, clear): the
    /// key of `BUNDLE_TIMES` and of the expiry watch (re-review N-3).
    static ACTIVE_EPOCH: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    /// ACTIVE now holds another bundle (or none): new epoch, times cache
    /// dropped.  `try_lock` only (install runs inside pumped paths); a busy
    /// cache is still invalid because its epoch no longer matches.
    fn active_changed() {
        ACTIVE_EPOCH.fetch_add(1, Ordering::AcqRel);
        if let Some(mut cache) = BUNDLE_TIMES.try_lock() {
            *cache = None;
        }
    }

    /// One evaluation's inputs.
    struct ExpiryView {
        level: policy::ExpiryLevel,
        now: u64,
        not_after: u64,
        hold: Option<policy::HoldReason>,
        /// The expiry watch's bundle key (`ACTIVE_EPOCH`, re-review N-3).
        key: u64,
    }

    #[cfg(not(test))]
    fn network_up() -> bool {
        has_address()
    }

    #[cfg(test)]
    fn network_up() -> bool {
        true
    }

    /// The inputs for the active bundle: `Ok(None)` without a wall clock or
    /// an active bundle, `Err` when a lock is busy (the caller keeps what it
    /// showed last — review M-2).
    fn expiry_inputs() -> Result<Option<ExpiryView>, ActiveBusy> {
        let Some(now) = wallclock::now_unix_secs() else {
            return Ok(None);
        };
        let (epoch, not_after, issued_at) = {
            promote_pending();
            let active = ACTIVE.try_lock().ok_or(ActiveBusy)?;
            let Some(active) = active.as_ref() else {
                return Ok(None);
            };
            let seq = active.state.seq;
            let epoch = ACTIVE_EPOCH.load(Ordering::Acquire);
            let mut cache = BUNDLE_TIMES.try_lock().ok_or(ActiveBusy)?;
            match *cache {
                Some(times) if times.0 == epoch && times.1 == seq => (epoch, times.2, times.3),
                _ => {
                    let Ok(parsed) = parse(&active.file) else {
                        return Ok(None);
                    };
                    *cache = Some((epoch, seq, parsed.body.not_after, parsed.body.issued_at));
                    (epoch, parsed.body.not_after, parsed.body.issued_at)
                }
            }
        };
        let (deferred, last_failed, last_success_s, any_result) = {
            let track = TRACK.try_lock().ok_or(ActiveBusy)?;
            let deferred = track
                .deferral
                .deferred_since()
                .and_then(|_| track.deferral.reason());
            let failed = matches!(
                track.last,
                Some((SyncState::Failed(_) | SyncState::Refused(_), _, _))
            );
            (deferred, failed, track.last_success_s, track.last.is_some())
        };
        let hold = policy::hold_reason(
            configured_target().is_some(),
            provisioned().is_some(),
            deferred,
            last_failed,
            network_up(),
        );
        // Re-review N-1 (2026-11-27): the early (percentage) warning only
        // when a check-in cannot renew the bundle; inside the server's
        // refresh window always.
        let cannot = policy::checkin_cannot_happen(
            hold,
            last_success_s,
            any_result,
            wallclock::monotonic_secs(),
        );
        Ok(Some(ExpiryView {
            level: policy::expiry_level(now, issued_at, not_after, cannot),
            now,
            not_after,
            hold,
            key: epoch,
        }))
    }

    /// Core-0 sites call this first (review I-1).  `console_clean`: no line
    /// in progress, no input pending, no console intercept — only then is
    /// the URGENT / EXPIRED unconditional UART line written; otherwise it
    /// waits for the next clean site (review I-5).  Emission never does FS
    /// I/O here: `status_note`, `audit_log` and `log_security` only queue
    /// (the deferred flushers write), so the GUI idle point and nested pumps
    /// are safe callers.
    #[cfg(not(test))]
    fn expiry_watch(now_s: u64, console_clean: bool) {
        let Some(mut watch) = EXPIRY.try_lock() else {
            return;
        };
        let due = watch.1 == 0 || now_s.saturating_sub(watch.1) >= 60;
        if !due && !(console_clean && watch.0.loud_pending()) {
            return;
        }
        let Ok(Some(view)) = expiry_inputs() else {
            return;
        };
        let actions = if due {
            watch.1 = now_s.max(1);
            watch.0.step(view.level, view.key, now_s)
        } else {
            policy::ExpiryActions::default()
        };
        // Re-review N-4 (2026-11-27): the queued loud line is consumed only
        // when a line is written now (the leaf also keeps it while the level
        // has none).
        let Some(line) = policy::expiry_line(view.level, view.now, view.not_after, view.hold)
        else {
            return;
        };
        let loud = watch.0.take_loud(console_clean);
        drop(watch);
        if actions.note {
            crate::kernel::console_log::status_note(&line);
        }
        if loud {
            // Unconditional (not behind console notices): URGENT or EXPIRED,
            // once per bundle and level this boot.
            crate::drivers::uart::Uart::new().write_line(&line);
        }
        if actions.audit {
            if let Some(label) = policy::expiry_audit_label(view.level, view.hold) {
                audit(AuditResult::Failure, &label);
            }
        }
    }

    /// The USB share window's one-line notice (owner decision 3): `Ok(None)`
    /// when the bundle is not near expiry, `Err` when a lock is busy (the
    /// window keeps its last text — review M-2).
    pub fn expiry_window_notice() -> Result<Option<String>, ()> {
        match expiry_inputs() {
            Ok(Some(view)) => Ok(policy::expiry_window_notice(
                view.level,
                view.now,
                view.not_after,
            )),
            Ok(None) => Ok(None),
            Err(ActiveBusy) => Err(()),
        }
    }

    /// One scheduled-check-in decision at `site` and, when it says so, the
    /// run.  Non-blocking up to the run itself: `try_lock` only.
    #[cfg(not(test))]
    fn scheduled_step(
        site: policy::Site,
        gates: policy::ConsoleGates,
    ) -> Option<policy::DeferReason> {
        // fix3 review m-4: never on a safety-link build without the bench
        // transport (module-level guard comment).
        if super::SCHEDULED_SYNC_REFUSED_ON_THIS_BUILD {
            return None;
        }
        let now_s = wallclock::monotonic_secs();
        let (decision, held_by) = {
            let Some(mut track) = TRACK.try_lock() else {
                return None;
            };
            let due = track.schedule.is_due(now_s, has_address());
            // What held it until now, for the "starting it now" note.
            let held_by = track.deferral.reason();
            (track.deferral.decide(due, site, gates, now_s), held_by)
        };
        let owner = match decision {
            policy::StartDecision::NotDue => return None,
            policy::StartDecision::Defer { reason, audit_cap } => {
                if audit_cap {
                    // Review N-1 / N-3: a check-in held past the cap is an
                    // event (once per streak), not a silent wait.
                    audit(
                        AuditResult::Failure,
                        &alloc::format!("sync-deferred-past-cap:{}", reason.label()),
                    );
                    crate::kernel::console_log::status_note(&alloc::format!(
                        "cert: scheduled check-in deferred past {}s ({})",
                        policy::DEFERRAL_CAP_SECS,
                        reason.label()
                    ));
                }
                return Some(reason);
            }
            policy::StartDecision::Start {
                owner,
                deferred_secs,
            } => {
                if deferred_secs > 0 {
                    crate::kernel::console_log::status_note(&alloc::format!(
                        "cert: check-in deferred {deferred_secs}s ({}); starting it now",
                        held_by.map_or("busy", policy::DeferReason::label)
                    ));
                }
                owner
            }
        };
        run_scheduled(site, owner);
        None
    }

    /// When the last background check-in ended (0 = none yet), and how long an
    /// open app is left alone after it.
    #[cfg(not(test))]
    static BACKGROUND_END_SECS: core::sync::atomic::AtomicU64 =
        core::sync::atomic::AtomicU64::new(0);
    #[cfg(not(test))]
    const GUI_REST_SECS: u64 = 60;

    /// Run a check-in nobody asked for: typed input is kept, the console is
    /// marked busy, the stack it used is measured.
    #[cfg(not(test))]
    pub fn in_background<R>(
        site: policy::Site,
        owner: policy::InputOwner,
        notice: &'static str,
        run: impl FnOnce() -> R,
    ) -> R {
        let site_label = match site {
            policy::Site::MainLoop => "main-loop",
            policy::Site::GuiIdle { .. } => "gui-idle",
            policy::Site::Nested => "nested",
        };
        let headroom = stack_probe::headroom();
        let start_sp = stack_probe::paint();
        let main_loop = site == policy::Site::MainLoop;
        let result = crate::kernel::cli::with_background_input(
            owner == policy::InputOwner::Window,
            main_loop,
            notice,
            || {
                if main_loop {
                    // At the prompt nothing marks the console busy yet; a
                    // foreground app's own command already does.
                    crate::kernel::cli::with_console_busy(run)
                } else {
                    run()
                }
            },
        );
        BACKGROUND_END_SECS.store(wallclock::monotonic_secs().max(1), Ordering::Relaxed);
        if let Some(start_sp) = start_sp {
            note_stack_sample(StackSample {
                site: site_label,
                headroom,
                peak: stack_probe::peak_since(start_sp),
            });
        }
        result
    }

    #[cfg(not(test))]
    fn run_scheduled(site: policy::Site, owner: policy::InputOwner) {
        crate::kernel::console_log::status_note(
            "cert: background check-in running (Ctrl-C cancels)",
        );
        let result = in_background(site, owner, BACKGROUND_NOTICE, || {
            run_sync(
                Trigger::Scheduled,
                configured_target().as_ref(),
                identity_ready(),
                // May begin while a line about a patient is worked on: the
                // address is the configured one, nothing is sent (2026-12-24).
                &mut |target, path| {
                    crate::kernel::private_line::own_request(|| {
                        https_fetch(target, path, SCHEDULED_BUDGET_MS, true)
                    })
                },
            )
        });
        match result {
            Ok(SyncResult::Installed(summary)) => {
                crate::kernel::console_log::status_note(&alloc::format!(
                    "cert: sync installed bundle seq {} ({} recipients){}",
                    summary.seq,
                    summary.recipients,
                    if summary.persisted {
                        ""
                    } else {
                        ", active but NOT persisted (bundle file write failed)"
                    }
                ));
            }
            // The operator pressed a cancel key: say it landed, on any build.
            Err(SyncError::Fetch(FetchError::Cancelled)) => {
                Uart::new().write_line("cert: background check-in cancelled");
            }
            _ => {}
        }
    }

    /// Record one run's stack measurement (fix round 3, review I-B): the
    /// last sample for `cert status`, the boot maximum for the GUI gate, and
    /// the 75 % latch, printed on any build and audited once.
    #[cfg(not(test))]
    fn note_stack_sample(sample: StackSample) {
        MAX_STACK_PEAK.fetch_max(sample.peak, Ordering::AcqRel);
        if let Some(mut last) = LAST_STACK.try_lock() {
            *last = Some(sample);
        }
        if policy::stack_peak_unsafe(sample.peak, sample.headroom)
            && !GUI_STACK_LATCHED.swap(true, Ordering::AcqRel)
        {
            let detail = alloc::format!(
                "{}:{}KiB/{}KiB",
                sample.site,
                sample.peak / 1024,
                sample.headroom / 1024
            );
            Uart::new().write_line(&alloc::format!(
                "cert: a scheduled check-in at {} used {} KiB of {} KiB stack (over {} %); GUI-idle check-ins are off until reboot",
                sample.site,
                sample.peak / 1024,
                sample.headroom / 1024,
                policy::STACK_SAFE_SHARE_PERCENT
            ));
            audit(
                AuditResult::Failure,
                &alloc::format!("sync-stack-latched:{detail}"),
            );
        }
    }

    /// Main-loop hook (core 0).  When an attempt is due and nothing is in
    /// the way (`cert_sync_policy::Deferral::decide`, `Site::MainLoop`), it
    /// runs the check-in inline (the 4 MiB core-0 stack the ML-DSA verify
    /// needs) with the console marked busy, so `https_client`'s cooperative
    /// `cli::poll()` never executes a nested command, and in `cli`'s
    /// background-input mode, so every byte typed meanwhile is kept and
    /// replayed (review I-1: it used to be discarded).  Watchdog progress
    /// comes from `svc::service_pump` inside the client loops; the attempt is
    /// bounded by `SCHEDULED_BUDGET_MS` (the TCP connect and the handshake
    /// honour the abort since fix round 2), and Ctrl-C / Ctrl-X cancels it.
    /// USB certificate-mode sessions snapshot their recipients at session
    /// start (`usb_export::cert_recipient_gate`), so an install here changes
    /// only the NEXT session.
    #[cfg(not(test))]
    pub fn tick() {
        // Review I-1 (2026-11-26): the expiry warning runs whether or not a
        // check-in target is configured (an offline `cert load` board).
        let line_in_progress = crate::kernel::cli::console_line_in_progress();
        let input_pending = crate::kernel::cli::console_input_pending();
        expiry_watch(
            wallclock::monotonic_secs(),
            policy::console_clean(
                line_in_progress,
                input_pending,
                crate::drivers::uart::is_intercept_active(),
            ),
        );
        if configured_target().is_none() {
            return;
        }
        // Asked again for the second check-in: the first takes seconds.
        let gates = || {
            let (cli_busy, python_busy, gui_busy) = crate::kernel::cli::input_gate_state();
            policy::ConsoleGates {
                command_running: cli_busy,
                python_busy,
                python_gui: gui_busy,
                wm_window_focused: crate::kernel::wm::gui_active_window() != usize::MAX,
                line_in_progress: crate::kernel::cli::console_line_in_progress(),
                input_pending: crate::kernel::cli::console_input_pending(),
                sync_running: SYNC_RUNNING.load(Ordering::Acquire),
                safety_display_active: safety_display_active(),
                live: live_now(),
                input_idle_secs: input_idle_secs(),
            }
        };
        if provisioned().is_some() {
            let _ = scheduled_step(policy::Site::MainLoop, gates());
        }
        crate::kernel::mdm_sync::scheduled(policy::Site::MainLoop, &gates);
    }

    /// Once-per-second rate limit for the nested sites (they are called per
    /// frame / per pump).
    #[cfg(not(test))]
    fn nested_slot(last: &core::sync::atomic::AtomicU64) -> bool {
        let now = wallclock::monotonic_ms();
        let prev = last.load(Ordering::Relaxed);
        if prev != 0 && now.saturating_sub(prev) < 1000 {
            return false;
        }
        last.store(now.max(1), Ordering::Relaxed);
        true
    }

    #[cfg(not(test))]
    static GUI_IDLE_LAST_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    #[cfg(not(test))]
    static NESTED_LAST_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    /// Foreground Python / NXUI app idle point (fix round 2, review N-1,
    /// 2026-11-26): `python.rs nexusai_gui_idle_wait`, the doze every
    /// `gui.App` / `ui.App.run()` frame ends in.  A kiosk that boots into a
    /// clinical app stays inside `python run` for weeks, so the main loop —
    /// and `tick()` — never ran: no check-in, no status, no audit, until the
    /// bundle expired.  At this point no Python code is mid-execution (the
    /// app called into the kernel to wait), no engine lock is held
    /// (`ui_engine::poll` releases the table first) and the window owns the
    /// key ring, which the run leaves alone.  A run starts only when:
    ///   * no live content is on screen and the app has not declared itself
    ///     not interruptible (fix round 3, review I-A — never overridden);
    ///   * input has been idle `GUI_IDLE_SECS`;
    ///   * the measured stack below this frame holds
    ///     `cert_sync_policy::gui_stack_need` and no run of this boot latched
    ///     the site off (fix round 3, review I-B);
    ///   * this is the local console's own foreground session (review m-E):
    ///     not under an SSH intercept (an SSH-launched script calling
    ///     `_gui.idle_wait` would run the check-in inside the SSH command,
    ///     with local Ctrl-C ignored and the intercept reset by the console
    ///     poll), and not inside a nested service pump.  (`python::
    ///     foreground_gui_session_active()` is NOT required: it marks only the
    ///     CLI's GUI launchers, not a plain `python` NXUI app, which is the
    ///     kiosk case this site exists for.)
    ///
    /// Otherwise the due check-in is recorded as suspended (`cert status`,
    /// one audit row past the cap).  Core 0 only.
    #[cfg(not(test))]
    pub fn gui_idle_tick() {
        if crate::arch::aarch64::get_core_id() != 0 {
            return;
        }
        // Review I-1/I-5: the expiry watch first, independent of a check-in
        // target; the loud line only with no input pending and no intercept
        // (the console line belongs to nobody while the app runs).
        expiry_watch(
            wallclock::monotonic_secs(),
            policy::console_clean(
                false,
                crate::drivers::uart::rx_ready()
                    || crate::drivers::virtio_input::key_event_pending(),
                crate::drivers::uart::is_intercept_active(),
            ),
        );
        if crate::drivers::uart::is_intercept_active()
            || crate::kernel::svc::nested_pump_active()
            || configured_target().is_none()
            || SYNC_RUNNING.load(Ordering::Acquire)
            || !nested_slot(&GUI_IDLE_LAST_MS)
        {
            return;
        }
        let gates = || policy::ConsoleGates {
            command_running: true,
            python_busy: crate::kernel::python::interpreter_busy(),
            python_gui: true,
            wm_window_focused: false,
            // The console line belongs to nobody while the app runs (and
            // its state is borrowed by the running command: not read here).
            line_in_progress: false,
            input_pending: crate::drivers::uart::rx_ready()
                || crate::drivers::virtio_input::key_event_pending(),
            sync_running: false,
            safety_display_active: safety_display_active(),
            live: live_now(),
            input_idle_secs: input_idle_secs(),
        };
        let headroom = stack_probe::headroom();
        let max_peak = MAX_STACK_PEAK.load(Ordering::Acquire);
        let site = || policy::Site::GuiIdle {
            stack: policy::gui_stack_verdict(
                headroom,
                MAX_STACK_PEAK.load(Ordering::Acquire),
                GUI_STACK_LATCHED.load(Ordering::Acquire),
            ),
        };
        // Two check-ins with a slow service would hold the app twice as long.
        let rested = || {
            let end = BACKGROUND_END_SECS.load(Ordering::Relaxed);
            end == 0 || wallclock::monotonic_secs().saturating_sub(end) >= GUI_REST_SECS
        };
        let mut held = None;
        if rested() && provisioned().is_some() {
            held = scheduled_step(site(), gates());
        }
        if rested() {
            crate::kernel::mdm_sync::scheduled(site(), &gates);
        }
        // Say once per suspension why a due check-in cannot run here, with
        // the measured numbers.
        if held == Some(policy::DeferReason::StackHeadroom) {
            if !HEADROOM_NOTED.swap(true, Ordering::AcqRel) {
                crate::kernel::console_log::status_note(&alloc::format!(
                    "cert: scheduled check-in suspended at the GUI idle point: {} KiB stack below it, needs {} KiB",
                    headroom / 1024,
                    policy::gui_stack_need(max_peak) / 1024
                ));
            }
        } else {
            HEADROOM_NOTED.store(false, Ordering::Release);
        }
    }

    #[cfg(not(test))]
    static HEADROOM_NOTED: AtomicBool = AtomicBool::new(false);

    /// Every other nested pump (`svc::service_pump` with a non-main-loop
    /// origin): never runs a check-in, but a due one is recorded as
    /// suspended, so `cert status` (over SSH) shows it and one audit row is
    /// written past the cap (review N-1 fallback for foreground work that
    /// has no safe idle point: a non-GUI script, an inference, a Rust modal
    /// loop).  Right after a GUI-site decision the GUI site's reason stands
    /// (`cert_sync_policy::GUI_SITE_PRECEDENCE_SECS`, review m-A).
    #[cfg(not(test))]
    pub fn note_nested() {
        if crate::arch::aarch64::get_core_id() != 0 {
            return;
        }
        // Review I-1: evaluate here too; never print the loud line from a
        // nested pump (the console state is unknown there, review I-5).
        expiry_watch(wallclock::monotonic_secs(), false);
        if SYNC_RUNNING.load(Ordering::Acquire)
            || !nested_slot(&NESTED_LAST_MS)
            || configured_target().is_none()
        {
            return;
        }
        let gates = || policy::ConsoleGates {
            command_running: true,
            safety_display_active: safety_display_active(),
            live: live_now(),
            ..policy::ConsoleGates::default()
        };
        if provisioned().is_some() {
            let _ = scheduled_step(policy::Site::Nested, gates());
        }
        crate::kernel::mdm_sync::scheduled(policy::Site::Nested, &gates);
    }

    fn sync_state_text(state: SyncState) -> String {
        match state {
            SyncState::Installed(seq) => alloc::format!("installed seq {seq}"),
            SyncState::UpToDate => String::from("up to date"),
            SyncState::NotYet => String::from("no bundle yet"),
            SyncState::Refused(label) => alloc::format!("refused ({label})"),
            SyncState::Failed(label) => alloc::format!("failed ({label})"),
        }
    }

    fn write_sync_status(uart: &mut Uart) {
        let Some(target) = configured_target() else {
            uart.write_line("cert: sync not configured");
            return;
        };
        uart.write_line(&alloc::format!(
            "cert: sync host {}:{}",
            target.host,
            target.port
        ));
        if super::SCHEDULED_SYNC_REFUSED_ON_THIS_BUILD {
            uart.write_line(
                "cert: scheduled check-ins off on this build (safety-link without the bench transport); cert sync and cert load still work",
            );
        }
        let Some(track) = TRACK.try_lock() else {
            uart.write_line("cert: sync running");
            return;
        };
        let now_s = wallclock::monotonic_secs();
        match track.last {
            None => uart.write_line("cert: last sync never"),
            Some((state, at_s, wall)) => {
                let when = wall.map_or_else(
                    || alloc::format!("{}s ago", now_s.saturating_sub(at_s)),
                    iso,
                );
                uart.write_line(&alloc::format!(
                    "cert: last sync {} at {}",
                    sync_state_text(state),
                    when
                ));
            }
        }
        if let Some(since) = track.deferral.deferred_since() {
            let reason = track
                .deferral
                .reason()
                .map_or("busy", policy::DeferReason::label);
            uart.write_line(&alloc::format!(
                "cert: sync deferred since {}s ago ({reason}; audited past {}s)",
                now_s.saturating_sub(since),
                policy::DEFERRAL_CAP_SECS
            ));
        }
        match track.schedule.next_due() {
            None => uart.write_line("cert: next sync when the network has an address"),
            Some(at) => uart.write_line(&alloc::format!(
                "cert: next sync in {}s",
                at.saturating_sub(now_s)
            )),
        }
        drop(track);
        #[cfg(not(test))]
        {
            let max_peak = MAX_STACK_PEAK.load(Ordering::Acquire);
            if let Some(Some(sample)) = LAST_STACK.try_lock().map(|last| *last) {
                uart.write_line(&alloc::format!(
                    "cert: last scheduled check-in at {}: stack peak {} KiB of {} KiB headroom (max peak {} KiB, gui-idle needs {} KiB)",
                    sample.site,
                    sample.peak / 1024,
                    sample.headroom / 1024,
                    max_peak / 1024,
                    policy::gui_stack_need(max_peak) / 1024
                ));
            }
            if GUI_STACK_LATCHED.load(Ordering::Acquire) {
                uart.write_line(
                    "cert: gui-idle check-ins off until reboot (a run used over 75 % of its stack)",
                );
            }
        }
    }

    fn boot_inner() -> Result<Summary, LoadError> {
        let file = read_bounded(BUNDLE_PATH)?;
        let stored = stored_state()?;
        let previous_seq = stored
            .seq
            .checked_sub(1)
            .ok_or(LoadError::Refused(Refusal::Rollback))?;
        let now = wallclock::now_unix_secs();
        let verified = verify_file(
            &file,
            &State {
                seq: previous_seq,
                revokes_below: stored.revokes_below,
                // Re-validating the ACTIVE file, not accepting a new one: the
                // downgrade guard is for acceptance.  A torn install can leave
                // an older-version file active under a raised stored minimum.
                min_version: Version::V1,
            },
            now,
        )?;
        if verified.parsed.body.seq != stored.seq {
            return Err(LoadError::Refused(Refusal::Rollback));
        }
        let result = summary(&verified);
        let state = State {
            seq: stored.seq,
            revokes_below: stored.revokes_below.max(verified.next_state.revokes_below),
            min_version: stored.min_version.max(verified.next_state.min_version),
        };
        let issued_at = verified.parsed.body.issued_at;
        let zt_policy = zt_policy_of(&file);
        install(file, state, None, true)?;
        install_zt(zt_policy);
        if let Some(floor) = next_floor(issued_at, now) {
            wallclock::raise_floor(floor);
        }
        // Covers a renewal whose overlay write failed, or a bundle installed
        // by an image that had no board serial yet, and makes the signed
        // entry win over a tampered overlay file.
        adopt_identity(true);
        Ok(result)
    }

    /// Boot: the persisted renewed identity certificate, before any TLS
    /// listener starts (main.rs: `device_identity::init` -> this ->
    /// listener inits).  Independent of bundle provisioning: the overlay is
    /// key-bound, and a fresh image simply has none.
    fn restore_identity(uart: &mut Uart) {
        use crate::kernel::device_identity::{self, RestoreOutcome};
        // Final review m-8: a serial-less image never restores an overlay.
        match device_identity::restore_renewed(branding::CERT_BOARD_SERIAL) {
            RestoreOutcome::Restored { not_after } => uart.write_line(&alloc::format!(
                "tls-identity: renewed certificate restored, valid until {}",
                iso(not_after)
            )),
            RestoreOutcome::Ignored(label) => uart.write_line(&alloc::format!(
                "tls-identity: stored renewed certificate ignored ({label}), provisioned certificate served"
            )),
            RestoreOutcome::Absent | RestoreOutcome::NotReady => {}
        }
    }

    fn iso(seconds: u64) -> String {
        let encoded = wallclock::iso8601_utc(seconds);
        String::from(core::str::from_utf8(&encoded).unwrap_or("0000-00-00T00:00:00Z"))
    }

    pub fn boot_restore(uart: &mut Uart) {
        // Check-in destination first, so the allow-list + pin exist before
        // the first scheduled attempt (which waits for an address anyway).
        #[cfg(not(test))]
        register_sync_destination(uart);
        restore_identity(uart);
        // 2026-12-01: the operator's local narrowing layer (revoke / drop
        // scope) before the bundle layer and before any mTLS listener starts.
        if let Err(error) = crate::kernel::zt_bundle::load_restrictions() {
            uart.write_line(&alloc::format!(
                "cert: {error}; mTLS listeners refuse every client while a bundle policy is active, until the file is repaired or reset"
            ));
        }
        if provisioned().is_none() {
            clear_active();
            uart.write_line(NOT_PROVISIONED_LINE);
            return;
        }
        write_lab_root_warning(uart);
        match fs::stat_path(BUNDLE_PATH) {
            Err(FsError::NotFound) => {
                clear_active();
                uart.write_line("cert: no bundle");
                return;
            }
            Err(_) => {
                clear_active();
                audit(AuditResult::Denied, "read");
                uart.write_line("cert: stored bundle refused (read)");
                return;
            }
            Ok(_) => {}
        }

        match boot_inner() {
            Ok(result) => {
                audit(AuditResult::Success, "boot-loaded");
                uart.write_line(&alloc::format!(
                    "cert: bundle seq {}, {} recipients, valid until {}",
                    result.seq,
                    result.recipients,
                    iso(result.not_after)
                ));
            }
            Err(error) => {
                clear_active();
                audit(AuditResult::Denied, error.label());
                uart.write_line(&alloc::format!(
                    "cert: stored bundle refused ({})",
                    error.label()
                ));
                // Final review I2 (2026-12-01): a stored bundle that is only
                // past its not_after still carries the mTLS client policy,
                // which gets the 7-day grace (`zt_policy::grace`) — the
                // running board keeps it through not_after, and a reboot
                // inside the grace must not turn that into deny-all.
                if matches!(error, LoadError::Refused(Refusal::Expired)) {
                    if let Some(policy) = expired_zt_policy() {
                        install_zt(Some(policy));
                        uart.write_line(
                            "cert: expired bundle's client policy kept for the grace period",
                        );
                    }
                }
            }
        }
    }

    /// The client policy of the stored bundle when its ONLY fault is expiry:
    /// re-verified as of one second before its own not_after (signature,
    /// signer validity, seq vs the stored state all still checked).
    fn expired_zt_policy() -> Option<(crate::kernel::zt_policy::BundlePolicy, u64)> {
        let file = read_bounded(BUNDLE_PATH).ok()?;
        let stored = stored_state().ok()?;
        let not_after = parse(&file).ok()?.body.not_after;
        let verified = verify_file(
            &file,
            &State {
                seq: stored.seq.checked_sub(1)?,
                revokes_below: stored.revokes_below,
                min_version: Version::V1,
            },
            Some(not_after.checked_sub(1)?),
        )
        .ok()?;
        if verified.parsed.body.seq != stored.seq {
            return None;
        }
        zt_policy_of(&file)
    }

    struct Status {
        origin: Option<Origin>,
        summary: Summary,
        tenant: [u8; 16],
        group: [u8; 16],
        recipients: Vec<Recipient>,
        /// SHA-256 of each issuing-CA certificate (final review m-10).
        cas: Vec<[u8; 32]>,
        /// Revoked serials, the first `STATUS_REVOKED_MAX` of them.
        revoked: Vec<Vec<u8>>,
        revoked_total: usize,
    }

    /// `cert status` output bounds (final review m-10, 2026-11-26): a bundle
    /// may list up to 65 535 revoked serials of up to 255 bytes; the console
    /// shows the count, the first 8 and at most 20 bytes of each.
    const STATUS_REVOKED_MAX: usize = 8;
    const STATUS_SERIAL_BYTES: usize = 20;

    fn status() -> Option<Status> {
        promote_pending();
        let active = ACTIVE.try_lock()?;
        let active = active.as_ref()?;
        let parsed = parse(&active.file).ok()?;
        Some(Status {
            origin: active.origin,
            summary: Summary {
                seq: active.state.seq,
                recipients: parsed.body.recipients().count(),
                not_after: parsed.body.not_after,
                issued_at: parsed.body.issued_at,
                persisted: active.persisted,
            },
            tenant: *parsed.body.tenant,
            group: *parsed.body.group,
            recipients: parsed
                .body
                .recipients()
                .map(|recipient| Recipient {
                    name: String::from(recipient.name),
                    kind: recipient.kind,
                    cert_der: recipient.der.to_vec(),
                })
                .collect(),
            cas: parsed.body.ca().map(crypto::sha256).collect(),
            revoked: parsed
                .body
                .revoked()
                .take(STATUS_REVOKED_MAX)
                .map(<[u8]>::to_vec)
                .collect(),
            revoked_total: parsed.body.revoked().count(),
        })
    }

    fn hex_prefix(bytes: &[u8]) -> String {
        let mut text = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(text, "{byte:02x}");
        }
        text
    }

    /// Identity lines (Plan D Task 3): which certificate is served for the
    /// provisioned key, its notAfter, and whether renewal is possible.
    fn write_identity_status(uart: &mut Uart) {
        use crate::kernel::device_identity;
        match device_identity::served_identity() {
            Some((source, Some(not_after))) => uart.write_line(&alloc::format!(
                "cert: identity {}, valid until {}",
                source.label(),
                iso(not_after)
            )),
            Some((source, None)) => uart.write_line(&alloc::format!(
                "cert: identity {}, validity unreadable",
                source.label()
            )),
            None => uart.write_line(&alloc::format!(
                "cert: identity not ready ({})",
                device_identity::status().label()
            )),
        }
        match branding::CERT_BOARD_SERIAL {
            Some(serial) => uart.write_line(&alloc::format!(
                "cert: identity renewal for board serial {serial}"
            )),
            None => uart.write_line("cert: identity renewal off (no board serial provisioned)"),
        }
        if RENEWAL_WAITS_FOR_CLOCK.load(Ordering::Acquire) {
            uart.write_line(
                "cert: identity renewal waiting for the clock (the bundle holds a newer certificate; it is adopted at the first check-in after the time is set)",
            );
        }
    }

    fn write_status(uart: &mut Uart) {
        if provisioned().is_none() {
            uart.write_line(NOT_PROVISIONED_LINE);
            return;
        }
        write_lab_root_warning(uart);
        write_sync_status(uart);
        write_identity_status(uart);
        // Final review I-1: a torn state/bundle pair is shown, with how it
        // heals (the next check-in or `cert load` of that seq).
        if let Ok((_, true)) = acceptance_state() {
            if let Ok(stored) = state_for_load() {
                uart.write_line(&alloc::format!(
                    "cert: stored state seq {} has no matching active bundle (a write was interrupted); the next check-in, or cert load of seq {}, restores it",
                    stored.seq,
                    stored.seq
                ));
            }
        }
        let Some(status) = status() else {
            uart.write_line("cert: no bundle");
            return;
        };
        uart.write_line(&alloc::format!(
            "cert: bundle seq {}, tenant {}, group {}",
            status.summary.seq,
            hex_prefix(&status.tenant[..4]),
            hex_prefix(&status.group[..4])
        ));
        // Own line: the Plan A QEMU gate anchors the line above at `$`.
        uart.write_line(match status.origin {
            None => "cert: bundle source stored (restored at boot)",
            Some(Origin::File) => "cert: bundle source file (cert load)",
            Some(Origin::Sync) => "cert: bundle source sync",
        });
        // N-1 (2026-11-26).
        if !status.summary.persisted {
            uart.write_line(&alloc::format!(
                "cert: active bundle seq {} is NOT persisted (the bundle file write failed, e.g. a full volume); it is enforced now, retried at every check-in, and a reboot before that refuses the stored bundle until a check-in or cert load stores seq {}",
                status.summary.seq,
                status.summary.seq
            ));
        }
        let now = wallclock::now_unix_secs();
        let validity = match now {
            None => "clock unset",
            Some(now) if now < status.summary.not_after => "valid now",
            Some(_) => "expired",
        };
        uart.write_line(&alloc::format!(
            "cert: valid until {} ({})",
            iso(status.summary.not_after),
            validity
        ));
        // Owner decision 3 (2026-11-26): days left and the hold reason.
        if let Ok(Some(view)) = expiry_inputs() {
            if let Some(line) = policy::expiry_line(view.level, view.now, view.not_after, view.hold)
            {
                uart.write_line(&line);
            }
        }
        for recipient in status.recipients {
            let kind = match recipient.kind {
                Kind::Workstation => "workstation",
                Kind::Recovery => "recovery",
            };
            let fingerprint = crypto::sha256(&recipient.cert_der);
            uart.write_line(&alloc::format!(
                "cert: recipient {} {} sha256:{}",
                recipient.name,
                kind,
                hex_prefix(&fingerprint[..8])
            ));
        }
        // Spec call 2 / final review m-10: the trust the bundle carries
        // besides recipients — issuing CAs and revoked serials.
        for fingerprint in &status.cas {
            uart.write_line(&alloc::format!(
                "cert: issuing ca sha256:{}",
                hex_prefix(&fingerprint[..8])
            ));
        }
        uart.write_line(&alloc::format!(
            "cert: revoked serials {}",
            status.revoked_total
        ));
        for serial in &status.revoked {
            let shown = &serial[..serial.len().min(STATUS_SERIAL_BYTES)];
            let more = if serial.len() > STATUS_SERIAL_BYTES {
                "..."
            } else {
                ""
            };
            uart.write_line(&alloc::format!(
                "cert: revoked serial {}{more}",
                hex_prefix(shown)
            ));
        }
        if status.revoked_total > status.revoked.len() {
            uart.write_line(&alloc::format!(
                "cert: revoked serials: {} more not shown",
                status.revoked_total - status.revoked.len()
            ));
        }
    }

    /// Final review m-2: may this caller add or remove a server pin for
    /// `host`?  Refused (and audited `server-pin-sync-host:local-console-only`)
    /// when `host` is the configured check-in host and the caller is not the
    /// local console, or runs at agent origin.  `server-pin` (cli.rs) and the
    /// Python admin FFI (python.rs, never the local console) ask here.
    pub fn sync_pin_change_allowed(host: &str, local_console: bool) -> bool {
        let agent = crate::kernel::python::script_origin_is_agent();
        if policy::sync_pin_change_allowed(host, branding::CERT_SYNC_HOST, local_console, agent) {
            return true;
        }
        audit(
            AuditResult::Denied,
            "server-pin-sync-host:local-console-only",
        );
        false
    }

    fn refuse_console(uart: &mut Uart, label: &str) {
        audit(AuditResult::Denied, label);
        uart.write_line(&alloc::format!("cert: refused ({label})"));
    }

    const USAGE: &str = "cert: usage cert status | cert load <path> | cert sync";

    fn cli_sync(uart: &mut Uart) {
        uart.write_line(&sync_reply_line(&sync_now()));
    }

    /// The `cert sync` console line.  Refusals — the acceptance path's AND
    /// the service's (403 / 400, Plan D Task 4 e2e: a deactivated board read
    /// "sync failed (server-refused-403)" while its audit row said
    /// `sync-refused:server-refused-403`) — say "refused", like the row.
    pub fn sync_reply_line(result: &Result<SyncResult, SyncError>) -> String {
        match result {
            Ok(SyncResult::Installed(result)) => alloc::format!(
                "cert: sync installed bundle seq {} ({} recipients){}",
                result.seq,
                result.recipients,
                if result.persisted {
                    ""
                } else {
                    ", active but NOT persisted (bundle file write failed)"
                }
            ),
            Ok(SyncResult::UpToDate) => String::from("cert: sync up to date"),
            Ok(SyncResult::NotYet) => String::from("cert: sync no bundle on the service yet"),
            Err(SyncError::NotConfigured) => String::from("cert: sync not configured"),
            Err(error) => match error.state() {
                SyncState::Refused(label) => {
                    alloc::format!("cert: sync refused ({label}), stored bundle kept")
                }
                _ => alloc::format!("cert: sync failed ({}), stored bundle kept", error.label()),
            },
        }
    }

    pub fn handle_cli(args: &[u8], uart: &mut Uart, local_console: bool) {
        let args = trim(args);
        let (verb, rest) = split_once(args);
        if verb == b"status" || verb.is_empty() {
            if rest.is_empty() {
                write_status(uart);
            } else {
                uart.write_line(USAGE);
            }
            return;
        }
        if verb == b"sync" {
            if !rest.is_empty() {
                uart.write_line(USAGE);
                return;
            }
            // Same gate as `cert load`: it changes the trust bundle.
            if !local_console || crate::kernel::python::script_origin_is_agent() {
                refuse_console(uart, "local-console-only");
                return;
            }
            cli_sync(uart);
            return;
        }
        if verb != b"load" || rest.is_empty() || rest.iter().any(u8::is_ascii_whitespace) {
            uart.write_line(USAGE);
            return;
        }
        if !local_console || crate::kernel::python::script_origin_is_agent() {
            refuse_console(uart, "local-console-only");
            return;
        }
        let Ok(path) = core::str::from_utf8(rest) else {
            refuse_console(uart, "read");
            return;
        };
        match load_file(path) {
            Ok(result) => uart.write_line(&alloc::format!(
                "cert: loaded bundle seq {} ({} recipients){}",
                result.seq,
                result.recipients,
                if result.persisted {
                    ""
                } else {
                    ", active but NOT persisted (bundle file write failed)"
                }
            )),
            Err(error) => uart.write_line(&alloc::format!("cert: refused ({})", error.label())),
        }
    }

    fn trim(mut bytes: &[u8]) -> &[u8] {
        while bytes.first().is_some_and(u8::is_ascii_whitespace) {
            bytes = &bytes[1..];
        }
        while bytes.last().is_some_and(u8::is_ascii_whitespace) {
            bytes = &bytes[..bytes.len() - 1];
        }
        bytes
    }

    fn split_once(bytes: &[u8]) -> (&[u8], &[u8]) {
        let Some(split) = bytes.iter().position(u8::is_ascii_whitespace) else {
            return (bytes, &[]);
        };
        (&bytes[..split], trim(&bytes[split..]))
    }
}

pub use service::{
    accept_bytes, boot_restore, bundle_valid_now, cancelled_fetch_error, configured_target,
    expiry_window_notice, handle_cli, identity_for, issuing_cas, load_file, recipients,
    revoked_serials, sync_now, sync_pin_change_allowed, sync_reply_line, sync_via, FetchError,
    HttpReply, LoadError, Origin, Recipient, Summary, SyncError, SyncResult, SyncTarget, Trigger,
    SYNC_RESPONSE_CAP,
};
#[cfg(not(test))]
pub use service::{
    exchange, gui_idle_tick, has_address, identity_ready, in_background, note_nested,
    reassert_sync_destination, tick, Ask, SyncGuard, OPERATOR_BUDGET_MS, SCHEDULED_BUDGET_MS,
};
#[cfg(test)]
pub use service::{
    hold_acceptance_for_test, hold_active_for_test, hold_pending_for_test, next_sync_due_for_test,
    reset_sync_for_test, run_sync_for_test, stored_latch,
};
