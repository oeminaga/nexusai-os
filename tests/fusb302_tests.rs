//! Host tests for `src/drivers/fusb302_logic.rs` (2026-11-16, USB MTP board
//! transport plan 3 Task 2): the FUSB302 register decode and the
//! attach/detach filter the role machine is fed from.  A wrong decode here
//! is the role machine powering the wrong peer, so every TOGSS code and
//! every SWITCHES0 byte is pinned.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/usb_role.rs"]
mod usb_role;

/// `fusb302_logic` names the role machine's `Cc` as `crate::kernel::usb_role`.
mod kernel {
    pub(crate) use super::usb_role;
}

#[allow(dead_code)]
#[path = "../src/drivers/fusb302_logic.rs"]
mod fusb302_logic;

use fusb302_logic::*;
use kernel::usb_role::Cc;

#[test]
fn register_map_matches_datasheet() {
    // FUSB302 datasheet Table 16 / Linux fusb302_reg.h.
    assert_eq!(DEVICE_ID, 0x01);
    assert_eq!(SWITCHES0, 0x02);
    assert_eq!(MEASURE, 0x04);
    assert_eq!(CONTROL2, 0x08);
    assert_eq!(MASK, 0x0A);
    assert_eq!(POWER, 0x0B);
    assert_eq!(RESET, 0x0C);
    assert_eq!(MASKA, 0x0E);
    assert_eq!(MASKB, 0x0F);
    assert_eq!(STATUS1A, 0x3D);
    assert_eq!(INTERRUPTA, 0x3E);
    assert_eq!(STATUS0, 0x40);
    assert_eq!(TOGGLE_DRP, 0x03);
    assert_eq!(POWER_ALL, 0x0F);
    assert_eq!(SW_RESET, 0x01);
}

#[test]
fn id_ok_accepts_versions_a_to_c() {
    for id in [0x81u8, 0x91, 0xA1, 0xB2] {
        assert!(id_ok(id), "{id:#04x} should be a FUSB302");
    }
    for id in [0x00u8, 0xFF, 0x71] {
        assert!(!id_ok(id), "{id:#04x} must not be a FUSB302");
    }
}

#[test]
fn togss_decodes_every_code() {
    let want = [
        Cc::Open,        // 000 toggle running
        Cc::SourceFound, // 001 SRC on CC1 (Rd seen)
        Cc::SourceFound, // 010 SRC on CC2
        Cc::Open,        // 011 reserved
        Cc::Open,        // 100 reserved
        Cc::SinkFound,   // 101 SNK on CC1 (Rp seen)
        Cc::SinkFound,   // 110 SNK on CC2
        Cc::Audio,       // 111 audio accessory
    ];
    for (code, w) in want.iter().enumerate() {
        // Noise in every other bit: [7:6] and [2:0].
        for noise in [0x00u8, 0xC7, 0x41, 0x86] {
            let s1a = ((code as u8) << 3) | noise;
            assert_eq!(togss(s1a), *w, "code {code:03b} noise {noise:#04x}");
        }
    }
}

#[test]
fn togss_cc2_marks_the_cc2_codes() {
    for code in 0u8..8 {
        let cc2 = togss_cc2((code << 3) | 0xC7);
        assert_eq!(cc2, code == 0b010 || code == 0b110, "code {code:03b}");
    }
}

#[test]
fn vbusok_bit7() {
    assert!(vbusok(0x80));
    assert!(vbusok(0xFF));
    assert!(!vbusok(0x7F));
    assert!(!vbusok(0x00));
}

#[test]
fn switches_sink_pulls_down_both_and_measures() {
    // PDWN1|PDWN2 (0x03) + MEAS_CC1 (0x04) / MEAS_CC2 (0x08).
    assert_eq!(switches_for(Cc::SinkFound, false), 0x07);
    assert_eq!(switches_for(Cc::SinkFound, true), 0x0B);
}

#[test]
fn switches_source_pulls_up_one() {
    // PU_EN1 (0x40) + MEAS_CC1 / PU_EN2 (0x80) + MEAS_CC2; never a pull-down.
    assert_eq!(switches_for(Cc::SourceFound, false), 0x44);
    assert_eq!(switches_for(Cc::SourceFound, true), 0x88);
}

#[test]
fn switches_anything_else_is_all_off() {
    for cc in [Cc::Open, Cc::Audio, Cc::Absent, Cc::Busy, Cc::ReadError] {
        assert_eq!(switches_for(cc, false), 0);
        assert_eq!(switches_for(cc, true), 0);
    }
}

#[test]
fn confirm_source_needs_comp_low() {
    // STATUS0.COMP (bit 5) = CC above the Rd threshold = no Rd.
    assert!(confirm_source(0x00));
    assert!(confirm_source(0x80)); // VBUSOK does not matter
    assert!(!confirm_source(0x20));
}

#[test]
fn confirm_sink_needs_bc_lvl() {
    // STATUS0.BC_LVL [1:0] = 0 means CC below 200 mV: no Rp.
    assert!(!confirm_sink(0x00));
    assert!(!confirm_sink(0xA0)); // other bits do not matter
    for lvl in 1u8..=3 {
        assert!(confirm_sink(lvl));
    }
}

#[test]
fn source_detach_needs_comp_open_twice() {
    let mut d = DetachFilter::new(Attached::Source);
    assert!(!d.detached(0x00));
    assert!(!d.detached(0x20)); // one open: bounce
    assert!(!d.detached(0x00)); // resets
    assert!(!d.detached(0x20));
    assert!(d.detached(0x20)); // twice in a row: gone
}

#[test]
fn source_detach_ignores_vbus() {
    // Our own VBUS reads as VBUSOK; it never keeps a removed peer attached
    // nor detaches a present one.
    let mut d = DetachFilter::new(Attached::Source);
    for _ in 0..5 {
        assert!(!d.detached(0x80));
    }
    assert!(!d.detached(0xA0));
    assert!(d.detached(0xA0));
}

#[test]
fn sink_detach_needs_vbusok_low_twice_after_vbus_seen() {
    let mut d = DetachFilter::new(Attached::Sink);
    assert!(!d.detached(0x81)); // VBUS up, Rp seen
    assert!(!d.detached(0x01)); // one low: bounce
    assert!(!d.detached(0x81));
    assert!(!d.detached(0x01));
    assert!(d.detached(0x01));
}

#[test]
fn sink_detach_vbus_low_counts_even_with_rp() {
    // After VBUS was seen, VBUSOK falling is the detach (Linux fusb302.c:
    // the sink detach source is the VBUS comparator), BC_LVL is ignored.
    let mut d = DetachFilter::new(Attached::Sink);
    assert!(!d.detached(0x83));
    assert!(!d.detached(0x03));
    assert!(d.detached(0x03));
}

#[test]
fn sink_waits_for_vbus_while_rp_present() {
    // A PC raises VBUS up to tVBUSON after attach: no VBUSOK yet must not
    // detach while Rp is still seen.
    let mut d = DetachFilter::new(Attached::Sink);
    for _ in 0..10 {
        assert!(!d.detached(0x01));
    }
    assert!(!d.detached(0x81));
}

#[test]
fn sink_without_vbus_detaches_on_rp_gone_twice() {
    let mut d = DetachFilter::new(Attached::Sink);
    assert!(!d.detached(0x01));
    assert!(!d.detached(0x00));
    assert!(!d.detached(0x01));
    assert!(!d.detached(0x00));
    assert!(d.detached(0x00));
}

#[test]
fn rd_threshold_is_1_6_volts() {
    // MDAC LSB 42 mV (datasheet MEASURE): 38 * 42 = 1596 mV, Linux
    // rd_mda_value[SRC_CURRENT_DEFAULT].
    assert_eq!(MDAC_RD_DEFAULT, 38);
    assert_eq!(u32::from(MDAC_RD_DEFAULT) * 42, 1596);
}

// ── Try.SNK (2026-11-16 review fix, ruling R7) ──────────────────────────────

#[test]
fn try_snk_switches_present_rd_on_both_and_measure_the_toggled_cc() {
    // PDWN1|PDWN2 + MEAS_CC1 / MEAS_CC2 — never a pull-up.
    assert_eq!(switches_try_snk(false), 0x07);
    assert_eq!(switches_try_snk(true), 0x0B);
    assert_eq!(switches_try_snk(false) & (0x40 | 0x80), 0);
    assert_eq!(switches_try_snk(true) & (0x40 | 0x80), 0);
}

#[test]
fn try_snk_rp_needs_bc_lvl() {
    assert!(!try_snk_rp(0x00));
    assert!(!try_snk_rp(0x20)); // COMP alone is not Rp
    assert!(try_snk_rp(0x01));
    assert!(try_snk_rp(0x03));
    // A PC: Rp and its VBUS.
    assert!(try_snk_rp(0x81));
    // Final-review minor 1: VBUSOK alone is NOT Rp.  Our own VBUS decays
    // slowly after VbusOff, so a stick / keyboard replugged quickly would
    // otherwise attach as a sink (and queue a sign-in window).  A PC always
    // presents Rp, i.e. BC_LVL != 0 with our Rd applied.
    assert!(!try_snk_rp(0x80));
}

#[test]
fn try_snk_outcome_sink_only_when_rp_debounced() {
    assert_eq!(try_snk_outcome(true), Cc::SinkFound);
    // No Rp after tDRPTry + tTryCCDebounce: resume the source attach (the
    // caller then still has to confirm Rd before reporting SourceFound).
    assert_eq!(try_snk_outcome(false), Cc::SourceFound);
}

#[test]
fn try_snk_timing_inside_the_spec_window() {
    // Type-C §4.11.2: tDRPTry 75-150 ms, tTryCCDebounce 10-20 ms; the whole
    // blocking wait stays under the 150 ms budget the review set.
    assert!((75..=150).contains(&T_DRP_TRY_MS));
    assert!((10..=20).contains(&T_TRY_CC_DEBOUNCE_MS));
    assert!(T_DRP_TRY_MS + T_TRY_CC_DEBOUNCE_MS < 150);
}

// ── Probe classification (2026-11-16 review fix 2): no latched Absent ──────

#[test]
fn nak_before_any_id_is_absent() {
    assert_eq!(classify_probe(false, IdRead::Nak), Cc::Absent);
}

#[test]
fn nak_after_an_id_is_read_error() {
    // Once a FUSB302 answered, a NAK is a bus fault, never "no controller".
    assert_eq!(classify_probe(true, IdRead::Nak), Cc::ReadError);
}

#[test]
fn bad_id_before_any_id_is_absent_after_is_read_error() {
    assert_eq!(classify_probe(false, IdRead::Id(0x71)), Cc::Absent);
    assert_eq!(classify_probe(false, IdRead::Id(0xFF)), Cc::Absent);
    assert_eq!(classify_probe(true, IdRead::Id(0x00)), Cc::ReadError);
}

#[test]
fn valid_id_continues() {
    for seen in [false, true] {
        assert_eq!(classify_probe(seen, IdRead::Id(0x91)), Cc::Open);
    }
}

#[test]
fn inconclusive_reads_are_never_absent() {
    for seen in [false, true] {
        assert_eq!(classify_probe(seen, IdRead::Bus), Cc::ReadError);
        assert_eq!(classify_probe(seen, IdRead::Busy), Cc::Busy);
    }
}

#[test]
fn absent_only_ever_comes_from_this_samples_nak_or_bad_id_before_an_id() {
    let reads = [
        IdRead::Nak,
        IdRead::Bus,
        IdRead::Busy,
        IdRead::Id(0x00),
        IdRead::Id(0x81),
        IdRead::Id(0xB2),
    ];
    for seen in [false, true] {
        for r in reads {
            let absent = classify_probe(seen, r) == Cc::Absent;
            let want = !seen && matches!(r, IdRead::Nak | IdRead::Id(0x00));
            assert_eq!(absent, want, "seen={seen} r={r:?}");
        }
    }
}

/// 2026-12-07 (5B board): the sign-in window is for a host that enumerated
/// the gadget, never for the CC reading alone, and once per attach.
#[test]
fn pc_notice_waits_for_a_host_that_configures_the_gadget() {
    use usb_role::{pc_notice_due, Role};
    // Device role, nobody enumerated us (dongle / charger reading as Rp).
    assert!(!pc_notice_due(Role::Device, false, false));
    // A PC configured the gadget.
    assert!(pc_notice_due(Role::Device, true, false));
    // Once per stay in Device.
    assert!(!pc_notice_due(Role::Device, true, true));
    // No other role ever gives the notice.
    for r in [
        Role::Host,
        Role::Idle,
        Role::Fallback,
        Role::Blocked,
        Role::Degraded,
    ] {
        assert!(!pc_notice_due(r, true, false));
    }
}
