//! The core end to end against a host endpoint (alarm-core plan Task 6).

mod common;
use common::*;
use nxsafe_core::alarms::Phase;
use nxsafe_core::engine::{Core, Key};
use nxsafe_core::settings::CONFIRM_PAGE_MS;
use nxsafe_link::alarm_id;
use nxsafe_link::endpoint::{Endpoint, Event, Identity, LinkState, Role};
use nxsafe_link::frame::MAX_FRAME;
use nxsafe_link::msg::{self, *};
use nxsafe_link::table::Table;
use nxsafe_link::token::display_token;

const KEY: [u8; 32] = [0x42; 32];

#[derive(Clone, Copy, PartialEq)]
enum Host {
    /// Sends nothing after the handshake.
    Quiet,
    /// Reports exactly what it received, as a correct host would.
    Correct,
}

struct Rig {
    core: Core<TestPlatform, MemStorage>,
    host: Endpoint<TestPlatform>,
    mode: Host,
    now: u64,
    frame_counter: u32,
    alarm_state: Vec<u8>,
    numerics: Vec<u8>,
    tech: Vec<u8>,
    echoes: Vec<(SettingsEchoHead, Vec<SettingEntry>)>,
    received: usize,
}

fn identity(table: &Table) -> Identity {
    Identity {
        fw_version: 1,
        fw_hash: [7; 32],
        catalog_digest: table.digest,
    }
}

impl Rig {
    fn with(table: &'static Table, storage: MemStorage, mode: Host) -> Rig {
        Rig::with_host_table(table, table, storage, mode)
    }

    fn with_host_table(
        table: &'static Table,
        host_table: &'static Table,
        storage: MemStorage,
        mode: Host,
    ) -> Rig {
        let core = Core::new(
            table,
            TestPlatform {
                next_nonce: [0x20; 16],
            },
            storage,
            KEY,
            identity(table),
            0,
        );
        let host = Endpoint::new(
            Role::Host,
            TestPlatform {
                next_nonce: [0x10; 16],
            },
            KEY,
            identity(host_table),
        );
        let mut rig = Rig {
            core,
            host,
            mode,
            now: 0,
            frame_counter: 0,
            alarm_state: Vec::new(),
            numerics: Vec::new(),
            tech: Vec::new(),
            echoes: Vec::new(),
            received: 0,
        };
        rig.handshake();
        rig
    }

    fn new(mode: Host) -> Rig {
        Rig::with(&FIXTURE, MemStorage::blank(), mode)
    }

    fn handshake(&mut self) {
        let (mut a, mut b) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
        let n = self.host.start_handshake(self.now, &mut a).unwrap();
        let n = self.core.link_rx(&a[..n], self.now, &mut b);
        let Ok(Event::Established { reply_len, .. }) = self.host.receive(&b[..n], self.now, &mut a)
        else {
            panic!("handshake")
        };
        assert_eq!(self.core.link_rx(&a[..reply_len], self.now, &mut b), 0);
        assert_eq!(self.core.link_state(), LinkState::Established);
    }

    fn host_send(&mut self, t: MsgType, payload: &[u8]) {
        let (mut f, mut r) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
        let n = self.host.send(t, payload, self.now, &mut f).unwrap();
        self.core.link_rx(&f[..n], self.now, &mut r);
    }

    fn heartbeat(&mut self) {
        let alarms: Vec<AlarmEntry> = match msg::decode(MsgType::AlarmState, &self.alarm_state) {
            Ok(Message::AlarmState(a)) => a.entries().collect(),
            _ => Vec::new(),
        };
        let nums: Vec<NumericEntry> = match msg::decode(MsgType::Numerics, &self.numerics) {
            Ok(Message::Numerics(n)) => n.entries().collect(),
            _ => Vec::new(),
        };
        let seq = |b: &[u8]| {
            b.get(..4)
                .map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()))
        };
        let shown = alarms.len() as u8;
        let mask = (1u32 << nums.len()).wrapping_sub(1) as u16;
        self.frame_counter += 1;
        let hb = Heartbeat {
            rendered_alarm_seq: seq(&self.alarm_state),
            alarms_shown: shown,
            rendered_block_seq: seq(&self.numerics),
            shown_mask: mask,
            token: display_token(&alarms, shown, &nums, mask),
            frame_counter: self.frame_counter,
        };
        let mut p = [0u8; 32];
        let n = msg::encode_heartbeat(&hb, &mut p).unwrap();
        self.host_send(MsgType::Heartbeat, &p[..n]);
    }

    /// Advances in 10 ms steps: tick, deliver everything the core sends, and
    /// (for a correct host) answer with a heartbeat every 100 ms.
    fn run(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 10;
            self.core.tick(self.now);
            self.drain();
            if self.mode == Host::Correct && self.now % 100 == 0 {
                self.heartbeat();
            }
        }
    }

    fn drain(&mut self) {
        let (mut f, mut r) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
        for _ in 0..64 {
            let n = self.core.next_frame(self.now, &mut f);
            if n == 0 {
                return;
            }
            self.received += 1;
            match self.host.receive(&f[..n], self.now, &mut r) {
                Ok(Event::Message { msg, .. }) => match msg {
                    Message::AlarmState(_) => {
                        self.alarm_state = nxsafe_link::frame::decode(&f[..n])
                            .unwrap()
                            .payload
                            .to_vec()
                    }
                    Message::Numerics(_) => {
                        self.numerics = nxsafe_link::frame::decode(&f[..n])
                            .unwrap()
                            .payload
                            .to_vec()
                    }
                    Message::TechStatus(_) => {
                        self.tech = nxsafe_link::frame::decode(&f[..n])
                            .unwrap()
                            .payload
                            .to_vec()
                    }
                    Message::SettingsEcho(e) => self.echoes.push((e.head, e.entries().collect())),
                    other => panic!("unexpected {other:?}"),
                },
                other => panic!("host rejected a core frame: {other:?}"),
            }
        }
        panic!("the core never stops sending");
    }

    fn alarms(&self) -> Vec<(u16, u8, u8, String)> {
        match msg::decode(MsgType::AlarmState, &self.alarm_state) {
            Ok(Message::AlarmState(a)) => a
                .entries()
                .map(|e| (e.alarm_id, e.priority, e.flags, e.text.to_string()))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn numeric(&self, signal: u16, part: u8) -> (String, String, u8) {
        let Ok(Message::Numerics(n)) = msg::decode(MsgType::Numerics, &self.numerics) else {
            panic!("no numerics yet")
        };
        let e = n
            .entries()
            .find(|e| e.signal_idx == signal && e.part == part)
            .expect("numeric present");
        (e.text.to_string(), e.unit.to_string(), e.quality)
    }

    fn ok(&mut self, signal: u16, part: u8, value: i32) {
        self.core
            .measurement(signal, part, value, QUALITY_OK, self.now);
    }

    /// Normal vitals, repeated every `run` step would be noise; tests call
    /// this each simulated second.
    fn vitals(&mut self, hr: i32, spo2: i32) {
        self.ok(HR, NONE, hr);
        self.ok(SPO2, NONE, spo2);
        self.ok(RR, NONE, 140);
        self.core.beat(self.now);
        self.core.breath(self.now);
    }

    fn seconds(&mut self, n: u64, hr: i32, spo2: i32) {
        for _ in 0..n {
            self.vitals(hr, spo2);
            self.run(1000);
        }
    }

    fn propose(&mut self, id: u32, entries: &[SettingEntry]) {
        let mut p = [0u8; 600];
        let n = msg::encode_settings_propose(id, entries, &mut p).unwrap();
        self.host_send(MsgType::SettingsPropose, &p[..n]);
    }
}

fn has(alarms: &[(u16, u8, u8, String)], id: u16) -> bool {
    alarms.iter().any(|a| a.0 == id)
}

#[test]
fn limit_alarm_reaches_the_host_with_id_text_and_priority() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(3, 720, 970);
    assert!(r.alarms().is_empty());
    r.ok(SPO2, NONE, 880);
    let before = r.now;
    r.run(250);
    let a = r.alarms();
    assert_eq!(
        a,
        [(
            alarm_id::limit(SPO2, 0),
            PRIO_MEDIUM,
            0,
            "SpO2 LOW 88 < 90".to_string()
        )],
        "within 250 ms of {before}"
    );
    assert_eq!(r.core.annunciation(r.now).audio, Some(PRIO_MEDIUM));
    // Worse: the high-priority limit too, sorted first.
    r.ok(SPO2, NONE, 840);
    r.run(250);
    let a = r.alarms();
    assert_eq!(a.len(), 2);
    assert_eq!(
        (a[0].0, a[0].1, a[0].3.as_str()),
        (alarm_id::limit(SPO2, 1), PRIO_HIGH, "SpO2 LOW 84 < 85")
    );
    // Recovery: the medium alarm ends, the unacknowledged high one latches.
    r.ok(SPO2, NONE, 970);
    r.run(250);
    let a = r.alarms();
    assert_eq!(a.len(), 1);
    assert_eq!((a[0].0, a[0].2), (alarm_id::limit(SPO2, 1), ALARM_LATCHED));
    r.core.key(Key::AudioPause, r.now);
    r.run(250);
    assert!(r.alarms().is_empty());
}

#[test]
fn asystole_and_technical_alarms_carry_table_text() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(2, 720, 970);
    // Beats stop; everything else continues.
    for _ in 0..5 {
        r.ok(HR, NONE, 720);
        r.ok(SPO2, NONE, 970);
        r.ok(RR, NONE, 140);
        r.core.breath(r.now);
        r.run(1000);
    }
    let a = r.alarms();
    assert!(
        a.contains(&(alarm_id::ASYSTOLE, PRIO_HIGH, 0, "ASYSTOLE".to_string())),
        "{a:?}"
    );
    r.core.technical(TECH_SENSOR_OFF, SPO2, true, r.now);
    r.run(250);
    let a = r.alarms();
    let off = a
        .iter()
        .find(|x| x.0 == alarm_id::technical(TECH_SENSOR_OFF, SPO2))
        .unwrap();
    assert_eq!(
        (off.1, off.2, off.3.as_str()),
        (PRIO_LOW, ALARM_TECHNICAL, "SENSOR OFF")
    );
    // The technical conditions are also listed in TechStatus.
    let Ok(Message::TechStatus(t)) = msg::decode(MsgType::TechStatus, &r.tech) else {
        panic!()
    };
    assert!(t
        .entries()
        .any(|e| e.code == TECH_SENSOR_OFF && e.signal_idx == SPO2 && e.active == 1));
}

#[test]
fn numerics_are_display_ready_and_dashes_when_not_measuring() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(1, 720, 970);
    r.ok(TEMP, NONE, 368);
    r.ok(NIBP, 0, 1200);
    r.ok(NIBP, 1, 800);
    r.ok(NIBP, 2, 930);
    r.run(1000);
    assert_eq!(
        r.numeric(HR, NONE),
        ("72".to_string(), "bpm".to_string(), QUALITY_OK)
    );
    assert_eq!(
        r.numeric(TEMP, NONE),
        ("36.8".to_string(), "C".to_string(), QUALITY_OK)
    );
    assert_eq!(r.numeric(NIBP, 0).0, "120");
    // Never measured: dashes, disconnected.
    let mut fresh = Rig::new(Host::Correct);
    fresh.run(1500);
    assert_eq!(
        fresh.numeric(HR, NONE),
        ("---".to_string(), "bpm".to_string(), QUALITY_DISCONNECTED)
    );
    // Stale: dashes, and the stale alarm.
    r.run(4000);
    assert_eq!(r.numeric(HR, NONE).0, "---");
    assert_eq!(r.numeric(HR, NONE).2, QUALITY_STALE);
    assert!(has(&r.alarms(), alarm_id::technical(TECH_STALE_SIGNAL, HR)));
    // Reported bad quality on a signal that was just measuring: dashes with
    // that quality.
    r.ok(SPO2, NONE, 970);
    r.core.measurement(SPO2, NONE, 0, QUALITY_LEAD_OFF, r.now);
    r.run(1000);
    assert_eq!(r.numeric(SPO2, NONE).2, QUALITY_LEAD_OFF);
    assert_eq!(r.numeric(SPO2, NONE).0, "---");
}

#[test]
fn settings_change_needs_the_hardware_key_and_then_takes_effect() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(2, 720, 970);
    let mut b = [0u8; 64];
    assert_eq!(r.core.trusted_view(r.now, &mut b).staged, None);
    r.propose(
        9,
        &[
            SettingEntry {
                signal_idx: HR,
                part: NONE,
                field: FIELD_HI_MEDIUM,
                value: 1100,
            },
            SettingEntry {
                signal_idx: SETTING_UNIT,
                part: 1,
                field: 0,
                value: 1,
            },
        ],
    );
    r.run(100);
    assert_eq!(r.echoes.last().unwrap().0.staged, STAGED_PENDING);
    assert_eq!(
        r.core.trusted_view(r.now, &mut b).staged,
        Some("1/2 HR HI 110 bpm")
    );
    // The host cannot apply it: without the key nothing changes.
    r.seconds(2, 1150, 970);
    assert_eq!(
        r.core.trusted_view(r.now, &mut b).staged,
        Some("2/2 temperature \u{b0}F")
    );
    r.seconds(3, 1150, 970); // both pages have now been shown
    assert!(
        !has(&r.alarms(), alarm_id::limit(HR, 0)),
        "115 is still within the old limit of 120"
    );
    r.core.key(Key::Confirm, r.now);
    r.ok(TEMP, NONE, 370);
    r.seconds(1, 1150, 970);
    let (head, entries) = r.echoes.last().unwrap().clone();
    assert_eq!(
        (head.staged, head.proposal_id, head.settings_rev),
        (STAGED_APPLIED, 9, 1)
    );
    assert!(entries.contains(&SettingEntry {
        signal_idx: HR,
        part: NONE,
        field: FIELD_HI_MEDIUM,
        value: 1100
    }));
    let a = r.alarms();
    assert!(
        has(&a, alarm_id::limit(HR, 0)),
        "115 now violates the new limit of 110: {a:?}"
    );
    assert!(a.iter().any(|x| x.3 == "HR HIGH 115 > 110"));
    assert_eq!(
        r.numeric(TEMP, NONE),
        ("98.6".to_string(), "F".to_string(), QUALITY_OK)
    );
    assert_eq!(r.core.trusted_view(r.now, &mut b).staged, None);
    // The change survives a restart of the MCU.
    let storage = r.core.storage().clone();
    let mut again = Rig::with(&FIXTURE, storage, Host::Correct);
    again.seconds(2, 1150, 970);
    assert!(has(&again.alarms(), alarm_id::limit(HR, 0)));
}

#[test]
fn rejected_and_expired_proposals_are_echoed() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(1, 720, 970);
    r.propose(
        1,
        &[SettingEntry {
            signal_idx: HR,
            part: NONE,
            field: FIELD_HI_MEDIUM,
            value: 9999,
        }],
    );
    r.run(100);
    let h = r.echoes.last().unwrap().0;
    assert_eq!(
        (h.staged, h.proposal_id, h.reject_reason),
        (STAGED_REJECTED, 1, REJECT_OUT_OF_BOUNDS)
    );
    r.propose(
        2,
        &[SettingEntry {
            signal_idx: HR,
            part: NONE,
            field: FIELD_HI_MEDIUM,
            value: 1100,
        }],
    );
    r.seconds((CONFIRM_PAGE_MS + 30_000) / 1000 + 1, 720, 970);
    let h = r.echoes.last().unwrap().0;
    assert_eq!((h.staged, h.proposal_id), (STAGED_TIMED_OUT, 2));
}

#[test]
fn trusted_view_shows_vitals_and_highest_alarm() {
    let mut r = Rig::new(Host::Correct);
    let mut b = [0u8; 64];
    let v = r.core.trusted_view(r.now, &mut b);
    assert_eq!((v.hr, v.spo2, v.alarm), ("---", "---", 0));
    r.seconds(2, 720, 970);
    let v = r.core.trusted_view(r.now, &mut b);
    assert_eq!((v.hr, v.spo2, v.alarm), ("72", "97", 0));
    r.seconds(1, 720, 840);
    assert_eq!(r.core.trusted_view(r.now, &mut b).alarm, PRIO_HIGH);
}

#[test]
fn a_silent_host_is_a_display_failure_and_gets_reset() {
    let mut r = Rig::new(Host::Quiet);
    let display_fail = alarm_id::technical(TECH_DISPLAY_FAIL, SIGNAL_NONE);
    let mut resets = 0;
    for _ in 0..29 {
        r.seconds(1, 720, 970);
        resets += u32::from(r.core.take_ap_reset());
    }
    assert!(!r.core.alarms().any(|a| a.id == display_fail), "boot grace");
    for _ in 0..3 {
        r.seconds(1, 720, 970);
    }
    let a = r
        .core
        .alarms()
        .find(|a| a.id == display_fail)
        .copied()
        .expect("display failure");
    assert_eq!((a.prio, a.technical), (PRIO_MEDIUM, true));
    assert_eq!(r.core.annunciation(r.now).audio, Some(PRIO_MEDIUM));
    for _ in 0..12 {
        r.seconds(1, 720, 970);
        resets += u32::from(r.core.take_ap_reset());
    }
    assert_eq!(resets, 1);
}

#[test]
fn a_correct_host_keeps_the_display_trusted() {
    let mut r = Rig::new(Host::Correct);
    for i in 0..90u64 {
        // Alarms come and go, numerics move: the host keeps reporting correctly.
        let spo2 = if (20..40).contains(&i) { 880 } else { 970 };
        r.seconds(1, 720 + (i as i32 % 7) * 10, spo2);
        assert!(!r.core.take_ap_reset());
    }
    let display_fail = alarm_id::technical(TECH_DISPLAY_FAIL, SIGNAL_NONE);
    assert!(!r.core.alarms().any(|a| a.id == display_fail));
    assert!(r.received > 200);
}

#[test]
fn a_host_reporting_a_blank_screen_is_a_display_failure() {
    let mut r = Rig::new(Host::Quiet);
    for i in 0..45u64 {
        r.vitals(720, 880); // an alarm is active
        for _ in 0..10 {
            r.run(100);
            // Heartbeats that claim nothing is shown (token of nothing).
            r.frame_counter += 1;
            let seq = |b: &[u8]| {
                b.get(..4)
                    .map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()))
            };
            let hb = Heartbeat {
                rendered_alarm_seq: seq(&r.alarm_state),
                alarms_shown: 0,
                rendered_block_seq: seq(&r.numerics),
                shown_mask: 0,
                token: display_token(&[], 0, &[], 0),
                frame_counter: r.frame_counter,
            };
            let mut p = [0u8; 32];
            let n = msg::encode_heartbeat(&hb, &mut p).unwrap();
            r.host_send(MsgType::Heartbeat, &p[..n]);
        }
        let _ = i;
    }
    let display_fail = alarm_id::technical(TECH_DISPLAY_FAIL, SIGNAL_NONE);
    assert!(r.core.alarms().any(|a| a.id == display_fail));
}

#[test]
fn high_priority_alarms_are_logged_to_storage() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(2, 720, 970);
    assert!(r.core.storage().log.is_empty());
    r.seconds(2, 720, 840); // high-priority SpO2
    let id = alarm_id::limit(SPO2, 1).to_le_bytes();
    let log = r.core.storage().log.clone();
    assert_eq!(log.len(), 1, "medium alarms are not logged");
    assert_eq!((log[0][0], &log[0][2..4]), (1, &id[..])); // onset
    let onset = u64::from_le_bytes(log[0][4..12].try_into().unwrap());
    assert!(onset > 2000 && onset <= r.now);
    r.seconds(2, 720, 970);
    let log = r.core.storage().log.clone();
    assert_eq!(log.len(), 2);
    assert_eq!((log[1][0], &log[1][2..4]), (2, &id[..])); // end
}

#[test]
fn catalog_mismatch_and_bad_settings_storage_are_alarms() {
    let mut r = Rig::with_host_table(&FIXTURE, &FIXTURE_DELAY, MemStorage::blank(), Host::Correct);
    r.seconds(1, 720, 970);
    assert!(has(
        &r.alarms(),
        alarm_id::technical(TECH_CATALOG_MISMATCH, SIGNAL_NONE)
    ));

    let mut bad = MemStorage::blank();
    bad.slots[0][..4].copy_from_slice(b"NXS1"); // a record that does not verify
    let mut r = Rig::with(&FIXTURE, bad, Host::Correct);
    r.seconds(1, 720, 970);
    let id = alarm_id::technical(TECH_SETTINGS_STORAGE, SIGNAL_NONE);
    assert!(has(&r.alarms(), id));
    // The operator acknowledges it; it does not come back.
    r.core.key(Key::AudioPause, r.now);
    r.seconds(2, 720, 970);
    assert!(!has(&r.alarms(), id));
}

#[test]
fn deliberate_disconnect_is_cleared_with_the_key() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(2, 720, 970);
    r.core.technical(TECH_SENSOR_OFF, SPO2, true, r.now);
    // SpO2 stops; the rest continues.
    for _ in 0..5 {
        r.ok(HR, NONE, 720);
        r.ok(RR, NONE, 140);
        r.core.beat(r.now);
        r.core.breath(r.now);
        r.run(1000);
    }
    let a = r.alarms();
    assert!(
        has(&a, alarm_id::technical(TECH_SENSOR_OFF, SPO2))
            && has(&a, alarm_id::technical(TECH_STALE_SIGNAL, SPO2))
    );
    r.core.key(Key::AudioPause, r.now);
    for _ in 0..200 {
        r.ok(HR, NONE, 720);
        r.ok(RR, NONE, 140);
        r.core.beat(r.now);
        r.core.breath(r.now);
        r.run(1000);
    }
    assert!(
        r.alarms().is_empty(),
        "disarmed until it measures again: {:?}",
        r.alarms()
    );
    // Reconnected, and low: it alarms again.
    r.core.technical(TECH_SENSOR_OFF, SPO2, false, r.now);
    r.seconds(1, 720, 880);
    assert!(has(&r.alarms(), alarm_id::limit(SPO2, 0)));
}

#[test]
fn link_error_burst_raises_the_link_alarm() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(2, 720, 970);
    let mut reply = [0u8; MAX_FRAME];
    for _ in 0..20 {
        r.core.link_rx(&[0xAB; 60], r.now, &mut reply);
    }
    r.seconds(1, 720, 970);
    let id = alarm_id::technical(TECH_LINK_ERRORS, SIGNAL_NONE);
    assert!(has(&r.alarms(), id));
    r.seconds(8, 720, 970);
    assert!(
        !has(&r.alarms(), id),
        "held 5 s after the last burst, then gone"
    );
}

#[test]
fn ai_advisory_is_counted_and_nothing_else() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(2, 720, 970);
    let ann = r.core.annunciation(r.now);
    let ai = AiAdvisory {
        advisory_id: 1,
        model_id: 2,
        model_ver: 3,
        score_x1000: 999,
        inputs_hash: [0; 32],
    };
    let mut p = [0u8; 64];
    let n = msg::encode_ai_advisory(&ai, &mut p).unwrap();
    r.host_send(MsgType::AiAdvisory, &p[..n]);
    r.seconds(1, 720, 970);
    assert_eq!(r.core.ai_advisories(), 1);
    assert_eq!(r.core.annunciation(r.now), ann);
    assert!(r.alarms().is_empty());
}

// Review Focus 1: nothing a host sends can touch the alarms.
#[test]
fn host_traffic_cannot_change_physiological_alarms() {
    /// (time, id, phase, acknowledged) of every non-technical alarm, sampled
    /// each step, plus the audio priority whenever no technical alarm exists.
    type Trace = Vec<(u64, Vec<(u16, Phase, bool)>, bool, Option<u8>)>;

    fn scenario(hostile: bool) -> Trace {
        let mut r = Rig::new(Host::Quiet);
        let mut trace = Trace::new();
        let mut x: u32 = 0xC0FF_EE11;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        let mut sent = 0u32;
        for step in 0..2400u64 {
            // 240 s in 100 ms steps: normal, desaturation, bradycardia, asystole, recovery, keys.
            let t = step / 10;
            let spo2 = match t {
                30..=59 => 840,
                60..=79 => 880,
                _ => 970,
            };
            let hr = if (100..=129).contains(&t) { 420 } else { 720 };
            r.ok(HR, NONE, hr);
            r.ok(SPO2, NONE, spo2);
            r.ok(RR, NONE, 140);
            r.core.breath(r.now);
            if !(150..=169).contains(&t) {
                r.core.beat(r.now);
            }
            if matches!(step, 700 | 1200 | 1650 | 1900) {
                r.core.key(Key::AudioPause, r.now);
            }
            // Hostile traffic comes in 10 s bursts with 10 s of silence between,
            // so host-origin alarms (link errors) start and end repeatedly,
            // including while an audio pause is running.
            if hostile && (step / 100) % 2 == 0 {
                for _ in 0..4 {
                    sent += 1;
                    let mut p = [0u8; 600];
                    match rnd() % 6 {
                        0 => {
                            let hb = Heartbeat {
                                rendered_alarm_seq: rnd(),
                                alarms_shown: rnd() as u8,
                                rendered_block_seq: rnd(),
                                shown_mask: rnd() as u16,
                                token: rnd(),
                                frame_counter: rnd(),
                            };
                            let n = msg::encode_heartbeat(&hb, &mut p).unwrap();
                            r.host_send(MsgType::Heartbeat, &p[..n]);
                        }
                        1 => {
                            let field = [
                                FIELD_LO_MEDIUM,
                                FIELD_HI_MEDIUM,
                                FIELD_LO_HIGH,
                                FIELD_ENABLED,
                                FIELD_DELAY_S,
                            ][rnd() as usize % 5];
                            let e = SettingEntry {
                                signal_idx: [HR, SPO2, RR, NIBP, SETTING_GLOBAL, SETTING_UNIT]
                                    [rnd() as usize % 6],
                                part: [NONE, 0, 1][rnd() as usize % 3],
                                field,
                                value: (rnd() % 3000) as i32,
                            };
                            let n = msg::encode_settings_propose(rnd(), &[e], &mut p).unwrap();
                            r.host_send(MsgType::SettingsPropose, &p[..n]);
                        }
                        2 => {
                            let ai = AiAdvisory {
                                advisory_id: rnd(),
                                model_id: 1,
                                model_ver: 1,
                                score_x1000: 1000,
                                inputs_hash: [0; 32],
                            };
                            let n = msg::encode_ai_advisory(&ai, &mut p).unwrap();
                            r.host_send(MsgType::AiAdvisory, &p[..n]);
                        }
                        3 => {
                            let n = msg::encode_time_sync(u64::from(rnd()), &mut p).unwrap();
                            r.host_send(MsgType::TimeSync, &p[..n]);
                        }
                        4 => {
                            // A data type the host may not send, and raw garbage.
                            let mut junk = [0u8; 80];
                            junk.iter_mut().for_each(|b| *b = rnd() as u8);
                            let mut reply = [0u8; MAX_FRAME];
                            r.core.link_rx(&junk, r.now, &mut reply);
                        }
                        _ => r.heartbeat(), // sometimes even a correct one
                    }
                }
            }
            r.run(100);
            let mut phys: Vec<(u16, Phase, bool)> = r
                .core
                .alarms()
                .filter(|a| !a.technical)
                .map(|a| (a.id, a.phase, a.acknowledged))
                .collect();
            phys.sort_by_key(|a| a.0);
            let ann = r.core.annunciation(r.now);
            trace.push((r.now, phys, ann.audio_paused, ann.audio_own));
        }
        if hostile {
            assert!(sent >= 4000, "{sent}");
        }
        trace
    }

    let quiet = scenario(false);
    let hostile = scenario(true);
    assert_eq!(quiet.len(), hostile.len());
    // The scenario really exercises alarms.
    assert!(quiet
        .iter()
        .any(|s| s.1.iter().any(|a| a.0 == alarm_id::ASYSTOLE)));
    assert!(quiet
        .iter()
        .any(|s| s.1.iter().any(|a| a.1 == Phase::Latched)));
    assert!(quiet.iter().any(|s| s.1.iter().any(|a| a.2)));
    for (q, h) in quiet.iter().zip(&hostile) {
        assert_eq!(
            (q.0, &q.1),
            (h.0, &h.1),
            "physiological alarms differ at {} ms",
            q.0
        );
        assert_eq!(q.2, h.2, "audio pause state differs at {} ms", q.0);
        // The audio owed to the alarms a host cannot raise must be identical
        // at every step (host-origin alarms sound on top of it, by design).
        assert_eq!(q.3, h.3, "own audio differs at {} ms", q.0);
    }
}

// Final review, important 4: the MCU's own display is the fallback when the
// host cannot be trusted; it must not show a value that is no longer measured.
#[test]
fn trusted_view_shows_dashes_for_a_stale_value() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(2, 720, 970);
    let mut b = [0u8; 64];
    assert_eq!(r.core.trusted_view(r.now, &mut b).spo2, "97");
    // SpO2 stops arriving; everything else continues.
    for _ in 0..5 {
        r.ok(HR, NONE, 720);
        r.core.beat(r.now);
        r.core.breath(r.now);
        r.run(1000);
    }
    let v = r.core.trusted_view(r.now, &mut b);
    assert_eq!((v.hr, v.spo2), ("72", "---"));
}

// Final review, important 5: a settings write that does not take is an alarm.
#[test]
fn failed_settings_write_raises_the_storage_alarm() {
    let mut storage = MemStorage::blank();
    storage.fail_writes = true;
    let mut r = Rig::with(&FIXTURE, storage, Host::Correct);
    r.seconds(1, 720, 970);
    r.propose(
        4,
        &[SettingEntry {
            signal_idx: HR,
            part: NONE,
            field: FIELD_HI_MEDIUM,
            value: 1100,
        }],
    );
    r.seconds(3, 720, 970);
    r.core.key(Key::Confirm, r.now);
    r.seconds(1, 1150, 970);
    let h = r.echoes.last().unwrap().0;
    assert_eq!(
        (h.staged, h.reject_reason),
        (STAGED_REJECTED, REJECT_STORAGE)
    );
    assert!(has(
        &r.alarms(),
        alarm_id::technical(TECH_SETTINGS_STORAGE, SIGNAL_NONE)
    ));
    assert!(
        !has(&r.alarms(), alarm_id::limit(HR, 0)),
        "the old limit of 120 is still in force"
    );
}

// Final review, important 9.
#[test]
fn driver_condition_for_an_impossible_signal_is_ignored() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(1, 720, 970);
    r.core.technical(TECH_LEAD_OFF, 0x7F00, true, r.now);
    r.core.technical(TECH_LEAD_OFF, 7, true, r.now); // the fixture has signals 0..=6
    r.seconds(1, 720, 970);
    assert!(r.alarms().is_empty(), "{:?}", r.alarms());
}

// A probe that is on the patient but reads badly is NOT disarmed by a press.
#[test]
fn a_press_does_not_disarm_a_signal_that_is_only_reading_badly() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(2, 720, 970);
    for _ in 0..5 {
        r.ok(HR, NONE, 720);
        r.ok(RR, NONE, 140);
        r.core.beat(r.now);
        r.core.breath(r.now);
        r.core.measurement(SPO2, NONE, 0, QUALITY_INVALID, r.now); // motion, low perfusion...
        r.run(1000);
    }
    let stale = alarm_id::technical(TECH_STALE_SIGNAL, SPO2);
    assert!(has(&r.alarms(), stale));
    r.core.key(Key::AudioPause, r.now);
    for _ in 0..130 {
        r.ok(HR, NONE, 720);
        r.ok(RR, NONE, 140);
        r.core.beat(r.now);
        r.core.breath(r.now);
        r.core.measurement(SPO2, NONE, 0, QUALITY_INVALID, r.now);
        r.run(1000);
    }
    assert!(has(&r.alarms(), stale), "still supervised");
    assert_eq!(
        r.core.annunciation(r.now).audio,
        Some(PRIO_LOW),
        "and audible again after the pause"
    );
}

// The beat source reattached without a beat is supervised again (critical 1,
// through the key's disarm path).
#[test]
fn asystole_is_supervised_after_leads_are_reattached_following_a_disarm() {
    let mut r = Rig::new(Host::Correct);
    r.seconds(2, 720, 970);
    r.core.technical(TECH_LEAD_OFF, ECG, true, r.now);
    for _ in 0..3 {
        r.ok(HR, NONE, 720);
        r.ok(SPO2, NONE, 970);
        r.ok(RR, NONE, 140);
        r.core.breath(r.now);
        r.run(1000);
    }
    r.core.key(Key::AudioPause, r.now); // "I took the leads off on purpose"
    r.core.technical(TECH_LEAD_OFF, ECG, false, r.now); // reattached; the heart is not beating
    for _ in 0..6 {
        r.ok(HR, NONE, 720);
        r.ok(SPO2, NONE, 970);
        r.ok(RR, NONE, 140);
        r.core.breath(r.now);
        r.run(1000);
    }
    assert!(has(&r.alarms(), alarm_id::ASYSTOLE), "{:?}", r.alarms());
}
