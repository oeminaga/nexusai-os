//! Host watch: is the display still to be trusted (alarm-core plan Task 5).

mod common;
use common::*;
use nxsafe_core::hostwatch::{HostWatch, Sent};
use nxsafe_link::endpoint::{DISPLAY_FAIL_MS, PEER_SILENT_MS};
use nxsafe_link::msg::*;
use nxsafe_link::token::display_token;

const GRACE: u64 = 30_000; // FIXTURE host_boot_grace_ms
const RESET_AFTER: u64 = 10_000; // FIXTURE ap_reset_after_ms

fn numeric(signal_idx: u16, part: u8, text: &'static str) -> NumericEntry<'static> {
    NumericEntry {
        signal_idx,
        part,
        quality: QUALITY_OK,
        value_x10: 0,
        text,
        unit: "u",
    }
}

const ALARMS: [AlarmEntry<'static>; 4] = [
    AlarmEntry {
        alarm_id: 1,
        signal_idx: ECG,
        priority: 3,
        flags: 0,
        onset_ms: 0,
        text: "ASYSTOLE",
    },
    AlarmEntry {
        alarm_id: 2,
        signal_idx: HR,
        priority: 2,
        flags: 0,
        onset_ms: 0,
        text: "HR LOW 45 < 50",
    },
    AlarmEntry {
        alarm_id: 3,
        signal_idx: SPO2,
        priority: 2,
        flags: 0,
        onset_ms: 0,
        text: "SpO2 LOW 88 < 90",
    },
    AlarmEntry {
        alarm_id: 4,
        signal_idx: RR,
        priority: 1,
        flags: 0,
        onset_ms: 0,
        text: "NO DATA",
    },
];

fn numerics() -> [NumericEntry<'static>; 7] {
    [
        numeric(HR, NONE, "72"),
        numeric(SPO2, NONE, "97"),
        numeric(RR, NONE, "14"),
        numeric(NIBP, 0, "120"),
        numeric(NIBP, 1, "80"),
        numeric(NIBP, 2, "93"),
        numeric(TEMP, NONE, "36.8"), // not required on screen
    ]
}
const REQUIRED_MASK: u16 = 0b011_1111;

fn sent<'a>(alarms: &'a [AlarmEntry<'a>], nums: &'a [NumericEntry<'a>]) -> Sent<'a> {
    Sent {
        alarm_seq: 5,
        alarm_changed_ms: 0,
        alarms,
        block_seq: 9,
        block_changed_ms: 0,
        numerics: nums,
    }
}

/// A heartbeat a correct host would send for `s`, showing `shown` alarms.
fn good(s: &Sent<'_>, shown: u8, mask: u16, frame_counter: u32) -> Heartbeat {
    Heartbeat {
        rendered_alarm_seq: s.alarm_seq,
        alarms_shown: shown,
        rendered_block_seq: s.block_seq,
        shown_mask: mask,
        token: display_token(s.alarms, shown, s.numerics, mask),
        frame_counter,
    }
}

/// Runs heartbeats every 100 ms from `from` to `to`; `make` builds each one.
fn run(w: &mut HostWatch, s: &Sent<'_>, from: u64, to: u64, make: &dyn Fn(u32) -> Heartbeat) {
    let mut t = from;
    while t <= to {
        w.heartbeat(&FIXTURE, &make((t / 100) as u32), s, t);
        w.tick(&FIXTURE, 0, t);
        t += 100;
    }
}

/// A watch whose host has been healthy long enough to be past boot grace.
fn healthy<'a>(s: &Sent<'a>) -> HostWatch {
    let mut w = HostWatch::new(&FIXTURE, 0);
    run(&mut w, s, 0, GRACE + 5000, &|fc| {
        good(s, 3, REQUIRED_MASK, fc)
    });
    assert!(!w.untrusted() && !w.display_failure());
    w
}

const T0: u64 = GRACE + 5100;

/// Feeds `make` heartbeats from T0 and returns when failure was first raised.
fn failure_time(s: &Sent<'_>, make: &dyn Fn(u32) -> Heartbeat) -> Option<u64> {
    let mut w = healthy(s);
    let mut t = T0;
    while t <= T0 + 2 * DISPLAY_FAIL_MS {
        w.heartbeat(&FIXTURE, &make((t / 100) as u32), s, t);
        w.tick(&FIXTURE, 0, t);
        if w.display_failure() {
            return Some(t - T0);
        }
        t += 100;
    }
    None
}

#[test]
fn a_correct_host_stays_trusted() {
    let nums = numerics();
    let s = sent(&ALARMS, &nums);
    let mut w = healthy(&s);
    run(&mut w, &s, T0, T0 + 60_000, &|fc| good(&s, 4, 0x7F, fc));
    assert!(!w.untrusted() && !w.display_failure() && !w.take_ap_reset());
}

#[test]
fn each_check_alone_raises_display_failure_after_the_fail_time() {
    let nums = numerics();
    let s = sent(&ALARMS, &nums);
    let cases: [(&str, Box<dyn Fn(u32) -> Heartbeat>); 7] = [
        (
            "wrong token",
            Box::new(|fc| Heartbeat {
                token: 0xDEAD_BEEF,
                ..good(&s, 3, REQUIRED_MASK, fc)
            }),
        ),
        (
            "frozen frame counter",
            Box::new(|_| good(&s, 3, REQUIRED_MASK, 7)),
        ),
        (
            "stale alarm seq",
            Box::new(|fc| Heartbeat {
                rendered_alarm_seq: 4,
                ..good(&s, 3, REQUIRED_MASK, fc)
            }),
        ),
        (
            "stale numerics seq",
            Box::new(|fc| Heartbeat {
                rendered_block_seq: 8,
                ..good(&s, 3, REQUIRED_MASK, fc)
            }),
        ),
        (
            "too few alarms shown",
            Box::new(|fc| good(&s, 2, REQUIRED_MASK, fc)),
        ),
        ("blank screen", Box::new(|fc| good(&s, 0, 0, fc))),
        (
            "a required numeric missing",
            Box::new(|fc| good(&s, 3, REQUIRED_MASK & !0b10, fc)),
        ),
    ];
    for (name, make) in cases.iter() {
        let at = failure_time(&s, make.as_ref()).unwrap_or_else(|| panic!("{name}: never failed"));
        // The frozen counter is only a failure once it has been frozen for PEER_SILENT_MS.
        let earliest = DISPLAY_FAIL_MS;
        let latest = DISPLAY_FAIL_MS + PEER_SILENT_MS + 100;
        assert!(
            (earliest..=latest).contains(&at),
            "{name}: failed at {at} ms"
        );
    }
}

#[test]
fn silence_raises_untrusted_then_failure() {
    let nums = numerics();
    let s = sent(&ALARMS, &nums);
    let mut w = healthy(&s);
    // No heartbeats at all from T0; the link reports growing silence.
    let mut untrusted_at = None;
    let mut failure_at = None;
    for dt in (0..=3 * DISPLAY_FAIL_MS).step_by(100) {
        w.tick(&FIXTURE, dt, T0 + dt);
        if w.untrusted() && untrusted_at.is_none() {
            untrusted_at = Some(dt);
        }
        if w.display_failure() && failure_at.is_none() {
            failure_at = Some(dt);
        }
    }
    let (u, f) = (untrusted_at.unwrap(), failure_at.unwrap());
    assert!(
        (PEER_SILENT_MS..=2 * PEER_SILENT_MS + 100).contains(&u),
        "untrusted at {u}"
    );
    assert!(
        (DISPLAY_FAIL_MS..=DISPLAY_FAIL_MS + PEER_SILENT_MS + 100).contains(&f),
        "failure at {f}"
    );
    assert!(u < f);
}

#[test]
fn a_short_lag_after_a_change_is_normal() {
    let nums = numerics();
    let mut s = sent(&ALARMS, &nums);
    let mut w = healthy(&s);
    // The alarm list changes at T0; the host is still showing the old one for 300 ms.
    let old = Heartbeat {
        ..good(&s, 3, REQUIRED_MASK, 0)
    };
    s.alarm_seq = 6;
    s.alarm_changed_ms = T0;
    for dt in (0..=300).step_by(100) {
        let hb = Heartbeat {
            frame_counter: 1000 + dt as u32,
            ..old
        };
        w.heartbeat(&FIXTURE, &hb, &s, T0 + dt);
        w.tick(&FIXTURE, 0, T0 + dt);
    }
    run(&mut w, &s, T0 + 400, T0 + 10_000, &|fc| {
        good(&s, 3, REQUIRED_MASK, fc)
    });
    assert!(!w.untrusted() && !w.display_failure());
}

#[test]
fn fewer_alarms_than_slots_need_all_of_them_shown() {
    let nums = numerics();
    let one = [ALARMS[0]];
    let s = sent(&one, &nums);
    assert!(failure_time(&s, &|fc| good(&s, 1, REQUIRED_MASK, fc)).is_none());
    assert!(failure_time(&s, &|fc| good(&s, 0, REQUIRED_MASK, fc)).is_some());
    // No alarm at all: showing none is correct.
    let s = sent(&[], &nums);
    assert!(failure_time(&s, &|fc| good(&s, 0, REQUIRED_MASK, fc)).is_none());
}

#[test]
fn recovery_clears_after_a_sustained_pass() {
    let nums = numerics();
    let s = sent(&ALARMS, &nums);
    let mut w = healthy(&s);
    run(&mut w, &s, T0, T0 + 3000, &|fc| good(&s, 0, 0, fc)); // blank screen
    assert!(w.display_failure() && w.untrusted());
    let back = T0 + 3100;
    run(&mut w, &s, back, back + DISPLAY_FAIL_MS - 200, &|fc| {
        good(&s, 3, REQUIRED_MASK, fc)
    });
    assert!(
        w.display_failure(),
        "not yet: must pass for the whole fail time"
    );
    run(
        &mut w,
        &s,
        back + DISPLAY_FAIL_MS - 100,
        back + DISPLAY_FAIL_MS + 100,
        &|fc| good(&s, 3, REQUIRED_MASK, fc),
    );
    assert!(!w.display_failure() && !w.untrusted());
}

#[test]
fn no_display_failure_during_boot_grace() {
    let mut w = HostWatch::new(&FIXTURE, 1000);
    for t in (1000..1000 + GRACE).step_by(100) {
        w.tick(&FIXTURE, t - 1000, t);
        assert!(!w.display_failure(), "t={t}");
    }
    assert!(
        w.untrusted(),
        "an absent display is not trusted, but it is not an alarm yet"
    );
    w.tick(&FIXTURE, GRACE, 1000 + GRACE);
    assert!(w.display_failure());
}

// Review Focus 5: a host that never comes up is not reset in a loop.
#[test]
fn a_dead_host_gets_a_bounded_number_of_resets() {
    let mut w = HostWatch::new(&FIXTURE, 0);
    let mut resets = Vec::new();
    for t in (0..=600_000u64).step_by(100) {
        w.tick(&FIXTURE, t, t);
        if w.take_ap_reset() {
            resets.push(t);
        }
    }
    assert_eq!(
        resets,
        [
            GRACE + RESET_AFTER,
            GRACE + RESET_AFTER + (GRACE + RESET_AFTER),
            GRACE + RESET_AFTER + 2 * (GRACE + RESET_AFTER),
        ]
    );
    assert!(w.display_failure(), "the alarm stays");
}

#[test]
fn reset_budget_is_restored_after_the_host_recovers() {
    let nums = numerics();
    let s = sent(&ALARMS, &nums);
    let mut w = HostWatch::new(&FIXTURE, 0);
    let mut resets = 0;
    let mut t = 0u64;
    while t <= 200_000 {
        w.tick(&FIXTURE, t, t);
        resets += u32::from(w.take_ap_reset());
        t += 100;
    }
    assert_eq!(resets, 3);
    // The host comes back and behaves for a while...
    run(&mut w, &s, t, t + 10_000, &|fc| {
        good(&s, 3, REQUIRED_MASK, fc)
    });
    assert!(!w.display_failure());
    // ...then dies again: it can be reset again.
    let died = t + 10_100;
    let mut again = 0;
    for dt in (0..=30_000u64).step_by(100) {
        w.tick(&FIXTURE, dt, died + dt);
        again += u32::from(w.take_ap_reset());
    }
    assert_eq!(again, 1);
}

// Final review, critical 2: a host that always claims to be one step behind
// was never checked for content, and the numbers change every second.
#[test]
fn a_host_that_always_lags_with_wrong_content_is_caught() {
    let nums = numerics();
    let mut s = sent(&ALARMS, &nums);
    let mut w = healthy(&s);
    let mut failed_at = None;
    for dt in (0..=20_000u64).step_by(100) {
        let now = T0 + dt;
        if dt % 1000 == 0 {
            s.block_seq += 1; // the numerics change every second
            s.block_changed_ms = now;
        }
        let hb = Heartbeat {
            rendered_alarm_seq: s.alarm_seq,
            alarms_shown: 0,
            rendered_block_seq: s.block_seq - 1, // "still rendering the previous one"
            shown_mask: 0,
            token: 0x1234_5678,
            frame_counter: (now / 100) as u32,
        };
        w.heartbeat(&FIXTURE, &hb, &s, now);
        w.tick(&FIXTURE, 0, now);
        if w.display_failure() && failed_at.is_none() {
            failed_at = Some(dt);
        }
    }
    let at = failed_at.expect("never caught");
    assert!(
        at <= 2 * DISPLAY_FAIL_MS + 1000,
        "caught only after {at} ms"
    );
}

// A sequence number that is not the current one or the one before is not a lag.
#[test]
fn an_arbitrary_old_sequence_number_is_not_tolerated() {
    let nums = numerics();
    let mut s = sent(&ALARMS, &nums);
    let mut w = healthy(&s);
    s.block_seq += 5;
    s.block_changed_ms = T0;
    let hb = Heartbeat {
        rendered_block_seq: s.block_seq - 3,
        ..good(&s, 3, REQUIRED_MASK, 1)
    };
    let mut failed = false;
    for dt in (0..=400u64).step_by(100) {
        w.heartbeat(
            &FIXTURE,
            &Heartbeat {
                frame_counter: 100 + dt as u32,
                ..hb
            },
            &s,
            T0 + dt,
        );
        w.tick(&FIXTURE, 0, T0 + dt);
    }
    for dt in (500..=3000u64).step_by(100) {
        w.heartbeat(
            &FIXTURE,
            &Heartbeat {
                frame_counter: 100 + dt as u32,
                ..hb
            },
            &s,
            T0 + dt,
        );
        w.tick(&FIXTURE, 0, T0 + dt);
        failed |= w.display_failure();
    }
    assert!(failed);
}

// An honest host that renders 200 ms behind content changing every second
// is still trusted: it verifies most of the time.
#[test]
fn an_honest_host_with_render_lag_stays_trusted() {
    let nums = numerics();
    let mut s = sent(&ALARMS, &nums);
    let mut w = healthy(&s);
    for dt in (0..=60_000u64).step_by(100) {
        let now = T0 + dt;
        if dt % 1000 == 0 {
            s.block_seq += 1;
            s.block_changed_ms = now;
        }
        // For 200 ms after a change it still reports the previous block.
        let lagging = dt % 1000 < 200;
        let mut hb = good(&s, 3, REQUIRED_MASK, (now / 100) as u32);
        if lagging {
            hb.rendered_block_seq = s.block_seq - 1;
            hb.token = 0; // whatever: the previous content is no longer known
        }
        w.heartbeat(&FIXTURE, &hb, &s, now);
        w.tick(&FIXTURE, 0, now);
        assert!(!w.display_failure() && !w.untrusted(), "t+{dt}");
    }
}
