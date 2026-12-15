//! Signal state + alarm conditions (alarm-core plan Task 2).

mod common;
use common::*;
use nxsafe_core::conditions::{limit_index, Cause, Conditions, LimitValue, LimitValues};
use nxsafe_core::signals::Signals;
use nxsafe_link::msg::*;
use nxsafe_link::table::Table;

struct Rig {
    table: &'static Table,
    signals: Signals,
    conditions: Conditions,
    limits: LimitValues,
}

impl Rig {
    fn new(table: &'static Table) -> Rig {
        Rig {
            table,
            signals: Signals::new(),
            conditions: Conditions::new(),
            limits: LimitValues::from_table(table),
        }
    }
    fn ok(&mut self, signal: u16, part: u8, value: i32, now: u64) {
        self.signals
            .measurement(self.table, signal, part, value, QUALITY_OK, now);
    }
    fn causes(&mut self, now: u64) -> Vec<Cause> {
        let mut out = Vec::new();
        self.conditions
            .evaluate(self.table, &self.signals, &self.limits, now, &mut |c| {
                out.push(c)
            });
        out
    }
}

fn stale(signal: u16) -> Cause {
    Cause::Technical {
        code: TECH_STALE_SIGNAL,
        signal_idx: signal,
    }
}

// Review Focus 3: nothing attached at power-up.
#[test]
fn nothing_alarms_before_the_first_measurement_beat_or_breath() {
    let mut r = Rig::new(&FIXTURE);
    for now in (0..=60_000).step_by(500) {
        assert!(r.causes(now).is_empty(), "t={now}");
    }
}

#[test]
fn limit_violation_and_recovery() {
    let mut r = Rig::new(&FIXTURE);
    r.ok(HR, NONE, 720, 1000);
    assert!(r.causes(1000).is_empty());
    r.ok(HR, NONE, 450, 2000);
    assert_eq!(
        r.causes(2000),
        [Cause::Limit {
            signal_idx: HR,
            limit_idx: 0,
            low: true,
            value_x10: 450,
            limit_x10: 500,
        }]
    );
    r.ok(HR, NONE, 1300, 3000);
    assert_eq!(
        r.causes(3000),
        [Cause::Limit {
            signal_idx: HR,
            limit_idx: 0,
            low: false,
            value_x10: 1300,
            limit_x10: 1200,
        }]
    );
    // Exactly at a limit is in range (the kernel compares strictly too).
    r.ok(HR, NONE, 1200, 4000);
    assert!(r.causes(4000).is_empty());
    r.ok(HR, NONE, 500, 5000);
    assert!(r.causes(5000).is_empty());
}

#[test]
fn two_priorities_on_one_signal_and_group_parts() {
    let mut r = Rig::new(&FIXTURE);
    r.ok(SPO2, NONE, 880, 1000);
    let c = r.causes(1000);
    assert_eq!(c.len(), 1);
    assert!(matches!(
        c[0],
        Cause::Limit {
            signal_idx: SPO2,
            limit_idx: 0,
            low: true,
            ..
        }
    ));
    r.ok(SPO2, NONE, 840, 2000);
    assert_eq!(r.causes(2000).len(), 2); // medium and high
    r.ok(SPO2, NONE, 970, 2500);
    r.ok(NIBP, 0, 850, 3000); // sys low
    r.ok(NIBP, 1, 500, 3000);
    r.ok(NIBP, 2, 700, 3000); // map in range
    assert_eq!(
        r.causes(3000),
        [Cause::Limit {
            signal_idx: NIBP,
            limit_idx: 0,
            low: true,
            value_x10: 850,
            limit_x10: 900,
        }]
    );
}

#[test]
fn limit_delay_is_exact() {
    let mut r = Rig::new(&FIXTURE_DELAY); // 5 s
    r.ok(HR, NONE, 720, 0);
    for now in (1000..=5999).step_by(500) {
        r.ok(HR, NONE, 450, now);
        assert!(r.causes(now).is_empty(), "t={now}");
    }
    r.ok(HR, NONE, 450, 6000); // violated since 1000
    assert_eq!(r.causes(6000).len(), 1);
    // Back in range restarts the delay.
    r.ok(HR, NONE, 720, 6500);
    assert!(r.causes(6500).is_empty());
    for now in (7000..=11_500).step_by(500) {
        r.ok(HR, NONE, 450, now); // keeps measuring, so it is not stale
        assert!(r.causes(now).is_empty(), "t={now}"); // the delay runs from the first evaluation
    }
    assert!(r.causes(11_999).is_empty());
    r.ok(HR, NONE, 450, 12_000);
    assert_eq!(r.causes(12_000).len(), 1);
}

#[test]
fn bad_quality_raises_no_limit_alarm() {
    let mut r = Rig::new(&FIXTURE);
    r.ok(HR, NONE, 720, 1000);
    r.signals
        .measurement(&FIXTURE, HR, NONE, 300, QUALITY_INVALID, 2000);
    assert!(r.causes(2000).is_empty());
    // A signal that never had a good reading is not armed at all.
    let mut r = Rig::new(&FIXTURE);
    r.signals
        .measurement(&FIXTURE, HR, NONE, 300, QUALITY_LEAD_OFF, 1000);
    assert!(r.causes(60_000).is_empty());
}

#[test]
fn stale_signal_after_its_stale_time() {
    let mut r = Rig::new(&FIXTURE);
    r.ok(HR, NONE, 450, 1000); // also violating
    assert_eq!(r.causes(4000).len(), 1); // 3000 ms old: not yet stale, limit still holds
    assert_eq!(r.causes(4001), [stale(HR)]); // stale replaces the limit alarm
    r.ok(HR, NONE, 720, 5000);
    assert!(r.causes(5000).is_empty());
    // A group's long stale time (NIBP: 10 min).
    r.ok(NIBP, 0, 1200, 5000);
    r.ok(HR, NONE, 720, 599_000);
    assert!(r.causes(600_000).is_empty());
    r.ok(HR, NONE, 720, 605_500);
    assert_eq!(r.causes(605_500), [stale(NIBP)]);
}

#[test]
fn asystole_timing_and_lead_off_gating() {
    let mut r = Rig::new(&FIXTURE);
    r.conditions.beat(1000);
    assert!(r.causes(4999).is_empty());
    assert_eq!(r.causes(5000), [Cause::Asystole]);
    r.conditions.beat(5200);
    assert!(r.causes(5200).is_empty());
    // Leads off: the lead-off alarm, not asystole, however long it lasts.
    r.conditions.technical(TECH_LEAD_OFF, ECG, true);
    let lead_off = Cause::Technical {
        code: TECH_LEAD_OFF,
        signal_idx: ECG,
    };
    assert_eq!(r.causes(30_000), [lead_off]);
    // Leads back on: supervision resumes at once, timed from the reattach.
    r.conditions.technical(TECH_LEAD_OFF, ECG, false);
    assert!(r.causes(60_000).is_empty());
    assert!(r.causes(63_999).is_empty());
    assert_eq!(r.causes(64_000), [Cause::Asystole]);
    r.conditions.beat(64_500);
    assert!(r.causes(64_500).is_empty());
}

#[test]
fn apnea_timing_and_sensor_off_gating() {
    let mut r = Rig::new(&FIXTURE);
    r.conditions.breath(1000);
    assert!(r.causes(20_999).is_empty());
    assert_eq!(r.causes(21_000), [Cause::Apnea]);
    r.conditions.technical(TECH_SENSOR_OFF, RESP, true);
    assert_eq!(
        r.causes(50_000),
        [Cause::Technical {
            code: TECH_SENSOR_OFF,
            signal_idx: RESP,
        }]
    );
}

#[test]
fn operator_disarm_silences_a_signal_until_it_measures_again() {
    let mut r = Rig::new(&FIXTURE);
    r.ok(SPO2, NONE, 970, 1000);
    r.conditions.technical(TECH_SENSOR_OFF, SPO2, true);
    assert_eq!(r.causes(5000).len(), 2); // sensor off + stale
    r.signals.disarm(SPO2);
    assert!(r.causes(5000).is_empty());
    assert!(r.causes(600_000).is_empty());
    // The probe is back: armed again, and a low value alarms.
    r.conditions.technical(TECH_SENSOR_OFF, SPO2, false);
    r.ok(SPO2, NONE, 880, 601_000);
    assert_eq!(r.causes(601_000).len(), 1);
}

#[test]
fn disabled_limit_raises_nothing() {
    let mut r = Rig::new(&FIXTURE);
    let k = limit_index(&FIXTURE, SPO2, 0).unwrap();
    let v = r.limits.get(k).unwrap();
    r.limits.set(
        k,
        LimitValue {
            enabled: false,
            ..v
        },
    );
    r.ok(SPO2, NONE, 880, 1000);
    assert!(r.causes(1000).is_empty());
    r.ok(SPO2, NONE, 840, 2000); // the high-priority limit is still enabled
    assert_eq!(r.causes(2000).len(), 1);
}

#[test]
fn adjusted_limit_values_are_used() {
    let mut r = Rig::new(&FIXTURE);
    let k = limit_index(&FIXTURE, HR, 0).unwrap();
    let v = r.limits.get(k).unwrap();
    assert_eq!(
        (v.lo_x10, v.hi_x10, v.enabled),
        (Some(500), Some(1200), true)
    );
    r.limits.set(
        k,
        LimitValue {
            lo_x10: Some(400),
            ..v
        },
    );
    r.ok(HR, NONE, 450, 1000);
    assert!(r.causes(1000).is_empty());
}

#[test]
fn driver_technical_conditions_pass_through() {
    let mut r = Rig::new(&FIXTURE);
    r.conditions.technical(TECH_BATTERY_LOW, SIGNAL_NONE, true);
    r.conditions
        .technical(TECH_SELF_TEST_FAIL, SIGNAL_NONE, true);
    r.conditions.technical(99, SIGNAL_NONE, true); // unknown code: ignored
    assert_eq!(r.causes(1).len(), 2);
    r.conditions.technical(TECH_BATTERY_LOW, SIGNAL_NONE, false);
    assert_eq!(
        r.causes(2),
        [Cause::Technical {
            code: TECH_SELF_TEST_FAIL,
            signal_idx: SIGNAL_NONE,
        }]
    );
}

#[test]
fn time_going_backwards_raises_nothing() {
    let mut r = Rig::new(&FIXTURE);
    r.ok(HR, NONE, 720, 50_000);
    r.conditions.beat(50_000);
    r.conditions.breath(50_000);
    assert!(r.causes(10).is_empty());
}

#[test]
fn unknown_indices_are_ignored() {
    let mut r = Rig::new(&FIXTURE);
    r.ok(99, NONE, 1, 1000);
    r.ok(HR, 2, 1, 1000); // hr has no parts
    r.ok(NIBP, 7, 1, 1000);
    r.ok(ECG, NONE, 1, 1000); // a wave is not a numeric
    assert!(r.signals.value(HR, NONE).is_none());
    assert!(!r.signals.armed(ECG));
    assert!(r.causes(60_000).is_empty());
    assert!(limit_index(&FIXTURE, 99, 0).is_none());
    assert!(limit_index(&FIXTURE, HR, 5).is_none());
    assert_eq!(limit_index(&FIXTURE, SPO2, 1), Some(2));
}

// Final review, critical 1: a patient who arrests while a lead is briefly off
// must still alarm asystole once the leads are back, with no beat to re-arm.
#[test]
fn asystole_supervision_survives_a_brief_lead_off() {
    let mut r = Rig::new(&FIXTURE);
    r.conditions.beat(1000); // the last beat ever
    assert!(r.causes(1500).is_empty());
    r.conditions.technical(TECH_LEAD_OFF, ECG, true);
    assert_eq!(r.causes(2000).len(), 1); // lead-off only
    r.conditions.technical(TECH_LEAD_OFF, ECG, false);
    assert!(r.causes(2010).is_empty());
    assert!(r.causes(6009).is_empty());
    assert_eq!(
        r.causes(6010),
        [Cause::Asystole],
        "4 s after the leads came back"
    );
    assert_eq!(r.causes(300_000), [Cause::Asystole], "and it stays");
}

#[test]
fn apnea_supervision_survives_a_brief_sensor_off() {
    let mut r = Rig::new(&FIXTURE);
    r.conditions.breath(1000);
    r.conditions.technical(TECH_SENSOR_OFF, RESP, true);
    r.causes(2000);
    r.conditions.technical(TECH_SENSOR_OFF, RESP, false);
    assert!(r.causes(2010).is_empty());
    assert!(r.causes(22_009).is_empty());
    assert_eq!(r.causes(22_010), [Cause::Apnea]);
}

// Before any beat was ever seen there is still nothing to supervise.
#[test]
fn lead_off_and_on_before_the_first_beat_arms_nothing() {
    let mut r = Rig::new(&FIXTURE);
    r.conditions.technical(TECH_LEAD_OFF, ECG, true);
    r.causes(1000);
    r.conditions.technical(TECH_LEAD_OFF, ECG, false);
    assert!(r.causes(60_000).is_empty());
}

// Final review, important 9: an out-of-range signal index would wrap the
// alarm id onto another alarm's (or onto 0, an invisible alarm).
#[test]
fn technical_condition_for_an_impossible_signal_is_ignored() {
    let mut r = Rig::new(&FIXTURE);
    r.conditions.technical(TECH_LEAD_OFF, 0x7F00, true);
    r.conditions.technical(TECH_LEAD_OFF, 0x7EFF, true);
    r.conditions.technical(TECH_LEAD_OFF, 32, true);
    assert!(r.causes(1000).is_empty());
}
