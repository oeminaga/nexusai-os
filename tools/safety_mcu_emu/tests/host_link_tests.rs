//! The kernel's host link model (`src/kernel/safety_host.rs`) against the
//! real alarm core (host-link slice, plan Task 2).  The renderer is played
//! by a closure that reports what a correct, an idle or a lying screen would.

use nxsafe_link::alarm_id;
use nxsafe_link::endpoint::{Identity, LinkState};
use nxsafe_link::frame::MAX_FRAME;
use nxsafe_link::generated::TABLE;
use nxsafe_link::msg::{PART_NONE, QUALITY_OK, SIGNAL_NONE, TECH_DISPLAY_FAIL};
use safety_mcu_emu::safety_host::{
    build_report, font_safe, group_text_strs, tile, DeviceView, HostEvent, HostLink, RenderReport,
    ReportBuilder, TileFit, ALARMS_FRESH_MS, NUMERICS_FRESH_MS,
};
use safety_mcu_emu::timeline::Timeline;
use safety_mcu_emu::{Emu, HostPlatform};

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

fn identity() -> Identity {
    Identity {
        fw_version: 7,
        fw_hash: [0; 32],
        catalog_digest: TABLE.digest,
    }
}

/// What the screen does with a view.
#[derive(Clone, Copy, PartialEq)]
enum Screen {
    /// Shows every alarm and every numeric, every frame.
    Correct,
    /// No monitoring window: nothing shown, frame counter frozen.
    Closed,
    /// Draws, but claims numerics it did not show faithfully: the token is
    /// taken over a view whose HR text was changed.
    Lying,
    /// Shows everything except the alarm bar.
    NoAlarmBar,
}

struct Bench {
    emu: Emu,
    host: HostLink<HostPlatform>,
    now: u64,
    screen: Screen,
    frames: u32,
    events: Vec<HostEvent>,
    /// Frames in flight.  `mcu_deaf` drops host -> MCU, `mcu_mute` MCU -> host.
    mcu_deaf: bool,
    mcu_mute: bool,
    /// (alarms known, numerics known) right after each `Up` event.
    at_up: Vec<(bool, bool)>,
    /// MCU -> host message types that are lost on the wire.
    drop_types: Vec<u8>,
}

impl Bench {
    fn new(scenario_name: &str, tl: Timeline, key: Option<[u8; 32]>) -> Bench {
        Bench {
            emu: Emu::new(&scenario(scenario_name), tl, KEY).unwrap(),
            host: HostLink::new(HostPlatform::new([0x11; 32]), key, identity()),
            now: 0,
            screen: Screen::Correct,
            frames: 0,
            events: Vec::new(),
            mcu_deaf: false,
            mcu_mute: false,
            at_up: Vec::new(),
            drop_types: Vec::new(),
        }
    }

    fn render(&mut self) {
        if self.screen == Screen::Closed {
            return;
        }
        self.frames += 1;
        let mut view: DeviceView = self.host.view().clone();
        if self.screen == Screen::Lying {
            if let Some(n) = view.numerics.first_mut() {
                n.text = String::from("999");
            }
        }
        let mut b = ReportBuilder::new(&view);
        for i in 0..view.numerics.len() {
            b.numeric(i);
        }
        if self.screen != Screen::NoAlarmBar {
            b.alarms(view.alarms.len());
        }
        let report = b.finish(self.frames);
        self.host.set_report(1, report, self.now);
    }

    fn step(&mut self) {
        self.now += STEP_MS;
        let now = self.now;
        let mut to_mcu: Vec<Vec<u8>> = Vec::new();
        let mut to_host: Vec<Vec<u8>> = Vec::new();
        self.host
            .tick(now, &mut |f| to_mcu.push(f.to_vec()), &mut self.events);
        let mut out = [0u8; MAX_FRAME];
        // Up to two round trips per step lets a whole handshake finish.
        for _ in 0..2 {
            for f in to_mcu.drain(..) {
                if self.mcu_deaf {
                    continue;
                }
                let n = self.emu.core().link_rx(&f, now, &mut out);
                if n > 0 {
                    to_host.push(out[..n].to_vec());
                }
            }
            self.emu.step(now);
            loop {
                let n = self.emu.core().next_frame(now, &mut out);
                if n == 0 {
                    break;
                }
                to_host.push(out[..n].to_vec());
            }
            for f in to_host.drain(..) {
                // Frame byte 3 is the message type.
                if self.mcu_mute || f.get(3).is_some_and(|t| self.drop_types.contains(t)) {
                    continue;
                }
                let before = self.events.len();
                self.host
                    .on_frame(&f, now, &mut |r| to_mcu.push(r.to_vec()), &mut self.events);
                if matches!(self.events.get(before), Some(HostEvent::Up { .. })) {
                    let v = self.host.view();
                    self.at_up.push((v.have_alarms, v.have_numerics));
                }
            }
        }
        if now % 50 == 0 {
            self.render();
        }
    }

    fn run_until(&mut self, end_ms: u64) {
        while self.now < end_ms {
            self.step();
        }
    }

    fn display_failure(&mut self) -> bool {
        let id = alarm_id::technical(TECH_DISPLAY_FAIL, SIGNAL_NONE);
        self.emu.core().alarms().any(|a| a.id == id)
    }

    fn count(&self, want: impl Fn(&HostEvent) -> bool) -> usize {
        self.events.iter().filter(|e| want(e)).count()
    }
}

#[test]
fn the_link_comes_up_and_the_view_holds_the_mcus_numbers() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    assert_eq!(b.host.state(), LinkState::Established);
    let v = b.host.view();
    assert!(v.ever_up && v.live && v.numerics_current() && v.alarms_current());
    assert_eq!(v.peer.map(|p| p.catalog_match), Some(true));
    // hr, spo2, pr, pi, rr, nibp x3, temp_core.
    assert_eq!(v.numerics.len(), 9);
    let hr = TABLE.index_of("hr").unwrap();
    let (_, n) = v.numeric(hr, PART_NONE).expect("hr entry");
    assert_eq!(n.quality, QUALITY_OK);
    assert_eq!(n.unit, "bpm");
    assert!(
        n.text.parse::<u32>().is_ok_and(|x| (40..200).contains(&x)),
        "{}",
        n.text
    );
    assert_eq!(
        b.count(|e| matches!(
            e,
            HostEvent::Up {
                catalog_match: true,
                ..
            }
        )),
        1
    );
    assert!(b.count(|e| matches!(e, HostEvent::Numerics)) >= 2);
}

#[test]
fn a_correct_screen_keeps_the_display_failure_alarm_off() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    // Past the 30 s boot grace, with margin.
    b.run_until(45_000);
    assert!(!b.display_failure());
    assert_eq!(b.host.state(), LinkState::Established);
}

#[test]
fn no_monitoring_window_raises_the_display_failure_alarm() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.screen = Screen::Closed;
    b.run_until(45_000);
    assert!(b.display_failure());
}

#[test]
fn opening_the_window_clears_the_display_failure_alarm() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.screen = Screen::Closed;
    b.run_until(40_000);
    assert!(b.display_failure());
    b.screen = Screen::Correct;
    b.run_until(50_000);
    assert!(!b.display_failure());
}

#[test]
fn a_screen_whose_numbers_differ_from_the_report_fails_the_watch() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.screen = Screen::Lying;
    b.run_until(45_000);
    assert!(b.display_failure());
}

#[test]
fn asystole_arrives_first_in_the_view_and_a_screen_without_an_alarm_bar_fails() {
    let mut b = Bench::new("normal", timeline("asystole"), Some(KEY));
    b.run_until(19_000);
    assert!(b.host.view().alarms.is_empty());
    b.run_until(26_000);
    let v = b.host.view().clone();
    let first = v.alarms.first().expect("an alarm");
    assert_eq!(first.alarm_id, alarm_id::ASYSTOLE);
    assert_eq!(first.text, TABLE.clinical.asystole_text);
    assert_eq!(first.priority, 3);
    assert!(
        b.count(|e| matches!(
            e,
            HostEvent::Alarms {
                top_priority: 3,
                ..
            }
        )) >= 1
    );
    assert!(!b.display_failure());

    // Same run with a screen that never shows alarms: once one is active the
    // watch must fail (past the boot grace).
    let mut c = Bench::new("normal", timeline("asystole"), Some(KEY));
    c.screen = Screen::NoAlarmBar;
    c.run_until(19_000);
    assert!(!c.display_failure());
    c.run_until(38_000);
    assert!(c.display_failure());
}

#[test]
fn silence_marks_the_view_not_live_once_and_traffic_restores_it() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    b.mcu_mute = true;
    b.run_until(3_400);
    assert!(b.host.view().live, "under PEER_SILENT_MS is still live");
    b.run_until(4_000);
    assert!(!b.host.view().live);
    assert!(!b.host.view().numerics_current() && !b.host.view().alarms_current());
    assert_eq!(b.count(|e| matches!(e, HostEvent::Down)), 1);
    b.mcu_mute = false;
    b.run_until(4_500);
    assert!(b.host.view().live);
    assert_eq!(b.count(|e| matches!(e, HostEvent::Up { .. })), 2);
}

#[test]
fn a_restarted_mcu_is_handshaken_again_and_old_content_is_not_shown() {
    let mut b = Bench::new("normal", timeline("asystole"), Some(KEY));
    b.run_until(26_000);
    assert!(!b.host.view().alarms.is_empty());
    // The MCU restarts: a fresh core with no session and no alarms.
    b.emu = Emu::new(&scenario("normal"), Timeline::empty(), KEY).unwrap();
    let restart = b.now;
    // Its clock starts again; keep feeding it the bench clock (monotonic).
    b.run_until(restart + 3_000);
    assert_eq!(b.host.state(), LinkState::Established);
    let v = b.host.view();
    assert!(v.live);
    assert!(v.alarms.iter().all(|a| a.alarm_id != alarm_id::ASYSTOLE));
    // The new session started from an empty view: nothing of the old MCU's
    // was on offer between the handshake and its first frames.
    assert_eq!(b.at_up, vec![(false, false), (false, false)]);
    assert!(b.count(|e| matches!(e, HostEvent::Down)) >= 1);
}

#[test]
fn a_long_outage_re_handshakes_without_a_nak() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    b.mcu_mute = true;
    b.mcu_deaf = true;
    b.run_until(8_000);
    assert_ne!(b.host.state(), LinkState::Established);
    b.mcu_mute = false;
    b.mcu_deaf = false;
    b.run_until(10_500);
    assert_eq!(b.host.state(), LinkState::Established);
    assert!(b.host.view().live);
}

#[test]
fn without_a_key_the_host_never_sends() {
    let mut b = Bench::new("normal", Timeline::empty(), None);
    let mut sent = 0;
    for t in (0..5_000).step_by(10) {
        b.host.tick(t, &mut |_| sent += 1, &mut b.events);
    }
    assert_eq!(sent, 0);
    assert!(!b.host.has_key());
    assert!(!b.host.view().ever_up);
}

#[test]
fn a_report_is_stamped_with_the_snapshot_it_was_built_from() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    let old = b.host.view().clone();
    let mut rb = ReportBuilder::new(&old);
    rb.numeric(0);
    let report = rb.finish(1);
    b.run_until(6_000); // the link's view has moved on
    assert_ne!(b.host.view().block_seq, old.block_seq);
    assert_eq!(report.block_seq, old.block_seq);
    assert_eq!(report.alarm_seq, old.alarm_seq);
    assert_eq!(report.shown_mask, 1);
}

#[test]
fn a_string_the_font_would_change_is_not_reported_as_shown() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    let mut v = b.host.view().clone();
    v.numerics[1].unit = String::from("\u{b0}C");
    v.alarms.push(safety_mcu_emu::safety_host::DevAlarm {
        alarm_id: 0x8000,
        signal_idx: SIGNAL_NONE,
        priority: 1,
        flags: 0,
        onset_ms: 0,
        text: String::from("TEMP 38\u{b7}5"),
    });
    let mut rb = ReportBuilder::new(&v);
    rb.numeric(0);
    rb.numeric(1);
    rb.numeric(99);
    rb.alarms(5);
    let r = rb.finish(1);
    assert_eq!(r.shown_mask, 0b01);
    assert_eq!(r.alarms_shown, 0);
    assert!(font_safe("HR HI 130 bpm") && !font_safe("38 \u{b0}C") && !font_safe("\u{3bc}V"));
}

#[test]
fn a_view_that_is_not_live_reports_nothing_shown() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    let mut v = b.host.view().clone();
    v.live = false;
    let mut rb = ReportBuilder::new(&v);
    rb.numeric(0);
    rb.alarms(3);
    let r: RenderReport = rb.finish(4);
    assert_eq!((r.shown_mask, r.alarms_shown, r.frame_counter), (0, 0, 4));
}

#[test]
fn group_text_joins_the_mcus_strings_with_the_layout_separators() {
    assert_eq!(group_text_strs("bp", &["120", "80", "93"]), "120/80 (93)");
    assert_eq!(group_text_strs("pair", &["1.5", "2"]), "1.5 / 2");
    assert_eq!(group_text_strs("triple", &["1", "2", "3"]), "1 / 2 / 3");
    assert_eq!(group_text_strs("bp", &["120"]), "120/--- (---)");
}

#[test]
fn a_tile_shows_the_mcus_text_unit_and_alarm() {
    let mut b = Bench::new("normal", timeline("asystole"), Some(KEY));
    b.run_until(3_000);
    let v = b.host.view().clone();
    let hr = TABLE.index_of("hr").unwrap();
    let (i, n) = v.numeric(hr, PART_NONE).unwrap();
    let t = tile(&v, hr, 0, "");
    assert_eq!(
        (t.shown.as_str(), t.unit.as_deref()),
        (n.text.as_str(), Some("bpm"))
    );
    assert_eq!(t.mask, 1 << i);
    assert_eq!(
        (t.quality, t.current, t.alarm.clone()),
        (QUALITY_OK, true, None)
    );

    // NIBP: three parts in the blood-pressure layout, three bits.
    let nibp = TABLE.index_of("nibp").unwrap();
    let parts: Vec<&str> = (0..3u8)
        .map(|p| v.numeric(nibp, p).unwrap().1.text.as_str())
        .collect();
    let g = tile(&v, nibp, 3, "bp");
    assert_eq!(g.shown, format!("{}/{} ({})", parts[0], parts[1], parts[2]));
    assert_eq!(g.mask.count_ones(), 3);
    assert_eq!(g.unit.as_deref(), Some("mmHg"));

    // A signal the MCU does not send, and a group with a part missing.
    assert_eq!(tile(&v, 999, 0, "").shown, "---");
    assert_eq!(tile(&v, 999, 0, "").mask, 0);
    let mut cut = v.clone();
    cut.numerics
        .retain(|n| !(n.signal_idx == nibp && n.part == 1));
    let g = tile(&cut, nibp, 3, "bp");
    assert_eq!((g.shown.as_str(), g.mask), ("---", 0));

    // Not live: nothing of the old block is offered.
    let mut dead = v.clone();
    dead.live = false;
    let t = tile(&dead, hr, 0, "");
    assert_eq!((t.shown.as_str(), t.mask, t.current), ("---", 0, false));

    // An alarm on the signal travels with the tile.
    let mut alarmed = v.clone();
    alarmed.alarms.push(safety_mcu_emu::safety_host::DevAlarm {
        alarm_id: alarm_id::limit(hr, 1),
        signal_idx: hr,
        priority: 2,
        flags: 0,
        onset_ms: 0,
        text: String::from("HR HI 130 bpm"),
    });
    assert_eq!(
        tile(&alarmed, hr, 0, "").alarm,
        Some((2, String::from("HR HI 130 bpm")))
    );
}

// ── Final review 2026-11-21 ─────────────────────────────────────────────────

/// C1: "current" is per message kind.  If only the alarm frames are lost,
/// the last list must not stay on offer as current while numerics keep the
/// link alive: the MCU has ASYSTOLE active and the host would show a quiet
/// alarm bar.
#[test]
fn losing_only_the_alarm_frames_makes_the_alarm_list_not_current() {
    let mut b = Bench::new("normal", timeline("asystole"), Some(KEY));
    b.run_until(19_000);
    assert!(b.host.view().alarms_current());
    b.drop_types = vec![0x10]; // AlarmState
    b.run_until(26_000);
    assert!(b.emu.core().alarms().any(|a| a.id == alarm_id::ASYSTOLE));
    let v = b.host.view();
    assert!(v.live, "numerics still arrive");
    assert!(v.numerics_current());
    assert!(
        !v.alarms_current(),
        "a 7 s old alarm list offered as current"
    );
    // And it comes back with the frames.
    b.drop_types.clear();
    b.run_until(27_000);
    assert!(b.host.view().alarms_current());
    assert_eq!(
        b.host.view().alarms.first().map(|a| a.alarm_id),
        Some(alarm_id::ASYSTOLE)
    );
}

#[test]
fn losing_only_the_numerics_frames_makes_the_numbers_not_current() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    b.drop_types = vec![0x11]; // Numerics
    b.run_until(3_000 + NUMERICS_FRESH_MS - 1_100);
    assert!(
        b.host.view().numerics_current(),
        "one late block is not stale yet"
    );
    b.run_until(20_000);
    let v = b.host.view().clone();
    assert!(v.live && v.alarms_current());
    assert!(!v.numerics_current(), "a 17 s old block offered as current");
    let hr = TABLE.index_of("hr").unwrap();
    assert_eq!(tile(&v, hr, 0, "").shown, "---");
}

#[test]
fn the_freshness_windows_follow_the_mcus_send_periods() {
    use nxsafe_link::endpoint::{ALARM_STATE_PERIOD_MS, PEER_SILENT_MS};
    assert_eq!(ALARMS_FRESH_MS, PEER_SILENT_MS);
    assert!(ALARMS_FRESH_MS >= 2 * ALARM_STATE_PERIOD_MS);
    assert_eq!(
        NUMERICS_FRESH_MS,
        nxsafe_core::engine::NUMERICS_PERIOD_MS + PEER_SILENT_MS
    );
}

/// After a silence the view must not go straight back to the pre-silence
/// content on the first frame of the other kind.
#[test]
fn going_down_forgets_what_was_known() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    b.mcu_mute = true;
    b.run_until(4_000);
    let v = b.host.view();
    assert!(!v.live && !v.have_alarms && !v.have_numerics);
    assert!(v.alarms.is_empty() && v.numerics.is_empty());
}

/// I1: a report describes a refresh; once refreshes stop (window closed,
/// GUI frozen) the heartbeat must stop claiming what that refresh showed.
#[test]
fn a_report_that_is_not_renewed_stops_being_claimed() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(5_000);
    let fresh = b.host.heartbeat_report(b.now);
    assert!(fresh.shown_mask != 0 && fresh.frame_counter > 0);
    b.screen = Screen::Closed;
    b.run_until(6_000);
    let stale = b.host.heartbeat_report(b.now);
    assert_eq!(
        (stale.shown_mask, stale.alarms_shown, stale.token),
        (0, 0, RenderReport::default().token)
    );
    assert_eq!(
        stale.frame_counter, fresh.frame_counter,
        "the counter stands still, it is not reset"
    );
}

#[test]
fn a_new_session_does_not_reuse_the_old_sessions_report() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(5_000);
    b.screen = Screen::Closed;
    b.emu = Emu::new(&scenario("normal"), Timeline::empty(), KEY).unwrap();
    let before = b.at_up.len();
    while b.at_up.len() == before {
        b.step();
    }
    let r = b.host.heartbeat_report(b.now);
    assert_eq!((r.shown_mask, r.alarms_shown), (0, 0));
}

/// I4: one window owns the report.  A second window cannot interleave its
/// own (its frame counter would hide a frozen first window); it takes over
/// only when the owner has stopped reporting.
#[test]
fn only_one_window_at_a_time_owns_the_report() {
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    // The bench's own window (owner 1) stops, and its ownership lapses.
    b.screen = Screen::Closed;
    b.run_until(4_000);
    let now = b.now;
    let a = RenderReport {
        shown_mask: 0b11,
        frame_counter: 10,
        ..RenderReport::default()
    };
    let other = RenderReport {
        shown_mask: 0,
        frame_counter: 999,
        ..RenderReport::default()
    };
    b.host.set_report(7, a, now);
    b.host.set_report(8, other, now + 10);
    assert_eq!(b.host.heartbeat_report(now + 20), a);
    b.host.set_report(8, other, now + 5_000);
    assert_eq!(b.host.heartbeat_report(now + 5_010).frame_counter, 999);
}

/// I5 / plan Review Focus 4: the report as a pure function of what the draw
/// decided.  A value that fell back to `###` or a tile out of view claims
/// nothing; the bar claims at most what fitted.
#[test]
fn the_report_claims_only_tiles_drawn_whole_and_alarms_that_fitted() {
    let mut b = Bench::new("normal", timeline("asystole"), Some(KEY));
    b.run_until(26_000);
    let v = b.host.view().clone();
    assert!(!v.alarms.is_empty());
    let tiles = [
        TileFit {
            mask: 0b0001,
            drawn_whole: true,
        },
        TileFit {
            mask: 0b0010,
            drawn_whole: false, // `###` or clipped
        },
        TileFit {
            mask: 0b1100,
            drawn_whole: true,
        },
    ];
    let r = build_report(&v, &tiles, Some(1), 42);
    assert_eq!(r.shown_mask, 0b1101);
    assert_eq!(r.alarms_shown, 1);
    assert_eq!(
        (r.alarm_seq, r.block_seq, r.frame_counter),
        (v.alarm_seq, v.block_seq, 42)
    );
    // No alarm bar on the screen, or nothing fitted.
    assert_eq!(build_report(&v, &tiles, None, 1).alarms_shown, 0);
    assert_eq!(build_report(&v, &tiles, Some(0), 1).alarms_shown, 0);
    // More fitted than the MCU has (host lines after the MCU's): clamped.
    assert_eq!(
        usize::from(build_report(&v, &tiles, Some(99), 1).alarms_shown),
        v.alarms.len()
    );
    // The token is the link crate's over exactly that claim.
    let mut rb = ReportBuilder::new(&v);
    rb.numeric(0);
    rb.numeric(2);
    rb.numeric(3);
    rb.alarms(1);
    assert_eq!(rb.finish(42), r);
}

/// C1 with other traffic keeping the link alive at a higher rate than the
/// silence limit (what waveform frames will do): a hand-driven MCU endpoint
/// sends one alarm list, then numerics every 200 ms and no alarm list again.
/// The link is live and heard throughout, yet the list must lapse.
#[test]
fn an_alarm_list_lapses_while_other_frames_keep_the_link_live() {
    use nxsafe_link::endpoint::{Endpoint, Event, Role};
    use nxsafe_link::msg::{self, AlarmEntry, MsgType, NumericEntry};

    let mut mcu = Endpoint::new(Role::Mcu, HostPlatform::new([0x22; 32]), KEY, identity());
    let mut host = HostLink::new(HostPlatform::new([0x11; 32]), Some(KEY), identity());
    let mut events = Vec::new();
    let mut to_mcu: Vec<Vec<u8>> = Vec::new();
    let mut reply = [0u8; MAX_FRAME];

    // Handshake.
    host.tick(0, &mut |f| to_mcu.push(f.to_vec()), &mut events);
    let hello = to_mcu.remove(0);
    let Ok(Event::Reply { len }) = mcu.receive(&hello, 0, &mut reply) else {
        panic!("hello")
    };
    host.on_frame(
        &reply[..len],
        0,
        &mut |f| to_mcu.push(f.to_vec()),
        &mut events,
    );
    let fin = to_mcu.remove(0);
    assert!(matches!(
        mcu.receive(&fin, 0, &mut reply),
        Ok(Event::Established { .. })
    ));
    assert_eq!(host.state(), LinkState::Established);

    let mut send = |host: &mut HostLink<HostPlatform>, t: MsgType, payload: &[u8], now: u64| {
        let mut out = [0u8; MAX_FRAME];
        let n = mcu.send(t, payload, now, &mut out).unwrap();
        host.on_frame(&out[..n], now, &mut |_| {}, &mut Vec::new());
    };
    let alarm = [AlarmEntry {
        alarm_id: alarm_id::ASYSTOLE,
        signal_idx: SIGNAL_NONE,
        priority: 3,
        flags: 0,
        onset_ms: 0,
        text: "ASYSTOLE",
    }];
    let mut p = [0u8; 600];
    let n = msg::encode_alarm_state(1, 0, 1, &alarm, &mut p).unwrap();
    send(&mut host, MsgType::AlarmState, &p[..n], 10);
    assert!(host.view().alarms_current());

    let numeric = |text: &'static str| {
        [NumericEntry {
            signal_idx: 7,
            part: PART_NONE,
            quality: QUALITY_OK,
            value_x10: 720,
            text,
            unit: "bpm",
        }]
    };
    for (k, now) in (200..=2_000u64).step_by(200).enumerate() {
        let n = msg::encode_numerics(k as u32, &numeric("72"), &mut p).unwrap();
        send(&mut host, MsgType::Numerics, &p[..n], now);
        host.tick(now, &mut |_| {}, &mut events);
        let v = host.view();
        assert!(v.live && v.numerics_current(), "t={now}");
        assert_eq!(v.alarms_current(), now <= 10 + ALARMS_FRESH_MS, "t={now}");
    }
    assert!(host.view().alarms.is_empty());
}

/// The host's own pump can stall (core 0 is cooperative).  The first tick
/// after a stall runs before the backlog on the wire has been read, so
/// judging freshness then would call the MCU silent because the HOST was
/// away (seen in QEMU: `alarms: not current` right after a window closed).
/// The judgement is held for `STALL_HOLD_MS` after a stall; if nothing
/// arrives in that time the view goes down as usual.
#[test]
fn a_host_stall_is_not_mistaken_for_a_silent_mcu() {
    use safety_mcu_emu::safety_host::{STALL_GAP_MS, STALL_HOLD_MS};
    let mut b = Bench::new("normal", Timeline::empty(), Some(KEY));
    b.run_until(3_000);
    assert!(b.host.view().alarms_current() && b.host.view().numerics_current());
    // The host does nothing for 1.2 s, then ticks before reading anything.
    let back = b.now + 1_200;
    assert!(1_200 > STALL_GAP_MS);
    b.host.tick(back, &mut |_| {}, &mut b.events);
    let v = b.host.view();
    assert!(v.live && v.alarms_current() && v.numerics_current());
    assert_eq!(b.count(|e| matches!(e, HostEvent::Down)), 0);
    // Still nothing after the hold: now it is the MCU that is silent.  Tick
    // often, as the pump does, so no new stall is seen.
    let mut t = back;
    while t < back + STALL_HOLD_MS + 100 {
        t += 20;
        b.host.tick(t, &mut |_| {}, &mut b.events);
    }
    assert!(!b.host.view().live);
    assert_eq!(b.count(|e| matches!(e, HostEvent::Down)), 1);
}
