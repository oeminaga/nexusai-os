//! OTA-5b — pure required-mask composition, split out of `ota_probation.rs`
//! so it is host-testable the same way `ota_health.rs` is: zero `crate::`
//! imports, `core`-only, no allocation, no I/O. `ota_probation.rs` is the
//! only caller; this file exists purely so `required_mask()` can be
//! exercised directly under different Cargo feature combinations in
//! `tests/kernel_unit_tests.rs` without dragging in the rest of the glue
//! layer (which calls into `fs`/`supervisor`/`svc`/`sshd`/`block_dev` and
//! cannot compile for the host target).
//!
//! # Which criteria are required (C1, final whole-branch review, 2026-10-10)
//!
//! A criterion belongs in the required mask only if this boot can actually
//! satisfy it. Requiring a bit that no code path on this build can ever
//! report present means probation can never confirm: every probationary
//! boot hits the deadline and rolls back a healthy image. Before this fix
//! that happened on every default build, with no operator present, because
//! three capability-backed bits were required unconditionally.
//! `ota_health::REQUIRED_MASK_ALWAYS` (FS persistent, OTA state persisted,
//! supervisor clean, service pump live, audit ready) is always required.
//! Each capability-backed bit is added only when its capability is compiled
//! in and expected to come up:
//!
//! - `WATCHDOG_ARMED` requires `hw-watchdog` and not `fault-halt-debug`.
//!   `fault::arm_watchdog` arms nothing on any other build, so
//!   `fault::watchdog_armed()` stays false. That covers every Orange Pi 5B
//!   image target and plain QEMU, since `SKELETON_WDT ?= 0` and the
//!   watchdog has been opt-in since the 2026-10-02 5B reboot loop.
//! - `NET_DRIVER_UP` requires a NIC driver that `main.rs` actually probes.
//!   That is virtio-net on non-RK3588 builds, or `net-gmac-rk3588` on
//!   RK3588. An RK3588 build without the GMAC feature skips the probe and
//!   hard-codes `net_up = false`. The criterion tracks driver PROBE success,
//!   not a DHCP lease, so an unplugged cable still cannot roll back a good
//!   image.
//! - `SSHD_LISTENING` requires a NIC driver (sshd is only started when the
//!   probe succeeds) and the SSH transport policy being ready at probation
//!   start (`ssh::transport_policy_ready()`, the same predicate
//!   `sshd::init()` uses to open or gate port 22). A device with no usable
//!   SSH key provisioned keeps its listener gated by design, so requiring
//!   the bit there would roll back every OTA on that device. This is the
//!   one runtime input; the caller passes it in.
//! - `MEDICAL_LISTENERS_BOUND` requires a NIC driver (the three listeners
//!   bind inside `main.rs`'s `if net_up` block) and one of the features
//!   that gate them (`mllpd`/`dicom_scp`/`ieee11073d`, the OTA-5b brief's
//!   report-site list). `fhir-r4`/`smart-on-fhir` are deliberately excluded:
//!   the FHIR HTTPS routes have no dedicated report call site, and
//!   `ota_health.rs`'s own doc comment calls the criterion "medical
//!   listeners bound", not "every medical feature initialized". Requiring
//!   the bit with no path to satisfy it would wedge probation on an
//!   `fhir-r4`-only build.
//!
//! A bit left out of the mask is still reported and still shown by
//! `ota probation`. It just does not gate confirm.

// `super::` rather than `crate::kernel::` so this file resolves identically
// whether it's compiled in place (module path `crate::kernel::
// ota_required_mask`, `super` = `crate::kernel`) or `#[path]`-included at
// the host test crate's root next to a sibling `mod ota_health` (`super`
// = the test crate root, where `ota_health` is declared the same way).
use super::ota_health::{self, Criterion};

/// `fault::watchdog_armed()` can only become true on this build.
pub const WATCHDOG_BUILT: bool = cfg!(all(
    feature = "hw-watchdog",
    not(feature = "fault-halt-debug")
));

/// `main.rs` probes a NIC driver on this build (see the module doc).
pub const NIC_DRIVER_BUILT: bool = cfg!(any(
    not(feature = "soc-rk3588"),
    feature = "net-gmac-rk3588"
));

/// At least one listener the `MEDICAL_LISTENERS_BOUND` report covers is
/// compiled in.
pub const MEDICAL_LISTENERS_BUILT: bool = cfg!(any(
    feature = "medical-device",
    feature = "mllp",
    feature = "dicom",
    feature = "ieee-11073"
));

/// Everything `compose` needs, so the composition rule itself can be
/// host-tested over every combination independent of the features the test
/// crate happens to be built with.
// Four independent yes/no capability facts — a truth-table input, not a
// state machine that bools are hiding; an enum per field would only add
// ceremony to the host tests' exhaustive 16-way sweep.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct MaskProfile {
    pub watchdog_built: bool,
    pub nic_driver_built: bool,
    /// Runtime: `ssh::transport_policy_ready()` at probation start.
    pub sshd_listener_expected: bool,
    pub medical_listeners_built: bool,
}

/// The pure composition rule (module doc). `const` so it is total and
/// trivially side-effect free.
#[must_use]
pub const fn compose(profile: MaskProfile) -> Criterion {
    let mut mask = ota_health::REQUIRED_MASK_ALWAYS;
    if profile.watchdog_built {
        mask = mask.union(Criterion::WATCHDOG_ARMED);
    }
    if profile.nic_driver_built {
        mask = mask.union(Criterion::NET_DRIVER_UP);
        if profile.sshd_listener_expected {
            mask = mask.union(Criterion::SSHD_LISTENING);
        }
        if profile.medical_listeners_built {
            mask = mask.union(Criterion::MEDICAL_LISTENERS_BOUND);
        }
    }
    mask
}

/// This build's profile, with the one runtime input supplied by the caller.
#[must_use]
pub const fn build_profile(sshd_listener_expected: bool) -> MaskProfile {
    MaskProfile {
        watchdog_built: WATCHDOG_BUILT,
        nic_driver_built: NIC_DRIVER_BUILT,
        sshd_listener_expected,
        medical_listeners_built: MEDICAL_LISTENERS_BUILT,
    }
}

/// The live required mask for this build. `sshd_listener_expected` is
/// `ssh::transport_policy_ready()` sampled by `ota_probation::start()`.
#[must_use]
pub const fn required_mask(sshd_listener_expected: bool) -> Criterion {
    compose(build_profile(sshd_listener_expected))
}
