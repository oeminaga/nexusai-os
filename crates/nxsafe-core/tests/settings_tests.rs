//! Settings: staging, hardware confirm, two-copy storage (alarm-core plan Task 4).

mod common;
use common::*;
use nxsafe_core::conditions::limit_index;
use nxsafe_core::settings::{Settings, CONFIRM_PAGE_MS};
use nxsafe_link::msg::*;

fn entry(signal_idx: u16, part: u8, field: u8, value: i32) -> SettingEntry {
    SettingEntry {
        signal_idx,
        part,
        field,
        value,
    }
}

fn fresh() -> (Settings, MemStorage) {
    let mut st = MemStorage::blank();
    let (s, bad) = Settings::load(&FIXTURE, &mut st);
    assert!(!bad);
    (s, st)
}

/// Propose, wait until every page was shown, press CONFIRM.
fn apply(
    s: &mut Settings,
    st: &mut MemStorage,
    id: u32,
    entries: &[SettingEntry],
    now: u64,
) -> u64 {
    assert_eq!(s.propose(&FIXTURE, id, entries, now), STAGED_PENDING);
    let shown = now + entries.len() as u64 * CONFIRM_PAGE_MS;
    s.tick(&FIXTURE, shown);
    assert!(s.confirm_key(&FIXTURE, st, shown), "confirm refused");
    shown
}

/// Like `apply`, but the outcome of the key press is not asserted: used when
/// the write is cut short, where a real device would be dead by then.
fn attempt(s: &mut Settings, st: &mut MemStorage, id: u32, entries: &[SettingEntry], now: u64) {
    assert_eq!(s.propose(&FIXTURE, id, entries, now), STAGED_PENDING);
    let shown = now + entries.len() as u64 * CONFIRM_PAGE_MS;
    s.tick(&FIXTURE, shown);
    s.confirm_key(&FIXTURE, st, shown);
}

fn hr_limit(s: &Settings) -> (Option<i32>, Option<i32>, bool) {
    let v = s
        .limits()
        .get(limit_index(&FIXTURE, HR, 0).unwrap())
        .unwrap();
    (v.lo_x10, v.hi_x10, v.enabled)
}

fn outcome(s: &mut Settings) -> (u8, u32, u8) {
    assert!(s.take_echo());
    let h = s.echo_head();
    (h.staged, h.proposal_id, h.reject_reason)
}

#[test]
fn blank_storage_gives_table_defaults() {
    let (s, st) = fresh();
    assert_eq!(hr_limit(&s), (Some(500), Some(1200), true));
    assert_eq!((s.unit(0), s.unit(1), s.rev()), (0, 0, 0));
    assert!(st.writes.is_empty());
}

#[test]
fn corrupt_storage_is_reported() {
    let (mut s, mut st) = fresh();
    apply(
        &mut s,
        &mut st,
        1,
        &[entry(HR, NONE, FIELD_HI_MEDIUM, 1300)],
        0,
    );
    st.slots[0][20] ^= 0xFF;
    let (again, bad) = Settings::load(&FIXTURE, &mut st);
    assert!(bad, "the only copy is corrupt: defaults, and say so");
    assert_eq!(hr_limit(&again), (Some(500), Some(1200), true));
}

#[test]
fn applied_change_is_persisted_and_reloaded() {
    let (mut s, mut st) = fresh();
    apply(
        &mut s,
        &mut st,
        7,
        &[
            entry(HR, NONE, FIELD_HI_MEDIUM, 1300),
            entry(HR, NONE, FIELD_LO_MEDIUM, 450),
            entry(SETTING_UNIT, 1, 0, 1),
        ],
        1000,
    );
    assert_eq!(hr_limit(&s), (Some(450), Some(1300), true));
    assert_eq!((s.unit(1), s.rev()), (1, 1));
    assert_eq!(outcome(&mut s), (STAGED_APPLIED, 7, 0));
    let (again, bad) = Settings::load(&FIXTURE, &mut st);
    assert!(!bad);
    assert_eq!(hr_limit(&again), (Some(450), Some(1300), true));
    assert_eq!((again.unit(1), again.rev()), (1, 1));
}

#[test]
fn confirm_needs_every_page_shown_first() {
    let (mut s, mut st) = fresh();
    let e = [
        entry(HR, NONE, FIELD_HI_MEDIUM, 1300),
        entry(TEMP, NONE, FIELD_LO_MEDIUM, 350),
    ];
    assert_eq!(s.propose(&FIXTURE, 1, &e, 0), STAGED_PENDING);
    assert_eq!(outcome(&mut s), (STAGED_PENDING, 1, 0));
    let mut b = [0u8; 32];
    assert_eq!(s.staged_line(&FIXTURE, &mut b), Some("1/2 HR HI 130 bpm"));
    assert!(!s.confirm_key(&FIXTURE, &mut st, 100));
    s.tick(&FIXTURE, CONFIRM_PAGE_MS);
    assert_eq!(s.staged_line(&FIXTURE, &mut b), Some("2/2 Temp LO 35.0 C"));
    assert!(!s.confirm_key(&FIXTURE, &mut st, 2 * CONFIRM_PAGE_MS - 1));
    assert_eq!(hr_limit(&s), (Some(500), Some(1200), true));
    s.tick(&FIXTURE, 2 * CONFIRM_PAGE_MS);
    assert!(s.confirm_key(&FIXTURE, &mut st, 2 * CONFIRM_PAGE_MS));
    assert_eq!(hr_limit(&s).1, Some(1300));
    assert_eq!(s.staged_line(&FIXTURE, &mut b), None);
    // A second press does nothing.
    assert!(!s.confirm_key(&FIXTURE, &mut st, 2 * CONFIRM_PAGE_MS + 1));
    assert_eq!(s.rev(), 1);
}

#[test]
fn confirm_with_nothing_staged_does_nothing() {
    let (mut s, mut st) = fresh();
    assert!(!s.confirm_key(&FIXTURE, &mut st, 5000));
    assert!(st.writes.is_empty());
    assert!(!s.take_echo());
}

#[test]
fn unconfirmed_proposal_times_out() {
    let (mut s, mut st) = fresh();
    s.propose(&FIXTURE, 3, &[entry(HR, NONE, FIELD_HI_MEDIUM, 1300)], 1000);
    outcome(&mut s);
    // One page, then the table's confirm timeout (30 s).
    let deadline = 1000 + CONFIRM_PAGE_MS + 30_000;
    s.tick(&FIXTURE, deadline - 1);
    assert!(!s.take_echo());
    s.tick(&FIXTURE, deadline);
    assert_eq!(outcome(&mut s), (STAGED_TIMED_OUT, 3, 0));
    assert!(!s.confirm_key(&FIXTURE, &mut st, deadline));
    assert_eq!(hr_limit(&s), (Some(500), Some(1200), true));
    assert!(st.writes.is_empty());
}

#[test]
fn rejections_carry_their_reason_and_change_nothing() {
    let cases: &[(&[SettingEntry], u8)] = &[
        (&[], REJECT_MALFORMED),
        (
            &[entry(HR, NONE, FIELD_HI_MEDIUM, 2500)],
            REJECT_OUT_OF_BOUNDS,
        ),
        (
            &[entry(HR, NONE, FIELD_LO_MEDIUM, 250)],
            REJECT_OUT_OF_BOUNDS,
        ),
        (
            &[entry(RR, NONE, FIELD_HI_MEDIUM, 300)],
            REJECT_NOT_ADJUSTABLE,
        ), // fixed bounds
        (
            &[entry(SPO2, NONE, FIELD_LO_HIGH, 800)],
            REJECT_NOT_ADJUSTABLE,
        ),
        (&[entry(HR, NONE, FIELD_DELAY_S, 10)], REJECT_NOT_ADJUSTABLE),
        (
            &[entry(SETTING_GLOBAL, 0, GLOBAL_PAUSE_DURATION_S, 600)],
            REJECT_NOT_ADJUSTABLE,
        ),
        (
            &[entry(SETTING_GLOBAL, 0, GLOBAL_MIN_VOLUME, 0)],
            REJECT_NOT_ADJUSTABLE,
        ),
        (&[entry(HR, NONE, FIELD_ENABLED, 0)], REJECT_OUT_OF_BOUNDS), // cannot be disabled
        (&[entry(HR, NONE, FIELD_ENABLED, 2)], REJECT_MALFORMED),
        (&[entry(99, NONE, FIELD_HI_MEDIUM, 1)], REJECT_UNKNOWN),
        (&[entry(ECG, NONE, FIELD_HI_MEDIUM, 1)], REJECT_UNKNOWN), // a wave has no limits
        (&[entry(HR, 1, FIELD_HI_MEDIUM, 1300)], REJECT_UNKNOWN),  // hr has no parts
        (&[entry(NIBP, 1, FIELD_HI_MEDIUM, 900)], REJECT_UNKNOWN), // dia has no limit
        (&[entry(SPO2, NONE, FIELD_HI_MEDIUM, 990)], REJECT_UNKNOWN), // no high side
        (&[entry(HR, NONE, FIELD_HI_HIGH, 1500)], REJECT_UNKNOWN), // no high-priority limit
        (&[entry(HR, NONE, 77, 1)], REJECT_UNKNOWN),
        (&[entry(SETTING_UNIT, 5, 0, 1)], REJECT_UNKNOWN),
        (&[entry(SETTING_UNIT, 1, 0, 2)], REJECT_UNKNOWN),
        (&[entry(SETTING_UNIT, 1, 0, -1)], REJECT_UNKNOWN),
        // Each value is within its bounds, but together lo >= hi.
        (
            &[
                entry(TEMP, NONE, FIELD_LO_MEDIUM, 365),
                entry(TEMP, NONE, FIELD_HI_MEDIUM, 375),
                entry(NIBP, 0, FIELD_LO_MEDIUM, 1000),
                entry(NIBP, 0, FIELD_HI_MEDIUM, 1400),
            ],
            STAGED_NONE, // placeholder: see below, this one is valid
        ),
    ];
    for (i, (entries, reason)) in cases.iter().enumerate() {
        let (mut s, mut st) = fresh();
        let got = s.propose(&FIXTURE, i as u32, entries, 0);
        if *reason == STAGED_NONE {
            assert_eq!(got, STAGED_PENDING, "case {i}");
            continue;
        }
        assert_eq!(got, STAGED_REJECTED, "case {i}");
        assert_eq!(
            outcome(&mut s),
            (STAGED_REJECTED, i as u32, *reason),
            "case {i}"
        );
        s.tick(&FIXTURE, 100_000);
        assert!(!s.confirm_key(&FIXTURE, &mut st, 100_000), "case {i}");
        assert_eq!(hr_limit(&s), (Some(500), Some(1200), true), "case {i}");
        assert!(st.writes.is_empty(), "case {i}");
    }
    // 33 entries.
    let (mut s, _) = fresh();
    let many = [entry(HR, NONE, FIELD_HI_MEDIUM, 1300); 33];
    assert_eq!(s.propose(&FIXTURE, 1, &many, 0), STAGED_REJECTED);
    assert_eq!(outcome(&mut s).2, REJECT_MALFORMED);
}

#[test]
fn crossed_limits_are_rejected() {
    // The fixture's temperature bounds overlap (lo up to 38.0, hi down to
    // 37.5), so values that are each within bounds can still cross.
    let (mut s, _) = fresh();
    let e = [
        entry(TEMP, NONE, FIELD_LO_MEDIUM, 380),
        entry(TEMP, NONE, FIELD_HI_MEDIUM, 375),
    ];
    assert_eq!(s.propose(&FIXTURE, 1, &e, 0), STAGED_REJECTED);
    assert_eq!(outcome(&mut s).2, REJECT_OUT_OF_BOUNDS);
    // lo == hi is crossed too (the default hi is 38.0).
    assert_eq!(
        s.propose(&FIXTURE, 2, &[entry(TEMP, NONE, FIELD_LO_MEDIUM, 380)], 0),
        STAGED_REJECTED
    );
    assert_eq!(outcome(&mut s).2, REJECT_OUT_OF_BOUNDS);
    assert_eq!(
        s.propose(&FIXTURE, 3, &[entry(TEMP, NONE, FIELD_LO_MEDIUM, 379)], 0),
        STAGED_PENDING
    );
}

#[test]
fn second_proposal_is_rejected_while_one_is_pending() {
    let (mut s, mut st) = fresh();
    s.propose(&FIXTURE, 1, &[entry(HR, NONE, FIELD_HI_MEDIUM, 1300)], 0);
    outcome(&mut s);
    assert_eq!(
        s.propose(&FIXTURE, 2, &[entry(HR, NONE, FIELD_HI_MEDIUM, 1100)], 100),
        STAGED_REJECTED
    );
    assert_eq!(outcome(&mut s), (STAGED_REJECTED, 2, REJECT_PENDING));
    // The first is still pending and still confirmable.
    let mut b = [0u8; 32];
    assert_eq!(s.staged_line(&FIXTURE, &mut b), Some("1/1 HR HI 130 bpm"));
    s.tick(&FIXTURE, CONFIRM_PAGE_MS);
    assert!(s.confirm_key(&FIXTURE, &mut st, CONFIRM_PAGE_MS));
    assert_eq!(hr_limit(&s).1, Some(1300));
}

#[test]
fn enable_flag_only_where_the_table_allows() {
    let (mut s, mut st) = fresh();
    // spo2's medium limit can be disabled, its high-priority one cannot, and
    // FIELD_ENABLED addresses every limit of the part.
    assert_eq!(
        s.propose(&FIXTURE, 1, &[entry(SPO2, NONE, FIELD_ENABLED, 0)], 0),
        STAGED_REJECTED
    );
    assert_eq!(outcome(&mut s).2, REJECT_OUT_OF_BOUNDS);
    // Re-enabling is always allowed.
    apply(
        &mut s,
        &mut st,
        2,
        &[entry(SPO2, NONE, FIELD_ENABLED, 1)],
        1000,
    );
}

#[test]
fn staged_lines_name_what_will_change() {
    let (mut s, _) = fresh();
    let e = [
        entry(NIBP, 0, FIELD_LO_MEDIUM, 850),
        entry(SETTING_UNIT, 1, 0, 1),
        entry(SETTING_UNIT, 0, 0, 0),
        entry(SPO2, NONE, FIELD_LO_MEDIUM, 880),
    ];
    assert_eq!(s.propose(&FIXTURE, 1, &e, 0), STAGED_PENDING);
    let mut b = [0u8; 32];
    let mut lines = Vec::new();
    for page in 0..4u64 {
        s.tick(&FIXTURE, page * CONFIRM_PAGE_MS);
        lines.push(s.staged_line(&FIXTURE, &mut b).unwrap().to_string());
    }
    assert_eq!(
        lines,
        [
            "1/4 NIBP sys LO 85 mmHg",
            "2/4 temperature \u{b0}F",
            "3/4 pressure mmHg",
            "4/4 SpO2 LO 88 %"
        ]
    );
}

#[test]
fn real_table_has_no_adjustable_limit_yet() {
    use nxsafe_link::generated::TABLE;
    let mut st = MemStorage::blank();
    let (mut s, _) = Settings::load(&TABLE, &mut st);
    let hr = TABLE.index_of("hr").unwrap();
    assert_eq!(
        s.propose(&TABLE, 1, &[entry(hr, NONE, FIELD_HI_MEDIUM, 1300)], 0),
        STAGED_REJECTED
    );
    assert!(s.take_echo());
    assert_eq!(s.echo_head().reject_reason, REJECT_NOT_ADJUSTABLE);
    // Proposing the current value is not a change and is accepted.
    assert_eq!(
        s.propose(&TABLE, 2, &[entry(hr, NONE, FIELD_HI_MEDIUM, 1200)], 0),
        STAGED_PENDING
    );
}

// Review Focus 2: a power cut at any byte of a settings write.
#[test]
fn power_cut_never_loses_the_settings() {
    for cut in 0..=nxsafe_core::storage::SLOT_LEN {
        // Generation A is safely stored; B's write is cut.
        let (mut s, mut st) = fresh();
        apply(
            &mut s,
            &mut st,
            1,
            &[entry(HR, NONE, FIELD_HI_MEDIUM, 1300)],
            0,
        );
        st.cut_at = Some(cut);
        attempt(
            &mut s,
            &mut st,
            2,
            &[entry(HR, NONE, FIELD_HI_MEDIUM, 1400)],
            10_000,
        );
        let (after, bad) = Settings::load(&FIXTURE, &mut st);
        let hi = hr_limit(&after).1;
        assert!(hi == Some(1300) || hi == Some(1400), "cut {cut}: {hi:?}");
        assert_eq!(
            hi == Some(1400),
            cut == nxsafe_core::storage::SLOT_LEN,
            "cut {cut}"
        );
        assert!(!bad, "cut {cut}");

        // A and B stored; C's write (over A, the older copy) is cut.
        let (mut s, mut st) = fresh();
        apply(
            &mut s,
            &mut st,
            1,
            &[entry(HR, NONE, FIELD_HI_MEDIUM, 1300)],
            0,
        );
        apply(
            &mut s,
            &mut st,
            2,
            &[entry(HR, NONE, FIELD_HI_MEDIUM, 1400)],
            10_000,
        );
        st.cut_at = Some(cut);
        attempt(
            &mut s,
            &mut st,
            3,
            &[entry(HR, NONE, FIELD_HI_MEDIUM, 1500)],
            20_000,
        );
        let (after, bad) = Settings::load(&FIXTURE, &mut st);
        let hi = hr_limit(&after).1;
        assert!(hi == Some(1400) || hi == Some(1500), "cut {cut}: {hi:?}");
        assert!(!bad, "cut {cut}");
        assert_eq!(st.writes, [0, 1, 0], "writes alternate between the copies");
    }
}

#[test]
fn settings_stored_for_another_table_are_not_used() {
    let (mut s, mut st) = fresh();
    apply(
        &mut s,
        &mut st,
        1,
        &[entry(HR, NONE, FIELD_HI_MEDIUM, 1300)],
        0,
    );
    let (other, bad) = Settings::load(&FIXTURE_DELAY, &mut st); // a different digest
    assert_eq!(
        other
            .limits()
            .get(limit_index(&FIXTURE_DELAY, HR, 0).unwrap())
            .unwrap()
            .hi_x10,
        Some(1200)
    );
    assert!(
        bad,
        "the operator must learn that limits went back to defaults"
    );
}

#[test]
fn echo_lists_every_setting() {
    let (mut s, mut st) = fresh();
    apply(&mut s, &mut st, 1, &[entry(SETTING_UNIT, 0, 0, 1)], 0);
    let mut out = [entry(0, 0, 0, 0); 128];
    let n = s.echo_entries(&FIXTURE, &mut out);
    let e = &out[..n];
    assert!(e.contains(&entry(HR, NONE, FIELD_LO_MEDIUM, 500)));
    assert!(e.contains(&entry(HR, NONE, FIELD_HI_MEDIUM, 1200)));
    assert!(e.contains(&entry(HR, NONE, FIELD_ENABLED, 1)));
    assert!(e.contains(&entry(SPO2, NONE, FIELD_LO_MEDIUM, 900)));
    assert!(e.contains(&entry(SPO2, NONE, FIELD_LO_HIGH, 850)));
    assert!(e.contains(&entry(NIBP, 2, FIELD_HI_MEDIUM, 1100)));
    assert!(e.contains(&entry(SETTING_UNIT, 0, 0, 1)));
    assert!(e.contains(&entry(SETTING_UNIT, 1, 0, 0)));
    // One enabled flag per (signal, part), not per limit.
    assert_eq!(
        e.iter()
            .filter(|x| x.signal_idx == SPO2 && x.field == FIELD_ENABLED)
            .count(),
        1
    );
    // hr: lo, hi, enabled; spo2: lo, lo-high, enabled; rr: 3; nibp: sys 3 + map 3; temp: 3; 2 units.
    assert_eq!(n, 3 + 3 + 3 + 6 + 3 + 2);
}

// Final review, important 5: a write that does not take must not be believed.
#[test]
fn failed_write_is_not_applied_and_is_reported() {
    let (mut s, mut st) = fresh();
    apply(
        &mut s,
        &mut st,
        1,
        &[entry(HR, NONE, FIELD_HI_MEDIUM, 1300)],
        0,
    ); // A in slot 0
    st.fail_writes = true;
    assert_eq!(
        s.propose(
            &FIXTURE,
            2,
            &[entry(HR, NONE, FIELD_HI_MEDIUM, 1400)],
            10_000
        ),
        STAGED_PENDING
    );
    s.tick(&FIXTURE, 10_000 + CONFIRM_PAGE_MS);
    assert!(!s.confirm_key(&FIXTURE, &mut st, 10_000 + CONFIRM_PAGE_MS));
    assert_eq!(
        hr_limit(&s).1,
        Some(1300),
        "the settings in force are the stored ones"
    );
    assert!(s.storage_failed());
    assert!(s.take_echo());
    let h = s.echo_head();
    assert_eq!(
        (h.staged, h.proposal_id, h.reject_reason),
        (STAGED_REJECTED, 2, REJECT_STORAGE)
    );
    assert_eq!(s.rev(), 1);
    // The next write, cut by a power loss, still cannot take the good copy with it.
    st.fail_writes = false;
    st.cut_at = Some(100);
    attempt(
        &mut s,
        &mut st,
        3,
        &[entry(HR, NONE, FIELD_HI_MEDIUM, 1500)],
        20_000,
    );
    let (after, bad) = Settings::load(&FIXTURE, &mut st);
    assert_eq!(hr_limit(&after).1, Some(1300));
    assert!(!bad);
}

/// A stored slot with a valid checksum whose first limit record is replaced.
fn crafted(st: &mut MemStorage, lo: i32, hi: i32, flags: u8) {
    let slot = &mut st.slots[0];
    // HR is signal 1 in the fixture; signal 0 (a wave) has no limits, so its
    // limit record is the first, at offset 28.
    slot[28..32].copy_from_slice(&lo.to_le_bytes());
    slot[32..36].copy_from_slice(&hi.to_le_bytes());
    slot[36] = flags;
    let crc = nxsafe_link::crc::crc32c(&[&slot[..316]]);
    slot[316..].copy_from_slice(&crc.to_le_bytes());
}

// Final review, important 6: the checksum is not a secret, so a stored slot
// is only as trustworthy as its contents.
#[test]
fn stored_settings_are_revalidated_against_the_table() {
    let cases: [(i32, i32, u8, &str); 6] = [
        (500, 2500, 0b111, "hi above its hard bound"),
        (250, 1200, 0b111, "lo below its hard bound"),
        (
            500,
            1200,
            0b110,
            "a limit that cannot be disabled is disabled",
        ),
        (500, 1200, 0b101, "the low side was deleted"),
        (500, 1200, 0b011, "the high side was deleted"),
        (600, 1000, 0b001, "both sides deleted"),
    ];
    for (lo, hi, flags, what) in cases {
        let (mut s, mut st) = fresh();
        apply(
            &mut s,
            &mut st,
            1,
            &[entry(HR, NONE, FIELD_HI_MEDIUM, 1300)],
            0,
        );
        crafted(&mut st, lo, hi, flags);
        let (after, bad) = Settings::load(&FIXTURE, &mut st);
        assert!(bad, "{what}: must be treated as corrupt");
        assert_eq!(hr_limit(&after), (Some(500), Some(1200), true), "{what}");
    }
    // The same record with values inside the bounds is accepted.
    let (mut s, mut st) = fresh();
    apply(
        &mut s,
        &mut st,
        1,
        &[entry(HR, NONE, FIELD_HI_MEDIUM, 1300)],
        0,
    );
    crafted(&mut st, 550, 1100, 0b111);
    let (after, bad) = Settings::load(&FIXTURE, &mut st);
    assert!(!bad);
    assert_eq!(hr_limit(&after), (Some(550), Some(1100), true));
}
