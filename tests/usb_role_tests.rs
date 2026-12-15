//! Host tests for `src/kernel/usb_role.rs` (2026-11-16, USB MTP board
//! transport plan 3 Task 1): the Type-C role / VBUS state machine.  A wrong
//! answer here is 5 V driven into a PC's USB port.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/usb_role.rs"]
mod usb_role;

use usb_role::*;

const CCS: [Cc; 7] = [
    Cc::Absent,
    Cc::ReadError,
    Cc::Busy,
    Cc::Open,
    Cc::SourceFound,
    Cc::SinkFound,
    Cc::Audio,
];

fn inp(cc: Cc, vbus_present: bool, sharing_enabled: bool) -> Input {
    Input {
        cc,
        vbus_present,
        sharing_enabled,
        host_silent: false,
    }
}

fn silent(cc: Cc, vbus_present: bool, sharing_enabled: bool) -> Input {
    Input {
        host_silent: true,
        ..inp(cc, vbus_present, sharing_enabled)
    }
}

// ── Host on the partner's VBUS (2026-12-07) ─────────────────────────────────

#[test]
fn silent_source_partner_becomes_sink_host_without_vbus() {
    for sharing in [false, true] {
        let mut m = RoleMachine::new();
        let _ = m.step(inp(Cc::SinkFound, true, sharing));
        let acts = m.step(silent(Cc::SinkFound, true, sharing));
        assert_eq!(m.role(), Role::SinkHost);
        assert!(!m.vbus());
        assert!(!acts.contains(&Act::VbusOn));
        assert_eq!(acts.last(), Some(&Act::StartHost));
        if sharing {
            assert_eq!(acts.first(), Some(&Act::StopGadget));
        }
    }
}

#[test]
fn sink_host_needs_the_partners_vbus() {
    let mut m = RoleMachine::new();
    let _ = m.step(silent(Cc::SinkFound, false, true));
    assert_eq!(m.role(), Role::Device);
}

#[test]
fn sink_host_is_kept_then_released_on_unplug() {
    let mut m = RoleMachine::new();
    let _ = m.step(silent(Cc::SinkFound, true, true));
    assert_eq!(m.role(), Role::SinkHost);
    // The gadget is gone, so `host_silent` is no longer measured: stay.
    assert!(m.step(inp(Cc::SinkFound, true, true)).is_empty());
    assert_eq!(m.role(), Role::SinkHost);
    // Unplugged: CC open keeps the controller for the shared Type-A socket.
    let acts = m.step(inp(Cc::Open, false, true));
    assert!(acts.is_empty());
    assert_eq!(m.role(), Role::SocketHost);
    assert!(!m.vbus());
    // A reading that needs no host gives it back.
    assert_eq!(m.step(inp(Cc::Audio, false, true)), [Act::ReleaseHost]);
    assert_eq!(m.role(), Role::Idle);
}

#[test]
fn sink_host_to_host_releases_before_powering() {
    let mut m = RoleMachine::new();
    let _ = m.step(silent(Cc::SinkFound, true, false));
    let _ = m.step(inp(Cc::SourceFound, false, false));
    let acts = m.step(inp(Cc::SourceFound, false, false));
    assert_eq!(acts, [Act::ReleaseHost, Act::VbusOn, Act::StartHost]);
    assert_eq!(m.role(), Role::Host);
}

/// Drive a fresh machine into `role` through legal inputs.
fn machine_in(role: Role) -> RoleMachine {
    let mut m = RoleMachine::new();
    match role {
        Role::Idle => {}
        Role::Fallback => {
            m.step(inp(Cc::Absent, false, false));
            m.step(inp(Cc::Absent, false, false));
        }
        Role::Host => {
            m.step(inp(Cc::SourceFound, false, false));
            m.step(inp(Cc::SourceFound, false, false));
        }
        Role::Device => {
            m.step(inp(Cc::SinkFound, false, true));
        }
        Role::Blocked => {
            m.step(inp(Cc::SourceFound, true, false));
        }
        Role::Degraded => {
            for _ in 0..DEGRADE_AFTER {
                m.step(inp(Cc::ReadError, false, false));
            }
        }
        Role::SinkHost => {
            m.step(silent(Cc::SinkFound, true, false));
        }
        Role::SocketHost => {
            m.step(inp(Cc::Open, false, false));
        }
    }
    assert_eq!(m.role(), role, "setup failed for {}", role.label());
    m
}

const ROLES: [Role; 8] = [
    Role::SocketHost,
    Role::SinkHost,
    Role::Fallback,
    Role::Idle,
    Role::Host,
    Role::Device,
    Role::Blocked,
    Role::Degraded,
];

#[test]
fn vbus_present_blocks_host_from_unpowered() {
    for prior in [Role::Idle, Role::Device, Role::Blocked] {
        let mut m = machine_in(prior);
        let a1 = m.step(inp(Cc::SourceFound, true, true));
        let a2 = m.step(inp(Cc::SourceFound, true, true));
        assert_eq!(m.role(), Role::Blocked, "prior {}", prior.label());
        assert!(!m.vbus());
        assert!(!a1.contains(&Act::VbusOn) && !a2.contains(&Act::VbusOn));
    }
}

#[test]
fn own_vbus_keeps_host() {
    for prior in [Role::Host, Role::Fallback] {
        let mut m = machine_in(prior);
        for _ in 0..5 {
            assert!(m.step(inp(Cc::SourceFound, true, true)).is_empty());
            assert_eq!(m.role(), prior);
            assert!(m.vbus());
        }
    }
}

/// Replay every 4-input sequence against a simulated VBUS line.
#[test]
fn action_stream_replay_is_safe() {
    let mut alpha = alloc::vec::Vec::new();
    for cc in CCS {
        for vp in [false, true] {
            for sh in [false, true] {
                alpha.push(inp(cc, vp, sh));
            }
        }
    }
    let n = alpha.len();
    for code in 0..n.pow(4) {
        let mut m = RoleMachine::new();
        let mut line = false;
        let mut prev: Option<Input> = None; // previous non-Busy input
        let mut c = code;
        for _ in 0..4 {
            let i = alpha[c % n];
            c /= n;
            let acts = m.step(i);
            if let Some(vo) = acts.iter().position(|a| *a == Act::VbusOff) {
                for a in &acts[..vo] {
                    assert!(!matches!(
                        a,
                        Act::ReleaseHost | Act::StartGadget | Act::StartHost
                    ));
                }
            }
            if let Some(on) = acts.iter().position(|a| *a == Act::VbusOn) {
                // Absent = no controller, so vbus_present carries no information.
                assert!(
                    !i.vbus_present || i.cc == Cc::Absent,
                    "VbusOn with VBUS present: {i:?}"
                );
                let p = prev.expect("VbusOn on first decision");
                assert!(
                    // Absent (no controller) has no VBUSOK to read: its decision
                    // ignores vbus_present.
                    p.cc == i.cc && (p.cc == Cc::Absent || !p.vbus_present),
                    "VbusOn without confirmation: {p:?} -> {i:?}"
                );
                // old role is stopped before the new one is powered
                for a in &acts[on..] {
                    assert!(!matches!(a, Act::StopGadget | Act::VbusOff));
                }
            }
            for a in &acts {
                match a {
                    Act::VbusOn => line = true,
                    Act::VbusOff => line = false,
                    _ => {}
                }
            }
            assert_eq!(line, m.vbus(), "line/vbus mismatch after {i:?}");
            if i.cc != Cc::Busy {
                prev = Some(i);
            }
        }
    }
}

#[test]
fn vbus_off_precedes_role_change() {
    let mut m = machine_in(Role::Host);
    let a = m.step(inp(Cc::SinkFound, false, true));
    assert_eq!(a, [Act::VbusOff, Act::ReleaseHost, Act::StartGadget]);
    assert_eq!(m.role(), Role::Device);
    assert!(!m.vbus());
}

#[test]
fn vbus_on_needs_two_ticks() {
    let mut m = RoleMachine::new();
    assert!(m.step(inp(Cc::SourceFound, false, false)).is_empty());
    assert_eq!(m.role(), Role::Idle);
    assert!(!m.vbus());
    assert_eq!(
        m.step(inp(Cc::SourceFound, false, false)),
        [Act::VbusOn, Act::StartHost]
    );
    assert_eq!(m.role(), Role::Host);
    assert!(m.vbus());
}

#[test]
fn vbus_on_confirmation_is_consecutive() {
    let mut m = RoleMachine::new();
    assert!(m.step(inp(Cc::SourceFound, false, false)).is_empty());
    m.step(inp(Cc::Open, false, false));
    assert!(m.step(inp(Cc::SourceFound, false, false)).is_empty());
    assert!(!m.vbus());
}

#[test]
fn device_to_host_waits_whole_transition() {
    let mut m = machine_in(Role::Device);
    assert!(m.step(inp(Cc::SourceFound, false, true)).is_empty());
    assert_eq!(m.role(), Role::Device);
    assert_eq!(
        m.step(inp(Cc::SourceFound, false, true)),
        [Act::StopGadget, Act::VbusOn, Act::StartHost]
    );
}

#[test]
fn fallback_to_host_emits_nothing() {
    let mut m = machine_in(Role::Fallback);
    assert!(m.step(inp(Cc::SourceFound, false, false)).is_empty());
    assert!(m.step(inp(Cc::SourceFound, false, false)).is_empty());
    assert_eq!(m.role(), Role::Host);
    assert!(m.vbus());
}

#[test]
fn off_is_immediate() {
    let mut m = machine_in(Role::Host);
    assert_eq!(m.step(inp(Cc::Open, false, false)), [Act::VbusOff]);
    assert_eq!(m.role(), Role::SocketHost);
    assert!(!m.vbus());
}

#[test]
fn sink_with_sharing_disabled_is_idle() {
    let mut m = RoleMachine::new();
    assert!(m.step(inp(Cc::SinkFound, false, false)).is_empty());
    assert_eq!(m.role(), Role::Idle);
}

#[test]
fn sharing_disabled_while_device_stops_gadget() {
    let mut m = machine_in(Role::Device);
    assert_eq!(m.step(inp(Cc::SinkFound, false, false)), [Act::StopGadget]);
    assert_eq!(m.role(), Role::Idle);
}

#[test]
fn fallback_only_before_first_read() {
    let mut m = RoleMachine::new();
    m.step(inp(Cc::Absent, false, false));
    m.step(inp(Cc::Absent, false, false));
    assert_eq!(m.role(), Role::Fallback);
    assert!(m.vbus());

    let mut m = RoleMachine::new();
    m.step(inp(Cc::Open, false, false));
    for _ in 0..DEGRADE_AFTER {
        m.step(inp(Cc::Absent, false, false));
        assert_ne!(m.role(), Role::Fallback);
    }
    assert_eq!(m.role(), Role::Degraded);
    assert!(!m.vbus());
}

#[test]
fn read_error_in_device_never_powers() {
    let mut m = machine_in(Role::Device);
    for _ in 0..DEGRADE_AFTER {
        m.step(inp(Cc::ReadError, false, true));
        assert!(!m.vbus());
    }
    assert_eq!(m.role(), Role::Degraded);
}

#[test]
fn degraded_from_host_cuts_vbus_and_is_terminal() {
    let mut m = machine_in(Role::Host);
    let mut all = alloc::vec::Vec::new();
    for _ in 0..DEGRADE_AFTER {
        all.extend(m.step(inp(Cc::ReadError, false, false)));
    }
    assert_eq!(all, [Act::VbusOff, Act::ReleaseHost]);
    assert_eq!(m.role(), Role::Degraded);
    for cc in CCS {
        assert!(m.step(inp(cc, false, true)).is_empty());
        assert!(m.step(inp(cc, false, true)).is_empty());
        assert_eq!(m.role(), Role::Degraded);
        assert!(!m.vbus());
    }
}

#[test]
fn busy_is_not_an_error() {
    let mut m = machine_in(Role::Device);
    for _ in 0..20 {
        assert!(m.step(inp(Cc::Busy, false, true)).is_empty());
    }
    assert_eq!(m.errors(), 0);
    assert_eq!(m.role(), Role::Device);
}

#[test]
fn good_read_resets_error_count() {
    let mut m = RoleMachine::new();
    for _ in 0..(DEGRADE_AFTER - 1) {
        m.step(inp(Cc::ReadError, false, false));
    }
    assert_eq!(m.errors(), DEGRADE_AFTER - 1);
    m.step(inp(Cc::Open, false, false));
    assert_eq!(m.errors(), 0);
    assert_eq!(m.role(), Role::SocketHost);
}

#[test]
fn labels() {
    let l: alloc::vec::Vec<_> = ROLES.iter().map(|r| r.label()).collect();
    assert_eq!(
        l,
        [
            "socket-host",
            "sink-host",
            "fallback",
            "idle",
            "host",
            "device",
            "blocked",
            "degraded"
        ]
    );
}

// ── VBUS-off safety tick (2026-11-16 final-review Important 2) ──────────────

#[test]
fn safety_cut_only_from_host_on_a_decided_non_source_reading() {
    for role in ROLES {
        for cc in CCS {
            let want = role == Role::Host && matches!(cc, Cc::Open | Cc::SinkFound | Cc::Audio);
            assert_eq!(safety_cut(role, cc), want, "{} / {cc:?}", role.label());
        }
    }
}

#[test]
fn safety_cut_never_in_fallback() {
    // Fallback = no controller: the safety tick has no reading to act on.
    for cc in CCS {
        assert!(!safety_cut(Role::Fallback, cc), "{cc:?}");
    }
}

#[test]
fn safety_cut_agrees_with_the_machine() {
    // Whenever the safety tick cuts, the next full tick's machine step on
    // the same reading leaves Host with VbusOff first; whenever the machine
    // would cut on its first step from Host, so does the safety rule (errors
    // and Busy are no decision for either, Absent after a probe is an error).
    for cc in CCS {
        for vbus_present in [false, true] {
            for sharing in [false, true] {
                let mut m = machine_in(Role::Host);
                let acts = m.step(inp(cc, vbus_present, sharing));
                let machine_cuts = acts.first() == Some(&Act::VbusOff);
                assert_eq!(
                    safety_cut(Role::Host, cc),
                    machine_cuts,
                    "{cc:?} vbus_present={vbus_present} sharing={sharing}"
                );
            }
        }
    }
}

/// Board 2026-12-08: the first sourced read (no reset, not configured) must
/// open the silent run; a host that speaks restarts it; unsourced clears it.
#[test]
fn silent_run_opens_on_the_first_sourced_read() {
    assert_eq!(silent_run_start(0, true, false, 100), 100);
    assert_eq!(silent_run_start(100, true, false, 900), 100);
    assert_eq!(silent_run_start(100, true, true, 900), 900);
    assert_eq!(silent_run_start(100, false, false, 900), 0);
    assert_eq!(silent_run_start(0, true, false, 0), 1);
}

// -- Host for the Type-A socket that shares the USB-C data pair (2026-12-14) --

#[test]
fn open_cc_runs_the_host_controller_without_vbus() {
    let mut m = RoleMachine::new();
    assert_eq!(m.step(inp(Cc::Open, false, false)), [Act::StartHost]);
    assert_eq!(m.role(), Role::SocketHost);
    assert!(!m.vbus());
    assert!(m.step(inp(Cc::Open, false, true)).is_empty());
}

#[test]
fn socket_host_never_switches_vbus_on_by_itself() {
    for sharing in [false, true] {
        for vbus in [false, true] {
            let mut m = RoleMachine::new();
            for _ in 0..4 {
                let acts = m.step(inp(Cc::Open, vbus, sharing));
                assert!(!acts.contains(&Act::VbusOn));
                assert!(!m.vbus());
            }
        }
    }
}

#[test]
fn socket_host_gives_the_controller_back_before_any_other_role() {
    let mut m = machine_in(Role::SocketHost);
    assert_eq!(
        m.step(inp(Cc::SinkFound, false, true)),
        [Act::ReleaseHost, Act::StartGadget]
    );
    let mut m = machine_in(Role::SocketHost);
    assert_eq!(m.step(inp(Cc::SinkFound, false, false)), [Act::ReleaseHost]);
    assert_eq!(m.role(), Role::Idle);
    let mut m = machine_in(Role::SocketHost);
    assert!(m.step(inp(Cc::SourceFound, false, false)).is_empty());
    assert_eq!(
        m.step(inp(Cc::SourceFound, false, false)),
        [Act::ReleaseHost, Act::VbusOn, Act::StartHost]
    );
    let mut m = machine_in(Role::SocketHost);
    assert_eq!(
        m.step(inp(Cc::SourceFound, true, false)),
        [Act::ReleaseHost]
    );
    assert_eq!(m.role(), Role::Blocked);
}

#[test]
fn unplugging_usb_c_keeps_the_host_and_only_cuts_the_rail() {
    let mut m = machine_in(Role::Host);
    assert_eq!(m.step(inp(Cc::Open, false, false)), [Act::VbusOff]);
    assert_eq!(m.role(), Role::SocketHost);
    let mut m = machine_in(Role::SinkHost);
    assert!(m.step(inp(Cc::Open, false, false)).is_empty());
    assert_eq!(m.role(), Role::SocketHost);
}
