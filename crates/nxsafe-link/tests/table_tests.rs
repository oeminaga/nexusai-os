//! Generated signal table tests (safety-link plan Task 5).  The expected
//! values are the medical catalog's (`.agents/nexusai/medical/signals.json`),
//! x10 fixed point.

use nxsafe_link::{generated::*, table::*};

#[test]
fn indices_are_the_list_order() {
    assert_eq!(index_of("ecg_i"), Some(0));
    assert_eq!(index_of("hr"), Some(7));
    assert_eq!(index_of("temp_core"), Some(15));
    assert_eq!(index_of("pip"), None);
    assert!(signal(16).is_none());
    assert_eq!(SIGNALS.len(), 16);
    assert_eq!(TABLE_VERSION, 1);
}

#[test]
fn catalog_values_carried_over() {
    let hr = signal(7).unwrap();
    assert_eq!((hr.id, hr.kind, hr.label), ("hr", Kind::Numeric, "HR ECG"));
    assert_eq!((hr.unit, hr.digits, hr.stale_ms), ("bpm", 0, 3000));
    assert_eq!(hr.limits[0].prio, Priority::Medium);
    assert_eq!(
        (hr.limits[0].lo_x10, hr.limits[0].hi_x10),
        (Some(500), Some(1200))
    );
    let spo2 = signal(index_of("spo2").unwrap()).unwrap();
    assert_eq!(spo2.limits.len(), 2);
    assert_eq!(spo2.limits[1].prio, Priority::High);
    assert_eq!(
        (spo2.limits[1].lo_x10, spo2.limits[1].hi_x10),
        (Some(850), None)
    );
    let nibp = signal(index_of("nibp").unwrap()).unwrap();
    assert_eq!(nibp.kind, Kind::Group);
    assert_eq!(
        (nibp.parts, nibp.stale_ms),
        (&["sys", "dia", "map"][..], 600_000)
    );
    assert_eq!((nibp.limits[0].part, nibp.limits[1].part), (0, 2)); // sys, map
    assert_eq!(QUANTITIES[nibp.quantity as usize].name, "pressure");
    let ecg = signal(1).unwrap();
    assert_eq!((ecg.id, ecg.kind, ecg.rate_hz), ("ecg_ii", Kind::Wave, 250));
    assert_eq!(ecg.quantity, 0xFF);
    let t = signal(15).unwrap();
    assert_eq!((t.unit, t.digits), ("\u{b0}C", 1));
    assert_eq!(QUANTITIES[t.quantity as usize].name, "temperature");
    assert_eq!(
        (t.limits[0].lo_x10, t.limits[0].hi_x10),
        (Some(360), Some(380))
    );
}

#[test]
fn unit_alternatives_carried_over() {
    assert_eq!(QUANTITIES.len(), 2);
    let kpa = &QUANTITIES[0].alts[0];
    assert_eq!(
        (kpa.label, kpa.num, kpa.den, kpa.add_x10, kpa.digits),
        ("kPa", 133_322, 1_000_000, 0, 1)
    );
    let f = &QUANTITIES[1].alts[0];
    assert_eq!(
        (
            QUANTITIES[1].base,
            f.label,
            f.num,
            f.den,
            f.add_x10,
            f.digits
        ),
        ("\u{b0}C", "\u{b0}F", 9, 5, 320, 1)
    );
}

// The catalog carries no hard bounds yet: every limit is fixed at its default
// until the catalog's signer adds them.
#[test]
fn limits_without_hard_bounds_are_fixed() {
    let l = &signal(7).unwrap().limits[0];
    assert_eq!(
        (
            l.hard.lo_min_x10,
            l.hard.lo_max_x10,
            l.hard.hi_min_x10,
            l.hard.hi_max_x10,
            l.hard.can_disable
        ),
        (500, 500, 1200, 1200, false)
    );
    for s in SIGNALS.iter() {
        for l in s.limits {
            assert!(!l.hard.can_disable, "{}", s.id);
            assert_eq!(l.hard.lo_min_x10, l.hard.lo_max_x10, "{}", s.id);
            assert_eq!(l.hard.hi_min_x10, l.hard.hi_max_x10, "{}", s.id);
        }
    }
}

#[test]
fn at_most_sixteen_numeric_values() {
    let n: usize = SIGNALS
        .iter()
        .map(|s| match s.kind {
            Kind::Numeric => 1,
            Kind::Group => s.parts.len(),
            Kind::Wave => 0,
        })
        .sum();
    assert!(n <= nxsafe_link::msg::MAX_NUMERICS, "{n}");
}

// Alarm core (2026-11-17): clinical block, Table, alarm ids.

#[test]
fn clinical_block_is_carried_and_unsigned() {
    use nxsafe_link::msg;
    let c = &TABLE.clinical;
    assert!(!CLINICAL_SIGNOFF && !c.signoff);
    assert_eq!(
        (c.asystole_ms, c.apnea_ms, c.limit_delay_ms),
        (4000, 20_000, 0)
    );
    assert_eq!((c.pause_duration_s, c.confirm_timeout_s), (120, 30));
    assert_eq!(
        (
            c.ap_reset_after_ms,
            c.host_boot_grace_ms,
            c.max_ap_resets,
            c.min_alarm_slots
        ),
        (10_000, 30_000, 3, 3)
    );
    assert!(c.latch_high);
    assert_eq!(c.beat_source, index_of("ecg_ii").unwrap());
    assert_eq!(c.breath_source, index_of("resp_wave").unwrap());
    assert_eq!(c.required_numerics, &[7, 9, 14, 13][..]);
    assert_eq!(
        (c.asystole_prio, c.asystole_text),
        (Priority::High, "ASYSTOLE")
    );
    assert_eq!((c.apnea_prio, c.apnea_text), (Priority::High, "APNEA"));
    for code in 1..=13u16 {
        let t = TABLE.tech(code).unwrap_or_else(|| panic!("tech {code}"));
        assert_eq!(t.code, code);
        assert!(!t.text.is_empty() && t.text.len() <= 24);
    }
    assert!(TABLE.tech(0).is_none() && TABLE.tech(14).is_none());
    let d = TABLE.tech(msg::TECH_DISPLAY_FAIL).unwrap();
    assert_eq!((d.text, d.prio), ("DISPLAY FAILURE", Priority::Medium));
    assert_eq!(
        TABLE.tech(msg::TECH_SELF_TEST_FAIL).unwrap().prio,
        Priority::High
    );
    assert_eq!(
        TABLE.tech(msg::TECH_ON_BATTERY).unwrap().prio,
        Priority::Low
    );
}

#[test]
fn table_static_wraps_the_generated_data() {
    assert_eq!(TABLE.digest, CATALOG_DIGEST);
    assert_eq!(TABLE.signals.len(), SIGNALS.len());
    assert_eq!(TABLE.quantities.len(), QUANTITIES.len());
    assert_eq!(TABLE.index_of("hr"), Some(7));
    assert_eq!(TABLE.signal(7).unwrap().id, "hr");
    assert!(TABLE.signal(16).is_none());
}

#[test]
fn alarm_ids() {
    use nxsafe_link::alarm_id;
    assert_eq!((alarm_id::ASYSTOLE, alarm_id::APNEA), (1, 2));
    assert_eq!(alarm_id::limit(9, 1), 0x0191);
    assert_eq!(alarm_id::limit(0, 0), 0x0100);
    assert_eq!(alarm_id::technical(1, 1), 0x8102);
    assert_eq!(alarm_id::technical(11, 0xFFFF), 0x8B00);
    // No two alarms of the generated table share an id.
    let mut ids = vec![alarm_id::ASYSTOLE, alarm_id::APNEA];
    for (s, def) in SIGNALS.iter().enumerate() {
        for l in 0..def.limits.len() {
            ids.push(alarm_id::limit(s as u16, l as u8));
        }
        for code in 1..=13u16 {
            ids.push(alarm_id::technical(code, s as u16));
        }
    }
    for code in 1..=13u16 {
        ids.push(alarm_id::technical(code, 0xFFFF));
    }
    let n = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), n);
}
