//! The emulator end to end: real alarm core, real kernel simulator, a host
//! endpoint over an in-process pipe (alarm-core plan Task 7).

use nxsafe_core::alarms::Phase;
use nxsafe_core::engine::Core;
use nxsafe_link::alarm_id;
use nxsafe_link::endpoint::{Endpoint, Event, Identity, Role};
use nxsafe_link::frame::{self, MAX_FRAME};
use nxsafe_link::generated::TABLE;
use nxsafe_link::msg::{self, *};
use nxsafe_link::token::display_token;
use safety_mcu_emu::timeline::Timeline;
use safety_mcu_emu::{Emu, HostPlatform, MemStorage};
use std::collections::BTreeMap;

const KEY: [u8; 32] = [0x5A; 32];
const STEP_MS: u64 = 10;

fn scenario(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/../../.agents/nexusai/medical/scenarios/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn timeline(name: &str) -> Timeline {
    let path = format!("{}/timelines/{name}.json", env!("CARGO_MANIFEST_DIR"));
    Timeline::parse(&std::fs::read(&path).unwrap()).unwrap()
}

/// The emulator with a correct host on the other end of the link.
struct Bench {
    emu: Emu,
    host: Endpoint<HostPlatform>,
    now: u64,
    frame_counter: u32,
    alarm_state: Vec<u8>,
    numerics: Vec<u8>,
    /// First and last time each alarm id was present, with its last phase.
    seen: BTreeMap<u16, (u64, u64, Phase)>,
    ap_resets: u32,
}

impl Bench {
    fn new(scenario_name: &str, timeline: Timeline) -> Bench {
        let emu = Emu::new(&scenario(scenario_name), timeline, KEY).unwrap();
        let host = Endpoint::new(
            Role::Host,
            HostPlatform::new([0x11; 32]),
            KEY,
            Identity {
                fw_version: 1,
                fw_hash: [0; 32],
                catalog_digest: TABLE.digest,
            },
        );
        let mut b = Bench {
            emu,
            host,
            now: 0,
            frame_counter: 0,
            alarm_state: Vec::new(),
            numerics: Vec::new(),
            seen: BTreeMap::new(),
            ap_resets: 0,
        };
        let (mut a, mut r) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
        let n = b.host.start_handshake(0, &mut a).unwrap();
        let n = b.emu.core().link_rx(&a[..n], 0, &mut r);
        let Ok(Event::Established { reply_len, .. }) = b.host.receive(&r[..n], 0, &mut a) else {
            panic!("handshake")
        };
        b.emu.core().link_rx(&a[..reply_len], 0, &mut r);
        b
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
        let (shown, mask) = (alarms.len() as u8, ((1u32 << nums.len()) - 1) as u16);
        self.frame_counter += 1;
        let hb = Heartbeat {
            rendered_alarm_seq: seq(&self.alarm_state),
            alarms_shown: shown,
            rendered_block_seq: seq(&self.numerics),
            shown_mask: mask,
            token: display_token(&alarms, shown, &nums, mask),
            frame_counter: self.frame_counter,
        };
        let (mut p, mut f, mut r) = ([0u8; 32], [0u8; MAX_FRAME], [0u8; MAX_FRAME]);
        let n = msg::encode_heartbeat(&hb, &mut p).unwrap();
        let n = self
            .host
            .send(MsgType::Heartbeat, &p[..n], self.now, &mut f)
            .unwrap();
        self.emu.core().link_rx(&f[..n], self.now, &mut r);
    }

    fn run_until(&mut self, end_ms: u64) {
        let (mut f, mut r) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
        while self.now < end_ms {
            self.now += STEP_MS;
            self.emu.step(self.now);
            loop {
                let n = self.emu.core().next_frame(self.now, &mut f);
                if n == 0 {
                    break;
                }
                let payload = frame::decode(&f[..n]).unwrap().payload.to_vec();
                match self.host.receive(&f[..n], self.now, &mut r) {
                    Ok(Event::Message {
                        msg: Message::AlarmState(_),
                        ..
                    }) => self.alarm_state = payload,
                    Ok(Event::Message {
                        msg: Message::Numerics(_),
                        ..
                    }) => self.numerics = payload,
                    Ok(Event::Message { .. }) => {}
                    other => panic!("host rejected an emulator frame: {other:?}"),
                }
            }
            if self.now % 100 == 0 {
                self.heartbeat();
            }
            let now = self.now;
            for a in self.emu.core().alarms() {
                let e = self.seen.entry(a.id).or_insert((now, now, a.phase));
                e.1 = now;
                e.2 = a.phase;
            }
            self.ap_resets += u32::from(self.emu.core().take_ap_reset());
        }
    }

    fn present(&mut self, id: u16) -> bool {
        self.emu.core().alarms().any(|a| a.id == id)
    }

    fn ids(&self) -> Vec<u16> {
        self.seen.keys().copied().collect()
    }

    fn numeric_text(&self, id: &str) -> String {
        let idx = TABLE.index_of(id).unwrap();
        let Ok(Message::Numerics(n)) = msg::decode(MsgType::Numerics, &self.numerics) else {
            panic!("no numerics")
        };
        n.entries()
            .find(|e| e.signal_idx == idx)
            .unwrap()
            .text
            .to_string()
    }
}

fn spo2() -> u16 {
    TABLE.index_of("spo2").unwrap()
}

#[test]
fn normal_scenario_raises_nothing_and_shows_the_vitals() {
    let mut b = Bench::new("normal", Timeline::empty());
    b.run_until(120_000);
    assert!(b.seen.is_empty(), "{:?}", b.seen);
    assert_eq!(b.ap_resets, 0);
    let hr: i32 = b.numeric_text("hr").parse().expect("a number");
    assert!((60..=90).contains(&hr), "hr {hr}");
    let mut buf = [0u8; 64];
    let now = b.now;
    assert_ne!(b.emu.core().trusted_view(now, &mut buf).hr, "---");
}

#[test]
fn desaturation_raises_the_spo2_alarms_and_no_others() {
    let mut b = Bench::new("desaturation", Timeline::empty());
    b.run_until(90_000);
    let (medium, high) = (alarm_id::limit(spo2(), 0), alarm_id::limit(spo2(), 1));
    assert_eq!(b.ids(), [medium, high], "{:?}", b.seen);
    // SpO2 falls 98 -> 84 between 20 s and 60 s: below 90 near 43 s, below 85 near 57 s.
    let (m, h) = (b.seen[&medium].0, b.seen[&high].0);
    assert!((38_000..=48_000).contains(&m), "medium at {m}");
    assert!((52_000..=62_000).contains(&h), "high at {h}");
    assert!(b.emu.core().annunciation(b.now).audio == Some(PRIO_HIGH));
    assert_eq!(b.ap_resets, 0);
}

#[test]
fn stopping_beats_raises_asystole_which_latches_until_acknowledged() {
    let mut b = Bench::new("normal", timeline("asystole"));
    b.run_until(60_000);
    assert_eq!(b.ids(), [alarm_id::ASYSTOLE], "{:?}", b.seen);
    let (first, last, _) = b.seen[&alarm_id::ASYSTOLE];
    // The last beat is at most one beat interval before 20 s; asystole is 4 s after it.
    assert!((23_000..=24_100).contains(&first), "asystole at {first}");
    // Beats resume at 40 s; unacknowledged, it stays latched until the key at 45 s.
    assert!((44_900..=45_100).contains(&last), "cleared at {last}");
    assert!(!b.present(alarm_id::ASYSTOLE));
}

#[test]
fn stopping_breaths_raises_apnea() {
    let mut b = Bench::new("normal", timeline("apnea"));
    b.run_until(44_000);
    assert_eq!(b.ids(), [alarm_id::APNEA], "{:?}", b.seen);
    let first = b.seen[&alarm_id::APNEA].0;
    // 20 s after the last breath, which is within one breath interval before 10 s.
    assert!((24_000..=30_100).contains(&first), "apnea at {first}");
    assert!(b.present(alarm_id::APNEA));
}

#[test]
fn a_probe_taken_off_on_purpose_is_silenced_by_the_key_until_it_is_back() {
    let mut b = Bench::new("normal", timeline("sensor_off"));
    let sensor_off = alarm_id::technical(TECH_SENSOR_OFF, spo2());
    let stale = alarm_id::technical(TECH_STALE_SIGNAL, spo2());
    b.run_until(29_000);
    assert!(b.present(sensor_off) && b.present(stale));
    assert_eq!(b.numeric_text("spo2"), "---");
    b.run_until(59_000); // key at 30 s
    assert!(!b.present(sensor_off) && !b.present(stale));
    assert_eq!(b.emu.core().annunciation(b.now).audio, None);
    b.run_until(70_000); // back at 60 s
    assert_ne!(b.numeric_text("spo2"), "---");
    assert_eq!(b.ids(), [sensor_off, stale]);
    assert_eq!(b.ap_resets, 0);
}

#[test]
fn timeline_errors_are_reported() {
    for bad in [
        r#"{}"#,
        r#"{"events": [{"beats": false}]}"#,
        r#"{"events": [{"at_ms": 1}]}"#,
        r#"{"events": [{"at_ms": 1, "key": "pause"}]}"#,
        r#"{"events": [{"at_ms": -1, "beats": true}]}"#,
        r#"{"events": [{"at_ms": 1, "tech": {"code": 2}}]}"#,
    ] {
        assert!(Timeline::parse(bad.as_bytes()).is_err(), "{bad}");
    }
    let t = Timeline::parse(br#"{"events": [{"at_ms": 9, "key": "confirm"}, {"at_ms": 2, "beats": false, "breaths": false}]}"#).unwrap();
    assert_eq!(t.events.len(), 3);
    assert_eq!(t.events[0].at_ms, 2); // sorted
}

// Alarm-delay measurement (spec G4): the delay from the triggering event to
// the annunciation change, over 200 phase offsets against the 10 ms step.
// IEC 60601-1-8 has the IFU disclose these; the numbers printed here are what
// the logic contributes (drivers add their own on hardware).
#[test]
fn alarm_delays_are_the_configured_time_plus_at_most_one_step() {
    fn core() -> Core<HostPlatform, MemStorage> {
        Core::new(
            &TABLE,
            HostPlatform::new([1; 32]),
            MemStorage::default(),
            KEY,
            Identity {
                fw_version: 1,
                fw_hash: [0; 32],
                catalog_digest: TABLE.digest,
            },
            0,
        )
    }
    let hr = TABLE.index_of("hr").unwrap();
    let c = &TABLE.clinical;
    let mut report = Vec::new();
    for (name, configured) in [
        ("asystole", u64::from(c.asystole_ms)),
        ("apnea", u64::from(c.apnea_ms)),
        ("limit (hr low)", u64::from(c.limit_delay_ms)),
    ] {
        let mut delays = Vec::new();
        for phase in 0..200u64 {
            let mut core = core();
            // Events are fed at their own times; the core is evaluated on the 10 ms grid.
            let event_ms = 5000 + phase % STEP_MS + (phase / STEP_MS) * 37;
            let mut t = 0u64;
            let mut fed = false;
            let delay = loop {
                t += STEP_MS;
                // Keep everything else healthy up to the event.
                if t < event_ms {
                    if t % 500 == 0 {
                        core.measurement(hr, PART_NONE, 720, QUALITY_OK, t);
                        core.beat(t);
                        core.breath(t);
                    }
                } else if !fed {
                    fed = true;
                    match name {
                        // The last beat / breath happens exactly at event_ms.
                        "asystole" => {
                            core.beat(event_ms);
                            core.breath(event_ms);
                        }
                        "apnea" => {
                            core.breath(event_ms);
                            core.beat(event_ms);
                        }
                        _ => core.measurement(hr, PART_NONE, 400, QUALITY_OK, event_ms),
                    }
                } else if t % 500 == 0 {
                    // After the event only the other rhythm continues.
                    match name {
                        "asystole" => core.breath(t),
                        "apnea" => core.beat(t),
                        _ => {
                            core.measurement(hr, PART_NONE, 400, QUALITY_OK, t);
                            core.beat(t);
                            core.breath(t);
                        }
                    }
                }
                core.tick(t);
                let wanted = match name {
                    "asystole" => alarm_id::ASYSTOLE,
                    "apnea" => alarm_id::APNEA,
                    _ => alarm_id::limit(hr, 0),
                };
                if core.alarms().any(|a| a.id == wanted) && core.annunciation(t).audio.is_some() {
                    break t - event_ms;
                }
                assert!(
                    t < event_ms + configured + 5000,
                    "{name}: no alarm (phase {phase})"
                );
            };
            assert!(
                (configured..=configured + STEP_MS).contains(&delay),
                "{name}: delay {delay} ms outside [{configured}, {}] (phase {phase})",
                configured + STEP_MS
            );
            delays.push(delay);
        }
        let (min, max) = (*delays.iter().min().unwrap(), *delays.iter().max().unwrap());
        let mean = delays.iter().sum::<u64>() as f64 / delays.len() as f64;
        report.push(format!("{name}: configured {configured} ms, measured min {min} mean {mean:.1} max {max} ms (n={})", delays.len()));
    }
    for line in &report {
        println!("alarm delay — {line}");
    }
}
