#![no_main]

//! Fuzz the safety MCU alarm core (2026-11-17, alarm-core plan Task 8): any
//! sequence of driver events, key presses, time steps and host frames.  The
//! input is decoded into events against the adjustable fixture table of the
//! core's own tests.  Host frames come in two kinds: raw bytes, and frames
//! properly tagged by an established host endpoint with fuzzed contents, so
//! the checks behind the tag are reached too.
//!
//! Nothing may panic, and after every event these must hold:
//! - equipment failure always sounds at high priority;
//! - a lamp is on exactly when an alarm of its priority exists;
//! - when no pause is running, audio is at least the highest priority of the
//!   alarms that are not host-origin;
//! - every limit in force is within its hard bounds, and a limit that cannot
//!   be disabled is enabled;
//! - the core stops producing frames.

use libfuzzer_sys::fuzz_target;
use nxsafe_core::engine::{Core, Key};
use nxsafe_link::endpoint::{Endpoint, Event, Identity, Role};
use nxsafe_link::frame::MAX_FRAME;
use nxsafe_link::msg::{self, *};

#[allow(dead_code)]
#[path = "../../crates/nxsafe-core/tests/common/mod.rs"]
mod common;
use common::{MemStorage, TestPlatform, FIXTURE};

struct Input<'a>(&'a [u8]);

impl Input<'_> {
    fn u8(&mut self) -> Option<u8> {
        let (first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*first)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes([self.u8()?, self.u8()?]))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from(self.u16()?) | u32::from(self.u16()?) << 16)
    }
    fn bytes(&mut self, n: usize) -> &[u8] {
        let n = n.min(self.0.len());
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        head
    }
}

fn check(core: &Core<TestPlatform, MemStorage>, now: u64) {
    let ann = core.annunciation(now);
    let mut highest_own = 0u8;
    let (mut high, mut medium, mut low, mut equipment) = (false, false, false, false);
    let mut count = 0usize;
    for a in core.alarms() {
        count += 1;
        assert!((1..=3).contains(&a.prio) && a.id != 0);
        match a.prio {
            3 => high = true,
            2 => medium = true,
            _ => low = true,
        }
        if !a.host_origin() {
            highest_own = highest_own.max(a.prio);
        }
        equipment |= matches!(
            a.cause,
            nxsafe_core::conditions::Cause::Technical {
                code: TECH_SELF_TEST_FAIL,
                ..
            }
        );
    }
    assert!(count <= nxsafe_core::alarms::MAX_ALARMS);
    assert_eq!((ann.lamp_high, ann.lamp_medium, ann.lamp_low), (high, medium, low));
    assert_eq!(ann.equipment_failure, equipment);
    if equipment {
        assert_eq!(ann.audio, Some(3));
    }
    if !ann.audio_paused && highest_own > 0 {
        assert!(ann.audio.is_some_and(|p| p >= highest_own));
    }
    let limits = core.settings().limits();
    let mut k = 0usize;
    for def in FIXTURE.signals {
        for limit in def.limits {
            let v = limits.get(k).expect("a value for every limit");
            k += 1;
            if let Some(lo) = v.lo_x10 {
                assert!((limit.hard.lo_min_x10..=limit.hard.lo_max_x10).contains(&lo));
            }
            if let Some(hi) = v.hi_x10 {
                assert!((limit.hard.hi_min_x10..=limit.hard.hi_max_x10).contains(&hi));
            }
            assert!(v.enabled || limit.hard.can_disable);
        }
    }
    let mut view = [0u8; 64];
    let _ = core.trusted_view(now, &mut view);
}

fuzz_target!(|data: &[u8]| {
    let key = [0x42u8; 32];
    let identity = Identity {
        fw_version: 1,
        fw_hash: [0; 32],
        catalog_digest: FIXTURE.digest,
    };
    let mut core = Core::new(
        &FIXTURE,
        TestPlatform {
            next_nonce: [0x20; 16],
        },
        MemStorage::blank(),
        key,
        identity,
        0,
    );
    let mut host = Endpoint::new(
        Role::Host,
        TestPlatform {
            next_nonce: [0x10; 16],
        },
        key,
        identity,
    );
    let (mut a, mut b) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
    let n = host.start_handshake(0, &mut a).unwrap();
    let n = core.link_rx(&a[..n], 0, &mut b);
    let Ok(Event::Established { reply_len, .. }) = host.receive(&b[..n], 0, &mut a) else {
        panic!("handshake")
    };
    core.link_rx(&a[..reply_len], 0, &mut b);

    let mut input = Input(data);
    let mut now = 0u64;
    while let Some(op) = input.u8() {
        match op % 9 {
            0 => {
                let (Some(s), Some(p), Some(v), Some(q)) =
                    (input.u8(), input.u8(), input.u16(), input.u8())
                else {
                    break;
                };
                let part = if p % 4 == 3 { PART_NONE } else { p % 4 };
                core.measurement(u16::from(s % 9), part, i32::from(v as i16), q % 6, now);
            }
            1 => core.beat(now),
            2 => core.breath(now),
            3 => {
                let (Some(c), Some(s), Some(on)) = (input.u8(), input.u8(), input.u8()) else {
                    break;
                };
                let signal = if s % 9 == 8 { SIGNAL_NONE } else { u16::from(s % 9) };
                core.technical(u16::from(c % 16), signal, on & 1 == 1, now);
            }
            4 => core.key(Key::AudioPause, now),
            5 => core.key(Key::Confirm, now),
            6 => {
                let Some(ms) = input.u16() else { break };
                now += u64::from(ms % 5001);
            }
            7 => {
                // Raw bytes on the wire.
                let Some(len) = input.u8() else { break };
                let frame = input.bytes(usize::from(len)).to_vec();
                core.link_rx(&frame, now, &mut b);
            }
            _ => {
                // A properly tagged host frame with fuzzed contents.
                let Some(kind) = input.u8() else { break };
                let mut p = [0u8; 600];
                let (t, n) = match kind % 4 {
                    0 => {
                        let hb = Heartbeat {
                            rendered_alarm_seq: input.u32().unwrap_or(0),
                            alarms_shown: input.u8().unwrap_or(0),
                            rendered_block_seq: input.u32().unwrap_or(0),
                            shown_mask: input.u16().unwrap_or(0),
                            token: input.u32().unwrap_or(0),
                            frame_counter: input.u32().unwrap_or(0),
                        };
                        (MsgType::Heartbeat, msg::encode_heartbeat(&hb, &mut p).unwrap())
                    }
                    1 => {
                        let count = usize::from(input.u8().unwrap_or(1) % 5);
                        let mut entries = Vec::new();
                        for _ in 0..count {
                            let signal = match input.u8().unwrap_or(0) % 11 {
                                9 => SETTING_GLOBAL,
                                10 => SETTING_UNIT,
                                s => u16::from(s),
                            };
                            entries.push(SettingEntry {
                                signal_idx: signal,
                                part: match input.u8().unwrap_or(0) % 5 {
                                    4 => PART_NONE,
                                    p => p,
                                },
                                field: input.u8().unwrap_or(0) % 8,
                                value: i32::from(input.u16().unwrap_or(0) as i16),
                            });
                        }
                        let id = input.u32().unwrap_or(0);
                        (
                            MsgType::SettingsPropose,
                            msg::encode_settings_propose(id, &entries, &mut p).unwrap(),
                        )
                    }
                    2 => {
                        let ai = AiAdvisory {
                            advisory_id: input.u32().unwrap_or(0),
                            model_id: 1,
                            model_ver: 1,
                            score_x1000: input.u16().unwrap_or(0),
                            inputs_hash: [0; 32],
                        };
                        (MsgType::AiAdvisory, msg::encode_ai_advisory(&ai, &mut p).unwrap())
                    }
                    _ => (
                        MsgType::TimeSync,
                        msg::encode_time_sync(u64::from(input.u32().unwrap_or(0)), &mut p).unwrap(),
                    ),
                };
                if let Ok(len) = host.send(t, &p[..n], now, &mut a) {
                    core.link_rx(&a[..len], now, &mut b);
                }
            }
        }
        core.tick(now);
        let mut frames = 0;
        loop {
            let n = core.next_frame(now, &mut a);
            if n == 0 {
                break;
            }
            // The host must accept everything the core sends.
            assert!(host.receive(&a[..n], now, &mut b).is_ok());
            frames += 1;
            assert!(frames < 64, "the core never stops sending");
        }
        check(&core, now);
    }
});
