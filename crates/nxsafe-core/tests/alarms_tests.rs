//! Alarm state machine, audio pause, annunciation (alarm-core plan Task 3).
//! The key and latching behaviour is the operator's policy, spec section 9.

mod common;
use common::*;
use nxsafe_core::alarms::{Alarm, Alarms, Phase};
use nxsafe_core::conditions::Cause;
use nxsafe_link::alarm_id;
use nxsafe_link::msg::*;

const HR_LOW: Cause = Cause::Limit {
    signal_idx: HR,
    limit_idx: 0,
    low: true,
    value_x10: 450,
    limit_x10: 500,
};
const SPO2_MED: Cause = Cause::Limit {
    signal_idx: SPO2,
    limit_idx: 0,
    low: true,
    value_x10: 880,
    limit_x10: 900,
};
const SPO2_HIGH: Cause = Cause::Limit {
    signal_idx: SPO2,
    limit_idx: 1,
    low: true,
    value_x10: 840,
    limit_x10: 850,
};
const SENSOR_OFF: Cause = Cause::Technical {
    code: TECH_SENSOR_OFF,
    signal_idx: SPO2,
};
const BATTERY: Cause = Cause::Technical {
    code: TECH_BATTERY_LOW,
    signal_idx: SIGNAL_NONE,
};
const EQUIPMENT: Cause = Cause::Technical {
    code: TECH_SELF_TEST_FAIL,
    signal_idx: SIGNAL_NONE,
};

/// One evaluation pass holding exactly `causes`.
fn pass(a: &mut Alarms, causes: &[Cause], now: u64) -> bool {
    a.begin();
    for c in causes {
        a.hold(&FIXTURE, *c, now);
    }
    a.end(&FIXTURE, now)
}

fn key(a: &mut Alarms, now: u64) -> Vec<u16> {
    let out = a.audio_pause_key(&FIXTURE, now);
    out.disarm[..usize::from(out.disarm_len)].to_vec()
}

fn find(a: &Alarms, id: u16) -> Option<Alarm> {
    a.iter().find(|x| x.id == id).copied()
}

#[test]
fn alarm_takes_id_priority_and_signal_from_the_table() {
    let mut a = Alarms::new();
    assert!(pass(
        &mut a,
        &[HR_LOW, Cause::Asystole, Cause::Apnea, SENSOR_OFF],
        1000
    ));
    let hr = find(&a, alarm_id::limit(HR, 0)).unwrap();
    assert_eq!(
        (hr.prio, hr.phase, hr.acknowledged, hr.technical),
        (2, Phase::Active, false, false)
    );
    assert_eq!((hr.onset_ms, hr.signal_idx, hr.cause), (1000, HR, HR_LOW));
    let asys = find(&a, alarm_id::ASYSTOLE).unwrap();
    assert_eq!((asys.prio, asys.signal_idx), (3, ECG));
    assert_eq!(find(&a, alarm_id::APNEA).unwrap().signal_idx, RESP);
    let off = find(&a, alarm_id::technical(TECH_SENSOR_OFF, SPO2)).unwrap();
    assert_eq!((off.prio, off.technical, off.signal_idx), (1, true, SPO2));
    assert_eq!(a.iter().count(), 4);
}

#[test]
fn medium_alarm_ends_with_its_cause() {
    let mut a = Alarms::new();
    pass(&mut a, &[HR_LOW], 1000);
    assert!(pass(&mut a, &[], 2000));
    assert_eq!(a.iter().count(), 0);
    assert_eq!(a.annunciation(2000).audio, None);
}

#[test]
fn unacknowledged_high_alarm_latches_and_keeps_sounding() {
    let mut a = Alarms::new();
    pass(&mut a, &[SPO2_HIGH], 1000);
    assert!(pass(&mut a, &[], 2000));
    let x = find(&a, alarm_id::limit(SPO2, 1)).unwrap();
    assert_eq!((x.phase, x.acknowledged), (Phase::Latched, false));
    let ann = a.annunciation(60_000);
    assert_eq!((ann.audio, ann.lamp_high), (Some(3), true));
    // A press with only latched alarms clears them and starts no pause.
    assert!(key(&mut a, 61_000).is_empty());
    assert_eq!(a.iter().count(), 0);
    assert_eq!(a.pause_remaining_s(61_000), 0);
    assert!(!a.annunciation(61_000).audio_paused);
}

#[test]
fn acknowledged_high_alarm_clears_by_itself() {
    let mut a = Alarms::new();
    pass(&mut a, &[SPO2_HIGH], 1000);
    key(&mut a, 1500);
    let x = find(&a, alarm_id::limit(SPO2, 1)).unwrap();
    assert_eq!((x.phase, x.acknowledged), (Phase::Active, true));
    pass(&mut a, &[], 2000);
    assert_eq!(a.iter().count(), 0);
}

#[test]
fn press_acknowledges_pauses_and_clears_latches() {
    let mut a = Alarms::new();
    pass(&mut a, &[SPO2_HIGH, HR_LOW], 1000);
    pass(&mut a, &[HR_LOW], 2000); // SpO2 high is now latched
    assert_eq!(a.annunciation(2000).audio, Some(3));
    key(&mut a, 3000);
    assert!(find(&a, alarm_id::limit(SPO2, 1)).is_none()); // latched: cleared
    assert!(find(&a, alarm_id::limit(HR, 0)).unwrap().acknowledged);
    let ann = a.annunciation(3000);
    assert_eq!(
        (ann.audio, ann.audio_paused, ann.lamp_medium),
        (None, true, true)
    ); // lamps stay
    assert_eq!(a.pause_remaining_s(3000), 120);
    assert_eq!(a.pause_remaining_s(3001), 120);
    assert_eq!(a.pause_remaining_s(122_999), 1);
}

#[test]
fn pause_expires_and_audio_resumes_for_a_persisting_alarm() {
    let mut a = Alarms::new();
    pass(&mut a, &[HR_LOW], 1000);
    key(&mut a, 1000);
    pass(&mut a, &[HR_LOW], 120_999);
    assert_eq!(a.annunciation(120_999).audio, None);
    pass(&mut a, &[HR_LOW], 121_000);
    let ann = a.annunciation(121_000);
    assert_eq!((ann.audio, ann.audio_paused), (Some(2), false));
    assert_eq!(a.pause_remaining_s(121_000), 0);
}

#[test]
fn press_during_a_pause_ends_it_and_does_nothing_else() {
    let mut a = Alarms::new();
    pass(&mut a, &[HR_LOW], 1000);
    key(&mut a, 1000);
    pass(&mut a, &[HR_LOW, SENSOR_OFF], 2000); // (a new alarm also ends the pause)
    key(&mut a, 2500); // acknowledges the new one, pauses again
    assert!(a.annunciation(2600).audio_paused);
    let before: Vec<Alarm> = a.iter().copied().collect();
    assert!(key(&mut a, 3000).is_empty()); // ends the pause
    assert!(!a.annunciation(3000).audio_paused);
    assert_eq!(a.iter().copied().collect::<Vec<_>>(), before);
    assert_eq!(a.annunciation(3000).audio, Some(2));
}

// Review Focus 4.
#[test]
fn a_new_alarm_ends_the_pause_at_once() {
    let mut a = Alarms::new();
    pass(&mut a, &[HR_LOW], 1000);
    key(&mut a, 1000);
    assert_eq!(a.annunciation(5000).audio, None);
    pass(&mut a, &[HR_LOW, SPO2_HIGH], 5000);
    let ann = a.annunciation(5000);
    assert_eq!((ann.audio, ann.audio_paused), (Some(3), false));
    assert!(!find(&a, alarm_id::limit(SPO2, 1)).unwrap().acknowledged);
    assert!(find(&a, alarm_id::limit(HR, 0)).unwrap().acknowledged);
}

// Review Focus 4.
#[test]
fn equipment_failure_sounds_through_a_pause() {
    let mut a = Alarms::new();
    pass(&mut a, &[BATTERY, EQUIPMENT], 1000);
    key(&mut a, 1000);
    let ann = a.annunciation(2000);
    assert_eq!(
        (ann.audio, ann.equipment_failure, ann.audio_paused),
        (Some(3), true, true)
    );
    pass(&mut a, &[BATTERY], 3000); // equipment failure went away while acknowledged
    let ann = a.annunciation(3000);
    assert_eq!((ann.audio, ann.equipment_failure), (None, false));
}

#[test]
fn relatched_alarm_becomes_active_and_unacknowledged_again() {
    let mut a = Alarms::new();
    pass(&mut a, &[SPO2_HIGH], 1000);
    pass(&mut a, &[], 2000);
    pass(&mut a, &[SPO2_HIGH], 9000);
    let x = find(&a, alarm_id::limit(SPO2, 1)).unwrap();
    assert_eq!(
        (x.phase, x.acknowledged, x.onset_ms),
        (Phase::Active, false, 9000)
    );
}

// Final review, important 8: only a sensor the DRIVER reports as off is
// disarmed.  "No valid data" alone (a probe on the patient reading badly)
// must never switch supervision off.
#[test]
fn key_disarms_only_sensors_reported_off() {
    let mut a = Alarms::new();
    let stale_hr = Cause::Technical {
        code: TECH_STALE_SIGNAL,
        signal_idx: HR,
    };
    let lead_off = Cause::Technical {
        code: TECH_LEAD_OFF,
        signal_idx: ECG,
    };
    pass(
        &mut a,
        &[SENSOR_OFF, stale_hr, lead_off, BATTERY, HR_LOW],
        1000,
    );
    let mut d = key(&mut a, 1000);
    d.sort_unstable();
    assert_eq!(d, [ECG, SPO2], "not HR: it is only stale");
    // With nothing active the key does nothing.
    let mut quiet = Alarms::new();
    let seq = quiet.seq();
    assert!(key(&mut quiet, 1).is_empty());
    assert_eq!(quiet.seq(), seq);
    assert!(!quiet.annunciation(1).audio_paused);
}

#[test]
fn top_orders_by_priority_then_onset_and_reports_the_total() {
    let mut a = Alarms::new();
    pass(&mut a, &[BATTERY], 1000);
    pass(&mut a, &[BATTERY, HR_LOW], 2000);
    pass(&mut a, &[BATTERY, HR_LOW, SPO2_HIGH, SPO2_MED], 3000);
    pass(
        &mut a,
        &[BATTERY, HR_LOW, SPO2_HIGH, SPO2_MED, Cause::Asystole],
        4000,
    );
    let mut out = [Alarm::EMPTY; 10];
    let (n, total) = a.top(&mut out);
    assert_eq!((n, total), (5, 5));
    let ids: Vec<u16> = out[..n].iter().map(|x| x.id).collect();
    assert_eq!(
        ids,
        [
            alarm_id::limit(SPO2, 1), // high, 3000
            alarm_id::ASYSTOLE,       // high, 4000
            alarm_id::limit(HR, 0),   // medium, 2000
            alarm_id::limit(SPO2, 0), // medium, 3000
            alarm_id::technical(TECH_BATTERY_LOW, SIGNAL_NONE),
        ]
    );
    // More than ten alarms: the ten best, and the real count.
    let mut many = Alarms::new();
    let causes: Vec<Cause> = (0..14)
        .map(|s| Cause::Technical {
            code: TECH_SENSOR_OFF,
            signal_idx: s,
        })
        .chain([Cause::Asystole])
        .collect();
    pass(&mut many, &causes, 1000);
    let (n, total) = many.top(&mut out);
    assert_eq!((n, total), (10, 15));
    assert_eq!(out[0].id, alarm_id::ASYSTOLE);
}

#[test]
fn seq_changes_only_when_the_host_must_redraw() {
    let mut a = Alarms::new();
    let s0 = a.seq();
    assert!(!pass(&mut a, &[], 1000));
    assert_eq!(a.seq(), s0);
    assert!(pass(&mut a, &[SPO2_HIGH], 2000));
    let s1 = a.seq();
    assert_ne!(s1, s0);
    assert!(!pass(&mut a, &[SPO2_HIGH], 3000)); // unchanged pass
    assert_eq!(a.seq(), s1);
    // The value in the alarm text changed.
    let worse = Cause::Limit {
        signal_idx: SPO2,
        limit_idx: 1,
        low: true,
        value_x10: 800,
        limit_x10: 850,
    };
    assert!(pass(&mut a, &[worse], 4000));
    let s2 = a.seq();
    assert_ne!(s2, s1);
    assert_eq!(find(&a, alarm_id::limit(SPO2, 1)).unwrap().onset_ms, 2000); // same alarm
    key(&mut a, 5000); // acknowledge + pause
    let s3 = a.seq();
    assert_ne!(s3, s2);
    assert!(pass(&mut a, &[], 6000)); // ended
    assert_ne!(a.seq(), s3);
    // Pause expiry is a change too (the host shows the pause state).
    let mut b = Alarms::new();
    pass(&mut b, &[HR_LOW], 0);
    key(&mut b, 0);
    let s = b.seq();
    assert!(!pass(&mut b, &[HR_LOW], 119_999));
    assert!(pass(&mut b, &[HR_LOW], 120_000));
    assert_ne!(b.seq(), s);
}

#[test]
fn latching_follows_the_table_policy() {
    // FIXTURE latches high alarms; a medium one never latches even if unacknowledged.
    let mut a = Alarms::new();
    pass(&mut a, &[HR_LOW, Cause::Asystole], 1000);
    pass(&mut a, &[], 2000);
    assert!(find(&a, alarm_id::limit(HR, 0)).is_none());
    assert_eq!(find(&a, alarm_id::ASYSTOLE).unwrap().phase, Phase::Latched);
}

// Host-origin technical alarms (display failure, link errors, catalog
// mismatch) are raised by what the host does.  If they took part in the
// pause, a host could change what a key press does to physiological alarms
// (spec G3), so they stand outside it: they never end a pause, they are not
// silenced by one, and acknowledging them never starts one.

const DISPLAY_FAIL: Cause = Cause::Technical {
    code: TECH_DISPLAY_FAIL,
    signal_idx: SIGNAL_NONE,
};
const LINK_ERRORS: Cause = Cause::Technical {
    code: TECH_LINK_ERRORS,
    signal_idx: SIGNAL_NONE,
};

#[test]
fn host_origin_alarm_does_not_end_a_pause_and_sounds_through_it() {
    let mut a = Alarms::new();
    pass(&mut a, &[HR_LOW], 1000);
    key(&mut a, 1000);
    pass(&mut a, &[HR_LOW, DISPLAY_FAIL], 5000);
    let ann = a.annunciation(5000);
    assert!(
        ann.audio_paused,
        "the pause is not ended by a host-origin alarm"
    );
    assert_eq!(ann.audio, Some(2), "but the display failure itself sounds");
    assert_eq!(a.pause_remaining_s(5000), 116);
    // Acknowledging it silences it and ends the running pause (a press
    // during a pause always does), exactly as without the host alarm.
    key(&mut a, 6000);
    let ann = a.annunciation(6000);
    assert_eq!((ann.audio, ann.audio_paused), (Some(2), false)); // HR low sounds again
    assert!(
        find(&a, alarm_id::technical(TECH_DISPLAY_FAIL, SIGNAL_NONE))
            .unwrap()
            .acknowledged
    );
}

#[test]
fn acknowledging_only_a_host_origin_alarm_starts_no_pause() {
    let mut a = Alarms::new();
    pass(&mut a, &[LINK_ERRORS], 1000);
    assert_eq!(a.annunciation(1000).audio, Some(1));
    key(&mut a, 2000);
    let ann = a.annunciation(2000);
    assert_eq!(
        (ann.audio, ann.audio_paused, ann.lamp_low),
        (None, false, true)
    );
    // A physiological alarm arriving now is heard at once.
    pass(&mut a, &[LINK_ERRORS, HR_LOW], 3000);
    assert_eq!(a.annunciation(3000).audio, Some(2));
}

#[test]
fn key_effect_on_other_alarms_is_the_same_with_or_without_a_host_alarm() {
    for with_host in [false, true] {
        let extra: &[Cause] = if with_host {
            &[DISPLAY_FAIL, LINK_ERRORS]
        } else {
            &[]
        };
        let all = |base: &[Cause]| [base, extra].concat();
        let mut a = Alarms::new();
        pass(&mut a, &all(&[SPO2_HIGH]), 1000);
        pass(&mut a, &all(&[]), 2000); // latched
        key(&mut a, 3000); // only a latched alarm: cleared, no pause
        assert!(
            find(&a, alarm_id::limit(SPO2, 1)).is_none(),
            "host={with_host}"
        );
        assert!(!a.annunciation(3000).audio_paused, "host={with_host}");
        pass(&mut a, &all(&[HR_LOW]), 4000);
        key(&mut a, 5000);
        assert!(a.annunciation(5000).audio_paused, "host={with_host}");
        assert!(
            find(&a, alarm_id::limit(HR, 0)).unwrap().acknowledged,
            "host={with_host}"
        );
    }
}

// Final review, important 3: an acknowledged host-origin alarm must not stay
// silent for as long as it persists.  Its acknowledgement lasts one pause
// duration, like the pause does for the other alarms.
#[test]
fn acknowledged_host_origin_alarm_sounds_again_after_the_pause_time() {
    let mut a = Alarms::new();
    pass(&mut a, &[DISPLAY_FAIL], 1000);
    key(&mut a, 2000);
    pass(&mut a, &[DISPLAY_FAIL], 121_999);
    assert_eq!(a.annunciation(121_999).audio, None);
    let seq = a.seq();
    assert!(pass(&mut a, &[DISPLAY_FAIL], 122_000));
    assert_eq!(a.annunciation(122_000).audio, Some(2));
    assert_ne!(a.seq(), seq);
    assert!(
        !find(&a, alarm_id::technical(TECH_DISPLAY_FAIL, SIGNAL_NONE))
            .unwrap()
            .acknowledged
    );
}

// The audio owed to the alarms a host cannot raise is reported separately,
// so tests can compare it whatever the host is doing.
#[test]
fn own_audio_ignores_host_origin_alarms() {
    let mut a = Alarms::new();
    pass(&mut a, &[DISPLAY_FAIL, LINK_ERRORS], 1000);
    let ann = a.annunciation(1000);
    assert_eq!((ann.audio, ann.audio_own), (Some(2), None));
    pass(&mut a, &[DISPLAY_FAIL, HR_LOW, SPO2_HIGH], 2000);
    let ann = a.annunciation(2000);
    assert_eq!((ann.audio, ann.audio_own), (Some(3), Some(3)));
    key(&mut a, 3000);
    let ann = a.annunciation(3000);
    assert_eq!((ann.audio, ann.audio_own), (None, None));
}

// More alarms than any table can raise still never drops one silently.
#[test]
fn every_possible_alarm_has_a_slot() {
    use nxsafe_core::{MAX_LIMITS, MAX_SIGNALS, MAX_TECH_SLOTS};
    assert!(nxsafe_core::alarms::MAX_ALARMS >= MAX_LIMITS + 2 + MAX_TECH_SLOTS + MAX_SIGNALS + 5);
}
