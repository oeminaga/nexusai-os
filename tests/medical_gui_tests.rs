//! Host tests for the medical GUI phase 1 pure modules (2026-11-04).  Mounts
//! the REAL leaves via `#[path]` (no replicas), like tests/nxui_tests.rs.
//! `medical_catalog` reaches its JSON reader as `super::json_lite`, so both
//! sit in the same parent module here.

extern crate alloc;

#[path = "../src/kernel/json_lite.rs"]
mod json_lite;

#[path = "../src/kernel/medical_catalog.rs"]
mod medical_catalog;

#[path = "../src/kernel/medical_units.rs"]
mod medical_units;

#[path = "../src/kernel/medical_settings.rs"]
mod medical_settings;

#[path = "../src/kernel/ui_markup.rs"]
mod ui_markup;

#[path = "../src/kernel/ui_layout.rs"]
mod ui_layout;
// ui_layout measures display widths through its sibling leaf (2026-11-27).
#[path = "../src/kernel/persistence_policy.rs"]
#[allow(dead_code)]
mod persistence_policy;
#[path = "../src/kernel/unicode_width.rs"]
#[allow(dead_code)]
mod unicode_width;

#[path = "../src/kernel/medical_policy.rs"]
mod medical_policy;

#[path = "../src/kernel/medical_edit.rs"]
mod medical_edit;

#[path = "../src/kernel/medical_intent.rs"]
mod medical_intent;

#[path = "../src/kernel/medical_route.rs"]
mod medical_route;

#[path = "../src/kernel/medical_pipeline.rs"]
mod medical_pipeline;

#[path = "../src/kernel/endo_demo.rs"]
mod endo_demo;

#[path = "../src/kernel/demo_stream_fmt.rs"]
mod demo_stream_fmt;

#[path = "../src/kernel/live_pane.rs"]
mod live_pane;

#[path = "../src/kernel/vitals_bus.rs"]
mod vitals_bus;

#[path = "../src/kernel/vitals_sim.rs"]
mod vitals_sim;

#[path = "../src/kernel/monitor_sources.rs"]
mod monitor_sources;
#[path = "../src/kernel/nxss_emu.rs"]
mod nxss_emu;
#[path = "../src/kernel/nxss_host.rs"]
mod nxss_host;
#[path = "../src/kernel/nxss_proto.rs"]
mod nxss_proto;
#[path = "../src/kernel/nxss_text.rs"]
mod nxss_text;
#[path = "../src/kernel/sensor_bind.rs"]
mod sensor_bind;

#[allow(dead_code)]
#[path = "../src/kernel/med_chan.rs"]
mod med_chan;
#[path = "../src/kernel/sensor_profile.rs"]
mod sensor_profile;
#[path = "../src/kernel/sensor_wizard.rs"]
mod sensor_wizard;

#[path = "../src/kernel/vitals_trend.rs"]
mod vitals_trend;

#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../src/kernel/safety_host.rs"]
mod safety_host;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../src/kernel/safety_stream.rs"]
mod safety_stream;
#[path = "../src/kernel/vitals_events.rs"]
mod vitals_events;

use medical_catalog::{Catalog, Prio, SignalKind};
use vitals_bus::{Bus, Origin, Quality};
use vitals_sim::{Scenario, Sim};

fn code(json: &str) -> &'static str {
    match Catalog::parse(json.as_bytes()) {
        Ok(_) => panic!("expected an error for {json}"),
        Err(e) => e.code,
    }
}

fn one(extra: &str) -> String {
    format!(
        r#"{{"version":1,"signals":[{{"id":"hr","kind":"numeric","unit":"bpm","label":"HR","color":"ecg","placeholder":true{extra}}}]}}"#
    )
}

#[test]
fn catalog_parses_shipped_file() {
    let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    assert_eq!(c.get("spo2").unwrap().limits[0].lo, Some(900));
    assert_eq!(c.get("ecg_ii").unwrap().rate_hz, 250);
    assert_eq!(c.get("ecg_ii").unwrap().range, (-25, 25));
    assert_eq!(c.get("temp_core").unwrap().limits[0].lo, Some(360));
    assert_eq!(c.get("temp_core").unwrap().digits, 1);
    assert_eq!(c.get("bis").unwrap().unit, "");
    let nibp = c.get("nibp").unwrap();
    assert_eq!(nibp.kind, SignalKind::Group);
    assert_eq!(nibp.stale_ms, 600_000);
    assert_eq!(nibp.limits[0].part.as_deref(), Some("sys"));
    assert_eq!(c.get("spo2").unwrap().limits[1].prio, Prio::High);
    // Clinical sign-off (2026-11-06): the shipped catalog is signed, so no
    // signal is a placeholder any more and the record is present.
    assert!(c.signals.iter().all(|s| !s.placeholder));
    let so = c
        .signoff
        .as_ref()
        .expect("shipped catalog carries its sign-off");
    assert_eq!(so.signer, "Okyaz Eminaga, MD");
    assert_eq!(so.date, "2026-11-06");
    assert!(so.scope.contains("alarm limits") && so.scope.contains("required readings"));
}

#[test]
fn catalog_rejects_unknown_kind() {
    assert_eq!(code(&one("").replace("numeric", "blob")), "bad-kind");
}

#[test]
fn catalog_rejects_duplicate_id() {
    let s = one("");
    let entry = s.split_once("[").unwrap().1.trim_end_matches("]}");
    let dup = format!(r#"{{"version":1,"signals":[{entry},{entry}]}}"#);
    assert_eq!(code(&dup), "duplicate-id");
}

#[test]
fn catalog_default_stale_ms_is_3000() {
    let c = Catalog::parse(one("").as_bytes()).unwrap();
    assert_eq!(c.get("hr").unwrap().stale_ms, 3000);
    let c = Catalog::parse(one(r#","stale_ms":500"#).as_bytes()).unwrap();
    assert_eq!(c.get("hr").unwrap().stale_ms, 500);
}

#[test]
fn catalog_rejects_the_other_codes() {
    assert_eq!(code("{nope"), "bad-json");
    assert_eq!(code(&one("").replace("\"hr\"", "\"Hr\"")), "bad-id");
    assert_eq!(code(&one("").replace("\"ecg\"", "\"mauve\"")), "bad-color");
    assert_eq!(code(&one("").replace("numeric", "wave")), "missing-rate");
    assert_eq!(code(&one("").replace("numeric", "group")), "missing-parts");
    assert_eq!(code(&one("").replace("true", "false")), "unsigned-limits");
    assert_eq!(code(&one("").replace("true", "\"no\"")), "not-placeholder");
    assert_eq!(
        code(&one(r#","limits":[{"lo":1,"prio":"med","part":"sys"}]"#)),
        "bad-part"
    );
    assert_eq!(code(&one(r#","limits":[{"prio":"med"}]"#)), "bad-limit");
    assert_eq!(
        code(&one(r#","limits":[{"lo":5,"hi":1,"prio":"med"}]"#)),
        "bad-limit"
    );
}

/// I7 (final review 2026-11-04): a limit the screen could never show is
/// refused.  A group draws only per-part limits, so a part-less one (or one
/// naming no part) is `bad-part`; a wave has no value to compare, so any
/// limit on it is `bad-limit`.  Same codes as the packer.
#[test]
fn catalog_rejects_limits_that_never_display() {
    let group = |lim: &str| {
        format!(
            r#"{{"version":1,"signals":[{{"id":"nibp","kind":"group","parts":["sys","dia","map"],"unit":"mmHg","label":"NIBP","color":"art","placeholder":true,"limits":[{lim}]}}]}}"#
        )
    };
    assert_eq!(code(&group(r#"{"lo":90,"prio":"med"}"#)), "bad-part");
    assert_eq!(
        code(&group(r#"{"lo":90,"prio":"med","part":"pulse"}"#)),
        "bad-part"
    );
    Catalog::parse(group(r#"{"lo":90,"prio":"med","part":"sys"}"#).as_bytes()).unwrap();
    let wave = r#"{"version":1,"signals":[{"id":"ecg_ii","kind":"wave","rate_hz":250,"unit":"mV","label":"II","color":"ecg","placeholder":true,"limits":[{"hi":2,"prio":"med"}]}]}"#;
    assert_eq!(code(wave), "bad-limit");
}

/// E3: x10 fixed point holds one decimal, so `digits` is 0..=1.
#[test]
fn catalog_digits_capped_at_one() {
    Catalog::parse(one(r#","digits":1"#).as_bytes()).unwrap();
    assert_eq!(code(&one(r#","digits":2"#)), "bad-digits");
}

#[test]
fn limits_round_half_away_from_zero() {
    let c = Catalog::parse(one(r#","limits":[{"lo":-0.25,"hi":36.8,"prio":"low"}]"#).as_bytes())
        .unwrap();
    let l = &c.get("hr").unwrap().limits[0];
    assert_eq!((l.lo, l.hi), (Some(-3), Some(368)));
}

fn shipped_bus() -> Bus {
    let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    Bus::new(&c, 10)
}

#[test]
fn numeric_roundtrip_ok_then_stale() {
    let mut b = shipped_bus();
    let i = b.index("spo2").unwrap();
    b.publish_numeric(i, 980, Quality::Ok, Origin::Sim, 0);
    let r = b.numeric(i, 1000);
    assert_eq!((r.value, r.quality, r.age_ms), (980, Quality::Ok, 1000));
    assert_eq!(b.numeric(i, 3001).quality, Quality::Stale);
}

#[test]
fn never_published_numeric_reads_disconnected() {
    let b = shipped_bus();
    let i = b.index("spo2").unwrap();
    assert_eq!(b.numeric(i, 5).quality, Quality::Disconnected);
    assert!(b.index("no_such_signal").is_none());
}

#[test]
fn staleness_survives_u32_wrap() {
    let mut b = shipped_bus();
    let i = b.index("spo2").unwrap();
    b.publish_numeric(i, 970, Quality::Ok, Origin::Device, u32::MAX - 500);
    let r = b.numeric(i, 499);
    assert_eq!(
        (r.quality, r.age_ms, r.origin),
        (Quality::Ok, 1000, Origin::Device)
    );
}

#[test]
fn wave_read_returns_new_samples_only() {
    let mut b = shipped_bus();
    let i = b.index("ecg_ii").unwrap();
    let a: Vec<i16> = (0..100).collect();
    let c: Vec<i16> = (100..150).collect();
    b.publish_wave(i, &a, Quality::Ok, Origin::Sim, 0);
    b.publish_wave(i, &c, Quality::Ok, Origin::Sim, 10);
    assert_eq!(b.wave_head(i), 150);
    let mut out = [0i16; 256];
    let r = b.wave_read(i, 100, &mut out);
    assert_eq!((r.n, r.skipped), (50, 0));
    assert_eq!(out[0], 100);
    assert_eq!(out[49], 149);
}

#[test]
fn wave_reader_behind_capacity_gets_tail_and_skip_count() {
    let mut b = shipped_bus();
    let i = b.index("ecg_ii").unwrap();
    let all: Vec<i16> = (0..3000).map(|v| v as i16).collect();
    b.publish_wave(i, &all, Quality::Ok, Origin::Sim, 0);
    let mut out = [0i16; 4096];
    let r = b.wave_read(i, 0, &mut out);
    assert_eq!((r.n, r.skipped), (2500, 500));
    assert_eq!(out[0], 500);
    assert_eq!(out[2499], 2999);
}

#[test]
fn group_roundtrip() {
    let mut b = shipped_bus();
    let i = b.index("nibp").unwrap();
    b.publish_group(i, &[1200, 800, 930], Quality::Ok, Origin::Sim, 0);
    let mut out = [0i32; 3];
    let r = b.group(i, 100, &mut out);
    assert_eq!(out, [1200, 800, 930]);
    assert_eq!(r.quality, Quality::Ok);
    assert_eq!(b.seq(i), 1);
}

/// I8: a group publish whose length is not the catalog's part count is
/// ignored whole (a short or long frame would mix members of two readings).
#[test]
fn group_publish_with_wrong_arity_is_ignored() {
    let mut b = shipped_bus();
    let i = b.index("nibp").unwrap();
    b.publish_group(i, &[1200, 800, 930], Quality::Ok, Origin::Sim, 0);
    b.publish_group(i, &[500, 400], Quality::Ok, Origin::Sim, 10);
    b.publish_group(i, &[1, 2, 3, 4], Quality::Ok, Origin::Sim, 20);
    let mut out = [0i32; 3];
    b.group(i, 30, &mut out);
    assert_eq!(out, [1200, 800, 930]);
    assert_eq!(b.seq(i), 1);
}

#[test]
fn lead_off_quality_propagates_to_wave_read() {
    let mut b = shipped_bus();
    let i = b.index("ecg_ii").unwrap();
    let mut out = [0i16; 8];
    assert_eq!(b.wave_read(i, 0, &mut out).quality, Quality::Disconnected);
    b.publish_wave(i, &[1, 2, 3], Quality::LeadOff, Origin::Sim, 0);
    assert_eq!(b.wave_read(i, 0, &mut out).quality, Quality::LeadOff);
}

#[test]
fn wrong_kind_and_bad_index_are_ignored() {
    let mut b = shipped_bus();
    let w = b.index("ecg_ii").unwrap();
    b.publish_numeric(w, 1, Quality::Ok, Origin::Sim, 0);
    b.publish_numeric(9999, 1, Quality::Ok, Origin::Sim, 0);
    assert_eq!(b.seq(w), 0);
    assert_eq!(b.numeric(9999, 0).quality, Quality::Disconnected);
    assert_eq!(b.wave_head(9999), 0);
}

#[test]
fn wave_goes_stale_after_stale_ms() {
    let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    let stale = c.get("ecg_ii").unwrap().stale_ms;
    let mut b = Bus::new(&c, 10);
    let i = b.index("ecg_ii").unwrap();
    assert_eq!(b.wave_quality(i, 0), Quality::Disconnected);
    b.publish_wave(i, &[1, 2, 3], Quality::Ok, Origin::Sim, 0);
    assert_eq!(b.wave_quality(i, 1000), Quality::Ok);
    assert_eq!(b.wave_quality(i, stale + 1), Quality::Stale);
    assert_eq!(b.wave_quality(9999, 0), Quality::Disconnected);
}

// ---- vitals_sim (Task 4) ----------------------------------------------

fn shipped_cat() -> Catalog {
    Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap()
}

fn sim_for(scn: &[u8]) -> (Catalog, Bus, Sim) {
    let c = shipped_cat();
    let b = Bus::new(&c, 10);
    let sc = Scenario::parse(scn).unwrap();
    let s = Sim::new(sc, &c, 0).unwrap();
    (c, b, s)
}

/// I8: a scenario whose group base (or numeric base) arity differs from the
/// catalog is refused when the simulator is built; a ramp already has to
/// match its base (`Scenario::parse`).
#[test]
fn sim_rejects_base_arity_mismatch() {
    let c = shipped_cat();
    for bad in [
        r#"{"name":"x","signals":{"nibp":[120,80]}}"#,
        r#"{"name":"x","signals":{"abp":[118,72,87,1]}}"#,
        r#"{"name":"x","signals":{"hr":[72,73]}}"#,
        r#"{"name":"x","signals":{"nibp":120}}"#,
    ] {
        let sc = Scenario::parse(bad.as_bytes()).unwrap();
        let e = Sim::new(sc, &c, 0).err().unwrap_or_else(|| panic!("{bad}"));
        assert_eq!(e.code, "bad-scenario", "{bad}");
    }
    let ramp = r#"{"name":"x","signals":{"nibp":[120,80,93]},"ramps":[{"id":"nibp","to":[80,44],"start_s":0,"dur_s":1}]}"#;
    assert_eq!(
        Scenario::parse(ramp.as_bytes()).unwrap_err().code,
        "bad-scenario"
    );
    for ok in [NORMAL, DESAT, HYPO, LEADOFF] {
        Sim::new(Scenario::parse(ok).unwrap(), &c, 0).unwrap();
    }
}

const NORMAL: &[u8] = include_bytes!("../.agents/nexusai/medical/scenarios/normal.json");
const DESAT: &[u8] = include_bytes!("../.agents/nexusai/medical/scenarios/desaturation.json");
const HYPO: &[u8] = include_bytes!("../.agents/nexusai/medical/scenarios/hypotension.json");
const LEADOFF: &[u8] = include_bytes!("../.agents/nexusai/medical/scenarios/lead_off.json");

fn run(scn: &[u8], steps: &[u32]) -> (Catalog, Bus) {
    let (c, mut b, mut s) = sim_for(scn);
    for &t in steps {
        s.advance(&mut b, &c, t);
    }
    (c, b)
}

#[test]
fn scenario_parse_reads_ramps_faults_and_x10_base() {
    let d = Scenario::parse(DESAT).unwrap();
    assert_eq!(d.name, "desaturation");
    assert_eq!(d.ramps.len(), 1);
    assert_eq!(d.ramps[0].to, vec![840]);
    assert_eq!((d.ramps[0].start_s, d.ramps[0].dur_s), (20, 40));
    assert!(d.base.iter().any(|(k, v)| k == "spo2" && v == &vec![980]));
    assert!(d
        .base
        .iter()
        .any(|(k, v)| k == "nibp" && v == &vec![1200, 800, 930]));
    let l = Scenario::parse(LEADOFF).unwrap();
    assert_eq!(l.faults.len(), 2);
    assert_eq!(l.faults[0].quality, Quality::LeadOff);
    assert_eq!(Scenario::parse(b"{nope").unwrap_err().code, "bad-json");
    let bad = br#"{"name":"x","seed":1,"signals":{"hr":72},"ramps":[{"id":"zz","to":1,"start_s":0,"dur_s":1}]}"#;
    assert_eq!(Scenario::parse(bad).unwrap_err().code, "bad-scenario");
}

#[test]
fn sim_is_deterministic() {
    let (c, a) = run(NORMAL, &[1000, 2500, 5000]);
    let (_, b) = run(NORMAL, &[1000, 2500, 5000]);
    let i = a.index("ecg_ii").unwrap();
    let (mut oa, mut ob) = ([0i16; 2500], [0i16; 2500]);
    let ra = a.wave_read(i, 0, &mut oa);
    let rb = b.wave_read(i, 0, &mut ob);
    assert!(ra.n > 1000);
    assert_eq!(ra, rb);
    assert_eq!(oa[..ra.n], ob[..rb.n]);
    let h = c.signals.iter().position(|s| s.id == "hr").unwrap();
    assert_eq!(a.numeric(h, 5000), b.numeric(h, 5000));
    assert_eq!(a.numeric(h, 5000).quality, Quality::Ok);
    assert_eq!(a.numeric(h, 5000).origin, Origin::Sim);
}

#[test]
fn ecg_r_peaks_match_hr() {
    let (_, b) = run(NORMAL, &[10_000]);
    let i = b.index("ecg_ii").unwrap();
    let mut out = [0i16; 2500];
    let r = b.wave_read(i, 0, &mut out);
    assert_eq!(r.n, 2500);
    // 70 % of the range span, in the i16 mapping lo -> -32768, hi -> 32767.
    let thr = -32768 + (65535 * 70) / 100;
    let mut peaks = 0;
    let mut above = false;
    for &v in &out[..r.n] {
        let hi = i32::from(v) > thr;
        if hi && !above {
            peaks += 1;
        }
        above = hi;
    }
    assert!((11..=13).contains(&peaks), "peaks={peaks}");
}

/// The last `n` samples of `lead` after `secs` of a scenario with only `hr`.
fn ecg_tail(hr: u32, lead: &str, n: usize) -> Vec<i32> {
    let scn = format!(r#"{{"name":"x","seed":1,"signals":{{"hr":{hr},"spo2":98}}}}"#);
    let (_, b) = run(scn.as_bytes(), &[10_000]);
    let i = b.index(lead).unwrap();
    let mut out = vec![0i16; n];
    let r = b.wave_read(i, b.wave_head(i) - n as u64, &mut out);
    assert_eq!(r.n, n, "{lead}");
    out.iter().map(|&v| i32::from(v)).collect()
}

/// Microvolts -> the i16 mapping of the +-2.5 mV ECG range.
fn uv(x: i32) -> i32 {
    x * 32768 / 2500
}

/// 2026-11-27: the beat is laid out in milliseconds, not in fractions of the
/// RR interval, so the QRS is as narrow at 40 bpm as at 150 bpm (the old
/// template gave 150 ms and 40 ms).  Width of the R wave at half height, in
/// 4 ms samples (250 Hz).
#[test]
fn ecg_qrs_width_does_not_stretch_with_the_rate() {
    let width = |hr: u32| {
        let w = ecg_tail(hr, "ecg_ii", 2500);
        let peak = *w.iter().max().unwrap();
        assert!(peak > uv(1200), "hr {hr}: R peak {peak}");
        let at = w.iter().position(|&v| v == peak).unwrap();
        let half = peak / 2;
        let l = (0..at).rev().take_while(|&k| w[k] > half).count();
        let r = (at + 1..w.len()).take_while(|&k| w[k] > half).count();
        l + r + 1
    };
    let (slow, normal, fast) = (width(40), width(72), width(150));
    for w in [slow, normal, fast] {
        assert!(
            (3..=7).contains(&w),
            "R half-width {slow} {normal} {fast} samples"
        );
    }
    assert!(slow.abs_diff(fast) <= 1, "{slow} vs {fast}");
}

/// Limb leads are derived, not scaled copies: III = II - I and
/// aVF = II - I / 2 sample for sample (Einthoven, Goldberger), within the
/// baseline wander and electrode noise each lead carries.
#[test]
fn ecg_limb_leads_obey_einthoven() {
    let lead = |id: &str| ecg_tail(72, id, 1000);
    let (i, ii, iii, avf) = (
        lead("ecg_i"),
        lead("ecg_ii"),
        lead("ecg_iii"),
        lead("ecg_avf"),
    );
    let tol = uv(110);
    for k in 0..1000 {
        assert!((iii[k] - (ii[k] - i[k])).abs() <= tol, "III at {k}");
        assert!((avf[k] - (ii[k] - i[k] / 2)).abs() <= tol, "aVF at {k}");
    }
    // The beat is there at all: lead I has an R wave of about 1 mV.
    assert!(*i.iter().max().unwrap() > uv(800));
}

/// Chest leads show the R-wave progression: V1 is mostly a deep S wave,
/// V5 mostly a tall R wave.
#[test]
fn ecg_chest_leads_show_r_wave_progression() {
    let v1 = ecg_tail(72, "ecg_v1", 1000);
    let v5 = ecg_tail(72, "ecg_v5", 1000);
    let (v1_min, v1_max) = (*v1.iter().min().unwrap(), *v1.iter().max().unwrap());
    let (v5_min, v5_max) = (*v5.iter().min().unwrap(), *v5.iter().max().unwrap());
    assert!(
        v1_min < uv(-900) && v1_max < -v1_min / 2,
        "V1 {v1_min}..{v1_max}"
    );
    assert!(
        v5_max > uv(1000) && -v5_min < v5_max / 2,
        "V5 {v5_min}..{v5_max}"
    );
}

/// The pulse follows the QRS: the pleth upstroke starts about 200 ms after
/// the R peak (it used to start most of a beat BEFORE it).
#[test]
fn pleth_upstroke_follows_the_r_wave() {
    let scn = br#"{"name":"x","seed":1,"signals":{"hr":60,"spo2":98}}"#;
    let (_, b) = run(scn, &[10_000]);
    let (e, p) = (b.index("ecg_ii").unwrap(), b.index("pleth").unwrap());
    // The last 2 s of each: 500 ECG samples at 250 Hz, 200 pleth at 100 Hz.
    let (mut ecg, mut pl) = ([0i16; 500], [0i16; 200]);
    assert_eq!(b.wave_read(e, b.wave_head(e) - 500, &mut ecg).n, 500);
    assert_eq!(b.wave_read(p, b.wave_head(p) - 200, &mut pl).n, 200);
    // First R peak in the window, in ms from its start.
    let r_at = (0..250).max_by_key(|&k| ecg[k]).unwrap() as i64 * 4;
    // The pleth trough (start of the upstroke) that follows it within a beat.
    let lo = ((r_at / 10) as usize..(r_at / 10 + 100) as usize)
        .min_by_key(|&k| pl[k])
        .unwrap() as i64
        * 10;
    let delay = lo - r_at;
    assert!(
        (120..=300).contains(&delay),
        "pulse starts {delay} ms after R"
    );
}

#[test]
fn desaturation_ramp_crosses_limit() {
    let (c, b) = run(DESAT, &[0, 10_000, 30_000, 50_000, 70_000]);
    let i = c.signals.iter().position(|s| s.id == "spo2").unwrap();
    assert!(b.numeric(i, 70_000).value < 900);
    assert!(b.numeric(i, 70_000).value >= 830);
    let (_, early) = run(DESAT, &[0, 10_000]);
    assert!(early.numeric(i, 10_000).value >= 979);
}

#[test]
fn hypotension_ramp_moves_abp_group() {
    let (c, b) = run(HYPO, &[0, 30_000, 60_000, 100_000]);
    let i = c.signals.iter().position(|s| s.id == "abp").unwrap();
    let mut g = [0i32; 3];
    b.group(i, 100_000, &mut g);
    assert!(
        (775..=785).contains(&g[0]) && (415..=425).contains(&g[1]),
        "{g:?}"
    );
}

#[test]
fn lead_off_fault_window() {
    let (c, mut b, mut s) = sim_for(LEADOFF);
    let i = b.index("ecg_ii").unwrap();
    let v5 = b.index("ecg_v5").unwrap();
    let mut out = [0i16; 16];
    s.advance(&mut b, &c, 10_000);
    assert_eq!(b.wave_read(i, 0, &mut out).quality, Quality::Ok);
    s.advance(&mut b, &c, 20_000);
    assert_eq!(b.wave_read(i, 0, &mut out).quality, Quality::LeadOff);
    assert_eq!(b.wave_read(v5, 0, &mut out).quality, Quality::LeadOff);
    assert_eq!(b.wave_quality(i, 20_000), Quality::LeadOff);
    let mut tail = [1i16; 8];
    let head = b.wave_head(i);
    let r = b.wave_read(i, head - 8, &mut tail);
    assert_eq!(r.n, 8);
    assert!(
        tail.iter().all(|&v| v == 0),
        "lead-off wave must be a flat line"
    );
    s.advance(&mut b, &c, 30_000);
    assert_eq!(b.wave_read(i, 0, &mut out).quality, Quality::Ok);
}

#[test]
fn nibp_published_on_cycle_only() {
    let (c, mut b, mut s) = sim_for(NORMAL);
    let i = c.signals.iter().position(|s| s.id == "nibp").unwrap();
    s.advance(&mut b, &c, 0);
    for t in (1000..=200_000).step_by(1000) {
        s.advance(&mut b, &c, t);
    }
    let mut g = [0i32; 3];
    let r = b.group(i, 200_000, &mut g);
    assert!(r.age_ms >= 200_000, "age={}", r.age_ms);
    assert_eq!(g, [1200, 800, 930]);
    assert_eq!(r.quality, Quality::Ok);
    // a single big jump must still stamp the cycle start, not "now"
    let (_, b2) = run(NORMAL, &[200_000]);
    assert!(b2.group(i, 200_000, &mut g).age_ms >= 200_000);
    // the next cycle (t = 300 s) refreshes it
    s.advance(&mut b, &c, 300_000);
    assert!(b.group(i, 300_500, &mut g).age_ms <= 500);
}

#[test]
fn unmentioned_signals_stay_disconnected() {
    let sc = br#"{"name":"pacu","seed":1,"signals":{"hr":72},"events":[]}"#;
    let (c, b) = run(sc, &[0, 2000]);
    let bis = c.signals.iter().position(|s| s.id == "bis").unwrap();
    assert_eq!(b.numeric(bis, 2000).quality, Quality::Disconnected);
    let eeg = b.index("eeg_fp1").unwrap();
    assert_eq!(b.wave_head(eeg), 0);
    assert!(b.wave_head(b.index("ecg_ii").unwrap()) > 0);
}

#[test]
fn advance_after_long_gap_is_bounded() {
    let (c, mut b, mut s) = sim_for(NORMAL);
    let i = b.index("ecg_ii").unwrap();
    s.advance(&mut b, &c, 1000);
    let h0 = b.wave_head(i);
    s.advance(&mut b, &c, 3_600_000);
    let grown = b.wave_head(i) - h0;
    assert!(grown <= 2500, "grown={grown}");
    assert!(grown > 0);
    // phase kept moving: the tail is real, in-range data
    let mut out = [0i16; 2500];
    assert_eq!(b.wave_read(i, b.wave_head(i) - 2500, &mut out).n, 2500);
    assert!(out.iter().any(|&v| v != 0));
}

#[test]
fn every_wave_style_is_in_range_and_moves() {
    let (c, b) = run(NORMAL, &[8000]);
    for id in [
        "ecg_ii",
        "ecg_v5",
        "pleth",
        "abp_wave",
        "co2_wave",
        "resp_wave",
        "eeg_fp1",
        "eeg_fp2",
        "emg_wave",
    ] {
        let i = b.index(id).unwrap();
        let mut out = [0i16; 4096];
        let r = b.wave_read(i, 0, &mut out);
        assert!(r.n > 100, "{id}");
        assert_eq!(r.quality, Quality::Ok, "{id}");
        let (mn, mx) = out[..r.n]
            .iter()
            .fold((i16::MAX, i16::MIN), |(a, z), &v| (a.min(v), z.max(v)));
        assert!(mx > mn, "{id} is flat");
        let _ = &c;
    }
}

#[test]
fn bus_exposes_wave_capacity() {
    let b = shipped_bus();
    assert_eq!(b.wave_capacity(b.index("ecg_ii").unwrap()), 2500);
    assert_eq!(b.wave_capacity(b.index("hr").unwrap()), 0);
    assert_eq!(b.wave_capacity(9999), 0);
}

// ── Medical policy check (Task 6, 2026-11-04) ───────────────────────────────

fn policy(body: &str, required: &[&str]) -> Result<(), medical_policy::PolicyError> {
    let cat = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    let doc = ui_markup::parse(&format!("// medical\nwindow \"m\"\n{body}")).unwrap();
    medical_policy::check(&doc, &cat, required)
}

fn policy_code(body: &str, required: &[&str]) -> (&'static str, String) {
    let e = policy(body, required).expect_err("expected a policy error");
    (e.code, e.detail)
}

#[test]
fn policy_accepts_minimal_monitor() {
    policy("  wave src=ecg_ii\n  vital src=spo2\n  alarm_bar\n", &[]).unwrap();
}

#[test]
fn policy_unknown_signal() {
    assert_eq!(
        policy_code("  vital src=foo\n  alarm_bar\n", &[]).0,
        "unknown-signal"
    );
    // a bed prefix parse_src rejects (beds 1..=8) is an unknown signal too
    assert_eq!(
        policy_code("  vital src=bed9.hr\n  alarm_bar\n", &[]).0,
        "unknown-signal"
    );
}

#[test]
fn policy_kind_mismatch() {
    let (c, d) = policy_code("  wave src=spo2\n", &[]);
    assert_eq!(c, "kind-mismatch");
    assert!(d.contains("vital"), "{d}");
    assert_eq!(
        policy_code("  vital src=ecg_ii\n  alarm_bar\n", &[]).0,
        "kind-mismatch"
    );
    assert_eq!(
        policy_code("  vital_group src=spo2\n  alarm_bar\n", &[]).0,
        "kind-mismatch"
    );
}

#[test]
fn policy_limit_widened() {
    assert_eq!(
        policy_code("  vital src=spo2 lo=80\n  alarm_bar\n", &[]).0,
        "limit-widened"
    );
    // spo2 least-severe lo is 90 (med), not the 85 high limit
    assert_eq!(
        policy_code("  vital src=spo2 lo=88\n  alarm_bar\n", &[]).0,
        "limit-widened"
    );
    policy("  vital src=spo2 lo=92\n  alarm_bar\n", &[]).unwrap();
    // hr hi 120: 130 widens, 110 narrows
    assert_eq!(
        policy_code("  vital src=hr hi=130\n  alarm_bar\n", &[]).0,
        "limit-widened"
    );
    policy("  vital src=hr hi=110\n  alarm_bar\n", &[]).unwrap();
}

#[test]
fn policy_alarm_bar_required() {
    assert_eq!(
        policy_code("  vital src=spo2\n", &[]).0,
        "alarm-bar-missing"
    );
    // a group with catalog limits needs the bar even without lo/hi attrs
    assert_eq!(
        policy_code("  vital_group src=nibp\n", &[]).0,
        "alarm-bar-missing"
    );
    // waves alone carry no limits
    policy("  wave src=ecg_ii\n", &[]).unwrap();
}

#[test]
fn policy_required_missing() {
    let (c, d) = policy_code("  vital src=spo2\n  alarm_bar\n", &["hr", "spo2"]);
    assert_eq!(c, "required-missing");
    assert_eq!(d, "hr");
    // a remote bed's hr does not satisfy a local requirement
    assert_eq!(
        policy_code("  vital src=bed2.hr\n  alarm_bar\n", &["hr"]).0,
        "required-missing"
    );
    policy("  vital src=hr\n  alarm_bar\n", &["hr"]).unwrap();
}

/// I1 (final review 2026-11-04, ruling 6): a document limit that is present
/// but unusable fails closed with `bad-limit`; it is never silently dropped
/// and a huge value never wraps.  The parser only admits small integers, so
/// the bad values are injected after parsing (a document can also reach the
/// policy through another producer).
#[test]
fn policy_doc_limit_x10_fails_closed() {
    use medical_policy::doc_limit_x10;
    let cat = shipped_cat();
    let mut doc =
        ui_markup::parse("// medical\nwindow \"m\"\n  vital src=spo2 lo=92\n  alarm_bar\n")
            .unwrap();
    let vi = doc
        .nodes
        .iter()
        .position(|n| n.kind == ui_markup::Kind::Vital)
        .unwrap();
    assert_eq!(doc_limit_x10(&doc.nodes[vi], "lo").unwrap(), Some(920));
    assert_eq!(doc_limit_x10(&doc.nodes[vi], "hi").unwrap(), None);
    for bad in ["abc", "9.5", "", "300000000"] {
        doc.nodes[vi].attrs = vec![("src".into(), "spo2".into()), ("lo".into(), bad.into())];
        let e = doc_limit_x10(&doc.nodes[vi], "lo").expect_err(bad);
        assert_eq!(e.code, "bad-limit", "{bad}");
        let e = medical_policy::check(&doc, &cat, &[]).expect_err(bad);
        assert_eq!(e.code, "bad-limit", "{bad}");
        assert_eq!(e.line, 3);
    }
}

/// I2 + I6: the load gate refuses an overflowing monitoring layout, a
/// missing catalog and any policy failure; a non-monitoring document passes
/// untouched.  Messages share the parser's `line N: code: detail` shape.
#[test]
fn monitoring_gate_refuses_overflow_policy_and_no_catalog() {
    use medical_policy::monitoring_gate;
    let cat = shipped_cat();
    let form = ui_markup::parse("window \"f\"\n  button \"Go\"\n").unwrap();
    monitoring_gate(&form, true, None).unwrap();
    let ok = ui_markup::parse("window \"m\"\n  vital src=spo2\n  alarm_bar\n").unwrap();
    monitoring_gate(&ok, false, Some(&cat)).unwrap();
    let e = monitoring_gate(&ok, true, Some(&cat)).unwrap_err();
    assert_eq!(
        e.message(),
        "line 1: layout-overflow: monitoring window does not fit above the footer"
    );
    assert_eq!(
        monitoring_gate(&ok, false, None).unwrap_err().code,
        "no-catalog"
    );
    let bad = ui_markup::parse("window \"m\"\n  vital src=spo2 lo=80\n  alarm_bar\n").unwrap();
    let e = monitoring_gate(&bad, false, Some(&cat)).unwrap_err();
    assert_eq!(e.code, "limit-widened");
    assert!(
        e.message().starts_with("line 2: limit-widened: "),
        "{}",
        e.message()
    );
    let nobar = ui_markup::parse("window \"m\"\n  vital src=spo2\n").unwrap();
    assert_eq!(
        monitoring_gate(&nobar, false, Some(&cat)).unwrap_err().code,
        "alarm-bar-missing"
    );
}

/// I2: a monitoring document with more rows than the screen holds really
/// does overflow in the pure layout (so the gate has something to refuse).
#[test]
fn overfull_monitoring_layout_reports_overflow() {
    let mut src = String::from("window \"m\"\n  alarm_bar\n");
    for w in [
        "ecg_ii",
        "ecg_v5",
        "pleth",
        "abp_wave",
        "co2_wave",
        "resp_wave",
        "eeg_fp1",
        "eeg_fp2",
    ] {
        src.push_str(&format!("  wave src={w} h=108\n"));
    }
    let doc = ui_markup::parse(&src).unwrap();
    let l = ui_layout::layout(
        &doc,
        1280,
        720,
        ui_layout::Metrics {
            char_w: 8,
            char_h: 16,
        },
    );
    assert!(l.overflow);
    assert_eq!(
        medical_policy::monitoring_gate(&doc, l.overflow, Some(&shipped_cat()))
            .unwrap_err()
            .code,
        "layout-overflow"
    );
}

#[test]
fn bed_prefix_parses_and_other_bed_is_distinct() {
    use medical_policy::{parse_src, SignalRef};
    assert_eq!(
        parse_src("bed2.hr"),
        Some(SignalRef {
            bed: Some(2),
            id: "hr"
        })
    );
    assert_eq!(parse_src("bed9.hr"), None);
    assert_eq!(parse_src("bed0.hr"), None);
    assert_eq!(parse_src("hr").unwrap().bed, None);
    assert_ne!(parse_src("bed2.hr"), parse_src("hr"));
}

// ── Task 7 (2026-11-04): display helpers the engine draws from ─────────────

#[test]
fn wave_columns_for_speed() {
    use vitals_bus::wave_px;
    // 25 mm/s at 4 px/mm = 100 px per second of a 250 Hz trace.
    assert_eq!(wave_px(250, 250, 2500, 4), 100);
    assert_eq!(wave_px(100, 100, 5000, 4), 200);
    assert_eq!(wave_px(25, 25, 625, 4), 25);
    // Fractional columns floor; a zero rate cannot divide by zero.
    assert_eq!(wave_px(1, 250, 2500, 4), 0);
    assert_eq!(wave_px(3, 250, 2500, 4), 1);
    assert_eq!(wave_px(10, 0, 2500, 4), 1000);
}

#[test]
fn fmt_x10_prints_digits() {
    use vitals_bus::fmt_x10;
    assert_eq!(fmt_x10(720, 0), "72");
    assert_eq!(fmt_x10(725, 0), "73");
    assert_eq!(fmt_x10(-725, 0), "-73");
    assert_eq!(fmt_x10(368, 1), "36.8");
    assert_eq!(fmt_x10(-5, 1), "-0.5");
    assert_eq!(fmt_x10(7, 2), "0.70");
}

#[test]
fn quality_names_and_tags() {
    use vitals_bus::{quality_name, quality_tag};
    assert_eq!(quality_name(Quality::LeadOff), "lead_off");
    assert_eq!(quality_name(Quality::Ok), "ok");
    assert_eq!(quality_tag(Quality::Ok), "");
    assert_eq!(quality_tag(Quality::Stale), "NO SIGNAL");
    assert_eq!(quality_tag(Quality::Disconnected), "NO SIGNAL");
    assert_eq!(quality_tag(Quality::LeadOff), "LEAD OFF");
}

#[test]
fn violation_picks_most_severe_and_doc_limits() {
    use vitals_bus::{alarm_text, limit_note, violation};
    let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    let spo2 = c.get("spo2").unwrap();
    assert!(violation(&spo2.limits, None, 950, None, None).is_none());
    let v = violation(&spo2.limits, None, 860, None, None).unwrap();
    assert_eq!((v.prio, v.low, v.limit), (Prio::Med, true, 900));
    assert_eq!(
        limit_note(
            "SpO2",
            860,
            &crate::medical_units::UnitView::identity("%", 0),
            v
        ),
        "SpO2 86 < 90"
    );
    assert_eq!(
        alarm_text(
            "SpO2",
            860,
            &crate::medical_units::UnitView::identity("%", 0),
            v
        ),
        "SpO2 LOW 86 < 90"
    );
    let v = violation(&spo2.limits, None, 840, None, None).unwrap();
    assert_eq!((v.prio, v.limit), (Prio::High, 850));
    // A narrowed document limit is checked too (at the side's catalog prio).
    let v = violation(&spo2.limits, None, 910, Some(920), None).unwrap();
    assert_eq!((v.prio, v.low, v.limit), (Prio::Med, true, 920));
    let hr = c.get("hr").unwrap();
    let v = violation(&hr.limits, None, 1300, None, None).unwrap();
    assert_eq!(
        alarm_text(
            "HR",
            1300,
            &crate::medical_units::UnitView::identity("bpm", 0),
            v
        ),
        "HR HIGH 130 > 120"
    );
    // Group members match their own part only.
    let nibp = c.get("nibp").unwrap();
    let v = violation(&nibp.limits, Some("sys"), 850, None, None).unwrap();
    assert_eq!(v.limit, 900);
    assert!(violation(&nibp.limits, Some("dia"), 10, None, None).is_none());
}

#[test]
fn wave_sample_maps_back_to_display_units() {
    use vitals_bus::wave_sample_x10;
    // ecg range -2.5..2.5 mV (x10: -25..25) spans the whole i16.
    assert_eq!(wave_sample_x10(i16::MIN, (-25, 25)), -25);
    assert_eq!(wave_sample_x10(i16::MAX, (-25, 25)), 25);
    assert_eq!(wave_sample_x10(0, (-25, 25)), 0);
}

/// Sensor sources step 1 (2026-11-30): an operator-connected sensor is
/// display only.  Its reading never violates a limit, the bus reports it for
/// the footer tag, it still goes stale, and the export names it.
#[test]
fn sensor_origin_is_shown_but_never_alarms() {
    use vitals_bus::{violation, violation_from};
    let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    let mut b = Bus::new(&c, 10);
    let i = b.index("spo2").unwrap();
    let limits = &c.signals[i].limits;
    // 80 % is below both shipped SpO2 limits.
    assert!(violation(limits, None, 800, None, None).is_some());
    assert!(violation_from(Origin::Sim, limits, None, 800, None, None).is_some());
    assert!(violation_from(Origin::Device, limits, None, 800, None, None).is_some());
    assert!(violation_from(Origin::Sensor, limits, None, 800, None, None).is_none());

    assert!(!b.has_sensor());
    b.publish_numeric(i, 800, Quality::Ok, Origin::Sensor, 0);
    assert!(b.has_sensor());
    let r = b.numeric(i, 0);
    assert_eq!(
        (r.value, r.quality, r.origin),
        (800, Quality::Ok, Origin::Sensor)
    );
    // A dead sensor is never shown as live.
    assert_eq!(b.numeric(i, 10 * 60 * 1000).quality, Quality::Stale);

    let mut t = vitals_trend::Trend::new(&c);
    t.sample(&b, &c, 0);
    assert_eq!(t.origin_label(), "SENSOR - UNVERIFIED");
    // A simulator on the same bed wins: never claim sensor data for a demo.
    b.publish_numeric(i, 970, Quality::Ok, Origin::Sim, 5000);
    assert!(!b.has_sensor());
    t.sample(&b, &c, 5000);
    assert_eq!(t.origin_label(), "SIMULATED");
}

#[test]
fn origin_is_none_until_published() {
    let mut b = shipped_bus();
    let i = b.index("hr").unwrap();
    assert_eq!(b.origin(i), None);
    b.publish_numeric(i, 720, Quality::Ok, Origin::Sim, 0);
    assert_eq!(b.origin(i), Some(Origin::Sim));
    assert_eq!(b.origin(9999), None);
}

#[test]
fn group_text_shapes() {
    use vitals_bus::{default_group_layout, group_text};
    assert_eq!(
        group_text(
            "bp",
            &[1200, 800, 930],
            &crate::medical_units::UnitView::identity("mmHg", 0)
        ),
        "120/80 (93)"
    );
    assert_eq!(
        group_text(
            "pair",
            &[21, 18],
            &crate::medical_units::UnitView::identity("", 1)
        ),
        "2.1 / 1.8"
    );
    assert_eq!(
        group_text(
            "triple",
            &[10, 20, 30],
            &crate::medical_units::UnitView::identity("", 0)
        ),
        "1 / 2 / 3"
    );
    let parts = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(default_group_layout(&parts(&["sys", "dia", "map"])), "bp");
    assert_eq!(default_group_layout(&parts(&["et", "fi"])), "pair");
    assert_eq!(default_group_layout(&parts(&["a", "b", "c"])), "triple");
}

/// Device glyph metric for ASCII text: one 8 px cell per char at scale 1
/// (`font::CHAR_W`; `font::str_width` counts one cell per ASCII char).
fn ascii_w(s: &str, scale: usize) -> i32 {
    (s.chars().count() * 8 * scale) as i32
}

/// I3: the value scale steps 5,3,2,1 (`size=l`) or 3,2,1 until the whole
/// text fits; `None` when nothing does (the engine shows `###`).
#[test]
fn value_scale_steps_down_never_truncates() {
    use vitals_bus::{fit_scale, value_scales};
    assert_eq!(value_scales(true), &[5, 3, 2, 1]);
    assert_eq!(value_scales(false), &[3, 2, 1]);
    // "120/80 (93)" = 11 cells: 264 px at 3, 176 at 2, 88 at 1.
    let t = "120/80 (93)";
    assert_eq!(fit_scale(t, 300, value_scales(false), ascii_w), Some(3));
    assert_eq!(fit_scale(t, 200, value_scales(false), ascii_w), Some(2));
    assert_eq!(fit_scale(t, 100, value_scales(false), ascii_w), Some(1));
    assert_eq!(fit_scale(t, 87, value_scales(false), ascii_w), None);
    assert_eq!(fit_scale("72", 80, value_scales(true), ascii_w), Some(5));
}

/// Phase-2a Task 1: the note line is drawn whole at scale 2 or 1, or not at
/// all (`None`; the engine then shows `LIMIT`).
#[test]
fn note_fit_never_cuts() {
    use vitals_bus::note_fit;
    // 10 cells: 160 px at 2, 80 px at 1.
    let n = "LOW < 90 ok";
    assert_eq!(note_fit(n, 400, ascii_w), Some(2));
    assert_eq!(note_fit(n, 100, ascii_w), Some(1));
    assert_eq!(note_fit(n, 87, ascii_w), None);
}

/// I4: alarm entries are drawn whole or not at all, and `+N more` always
/// has room after the shown ones.
#[test]
fn alarm_bar_fits_whole_entries_then_more() {
    use vitals_bus::{alarm_fit, more_text};
    let w = |s: &str| ascii_w(s, 2);
    let a = ["SpO2 LOW 86 < 90", "HR HIGH 130 > 120", "RR LOW 6 < 8"];
    // Everything fits: 16+17+12 cells * 16 px + 2 gaps of 32.
    let all = w(a[0]) + w(a[1]) + w(a[2]) + 2 * 32;
    assert_eq!(alarm_fit(&a, all, 32, w), 3);
    // One px short: the last entry would be clipped, so it is left out and
    // "+1 more" goes after the second.
    let k = alarm_fit(&a, all - 1, 32, w);
    assert_eq!(k, 2);
    assert!(w(a[0]) + w(a[1]) + 2 * 32 + w(&more_text(1)) <= all - 1);
    // Room for the first entry alone but not for it plus "+2 more".
    assert_eq!(alarm_fit(&a, w(a[0]) + 10, 32, w), 0);
    assert_eq!(alarm_fit(&a, w(a[0]) + 32 + w(&more_text(2)), 32, w), 1);
    assert_eq!(alarm_fit(&[], 0, 32, w), 0);
    assert_eq!(more_text(3), "+3 more");
}

/// I5: glyphs the device font may lack never reach the screen.
#[test]
fn display_safe_maps_missing_glyphs() {
    use vitals_bus::display_safe;
    assert_eq!(display_safe("\u{b0}C"), "C");
    assert_eq!(display_safe("\u{b5}V"), "uV");
    assert_eq!(display_safe("\u{3bc}S"), "uS");
    assert_eq!(
        display_safe("NOT FOR PRIMARY MONITORING \u{b7} SECONDARY DISPLAY"),
        "NOT FOR PRIMARY MONITORING - SECONDARY DISPLAY"
    );
    assert_eq!(display_safe("SpO2 86 < 90"), "SpO2 86 < 90");
    // Every unit and label the shipped catalog carries comes out ASCII.
    for s in &shipped_cat().signals {
        assert!(display_safe(&s.unit).is_ascii(), "{}", s.unit);
        assert!(display_safe(&s.label).is_ascii(), "{}", s.label);
    }
}

#[test]
fn valid_name_accepts_schema_pattern_only() {
    use vitals_bus::valid_name;
    for ok in ["anesthesia_or", "pacu", "lead_off", "2x", &"a".repeat(24)] {
        assert!(valid_name(ok), "{ok}");
    }
    for bad in [
        "",
        "../x",
        "A",
        "x.json",
        "_x",
        "a/b",
        "a'b",
        &"a".repeat(25),
    ] {
        assert!(!valid_name(bad), "{bad}");
    }
}

// ── Task 8: shipped presets ─────────────────────────────────────────────────

macro_rules! preset {
    ($id:literal) => {
        (
            include_str!(concat!("../.agents/nexusai/medical/presets/", $id, ".nxui")),
            include_str!(concat!("../.agents/nexusai/medical/presets/", $id, ".json")),
        )
    };
}

/// Every shipped preset parses, passes `medical_policy::check` with its own
/// manifest `required` list, and lays out at 1280x720 with no widget in the
/// 28 px footer band and no overflow (device metrics 8x16).
#[test]
fn presets_parse_and_pass_policy() {
    check_presets(
        &[
            ("anesthesia_or", preset!("anesthesia_or")),
            ("pacu", preset!("pacu")),
            ("physio_monitor", preset!("physio_monitor")),
        ],
        false,
    );
}

/// Phase 2a presets (Task 7): the same parse / policy / fit / worst-case
/// text checks as phase 1 (shared helper), with `required` allowed to be
/// empty for the bed-grid presets (their readings are per bed, bus-side).
#[test]
fn phase2a_presets_parse_fit_and_pass_policy() {
    check_presets(
        &[
            ("induction", preset!("induction")),
            ("icu_bedside", preset!("icu_bedside")),
            ("transport", preset!("transport")),
            ("central_station", preset!("central_station")),
            ("case_board", preset!("case_board")),
            ("anesthesia_record", preset!("anesthesia_record")),
        ],
        true,
    );
    // `demo_beds` (optional manifest key): 1..=8 scenario names that exist.
    for (id, (_, manifest)) in [
        ("central_station", preset!("central_station")),
        ("case_board", preset!("case_board")),
    ] {
        let m = json_lite::parse(manifest).unwrap();
        let beds = m.get("demo_beds").and_then(|v| v.str_array()).expect(id);
        assert_eq!(beds, ["ward", "demo", "icu", "ward"], "{id}");
    }
}

fn check_presets(presets: &[(&str, (&str, &str))], allow_empty_required: bool) {
    let cat = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    for &(id, (nxui, manifest)) in presets {
        let doc = ui_markup::parse(nxui).unwrap_or_else(|e| panic!("{id}: {}", e.message()));
        let m = json_lite::parse(manifest).unwrap_or_else(|_| panic!("{id}: manifest json"));
        assert_eq!(
            m.get("family").and_then(|v| v.as_str()),
            Some("monitoring"),
            "{id}"
        );
        assert!(
            !m.get("summary")
                .and_then(|v| v.as_str())
                .unwrap()
                .is_empty(),
            "{id}"
        );
        let req = m
            .get("required")
            .and_then(|v| v.str_array())
            .expect("required");
        let req: Vec<&str> = req.iter().map(String::as_str).collect();
        assert!(allow_empty_required || !req.is_empty(), "{id}");
        if let Err(e) = medical_policy::check(&doc, &cat, &req) {
            panic!("{id}: policy {e:?}");
        }

        let l = ui_layout::layout(
            &doc,
            1280,
            720,
            ui_layout::Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        assert!(ui_layout::has_monitoring(&doc), "{id}");
        assert!(!l.overflow, "{id}: layout overflows {:?}", l.rects);
        let foot = ui_layout::footer_rect(1280, 720);
        for (n, r) in doc.nodes.iter().zip(&l.rects) {
            if n.kind.is_container() {
                continue;
            }
            assert!(
                r.x >= 0 && r.x + r.w <= 1280,
                "{id}: {:?} outside width {r:?}",
                n.kind
            );
            assert!(
                r.y + r.h <= foot.y,
                "{id}: {:?} reaches footer {r:?}",
                n.kind
            );
            assert!(r.w > 0 && r.h > 0, "{id}: {:?} empty {r:?}", n.kind);
            // I3: the widest value text fits whole at some allowed scale
            // (the engine draws values in `r.w - 16`).
            let worst = match n.kind {
                ui_markup::Kind::VitalGroup => match n.attr("layout") {
                    Some("pair") => "-88.8 / -88.8",
                    Some("triple") => "-888 / -888 / -888",
                    _ => "888/888 (888)",
                },
                ui_markup::Kind::Vital => {
                    let digits = n
                        .attr("digits")
                        .and_then(|d| d.parse::<u8>().ok())
                        .or_else(|| n.attr("src").and_then(|s| cat.get(s)).map(|s| s.digits))
                        .unwrap_or(0);
                    if digits == 0 {
                        "-8888"
                    } else {
                        "-888.8"
                    }
                }
                _ => continue,
            };
            let big = n.attr("size") == Some("l");
            let sc = vitals_bus::fit_scale(worst, r.w - 16, vitals_bus::value_scales(big), ascii_w);
            assert!(
                sc.is_some(),
                "{id}: {worst:?} does not fit {:?} {r:?} at any scale",
                n.attr("src")
            );
        }
    }
}

// ---- demo mode (Task 10, operator request 2026-11-04) -------------------

const DEMO: &[u8] = include_bytes!("../.agents/nexusai/medical/scenarios/demo.json");

#[test]
fn scenario_bad_loop_rejected() {
    for bad in [
        r#"{"name":"x","signals":{"hr":72},"loop_s":5}"#,
        r#"{"name":"x","signals":{"hr":72},"loop_s":3601}"#,
        r#"{"name":"x","signals":{"hr":72},"loop_s":"60"}"#,
        r#"{"name":"x","signals":{"hr":72},"loop_s":60.5}"#,
    ] {
        assert_eq!(
            Scenario::parse(bad.as_bytes()).unwrap_err().code,
            "bad-loop",
            "{bad}"
        );
    }
    let ok = Scenario::parse(br#"{"name":"x","signals":{"hr":72},"loop_s":30}"#).unwrap();
    assert_eq!(ok.loop_s, Some(30));
    assert_eq!(Scenario::parse(NORMAL).unwrap().loop_s, None);
}

#[test]
fn demo_scenario_loops() {
    let (c, mut b, mut s) = sim_for(DEMO);
    let i = c.signals.iter().position(|s| s.id == "spo2").unwrap();
    let ecg = b.index("ecg_ii").unwrap();
    // t=50 s, not the brief's 45 s: the 98->86 ramp (30 s over 25 s) only
    // crosses 90 at 46.7 s, so SpO2 at 45 s is still 90.8.
    let mut at45 = 0;
    let mut head180 = 0;
    // 100 ms steps keep numeric stamps fresh (staleness is time-based).
    let mut t = 0u32;
    while t <= 230_000 {
        s.advance(&mut b, &c, t);
        if t == 50_000 {
            at45 = b.numeric(i, t).value;
            head180 = b.wave_head(ecg);
        }
        if t == 230_000 {
            let again = b.numeric(i, t).value;
            assert!(at45 < 900, "{at45}");
            assert_eq!(again, at45, "loop must repeat the t=50 s value");
            assert!(
                b.wave_head(ecg) >= head180 + 179 * 250,
                "wave must keep growing across the boundary"
            );
        }
        t += 100;
    }
}

#[test]
fn demo_scenario_reaches_every_state() {
    let (c, mut b, mut s) = sim_for(DEMO);
    let spo2 = c.signals.iter().position(|s| s.id == "spo2").unwrap();
    let abp = c.signals.iter().position(|s| s.id == "abp").unwrap();
    let ecg = b.index("ecg_ii").unwrap();
    let (mut low_spo2, mut low_abp, mut leadoff) = (false, false, false);
    let mut g = [0i32; 3];
    let mut t = 0u32;
    while t < 180_000 {
        s.advance(&mut b, &c, t);
        low_spo2 |= b.numeric(spo2, t).value < 900;
        b.group(abp, t, &mut g);
        low_abp |= g[2] < 650;
        leadoff |= b.wave_quality(ecg, t) == Quality::LeadOff;
        t += 500;
    }
    assert!(
        low_spo2 && low_abp && leadoff,
        "{low_spo2} {low_abp} {leadoff}"
    );
}

// ---- Task 2 (phase 2a): 24 h trend store, 2026-11-04 ----
mod trend_tests {
    use super::*;
    use crate::vitals_trend::{Series, Trend, GAP, TREND_SAMPLES};

    fn setup() -> (Catalog, Bus, Trend) {
        let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let b = Bus::new(&c, 10);
        let t = Trend::new(&c);
        (c, b, t)
    }

    #[test]
    fn trend_samples_every_5s() {
        let (c, mut b, mut t) = setup();
        let i = b.index("hr").unwrap();
        for now in [0u32, 5000, 10_000] {
            // hr stale_ms is 3 s: republish so each tick sees an Ok reading.
            b.publish_numeric(i, 720, Quality::Ok, Origin::Sim, now);
            t.sample(&b, &c, now);
            t.sample(&b, &c, now + 100); // < 5 s: no extra sample
        }
        let s = t.series(i, 0).unwrap();
        assert_eq!(s.head(), 3);
        let mut out = [0i32; 8];
        assert_eq!(s.window(3, &mut out), 3);
        assert_eq!(&out[..3], &[720, 720, 720]);
    }

    #[test]
    fn trend_records_gap_when_not_ok() {
        let (c, b, mut t) = setup();
        let i = b.index("spo2").unwrap();
        t.sample(&b, &c, 0);
        let mut out = [0i32; 2];
        assert_eq!(t.series(i, 0).unwrap().window(2, &mut out), 1);
        assert_eq!(out[0], GAP);
    }

    #[test]
    fn trend_long_gap_bounded_and_newest_kept() {
        let (c, mut b, mut t) = setup();
        let i = b.index("hr").unwrap();
        b.publish_numeric(i, 720, Quality::Ok, Origin::Sim, 0);
        t.sample(&b, &c, 0);
        let now = 30 * 3600 * 1000;
        b.publish_numeric(i, 650, Quality::Ok, Origin::Sim, now);
        t.sample(&b, &c, now);
        let s = t.series(i, 0).unwrap();
        assert_eq!(s.head(), 1 + TREND_SAMPLES as u64);
        let mut out = vec![0i32; TREND_SAMPLES];
        assert_eq!(s.window(TREND_SAMPLES, &mut out), TREND_SAMPLES);
        // Lateness (30 h) exceeds stale_ms: catch-up ticks are gaps, never garbage.
        assert!(out.iter().all(|&v| v == 650 || v == GAP));
    }

    #[test]
    fn trend_at_interval_5min() {
        let mut s = Series::new();
        for k in 0..600 {
            s.push(Some(k));
        }
        let mut out = [0i32; 4];
        // every 60 samples (5 min at 5 s), newest 4 points, oldest first.
        assert_eq!(s.at_interval(60, 4, &mut out), 4);
        assert_eq!(out, [419, 479, 539, 599]);
        let mut short = Series::new();
        for k in 0..100 {
            short.push(Some(k));
        }
        assert_eq!(short.at_interval(60, 4, &mut out), 2);
        assert_eq!(&out[..2], &[39, 99]);
        s.push(None);
        let mut one = [0i32; 1];
        assert_eq!(s.at_interval(60, 1, &mut one), 1);
        assert_eq!(one[0], GAP);
    }

    #[test]
    fn trend_group_parts_separate() {
        let (c, mut b, mut t) = setup();
        let i = b.index("nibp").unwrap();
        b.publish_group(i, &[1200, 800, 930], Quality::Ok, Origin::Sim, 0);
        t.sample(&b, &c, 0);
        let mut o = [0i32; 1];
        for (p, want) in [1200, 800, 930].into_iter().enumerate() {
            assert_eq!(t.series(i, p).unwrap().window(1, &mut o), 1);
            assert_eq!(o[0], want);
        }
        assert!(t.series(i, 3).is_none());
        assert!(t.series(b.index("ecg_ii").unwrap(), 0).is_none());
    }
}

// ---- Task 3 (phase 2a): beds + per-bed event log, 2026-11-04 ----
mod bed_tests {
    use super::*;
    use crate::vitals_events::{countdown_text, elapsed_text, EventLog, EVENT_CAP};

    #[test]
    fn event_log_bounded_and_case_start() {
        let mut log = EventLog::new();
        assert_eq!(log.case_start(), None);
        log.push("Note", 5);
        // No Induction yet: the first event starts the case.
        assert_eq!(log.case_start(), Some(5));
        log.push("Induction", 10);
        assert_eq!(log.case_start(), Some(10));
        for k in 0..300u32 {
            log.push("Drug", 100 + k);
        }
        assert_eq!(EVENT_CAP, 256);
        assert_eq!(log.events().len(), 256);
        // Oldest dropped (302 pushed): the Note, the Induction, 44 drugs.
        assert_eq!(log.events()[0].t_ms, 100 + 44);
        assert_eq!(log.events()[255].t_ms, 399);
        assert_eq!(log.last("Drug"), Some(399));
        assert_eq!(log.last("Induction"), None);
        let mut log = EventLog::new();
        log.push("Incision", 1);
        log.push("Induction", 2);
        log.push("Induction", 3);
        assert_eq!(
            log.case_start(),
            Some(2),
            "first Induction, not first event"
        );
        assert_eq!(log.last("Induction"), Some(3));
        assert!(vitals_events::valid_label("Induction"));
        assert!(!vitals_events::valid_label(""));
        assert!(!vitals_events::valid_label("a\nb"));
        assert!(!vitals_events::valid_label(&"x".repeat(25)));
    }

    #[test]
    fn case_timer_before_start_shows_dashes() {
        assert_eq!(elapsed_text(None, 123_456), "--:--");
        assert_eq!(elapsed_text(Some(0), 65_000), "01:05");
        assert_eq!(elapsed_text(Some(0), 3_725_000), "1:02:05");
        assert_eq!(elapsed_text(Some(1000), 1000), "00:00");
        // u32 wrap: start just before the counter wraps.
        assert_eq!(elapsed_text(Some(u32::MAX - 999), 9_000), "00:10");
        assert_eq!(countdown_text(None, 60, 0), "--:--");
    }

    #[test]
    fn countdown_text_due() {
        assert_eq!(countdown_text(Some(0), 60, 61_000), "DUE");
        assert_eq!(countdown_text(Some(0), 60, 60_000), "DUE");
        assert_eq!(countdown_text(Some(0), 60, 15_000), "00:45");
        assert_eq!(countdown_text(Some(0), 3_700, 0), "1:01:40");
    }

    #[test]
    fn sim_request_nibp_publishes_now() {
        let (c, mut b, mut s) = sim_for(NORMAL);
        let i = c.signals.iter().position(|s| s.id == "nibp").unwrap();
        s.advance(&mut b, &c, 0);
        for t in (1000..=120_000).step_by(1000) {
            s.advance(&mut b, &c, t);
        }
        let mut g = [0i32; 3];
        assert!(b.group(i, 120_001, &mut g).age_ms >= 120_000);
        s.request_nibp(120_000);
        s.advance(&mut b, &c, 120_001);
        let r = b.group(i, 120_001, &mut g);
        assert!(r.age_ms <= 1, "age={}", r.age_ms);
        assert_eq!(r.quality, Quality::Ok);
        assert_eq!(g, [1200, 800, 930]);
        // One-shot: the request does not keep re-stamping later advances.
        s.advance(&mut b, &c, 125_000);
        assert!(b.group(i, 125_000, &mut g).age_ms >= 4_999);
    }

    #[test]
    fn beds_get_distinct_seeds() {
        let c = shipped_cat();
        let ecg = |off: u32| {
            let mut sc = Scenario::parse(NORMAL).unwrap();
            sc.seed = sc.seed.wrapping_add(off);
            let mut b = Bus::new(&c, 10);
            let mut s = Sim::new(sc, &c, 0).unwrap();
            assert!(s.take_events().is_empty());
            s.advance(&mut b, &c, 2000);
            let i = b.index("ecg_ii").unwrap();
            let mut out = [0i16; 500];
            let n = b.wave_read(i, 0, &mut out).n;
            assert_eq!(n, 500);
            out
        };
        assert_ne!(ecg(1), ecg(2), "beds must not show identical traces");
        assert_eq!(ecg(1), ecg(1));
    }

    #[test]
    fn bed_without_source_reads_disconnected() {
        use medical_policy::{bed_index, parse_src};
        assert_eq!(bed_index(&parse_src("hr").unwrap()), 0);
        assert_eq!(bed_index(&parse_src("bed1.hr").unwrap()), 1);
        assert_eq!(bed_index(&parse_src("bed8.spo2").unwrap()), 8);
        // Bed 3 has a bus but no source ever published into it, while the
        // local bed runs: bed 3 reads Disconnected, never the local value.
        let c = shipped_cat();
        let (_, local) = run(NORMAL, &[0, 2000]);
        let bed3 = Bus::new(&c, 10);
        let h = c.signals.iter().position(|s| s.id == "hr").unwrap();
        assert_eq!(local.numeric(h, 2000).quality, Quality::Ok);
        assert_eq!(bed3.numeric(h, 2000).quality, Quality::Disconnected);
        assert_eq!(bed3.origin(h), None);
    }
}

// ---- phase 2a Task 4: catalog keys + scripted scenario events ----------

const INDUCTION: &[u8] = include_bytes!("../.agents/nexusai/medical/scenarios/induction_case.json");
const ICU: &[u8] = include_bytes!("../.agents/nexusai/medical/scenarios/icu.json");
const WARD: &[u8] = include_bytes!("../.agents/nexusai/medical/scenarios/ward.json");

#[test]
fn catalog_parses_cycle_s() {
    let c = shipped_cat();
    assert_eq!(c.get("nibp").unwrap().cycle_s, 300);
    assert_eq!(c.get("hr").unwrap().cycle_s, 0);
    assert_eq!(c.get("uo").unwrap().limits[0].lo, Some(300));
    assert_eq!(c.get("infusion_3").unwrap().parts, ["rate", "total"]);
    assert_eq!(c.get("infusion_3").unwrap().label, "Infusion 3");
    let ok = Catalog::parse(one(r#","cycle_s":60"#).as_bytes()).unwrap();
    assert_eq!(ok.get("hr").unwrap().cycle_s, 60);
    for bad in [
        ",\"cycle_s\":0",
        ",\"cycle_s\":1.5",
        ",\"cycle_s\":\"5\"",
        ",\"cycle_s\":86401",
    ] {
        assert_eq!(code(&one(bad)), "bad-cycle", "{bad}");
    }
    // Waves are continuous: the key is misplaced there.
    let wave = r#"{"version":1,"signals":[{"id":"w","kind":"wave","unit":"mV","label":"W","color":"ecg","placeholder":true,"rate_hz":100,"cycle_s":5}]}"#;
    assert_eq!(code(wave), "bad-field");
}

#[test]
fn nibp_cycle_follows_catalog() {
    let mut c = shipped_cat();
    c.signals
        .iter_mut()
        .find(|s| s.id == "nibp")
        .unwrap()
        .cycle_s = 60;
    let mut b = Bus::new(&c, 10);
    let mut s = Sim::new(Scenario::parse(NORMAL).unwrap(), &c, 0).unwrap();
    let i = b.index("nibp").unwrap();
    let mut g = [0i32; 3];
    s.advance(&mut b, &c, 1000);
    s.advance(&mut b, &c, 61_000);
    assert!(
        b.group(i, 61_000, &mut g).age_ms <= 1000,
        "second reading at 60 s"
    );
}

#[test]
fn scenario_events_parse_and_fire() {
    let sc = Scenario::parse(INDUCTION).unwrap();
    assert_eq!(
        sc.events,
        [
            ("Induction".to_string(), 10),
            ("Intubation".to_string(), 40),
            ("Incision".to_string(), 120)
        ]
    );
    assert!(Scenario::parse(NORMAL).unwrap().events.is_empty());
    let (c, mut b, mut s) = sim_for(INDUCTION);
    s.advance(&mut b, &c, 9_000);
    assert!(s.take_events().is_empty());
    s.advance(&mut b, &c, 10_500);
    // Stamped at the event's own time, 500 ms before this advance.
    assert_eq!(s.take_events(), [("Induction".to_string(), 10_000)]);
    s.advance(&mut b, &c, 11_000);
    assert!(s.take_events().is_empty(), "fires once");
    // A long gap delivers the rest in time order.
    s.advance(&mut b, &c, 130_000);
    let ev = s.take_events();
    assert_eq!(ev[0], ("Intubation".to_string(), 40_000));
    assert_eq!(ev[1], ("Incision".to_string(), 120_000));
    assert_eq!(ev.len(), 2);
}

#[test]
fn scenario_events_at_zero_and_loop() {
    let sc = br#"{"name":"x","signals":{"hr":72},"loop_s":30,"events":[{"label":"Tick","at_s":0},{"label":"Mid","at_s":10}]}"#;
    let (c, mut b, mut s) = sim_for(sc);
    s.advance(&mut b, &c, 0);
    assert_eq!(s.take_events(), [("Tick".to_string(), 0)]);
    s.advance(&mut b, &c, 10_000);
    assert_eq!(s.take_events(), [("Mid".to_string(), 10_000)]);
    s.advance(&mut b, &c, 29_999);
    assert!(s.take_events().is_empty());
    // One per loop iteration, not once per run.
    s.advance(&mut b, &c, 70_000);
    let ev = s.take_events();
    let labels: Vec<_> = ev.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(labels, ["Tick", "Mid", "Tick", "Mid"]);
    assert_eq!(ev[0].1, 30_000);
    assert_eq!(ev[2].1, 60_000);
    assert_eq!(ev[3].1, 70_000);
    // A huge gap is bounded, not one event per missed loop.
    s.advance(&mut b, &c, 70_000 + 30_000 * 1000);
    assert!(s.take_events().len() <= 2 * 16);
}

#[test]
fn scenario_events_rejected() {
    for bad in [
        r#"{"name":"x","signals":{"hr":72},"events":{"a":1}}"#,
        r#"{"name":"x","signals":{"hr":72},"events":[{"label":"A"}]}"#,
        r#"{"name":"x","signals":{"hr":72},"events":[{"label":"A","at_s":-1}]}"#,
        r#"{"name":"x","signals":{"hr":72},"events":[{"label":"A","at_s":1.5}]}"#,
        r#"{"name":"x","signals":{"hr":72},"events":[{"label":"A","at_s":1,"extra":2}]}"#,
        r#"{"name":"x","signals":{"hr":72},"events":[{"label":"","at_s":1}]}"#,
        r#"{"name":"x","signals":{"hr":72},"events":[{"label":"A\nB","at_s":1}]}"#,
        r#"{"name":"x","signals":{"hr":72},"loop_s":30,"events":[{"label":"A","at_s":30}]}"#,
    ] {
        assert_eq!(
            Scenario::parse(bad.as_bytes()).unwrap_err().code,
            "bad-event",
            "{bad}"
        );
    }
}

#[test]
fn induction_case_dips_then_mac_rises() {
    let (c, mut b, mut s) = sim_for(INDUCTION);
    let abp = b.index("abp").unwrap();
    let mac = b.index("mac").unwrap();
    let mut g = [0i32; 3];
    let mut t = 0;
    let (mut lo_map, mut mac_at_20, mut mac_at_150) = (i32::MAX, 0, 0);
    while t <= 150_000 {
        s.advance(&mut b, &c, t);
        if t >= 40_000 {
            b.group(abp, t, &mut g);
            lo_map = lo_map.min(g[2]);
        }
        if t == 20_000 {
            mac_at_20 = b.numeric(mac, t).value;
        }
        if t == 150_000 {
            mac_at_150 = b.numeric(mac, t).value;
        }
        t += 1000;
    }
    assert!(lo_map < 750, "hypotension dip after induction: {lo_map}");
    assert!(mac_at_150 > mac_at_20 + 4, "{mac_at_20} -> {mac_at_150}");
}

#[test]
fn icu_and_ward_scenarios() {
    let (c, mut b, mut s) = sim_for(ICU);
    let (uo, i1) = (b.index("uo").unwrap(), b.index("infusion_1").unwrap());
    let mut g = [0i32; 2];
    let mut totals = Vec::new();
    for k in 0..=3 {
        let t = k * 1200_000;
        s.advance(&mut b, &c, t as u32 + 1000);
        assert!((b.numeric(uo, t as u32 + 1000).value - 600).abs() <= 1);
        b.group(i1, t as u32 + 1000, &mut g);
        assert_eq!(g[0], 50, "rate exact, no jitter");
        totals.push(g[1]);
    }
    assert!(
        totals.windows(2).all(|w| w[0] < w[1]),
        "totals ramp up: {totals:?}"
    );
    let (c, mut b, mut s) = sim_for(WARD);
    s.advance(&mut b, &c, 2000);
    assert_eq!(
        b.numeric(b.index("uo").unwrap(), 2000).quality,
        Quality::Disconnected
    );
    assert_ne!(
        b.numeric(b.index("hr").unwrap(), 2000).quality,
        Quality::Disconnected
    );
    assert_eq!(
        b.numeric(b.index("etco2").unwrap(), 2000).quality,
        Quality::Disconnected
    );
}

#[test]
fn bed_seed_is_scenario_seed_plus_bed() {
    use vitals_sim::bed_seed;
    assert_eq!(bed_seed(7, 0), 7);
    assert_eq!(bed_seed(7, 3), 10);
    assert_eq!(bed_seed(u32::MAX, 1), 0);
}

#[test]
fn icu_publishes_cvp_and_moving_wave() {
    let (c, mut b, mut s) = sim_for(ICU);
    let (n, w) = (b.index("cvp").unwrap(), b.index("cvp_wave").unwrap());
    s.advance(&mut b, &c, 4000);
    let v = b.numeric(n, 4000);
    assert_eq!(v.quality, Quality::Ok);
    assert!((v.value - 80).abs() <= 1, "{}", v.value);
    let mut out = [0i16; 300];
    let r = b.wave_read(w, 0, &mut out);
    assert_eq!(r.n, 300);
    let (lo, hi) = (out.iter().min().unwrap(), out.iter().max().unwrap());
    assert!(
        i32::from(*hi) - i32::from(*lo) > 500,
        "wave must move: {lo}..{hi}"
    );
}

// ── Phase 2a Task 6: policy pairings + draw helpers (2026-11-04) ────────────

#[test]
fn policy_phase2a_pairs() {
    let mm = |body: &str| policy_code(body, &[]).0;
    // trend: numeric or group, never a wave
    assert_eq!(mm("  trend src=ecg_ii\n"), "kind-mismatch");
    policy("  trend src=hr\n", &[]).unwrap();
    policy("  trend src=nibp\n", &[]).unwrap();
    // trends do not count for alarm-bar-missing: a trend of a limited
    // signal alone needs no bar
    policy("  trend src=spo2 lo=92\n", &[]).unwrap();
    // limit-widened applies to trend lo/hi exactly as for vital
    assert_eq!(mm("  trend src=spo2 lo=80\n"), "limit-widened");
    assert_eq!(mm("  trend src=hr hi=130\n"), "limit-widened");
    // trend_table: each item numeric or group
    policy("  trend_table src=\"hr,nibp,bed2.spo2\"\n", &[]).unwrap();
    assert_eq!(mm("  trend_table src=\"hr,ecg_ii\"\n"), "kind-mismatch");
    assert_eq!(mm("  trend_table src=\"hr,nosuch\"\n"), "unknown-signal");
    // infusion: a group with parts rate,total
    policy("  infusion src=infusion_1\n", &[]).unwrap();
    let (c, d) = policy_code("  infusion src=nibp\n", &[]);
    assert_eq!(c, "kind-mismatch");
    assert!(d.contains("nibp"), "{d}");
    assert_eq!(mm("  infusion src=hr\n"), "kind-mismatch");
    // fluid_balance: each item numeric
    policy("  fluid_balance src=\"uo,ebl\"\n", &[]).unwrap();
    assert_eq!(
        mm("  fluid_balance src=\"uo,infusion_1\"\n"),
        "kind-mismatch"
    );
    // nibp_cycle: a group with cycle_s > 0 (default src nibp)
    policy("  nibp_cycle\n", &[]).unwrap();
    policy("  nibp_cycle src=bed3.nibp\n", &[]).unwrap();
    assert_eq!(mm("  nibp_cycle src=hr\n"), "kind-mismatch");
    assert_eq!(mm("  nibp_cycle src=abp\n"), "kind-mismatch");
    // the src-less kinds bind nothing
    policy(
        "  events options=\"Induction,Incision\"\n  case_timer\n  bed_grid beds=4\n",
        &[],
    )
    .unwrap();
}

#[test]
fn trend_points_break_at_gaps() {
    use vitals_bus::trend_points;
    use vitals_trend::GAP;
    let p = trend_points(&[0, GAP, 100, 50, GAP], 5, 11, 0, 100);
    assert_eq!(
        p,
        vec![Some((0, 10)), None, Some((2, 0)), Some((3, 5)), None]
    );
    // y clamps to the rect, never off it
    let p = trend_points(&[-500, 900], 3, 11, 0, 100);
    assert_eq!(p, vec![Some((0, 10)), Some((2, 0))]);
    // one sample sits at the right edge (newest); degenerate rects never panic
    assert_eq!(trend_points(&[50], 9, 11, 0, 100), vec![Some((8, 5))]);
    assert!(trend_points(&[], 9, 11, 0, 100).is_empty());
    assert_eq!(trend_points(&[1, 2], 0, 0, 5, 5).len(), 2);
}

#[test]
fn trend_scale_covers_limits_and_flat() {
    use vitals_bus::trend_scale;
    use vitals_trend::GAP;
    // data 600..800 plus limits 500..1200: span 700, 10 % headroom 70
    assert_eq!(
        trend_scale(&[600, GAP, 800], None, (Some(500), Some(1200))),
        (430, 1270)
    );
    // data only
    assert_eq!(trend_scale(&[600, 800], None, (None, None)), (580, 820));
    // a flat series gets +-1 unit (x10)
    assert_eq!(
        trend_scale(&[720, 720, GAP], None, (None, None)),
        (710, 730)
    );
    // no data, no limits: the catalog range, else a unit span
    assert_eq!(trend_scale(&[GAP], Some((0, 400)), (None, None)), (0, 400));
    assert_eq!(trend_scale(&[], None, (None, None)), (-10, 10));
    // gaps are never read as 0
    assert_eq!(trend_scale(&[GAP, 900], None, (None, None)), (890, 910));
}

#[test]
fn trend_row_text_gaps() {
    use vitals_bus::{trend_header_text, trend_row_text};
    assert_eq!(
        trend_row_text(
            "-5m",
            &[Some(720), None, Some(365)],
            &[
                crate::medical_units::UnitView::identity("", 0),
                crate::medical_units::UnitView::identity("", 0),
                crate::medical_units::UnitView::identity("", 1)
            ]
        ),
        "-5m         72     ---    36.5"
    );
    assert_eq!(
        trend_header_text(&["HR", "SpO2", "NIBP MAP"]),
        "            HR    SpO2 NIBP MA"
    );
    use vitals_bus::trend_time_label;
    assert_eq!(trend_time_label(0, 5), "now");
    assert_eq!(trend_time_label(2, 5), "-10m");
    assert_eq!(trend_time_label(5, 15), "-75m");
}

fn rd(q: Quality, value: i32) -> vitals_bus::Reading {
    vitals_bus::Reading {
        value,
        quality: q,
        origin: Origin::Sim,
        age_ms: 0,
    }
}

#[test]
fn bed_tile_lines_no_signal() {
    use vitals_bus::bed_tile_lines;
    let dead = rd(Quality::Disconnected, 0);
    let l = bed_tile_lines(
        3,
        dead,
        dead,
        (dead, [0; 3]),
        &crate::medical_units::UnitView::identity("mmHg", 0),
        None,
    );
    assert_eq!(l[0], "Bed 3");
    assert_eq!(l[1], "HR ---  SpO2 ---  NIBP ---");
    assert_eq!(l[2], "NO SIGNAL");
    let ok = |v| rd(Quality::Ok, v);
    let l = bed_tile_lines(
        1,
        ok(720),
        ok(980),
        (ok(0), [1200, 800, 930]),
        &crate::medical_units::UnitView::identity("mmHg", 0),
        None,
    );
    assert_eq!(l[1], "HR 72  SpO2 98  NIBP 120/80 (93)");
    assert_eq!(l[2], "");
    let l = bed_tile_lines(
        2,
        ok(720),
        ok(860),
        (dead, [0; 3]),
        &crate::medical_units::UnitView::identity("mmHg", 0),
        Some("SpO2 86 < 90"),
    );
    assert_eq!(l[1], "HR 72  SpO2 86  NIBP ---");
    assert_eq!(l[2], "SpO2 86 < 90");
    // one dead sensor among live ones names itself
    let l = bed_tile_lines(
        4,
        rd(Quality::LeadOff, 0),
        ok(980),
        (dead, [0; 3]),
        &crate::medical_units::UnitView::identity("mmHg", 0),
        None,
    );
    assert_eq!(l[1], "HR ---  SpO2 98  NIBP ---");
    assert_eq!(l[2], "HR LEAD OFF");
}

#[test]
fn fluid_text_net_sign() {
    use vitals_bus::{fluid_line, fluid_text};
    assert_eq!(fluid_text(1200, 450), "IN 1200  OUT 450  NET +750");
    assert_eq!(fluid_text(200, 450), "IN 200  OUT 450  NET -250");
    assert_eq!(fluid_text(450, 450), "IN 450  OUT 450  NET 0");
    assert_eq!(
        fluid_line(Some(1200), Some(450)),
        "IN 1200  OUT 450  NET +750"
    );
    assert_eq!(fluid_line(None, Some(450)), "IN ---  OUT 450  NET ---");
    assert_eq!(fluid_line(Some(10), None), "IN 10  OUT ---  NET ---");
}

#[test]
fn trend_columns_keep_extremes_and_gaps() {
    use vitals_bus::trend_columns;
    use vitals_trend::GAP;
    let mut out = Vec::new();
    // short series: copied as is
    trend_columns(&[1, GAP, 3], 4, &mut out);
    assert_eq!(out, vec![1, GAP, 3]);
    // 8 samples into 2 columns: min, max per column; a column holding a gap
    // is a gap (never a line drawn through missing data)
    trend_columns(&[5, 1, 9, 3, 4, GAP, 6, 7], 2, &mut out);
    assert_eq!(out, vec![1, 9, GAP, GAP]);
    trend_columns(&[5, 1, 9, 3, 4, 8, 6, 7], 0, &mut out);
    assert!(out.is_empty());
}

#[test]
fn infusion_and_nibp_texts() {
    use vitals_bus::infusion_text;
    assert_eq!(
        infusion_text("Propofol", Some((50, 123))),
        "Propofol  5.0 mL/h  12.3 mL"
    );
    assert_eq!(
        infusion_text("Infusion 1", None),
        "Infusion 1  --- mL/h  --- mL"
    );
    use vitals_events::nibp_next_text;
    assert_eq!(nibp_next_text(None, 300), "Next BP --:--");
    assert_eq!(nibp_next_text(Some(60_000), 300), "Next BP 04:00");
    assert_eq!(nibp_next_text(Some(300_000), 300), "Next BP DUE");
}

#[test]
fn timer_start_follows_kind() {
    use vitals_events::{timer_start, EventLog};
    let mut log = EventLog::new();
    assert_eq!(timer_start(&log, "case"), None);
    log.push("Tourniquet", 1_000);
    log.push("Induction", 2_000);
    log.push("Antibiotic", 3_000);
    log.push("Tourniquet", 4_000);
    assert_eq!(timer_start(&log, "case"), Some(2_000));
    assert_eq!(timer_start(&log, "tourniquet"), Some(4_000));
    assert_eq!(timer_start(&log, "redose"), Some(3_000));
    assert_eq!(timer_start(&log, "other"), None);
}

#[test]
fn note_below_never_overlaps_the_value() {
    use vitals_bus::note_below;
    // 16 px glyphs: value ends at y=92, box bottom 116 -> scale 2 (32 px)
    // would overlap, scale 1 fits
    assert_eq!(note_below(94, 116, 16, |_| true), Some(1));
    assert_eq!(note_below(60, 116, 16, |_| true), Some(2));
    // too wide at 2 -> 1
    assert_eq!(note_below(60, 116, 16, |s| s == 1), Some(1));
    // no room at all
    assert_eq!(note_below(110, 116, 16, |_| true), None);
}

#[test]
fn timers_never_wrap_on_a_future_start() {
    use vitals_events::{countdown_text, elapsed_text};
    // an event stamped 3 ms after the caller's clock sample
    assert_eq!(elapsed_text(Some(1_003), 1_000), "00:00");
    assert_eq!(countdown_text(Some(1_003), 600, 1_000), "10:00");
    assert_eq!(elapsed_text(Some(1_000), 62_000), "01:01");
}

/// Fix round 1: a trend on a group narrows-or-keeps the limits of the part
/// it trends (nibp -> MAP 65..110), exactly as a vital does its own.
#[test]
fn policy_group_trend_limits_follow_trended_part() {
    let mm = |body: &str| policy_code(body, &[]).0;
    assert_eq!(mm("  trend src=nibp lo=40\n"), "limit-widened");
    assert_eq!(mm("  trend src=nibp hi=200\n"), "limit-widened");
    policy("  trend src=nibp lo=70\n", &[]).unwrap();
    policy("  trend src=nibp lo=70 hi=100\n", &[]).unwrap();
    let cat = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    assert_eq!(
        medical_policy::least_severe_part(cat.get("nibp").unwrap(), Some("map")),
        (Some(650), Some(1100))
    );
}

// ── Phase 2b Task 2: edit ops (medical_edit.rs) ─────────────────────────────

mod edit {
    use super::medical_edit::{apply, op_text, parse_ops, Op, Place};
    use super::ui_markup::{parse, render, Kind};

    const ANESTHESIA: &str = include_str!("../.agents/nexusai/medical/presets/anesthesia_or.nxui");

    fn kinds(doc: &super::ui_markup::Doc) -> Vec<(&'static str, String)> {
        doc.nodes
            .iter()
            .map(|n| (n.kind.name(), n.id.clone()))
            .collect()
    }

    #[test]
    fn parse_ops_grammar() {
        let (ops, errs) = parse_ops(
            "add wave cvp_wave after abp_wave color=cvp label=\"CVP\"\n\
             remove bis\n\
             set ecg_ii src=ecg_v5\n\
             move spo2 top\n\
             move hr after nibp\n\
             size spo2 l\n\
             add alarm_bar\n\
             frobnicate x\n\
             set onlyid\n",
        );
        assert_eq!(errs.len(), 2);
        assert_eq!(errs[0].code, "bad-op");
        assert_eq!(errs[1].code, "bad-op");
        assert_eq!(ops.len(), 7);
        match &ops[0] {
            Op::Add {
                widget,
                src,
                place,
                attrs,
            } => {
                assert_eq!(*widget, Kind::Wave);
                assert_eq!(src, "cvp_wave");
                assert_eq!(*place, Place::After("abp_wave".into()));
                assert!(attrs.iter().any(|(k, v)| k == "label" && v == "CVP"));
                assert_eq!(attrs[0], ("src".to_string(), "cvp_wave".to_string()));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(ops[1], Op::Remove { id: "bis".into() });
        assert_eq!(
            ops[2],
            Op::Set {
                id: "ecg_ii".into(),
                key: "src".into(),
                value: "ecg_v5".into()
            }
        );
        assert_eq!(
            ops[3],
            Op::Move {
                id: "spo2".into(),
                place: Place::Top
            }
        );
        assert_eq!(
            ops[4],
            Op::Move {
                id: "hr".into(),
                place: Place::After("nibp".into())
            }
        );
        assert_eq!(
            ops[5],
            Op::Size {
                id: "spo2".into(),
                size: "l".into()
            }
        );
        assert!(matches!(
            &ops[6],
            Op::Add {
                widget: Kind::AlarmBar,
                ..
            }
        ));
        assert_eq!(op_text(&ops[1]), "remove bis");
        assert_eq!(op_text(&ops[5]), "size spo2 l");
    }

    #[test]
    fn bad_widget_and_too_many_ops() {
        let (_, errs) = parse_ops("add label foo\n");
        assert_eq!(errs[0].code, "bad-widget");
        let many = (0..14)
            .map(|i| format!("size spo2 {}\n", ["s", "m", "l"][i % 3]))
            .collect::<String>();
        let (ops, errs) = parse_ops(&many);
        assert_eq!(ops.len(), 12);
        assert!(errs.iter().any(|e| e.code == "too-many-ops"));
    }

    #[test]
    fn add_wave_default_after_last_wave() {
        let mut doc = parse(ANESTHESIA).unwrap();
        let (ops, errs) = parse_ops("add wave cvp_wave color=cvp\n");
        assert!(errs.is_empty());
        let errs = apply(&mut doc, &ops);
        assert!(errs.is_empty(), "{errs:?}");
        let pos_cvp = doc.find("cvp_wave").unwrap();
        let pos_co2 = doc.find("co2_wave").unwrap();
        // after the last wave (the capnogram), before the vitals grid
        assert_eq!(pos_cvp, pos_co2 + 1, "{:?}", kinds(&doc));
        assert_eq!(doc.nodes[pos_cvp].depth, doc.nodes[pos_co2].depth);
    }

    #[test]
    fn add_vital_after_last_vital() {
        let mut doc = parse(ANESTHESIA).unwrap();
        let (ops, _) = parse_ops("add vital cvp lo=2 hi=12 color=cvp\n");
        let errs = apply(&mut doc, &ops);
        assert!(errs.is_empty(), "{errs:?}");
        let pos_cvp = doc.find("cvp").unwrap();
        let pos_temp = doc.find("temp_core").unwrap();
        assert_eq!(pos_cvp, pos_temp + 1, "{:?}", kinds(&doc));
    }

    #[test]
    fn remove_and_set_and_size() {
        let mut doc = parse(ANESTHESIA).unwrap();
        // `set ... src=` renames the slug id; `ecg_v5` already exists in this
        // preset, so the rename targets a free signal slug.
        let (ops, _) = parse_ops("remove bis\nset ecg_ii src=ecg_v1\nsize spo2 l\n");
        let errs = apply(&mut doc, &ops);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(doc.find("bis").is_none());
        assert!(doc.find("ecg_ii").is_none());
        let v1 = doc.find("ecg_v1").expect("renamed");
        assert_eq!(doc.nodes[v1].attr("src"), Some("ecg_v1"));
        let spo2 = doc.find("spo2").unwrap();
        assert_eq!(doc.nodes[spo2].attr("size"), Some("l"));
    }

    #[test]
    fn move_top_bottom_before_after() {
        let mut doc = parse(ANESTHESIA).unwrap();
        let (ops, _) = parse_ops("move temp_core top\nmove hr bottom\nmove mac before bis\n");
        let errs = apply(&mut doc, &ops);
        assert!(errs.is_empty(), "{errs:?}");
        // temp_core is now the window's first child (before alarm_bar? no -
        // top = first child slot; alarm_bar was first).
        let first_child = doc.nodes[0].children[0];
        assert_eq!(doc.nodes[first_child].id, "temp_core", "{:?}", kinds(&doc));
        let last = *doc.nodes[0].children.last().unwrap();
        assert_eq!(doc.nodes[last].id, "hr");
        let ks = kinds(&doc);
        let mac = ks.iter().position(|(_, id)| *id == "mac").unwrap();
        let bis = ks.iter().position(|(_, id)| *id == "bis").unwrap();
        assert!(mac < bis, "{ks:?}");
    }

    #[test]
    fn unknown_target_refused_others_applied() {
        let mut doc = parse(ANESTHESIA).unwrap();
        let (ops, _) = parse_ops("remove nosuch\nsize spo2 l\nmove hr after ghost\n");
        let errs = apply(&mut doc, &ops);
        assert_eq!(errs.len(), 2);
        assert_eq!(errs[0].code, "no-such-id");
        assert_eq!(errs[0].op, 0);
        assert_eq!(errs[1].code, "bad-place"); // missing after/before target
        assert_eq!(errs[1].op, 2);
        let spo2 = doc.find("spo2").unwrap();
        assert_eq!(doc.nodes[spo2].attr("size"), Some("l"));
    }

    #[test]
    fn duplicate_add_refused() {
        let mut doc = parse(ANESTHESIA).unwrap();
        let (ops, _) = parse_ops("add vital spo2\n");
        let errs = apply(&mut doc, &ops);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].code, "duplicate-id");
        assert_eq!(errs[0].detail, "spo2");
    }

    #[test]
    fn move_before_next_sibling_stays_put() {
        // moving ecg_ii before ecg_v5 (its immediate successor) is a no-op
        let mut doc = parse(ANESTHESIA).unwrap();
        let before = kinds(&doc);
        let (ops, _) = parse_ops("move ecg_ii before ecg_v5\n");
        let errs = apply(&mut doc, &ops);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(before, kinds(&doc));
    }

    #[test]
    fn move_self_place_refused() {
        let mut doc = parse(ANESTHESIA).unwrap();
        let (ops, _) = parse_ops("move ecg_ii after ecg_ii\n");
        let errs = apply(&mut doc, &ops);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].code, "bad-place");
    }

    #[test]
    fn apply_then_render_parses() {
        let mut doc = parse(ANESTHESIA).unwrap();
        let (ops, _) = parse_ops(
            "add wave cvp_wave color=cvp label=\"CVP\"\nremove bis\nmove spo2 top\nsize hr l\n",
        );
        assert!(apply(&mut doc, &ops).is_empty());
        let src = render(&doc);
        let again = parse(&src).unwrap_or_else(|e| panic!("{}\n{src}", e.message()));
        assert_eq!(again.nodes.len(), doc.nodes.len());
        assert!(again.find("cvp_wave").is_some());
        assert!(again.find("bis").is_none());
    }
}

// ── Phase 2b Task 3: words → ops (medical_intent.rs + lexicon) ─────────────

mod intent {
    use super::medical_edit::Op;
    use super::medical_intent::{intent_ops, Lexicon};
    use super::ui_markup::parse;
    use super::Catalog;

    const LEXICON: &[u8] = include_bytes!("../.agents/nexusai/medical/edit_lexicon.json");
    const ANESTHESIA: &str = include_str!("../.agents/nexusai/medical/presets/anesthesia_or.nxui");

    fn lexicon() -> (Catalog, Lexicon) {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let lex = Lexicon::parse(LEXICON, &cat).unwrap();
        (cat, lex)
    }

    #[test]
    fn arguments_in_everyday_words_resolve_whole_or_not_at_all() {
        use super::medical_intent::{
            common_signals, known_words, only_filler, resolve_scenario, resolve_signal, split_bed,
            vitals_clause,
        };
        let (cat, lex) = lexicon();
        for (say, id) in [
            ("hr", "hr"),
            ("heart rate", "hr"),
            ("the patient's heart rate", "hr"),
            ("Heart Rate signal", "hr"),
            ("SpO2", "spo2"),
            ("oxygen saturation", "spo2"),
            ("blood pressure", "nibp"),
            ("core temperature", "temp_core"),
            ("skin temperature", "temp_skin"),
            ("temp core", "temp_core"),
            // Never the shorter name inside a longer one.
            ("heart rate variability", "hrv_rmssd"),
            ("pulse rate", "pr"),
        ] {
            assert_eq!(
                resolve_signal(say, &lex, &cat).as_deref(),
                Some(id),
                "{say}"
            );
        }
        for say in [
            "",
            "patient",
            "hr and spo2",
            "heart rate alarm limit",
            "not heart rate",
            "heart",
            "/var/log/audit.log",
        ] {
            assert_eq!(resolve_signal(say, &lex, &cat), None, "{say}");
        }
        let mut names: Vec<String> = std::fs::read_dir(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(".agents/nexusai/medical/scenarios"),
        )
        .unwrap()
        .map(|e| {
            e.unwrap()
                .path()
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
        names.sort();
        // Every shipped scenario, bare and in a sentence.
        for n in &names {
            let say = format!("the {} patient simulator", n.replace('_', " "));
            assert_eq!(resolve_scenario(n, &names, &lex).as_ref(), Some(n));
            assert_eq!(
                resolve_scenario(&say, &names, &lex).as_ref(),
                Some(n),
                "{say}"
            );
        }
        for say in [
            "",
            "the patient",
            "icu without spo2",
            "icu hypotension",
            "<scenario>",
            "../icu",
        ] {
            let got = resolve_scenario(say, &names, &lex);
            // Path characters are separators, so "../icu" can only ever
            // yield an installed name.
            assert!(
                got.is_none() || (say == "../icu" && got.as_deref() == Some("icu")),
                "{say}"
            );
        }
        // A whole clause, as the planner and the console hand it over.
        for (say, want) in [
            ("start the icu patient simulator", "vitals_sim start icu"),
            ("start a patient simulator", "vitals_sim start"),
            (
                "run the icu simulation on bed 2",
                "vitals_sim start icu bed=2",
            ),
            (
                "switch the patient simulator to hypotension",
                "vitals_sim start hypotension",
            ),
            (
                "start the lead_off patient simulator",
                "vitals_sim start lead_off",
            ),
            ("Stop the patient simulator", "vitals_sim stop"),
            ("stop the simulator on bed 2", "vitals_sim stop bed=2"),
            ("show the nibp signal", "vitals_show nibp"),
            (
                "what is the heart rate of the patient right now",
                "vitals_show hr",
            ),
            ("what is the current spo2", "vitals_show spo2"),
            ("read the core temperature", "vitals_show temp_core"),
        ] {
            assert_eq!(
                vitals_clause(say, &names, &lex, &cat).as_deref(),
                Some(want),
                "{say}"
            );
        }
        for say in [
            "",
            "start",
            "stop",
            "stop the patient",
            "start the patient monitor",
            "what is a patient simulator",
            "how does the icu simulation work",
            "do not start the icu simulator",
            "start the icu simulator without spo2",
            "start the unicorn simulator",
            "what is heart rate",
            "what is the normal heart rate",
            "show the heart rate of bed 2",
            "show me the ecg monitor",
            "show the spo2 screen",
            "set the heart rate alarm limit to 120",
            "show the patient vitals",
        ] {
            assert_eq!(vitals_clause(say, &names, &lex, &cat), None, "{say}");
        }
        let words = known_words(&lex, &cat);
        for w in ["nibp", "cvp", "saturation"] {
            assert!(words.iter().any(|x| x == w), "{w}");
        }
        assert!(only_filler("the patient simulator", &lex));
        assert!(only_filler("", &lex));
        assert!(!only_filler("icu", &lex));
        assert!(!only_filler("the alarm", &lex));
        for (say, want) in [
            ("icu", Some(("icu", None))),
            ("icu bed=2", Some(("icu", Some(2)))),
            ("icu on bed 2", Some(("icu", Some(2)))),
            ("icu bed2", Some(("icu", Some(2)))),
            ("icu [bed=N]", Some(("icu", None))),
            ("bed=3", Some(("", Some(3)))),
            ("", Some(("", None))),
            ("icu bed=x", None),
            ("icu bed=", None),
        ] {
            let got = split_bed(say);
            assert_eq!(got.as_ref().map(|(s, b)| (s.as_str(), *b)), want, "{say}");
        }
        let known = common_signals(&lex, &cat).join(" ");
        assert!(known.starts_with("hr spo2 "), "{known}");
        assert!(
            known.len() < 200,
            "a refusal must fit the loop's excerpt: {known}"
        );
    }

    #[test]
    fn lexicon_rejects_unknown_signal() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let bad = br#"{"version":1,"signals":{"nope":["flux"]}}"#;
        let e = Lexicon::parse(bad, &cat).err().expect("rejected");
        assert_eq!(e.code, "bad-lexicon");
        assert!(
            e.detail.contains("nope")
                || e.detail.contains("flux")
                || e.detail.contains("nope")
                || e.detail.contains("n")
        );
    }

    #[test]
    fn intent_add_cvp_drop_bis_lead_v5_bigger_spo2() {
        let (cat, lex) = lexicon();
        let doc = parse(ANESTHESIA).unwrap();
        let intent = intent_ops(
            "add cvp, drop bis, ECG lead V5, bigger SpO2",
            &lex,
            &doc,
            &cat,
            &[],
        );
        let texts: Vec<String> = intent
            .ops
            .iter()
            .map(super::medical_edit::op_text)
            .collect();
        assert!(texts.iter().any(|t| t == "add wave cvp_wave"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "add vital cvp"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "remove bis"), "{texts:?}");
        assert!(
            texts.iter().any(|t| t == "set ecg_ii src=ecg_v5"),
            "{texts:?}"
        );
        assert!(texts.iter().any(|t| t == "size spo2 l"), "{texts:?}");
    }

    #[test]
    fn ambiguous_term_uses_lexicon_default() {
        let (cat, lex) = lexicon();
        let doc = parse(ANESTHESIA).unwrap();
        let intent = intent_ops("add pressure", &lex, &doc, &cat, &[]);
        // "pressure" is ambiguous (abp/nibp/cvp/pap); the lexicon rules nibp
        // and the note says which one — never several.
        assert!(
            intent
                .notes
                .iter()
                .any(|n| n.contains("pressure") && n.contains("nibp")),
            "{:?}",
            intent.notes
        );
        let added: Vec<&String> = intent
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Add { src, .. } => Some(src),
                _ => None,
            })
            .collect();
        assert_eq!(added, [&"nibp".to_string()], "{:?}", intent.ops);
    }

    #[test]
    fn unknown_words_become_notes() {
        let (cat, lex) = lexicon();
        let doc = parse(ANESTHESIA).unwrap();
        let intent = intent_ops("add flux capacitor", &lex, &doc, &cat, &[]);
        assert!(intent.ops.is_empty());
        assert!(
            intent.notes.iter().any(|n| n.starts_with("ignored:")),
            "{:?}",
            intent.notes
        );
    }

    #[test]
    fn remove_signal_removes_all_bound_widgets() {
        let (cat, lex) = lexicon();
        let doc = parse(ANESTHESIA).unwrap();
        // spo2 has a vital AND its companion pleth wave.
        let intent = intent_ops("drop spo2", &lex, &doc, &cat, &[]);
        let texts: Vec<String> = intent
            .ops
            .iter()
            .map(super::medical_edit::op_text)
            .collect();
        assert!(texts.iter().any(|t| t == "remove spo2"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "remove pleth"), "{texts:?}");
    }

    #[test]
    fn remove_required_is_refused_at_intent_level() {
        let (cat, lex) = lexicon();
        let doc = parse(ANESTHESIA).unwrap();
        // spo2 is required on anesthesia_or: no remove op, a note instead, and
        // the companion pleth wave stays too.
        let intent = intent_ops("drop spo2", &lex, &doc, &cat, &["spo2"]);
        assert!(intent.ops.is_empty(), "{:?}", intent.ops);
        assert!(
            intent.notes.iter().any(|n| n.contains("required")),
            "{:?}",
            intent.notes
        );
    }

    #[test]
    fn clause_split_on_and() {
        let (cat, lex) = lexicon();
        let doc = parse(ANESTHESIA).unwrap();
        let intent = intent_ops("add cvp and drop bis", &lex, &doc, &cat, &[]);
        let texts: Vec<String> = intent
            .ops
            .iter()
            .map(super::medical_edit::op_text)
            .collect();
        assert!(texts.iter().any(|t| t == "add vital cvp"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "remove bis"), "{texts:?}");
    }
}

// ── Phase 2b Task 4: BM25 preset routing (medical_route.rs) ────────────────

mod route {
    use super::json_lite::{self, Value};
    use super::medical_route::{PresetDoc, Router};

    /// The routing pool on device EXCLUDES family=form presets (2026-11-05:
    /// "recovery room" routed to room_status_board over pacu).  Scan the
    /// manifests like the console does and keep non-forms.
    fn preset_docs() -> Vec<super::medical_route::PresetDoc> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".agents/nexusai/medical/presets");
        let mut ids: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| {
                let p = e.unwrap().path();
                (p.extension().is_some_and(|x| x == "nxui"))
                    .then(|| p.file_stem().unwrap().to_string_lossy().into_owned())
            })
            .collect();
        ids.sort();
        ids.iter()
            .filter_map(|id| {
                let text = std::fs::read_to_string(dir.join(format!("{id}.json"))).unwrap();
                let v = json_lite::parse(&text).unwrap();
                if v.get("family").and_then(Value::as_str) == Some("form") {
                    return None;
                }
                let mut bag = v
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                for k in v.get("keywords").and_then(Value::as_arr).unwrap_or(&[]) {
                    if let Some(s) = k.as_str() {
                        bag.push(' ');
                        bag.push_str(s);
                    }
                }
                Some(super::medical_route::PresetDoc {
                    id: id.clone(),
                    text: bag,
                })
            })
            .collect()
    }

    fn router() -> Router {
        // Generic tokens come from the real lexicon (data), never a test copy.
        let cat = super::Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json"))
            .unwrap();
        let lex = super::medical_intent::Lexicon::parse(
            include_bytes!("../.agents/nexusai/medical/edit_lexicon.json"),
            &cat,
        )
        .unwrap();
        Router::new(&preset_docs(), &lex.generic)
    }

    #[test]
    fn routes_named_requests() {
        let r = router();
        let cases = [
            ("anesthesia monitor", "anesthesia_or"),
            ("ICU bedside with infusions", "icu_bedside"),
            ("watch four beds", "central_station"),
            ("recovery room", "pacu"),
            ("EEG and skin conductance", "physio_monitor"),
        ];
        for (req, want) in cases {
            let (got, score) = r.best(req).unwrap_or_else(|| panic!("{req}: no route"));
            assert_eq!(got, want, "{req}");
            assert!(score > 0.0);
        }
    }

    #[test]
    fn generic_only_is_no_match() {
        let r = router();
        assert!(r.best("monitor").is_none());
        assert!(r.best("show me the screen").is_none());
    }

    #[test]
    fn top_returns_ranked() {
        let r = router();
        // Bare "anesthesia" matches both anesthesia presets; the OR monitor
        // must be in the top ranks (BM25 length-normalises the longer
        // record manifest, so rank 1 is not pinned here).
        let top = r.top("anesthesia", 3);
        assert!(top.len() >= 2);
        assert!(top.iter().any(|(id, _)| id == "anesthesia_or"), "{top:?}");
        let top = r.top("anesthesia monitor", 3);
        assert_eq!(top[0].0, "anesthesia_or", "{top:?}");
    }
    #[test]
    fn route_recovery_room_is_pacu_not_a_form() {
        // Regression (QEMU 2026-11-05): with forms in the pool, "recovery
        // room" routed to room_status_board.  The pool excludes forms.
        let (got, _) = router().best("recovery room").expect("a route");
        assert_eq!(got, "pacu");
    }
}

// ── Phase 2b Task 5: customise pipeline (medical_pipeline.rs) ──────────────

mod pipeline {
    use super::medical_edit::parse_ops;
    use super::medical_pipeline::{
        customise, monitor_words_decision, save_name_ok, MonitorWords, PipelineError,
    };
    use super::ui_layout::Metrics;
    use super::ui_markup::parse;
    use super::Catalog;

    const ANESTHESIA: &str = include_str!("../.agents/nexusai/medical/presets/anesthesia_or.nxui");
    const REQUIRED: &[&str] = &["hr", "spo2", "etco2", "nibp", "temp_core"];

    fn cat() -> Catalog {
        Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap()
    }
    fn metrics() -> Metrics {
        Metrics {
            char_w: 8,
            char_h: 16,
        }
    }
    const SCREEN: (i32, i32) = (1280, 720);

    fn run(ops_text: &str) -> Result<super::medical_pipeline::Outcome, PipelineError> {
        let (ops, op_errors) = parse_ops(ops_text);
        customise(
            "anesthesia_or",
            ANESTHESIA,
            REQUIRED,
            &ops,
            &op_errors,
            &cat(),
            SCREEN,
            metrics(),
        )
    }

    #[test]
    fn customise_applies_and_reports() {
        let out = run("add vital cvp lo=2 hi=12\nsize spo2 l\n").unwrap();
        assert_eq!(out.preset, "anesthesia_or");
        assert!(
            out.applied.iter().any(|t| t.starts_with("add vital cvp")),
            "{:?}",
            out.applied
        );
        assert!(out.applied.iter().any(|t| t == "size spo2 l"));
        assert!(out.refused.is_empty(), "{:?}", out.refused);
        let doc = parse(&out.doc_src).unwrap();
        assert!(doc.find("cvp").is_some());
    }

    #[test]
    fn customise_refuses_required_removal() {
        // Removing a required reading is refused; the rest still lands.
        let out = run("remove spo2\nsize hr l\n").unwrap();
        assert!(
            out.refused
                .iter()
                .any(|t| t.contains("remove spo2") && t.contains("required-missing")),
            "{:?}",
            out.refused
        );
        assert!(out.applied.iter().any(|t| t == "size hr l"));
        let doc = parse(&out.doc_src).unwrap();
        assert!(doc.find("spo2").is_some());
    }

    #[test]
    fn customise_widened_limit_refused() {
        let out = run("set spo2 lo=80\n").unwrap();
        assert!(
            out.refused
                .iter()
                .any(|t| t.contains("set spo2") && t.contains("limit-widened")),
            "{:?}",
            out.refused
        );
        let doc = parse(&out.doc_src).unwrap();
        let spo2 = doc.find("spo2").unwrap();
        assert_eq!(doc.nodes[spo2].attr("lo"), None);
    }

    #[test]
    fn customise_overflow_refused() {
        // anesthesia_or already fills the window; five tall catalog waves on
        // top of it cannot fit at 1280x720.  Each add is individually
        // droppable, so the pipeline refuses them one by one (never applied
        // silently) and still opens the rest.
        let text = "add wave resp_wave h=200\nadd wave eeg_fp1 h=200\nadd wave eeg_fp2 h=200\nadd wave emg_wave h=200\nadd wave cvp_wave h=200\n";
        let out = run(text).unwrap();
        assert!(out.applied.is_empty(), "{:?}", out.applied);
        assert_eq!(out.refused.len(), 5, "{:?}", out.refused);
        assert!(
            out.refused.iter().all(|r| r.contains("layout-overflow")),
            "{:?}",
            out.refused
        );
    }

    #[test]
    fn customise_overflow_unrepairable() {
        // A preset that overflows on its own cannot be repaired by dropping
        // ops (there are none) -> Overflow.
        let big = "window \"X\"\n  alarm_bar\n  wave src=ecg_ii h=600\n  wave src=pleth h=600\n";
        let (ops, errs) = parse_ops("");
        let r = customise("x", big, &[], &ops, &errs, &cat(), SCREEN, metrics());
        assert!(matches!(r, Err(PipelineError::Overflow)), "{r:?}");
    }

    #[test]
    fn customise_unrepairable_is_policy_error() {
        // Removing THREE required readings: single-op refusal cannot fix it.
        match run("remove spo2\nremove hr\nremove etco2\n") {
            Err(PipelineError::Policy(_)) => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn save_name_rules() {
        assert!(save_name_ok("mymon", &["anesthesia_or"]).is_ok());
        assert_eq!(
            save_name_ok("anesthesia_or", &["anesthesia_or"]),
            Err("builtin-name")
        );
        assert_eq!(save_name_ok("../x", &[]), Err("bad-name"));
        assert_eq!(save_name_ok("", &[]), Err("bad-name"));
        assert_eq!(save_name_ok("Abc", &[]), Err("bad-name"));
    }

    #[test]
    fn monitor_words_route_decision() {
        assert_eq!(
            monitor_words_decision(&["anesthesia_or", "add", "cvp"], true, false),
            MonitorWords::Customise
        );
        assert_eq!(
            monitor_words_decision(&["the", "cpu", "load"], false, false),
            MonitorWords::Chat
        );
        assert_eq!(
            monitor_words_decision(&["icu", "with", "cvp"], false, true),
            MonitorWords::Route
        );
        assert_eq!(
            monitor_words_decision(&[], false, false),
            MonitorWords::Chat
        );
    }
}

// ── Phase 2b Task 7: gate preset decision ──────────────────────────────────

#[test]
fn gate_unknown_preset_falls_back_to_route() {
    use medical_pipeline::{gate_preset_decision, GatePreset};
    assert_eq!(
        gate_preset_decision(Some("cardiac_icu"), false),
        GatePreset::RouteByTask
    );
    assert_eq!(
        gate_preset_decision(Some("anesthesia_or"), true),
        GatePreset::UseNamed
    );
    assert_eq!(gate_preset_decision(None, false), GatePreset::RouteByTask);
    assert_eq!(
        gate_preset_decision(Some(""), true),
        GatePreset::RouteByTask
    );
}

// ── Phase 2b Task 8: creation path helpers ─────────────────────────────────

#[test]
fn medical_signals_block_render() {
    let cat = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    let block = medical_pipeline::medical_signals_block(&cat);
    assert!(block.len() <= 1024, "{} bytes", block.len());
    assert!(block.lines().all(|l| l.split(' ').count() == 3), "{block}");
    assert!(block.contains("spo2 numeric %"));
    assert!(block.contains("ecg_ii wave mV"));
    assert!(block.contains("nibp group mmHg"));
}

#[test]
fn refusal_feedback_text() {
    assert_eq!(
        medical_pipeline::refusal_feedback("limit-widened", "src=spo2 lo=80"),
        "monitoring screen refused: limit-widened: src=spo2 lo=80"
    );
    assert_eq!(
        medical_pipeline::refusal_feedback("layout-overflow", ""),
        "monitoring screen refused: layout-overflow"
    );
}

#[test]
fn gate_new_routes_to_model_with_examples() {
    use medical_pipeline::gate_monitor_is_create;
    assert!(gate_monitor_is_create(Some("new")));
    assert!(!gate_monitor_is_create(Some("anesthesia_or")));
    assert!(!gate_monitor_is_create(None));
}

// ── Phase 3: presets + policy pairings + sim coverage ──────────────────────

#[test]
fn phase3_presets_parse_policy_fit() {
    let cat = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".agents/nexusai/medical/presets");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "nxui"))
        .collect();
    files.sort();
    assert!(files.len() >= 24, "{} presets", files.len());
    for f in files {
        let id = f.file_stem().unwrap().to_string_lossy().to_string();
        let src = std::fs::read_to_string(&f).unwrap();
        let manifest = std::fs::read_to_string(f.with_extension("json")).unwrap();
        let mv = json_lite::parse(&manifest).unwrap();
        let req: Vec<String> = mv
            .get("required")
            .and_then(|v| v.str_array())
            .expect("required");
        let req: Vec<&str> = req.iter().map(String::as_str).collect();
        let doc = ui_markup::parse(&src).unwrap_or_else(|e| panic!("{id}: {}", e.message()));
        medical_policy::check(&doc, &cat, &req)
            .unwrap_or_else(|e| panic!("{id}: policy {}: {}", e.code, e.detail));
        let l = ui_layout::layout(
            &doc,
            1280,
            720,
            ui_layout::Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        assert!(!l.overflow, "{id}: layout overflows {:?}", l.rects);
    }
}

#[test]
fn policy_kind_pairings_phase3() {
    let code = |body: &str| {
        let src = alloc::format!("window \"T\"\n{body}");
        let doc = ui_markup::parse(&src).unwrap();
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        match medical_policy::check(&doc, &cat, &[]) {
            Ok(()) => "ok",
            Err(e) => e.code,
        }
    };
    assert_eq!(code("  wave_stack src=\"eeg_fp1,eeg_f3\"\n"), "ok");
    assert_eq!(code("  wave_stack src=\"eeg_fp1,spo2\"\n"), "kind-mismatch");
    assert_eq!(code("  spectrogram src=spo2\n"), "kind-mismatch");
    assert_eq!(code("  loop src=\"paw_wave,vol_wave\"\n"), "ok");
    assert_eq!(code("  loop src=\"paw_wave\"\n"), "ok"); // one wave parses; engine shows one
    assert_eq!(code("  loop src=\"paw_wave,spo2\"\n"), "kind-mismatch");
    assert_eq!(code("  scatter x=hr y=cgm\n"), "ok");
    assert_eq!(code("  scatter x=hr y=pleth\n"), "kind-mismatch");
    assert_eq!(code("  state src=vent_mode\n"), "ok");
    assert_eq!(code("  state src=hr\n"), "kind-mismatch");
    assert_eq!(code("  results src=labs\n"), "ok");
    assert_eq!(code("  results src=hr\n"), "kind-mismatch");
    assert_eq!(code("  bar_range src=cgm lo=40 hi=400\n"), "ok");
    // bar_range lo/hi are the display span (the target zone is the safety
    // cue), so a wide span is NOT a limit widening; a trend's still is.
    assert_eq!(code("  trend src=cgm lo=40 hi=400\n"), "limit-widened");
}

#[test]
fn sim_produces_phase3_signals() {
    let cat = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    // vent scenario: ventilator waves breathe; states publish their code.
    let sc = Scenario::parse(include_bytes!(
        "../.agents/nexusai/medical/scenarios/vent.json"
    ))
    .unwrap();
    let mut bus = Bus::new(&cat, 10);
    let mut sim = Sim::new(sc, &cat, 0).unwrap();
    sim.advance(&mut bus, &cat, 12_000);
    let paw = bus.index("paw_wave").unwrap();
    assert!(bus.wave_head(paw) >= 500, "paw head {}", bus.wave_head(paw));
    let vm = bus.index("vent_mode").unwrap();
    assert_eq!(bus.numeric(vm, 12_000).value, 1); // PC in the vent scenario
                                                  // icu scenario: labs table published once.
    let sc = Scenario::parse(include_bytes!(
        "../.agents/nexusai/medical/scenarios/icu.json"
    ))
    .unwrap();
    let mut bus = Bus::new(&cat, 10);
    let mut sim = Sim::new(sc, &cat, 0).unwrap();
    sim.advance(&mut bus, &cat, 1_000);
    let labs = bus.index("labs").unwrap();
    let (rows, q) = bus.table(labs, 1_000).unwrap();
    assert_eq!(q, Quality::Ok);
    assert!(rows.len() >= 8);
    assert_eq!(rows[5].2, "H"); // Lactate
                                // 12-lead: every lead beats (hr drives them) and avr is inverted.
    let sc = Scenario::parse(include_bytes!(
        "../.agents/nexusai/medical/scenarios/normal.json"
    ))
    .unwrap();
    let mut bus = Bus::new(&cat, 10);
    let mut sim = Sim::new(sc, &cat, 0).unwrap();
    sim.advance(&mut bus, &cat, 10_000);
    for lead in ["ecg_i", "ecg_iii", "ecg_avr", "ecg_avf", "ecg_v1", "ecg_v6"] {
        let i = bus.index(lead).unwrap();
        assert!(bus.wave_head(i) >= 2000, "{lead}");
    }
    let avr = bus.index("ecg_avr").unwrap();
    let mut buf = [0i16; 500];
    bus.wave_read(avr, bus.wave_head(avr) - 500, &mut buf);
    // aVR is inverted: its R peaks are the most NEGATIVE samples.
    let min = buf.iter().copied().min().unwrap();
    let max = buf.iter().copied().max().unwrap();
    assert!(
        min < -8000 && max < -min / 2,
        "aVR inverted: min {min} max {max}"
    );
}

// ── Phase 4: frame widgets + synthetic frames ──────────────────────────────

#[test]
fn policy_kind_pairings_phase4() {
    let code = |body: &str| {
        let src = alloc::format!("window \"T\"\n{body}");
        let doc = ui_markup::parse(&src).unwrap();
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        match medical_policy::check(&doc, &cat, &[]) {
            Ok(()) => "ok",
            Err(e) => e.code,
        }
    };
    assert_eq!(code("  image src=us_frame\n"), "ok");
    assert_eq!(code("  image src=ecg_ii\n"), "kind-mismatch");
    assert_eq!(code("  cine src=us_frame fps=8\n"), "ok");
    assert_eq!(code("  mmode src=us_frame line=50\n"), "ok");
    assert_eq!(code("  video src=photo fit=contain\n"), "ok");
    // `src=detect` (2026-12-09): the detection service's own frame, bound to
    // no catalog signal; only `video` takes it.
    assert_eq!(code("  video src=detect ai=det\n"), "ok");
    assert_eq!(code("  image src=detect\n"), "unknown-signal");
    assert_eq!(code("  thumbs src=us_frame cols=3\n"), "ok");
    assert_eq!(
        code("  caliper src=us_frame x1=10 y1=10 x2=90 y2=90\n"),
        "ok"
    );
}

#[test]
fn sim_produces_frames() {
    let cat = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    let sc = Scenario::parse(include_bytes!(
        "../.agents/nexusai/medical/scenarios/icu.json"
    ))
    .unwrap();
    let mut bus = Bus::new(&cat, 10);
    let mut sim = Sim::new(sc, &cat, 0).unwrap();
    sim.advance(&mut bus, &cat, 250);
    let i = bus.index("us_frame").unwrap();
    let (f, q) = bus.frame(i, 250).expect("a frame");
    assert_eq!(q, Quality::Ok);
    assert_eq!((f.w, f.h), (160, 120));
    assert_eq!(f.data.len(), 160 * 120);
    assert!(f.data.iter().any(|&v| v > 128), "frame not blank");
    // A second frame differs (speckle moves).
    let seq1 = f.seq;
    let first = f.data.clone();
    sim.advance(&mut bus, &cat, 500);
    let (f2, _) = bus.frame(i, 500).unwrap();
    assert!(f2.seq > seq1);
    assert!(f2.data != first, "frame must move");
    // `photo` is the test card.
    let p = bus.index("photo").unwrap();
    assert!(bus.frame(p, 500).is_some());
}

// ── Phase 5: forms + the MAR grid ──────────────────────────────────────────

#[test]
fn phase5_forms_parse_and_fit() {
    let cat = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    let forms = [
        "patient_checkin",
        "wristband_verify",
        "specimen_label",
        "vitals_entry",
        "vitals_trend",
        "pain_scale",
        "symptom_checklist",
        "med_admin_log",
        "shift_handoff",
        "consent_ack",
        "room_status_board",
        "equipment_checkout",
        "cleaning_log",
        "fridge_temp_log",
        "or_checklist",
    ];
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/.agents/nexusai/medical/presets"
    );
    for id in forms {
        let src = std::fs::read_to_string(format!("{dir}/{id}.nxui")).unwrap();
        let manifest = std::fs::read_to_string(format!("{dir}/{id}.json")).unwrap();
        let mv = json_lite::parse(&manifest).unwrap();
        assert_eq!(
            mv.get("family").and_then(|v| v.as_str()),
            Some("form"),
            "{id}"
        );
        let doc = ui_markup::parse(&src).unwrap_or_else(|e| panic!("{id}: {}", e.message()));
        medical_policy::check(&doc, &cat, &[])
            .unwrap_or_else(|e| panic!("{id}: {}: {}", e.code, e.detail));
        let l = ui_layout::layout(
            &doc,
            1280,
            720,
            ui_layout::Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        assert!(!l.overflow, "{id}: overflows {:?}", l.rects);
    }
}

#[test]
fn mar_grid_parses_and_binds_nothing() {
    let doc = ui_markup::parse("window \"MAR\"\n  mar_grid options=\"Propofol,Norepi\" hours=6\n")
        .unwrap();
    let cat = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
    medical_policy::check(&doc, &cat, &[]).unwrap();
    // layout height scales with the option count
    let l = ui_layout::layout(
        &doc,
        1280,
        720,
        ui_layout::Metrics {
            char_w: 8,
            char_h: 16,
        },
    );
    assert!(l.rects[1].h == 40 + 28 * 2, "{:?}", l.rects[1]);
}
mod record_export {
    //! Task 8 (2026-11-05): anesthesia record export.  Review Focus 5: the
    //! case name is validated, the path cannot leave /var/medical/records/.
    use super::*;
    use crate::ui_markup::Handler;
    use crate::vitals_bus::record_path;
    use crate::vitals_events::EventLog;
    use crate::vitals_trend::{record_text, Trend};

    #[test]
    fn record_path_rejects_traversal() {
        for bad in ["../x", "a/b", "", "..", "a.b", "Case", "x y", "a\nb"] {
            assert_eq!(record_path(bad), None, "{bad:?}");
        }
        assert_eq!(record_path(&"a".repeat(25)), None);
        assert_eq!(
            record_path("case_1").as_deref(),
            Some("/var/medical/records/case_1.txt")
        );
    }

    #[test]
    fn record_text_shape() {
        let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let mut b = Bus::new(&c, 10);
        let mut t = Trend::new(&c);
        let hr = b.index("hr").unwrap();
        for k in 0..130u32 {
            let now = k * 5000;
            // The first 60 ticks leave hr stale (gap); the rest are live.
            if k >= 60 {
                b.publish_numeric(hr, 720 + k as i32, Quality::Ok, Origin::Sim, now);
            }
            t.sample(&b, &c, now);
        }
        let mut log = EventLog::new();
        log.push("Induction", 1000);
        log.push("Incision", 61_000);
        let text = record_text(
            &c,
            &crate::medical_units::DisplayUnits::default(),
            &t,
            &log,
            60,
            3,
            650_000,
        );
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("NOT FOR PRIMARY MONITORING - SIMULATED - exported "));
        // header + 3 rows + 2 events, nothing else.
        assert_eq!(lines.len(), 1 + 1 + 3 + 2, "{text}");
        assert!(lines[1].contains("HR ECG"), "{}", lines[1]);
        assert!(lines[2].starts_with("-10m"), "{}", lines[2]);
        assert!(lines[4].starts_with("now"), "{}", lines[4]);
        // hr went live only at k=60; the oldest sampled row (k=0) is a gap.
        assert!(lines[2].contains("---"), "{}", lines[2]);
        assert_eq!(lines[5], "event,Induction,00:00");
        assert_eq!(lines[6], "event,Incision,01:00");
        // Exact cell set: every field after the time label is `---` or a
        // plain number (`-?\d+` / `-?\d+.\d`), and hr's column (first
        // column) is a gap only in the oldest row.
        let num = |f: &str| {
            let d = f.strip_prefix('-').unwrap_or(f);
            let (a, b) = d.split_once('.').map_or((d, None), |(a, b)| (a, Some(b)));
            !a.is_empty()
                && a.bytes().all(|c| c.is_ascii_digit())
                && b.is_none_or(|b| b.len() == 1 && b.bytes().all(|c| c.is_ascii_digit()))
        };
        for l in &lines[2..5] {
            for f in l.split_whitespace().skip(1) {
                assert!(f == "---" || num(f), "unexpected cell {f:?} in {l:?}");
            }
        }
        let hr_cell = |l: &str| l.split_whitespace().nth(1).unwrap().to_string();
        assert_eq!(hr_cell(lines[2]), "---");
        assert_ne!(hr_cell(lines[3]), "---");
        assert_ne!(hr_cell(lines[4]), "---");
        // No events: no event lines.
        let none = record_text(
            &c,
            &crate::medical_units::DisplayUnits::default(),
            &t,
            &EventLog::new(),
            60,
            3,
            650_000,
        );
        assert_eq!(none.lines().count(), 5);
    }

    #[test]
    fn export_handler_parses() {
        let doc = ui_markup::parse("window \"w\"\n  button \"Export\" on=export\n").unwrap();
        assert_eq!(doc.handler(1), Some(Handler::Export));
        // Not a Python identifier call, and no argument form.
        assert!(ui_markup::parse("window \"w\"\n  button \"E\" on=export:/x\n").is_err());
    }

    #[test]
    fn record_origin_is_sticky_simulated() {
        use crate::vitals_trend::origin_label;
        assert_eq!(origin_label(false, true), "DEVICE");
        assert_eq!(origin_label(true, false), "SIMULATED");
        assert_eq!(origin_label(true, true), "SIMULATED");
        // Never published: not claimed as a device record.
        assert_eq!(origin_label(false, false), "SIMULATED");
        let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let mut b = Bus::new(&c, 10);
        let mut t = Trend::new(&c);
        let hr = b.index("hr").unwrap();
        b.publish_numeric(hr, 720, Quality::Ok, Origin::Device, 0);
        t.sample(&b, &c, 0);
        assert_eq!(t.origin_label(), "DEVICE");
        b.publish_numeric(hr, 720, Quality::Ok, Origin::Sim, 5000);
        t.sample(&b, &c, 5000);
        // The sim "stops": nothing is published any more, label stays.
        t.sample(&b, &c, 60_000);
        assert_eq!(t.origin_label(), "SIMULATED");
        let text = record_text(
            &c,
            &crate::medical_units::DisplayUnits::default(),
            &t,
            &EventLog::new(),
            60,
            3,
            70_000,
        );
        assert!(text.starts_with("NOT FOR PRIMARY MONITORING - SIMULATED - exported "));
    }
}

mod units_tests {
    //! Settings Task 1 (2026-11-06): display-unit tables.  Conversion is
    //! display-only and integer-only; the catalog stays in base units.
    use crate::medical_catalog::Catalog;
    use crate::medical_units::{view_for, UnitChoice, UnitView, Units};

    const SIGNALS: &[u8] = include_bytes!("../.agents/nexusai/medical/signals.json");
    const UNITS: &[u8] = include_bytes!("../.agents/nexusai/medical/units.json");

    fn cat() -> Catalog {
        Catalog::parse(SIGNALS).unwrap()
    }

    fn units(c: &Catalog) -> Units {
        Units::parse(UNITS, c).unwrap()
    }

    fn mini(extra: &str) -> Catalog {
        let j = format!(
            r#"{{"version":1,"signals":[{{"id":"hr","kind":"numeric","unit":"bpm","label":"HR","color":"ecg","placeholder":true{extra}}}]}}"#
        );
        Catalog::parse(j.as_bytes()).unwrap()
    }

    #[test]
    fn units_parse_shipped_file() {
        let c = cat();
        let u = units(&c);
        for q in ["pressure", "co2", "temperature", "glucose"] {
            assert!(u.quantity(q).is_some(), "{q}");
        }
        let k = UnitChoice::base()
            .with("pressure", "kpa")
            .with("co2", "kpa");
        assert_eq!(view_for(c.get("abp").unwrap(), &u, &k).label(), "kPa");
        assert_eq!(view_for(c.get("etco2").unwrap(), &u, &k).label(), "kPa");
        assert_eq!(view_for(c.get("co2_wave").unwrap(), &u, &k).label(), "kPa");
        // Pressure choice must not leak into CO2 and vice versa.
        let only_p = UnitChoice::base().with("pressure", "kpa");
        assert_eq!(
            view_for(c.get("etco2").unwrap(), &u, &only_p).label(),
            "mmHg"
        );
        let f = UnitChoice::base()
            .with("temperature", "f")
            .with("glucose", "mmol");
        assert_eq!(view_for(c.get("temp_core").unwrap(), &u, &f).label(), "°F");
        assert_eq!(view_for(c.get("cgm").unwrap(), &u, &f).label(), "mmol/L");
        // A signal with no quantity never converts, whatever the choice.
        let all = k.clone().with("temperature", "f").with("glucose", "mmol");
        assert_eq!(view_for(c.get("spo2").unwrap(), &u, &all).label(), "%");
    }

    #[test]
    fn every_mmhg_celsius_mgdl_signal_is_tagged() {
        let c = cat();
        for s in &c.signals {
            let convertible = matches!(s.unit.as_str(), "mmHg" | "°C" | "mg/dL");
            assert_eq!(s.quantity.is_some(), convertible, "{}", s.id);
        }
        assert_eq!(c.get("abp").unwrap().quantity.as_deref(), Some("pressure"));
        assert_eq!(c.get("etco2").unwrap().quantity.as_deref(), Some("co2"));
        assert_eq!(c.get("co2_wave").unwrap().quantity.as_deref(), Some("co2"));
        assert_eq!(c.get("cgm").unwrap().quantity.as_deref(), Some("glucose"));
        assert_eq!(c.get("spo2").unwrap().quantity, None);
    }

    #[test]
    fn convert_known_values() {
        let c = cat();
        let u = units(&c);
        let kpa = UnitChoice::base().with("pressure", "kpa");
        let v = view_for(c.get("abp").unwrap(), &u, &kpa);
        assert_eq!(v.convert(1200), 160); // 120 mmHg = 16.0 kPa
        assert_eq!(v.convert(0), 0);
        assert_eq!(v.digits(), 1);
        let f = UnitChoice::base().with("temperature", "f");
        let t = view_for(c.get("temp_core").unwrap(), &u, &f);
        assert_eq!(t.convert(368), 982); // 36.8 C = 98.2 F
        assert_eq!(t.convert(-50), 230); // -5.0 C = 23.0 F
        let m = UnitChoice::base().with("glucose", "mmol");
        let g = view_for(c.get("cgm").unwrap(), &u, &m);
        assert_eq!(g.convert(1100), 61); // 110 mg/dL = 6.1 mmol/L
                                         // Base choice: identity, base label, catalog digits.
        let id = view_for(c.get("abp").unwrap(), &u, &UnitChoice::base());
        assert_eq!(id.convert(1234), 1234);
        assert_eq!(id.label(), "mmHg");
        assert_eq!(UnitView::identity("bpm", 0).convert(-77), -77);
    }

    #[test]
    fn convert_rounds_half_away_from_zero_in_both_directions() {
        let c = cat();
        let u = units(&c);
        let f = UnitChoice::base().with("temperature", "f");
        let t = view_for(c.get("temp_core").unwrap(), &u, &f);
        // 5 x10 C -> 5*9/5 = 9 exactly; use a half case: 1 x10 -> 1.8 -> 2; -1 -> -2
        assert_eq!(t.convert(1), 322);
        assert_eq!(t.convert(-1), 318);
    }

    #[test]
    fn units_rejects_quantity_unit_mismatch() {
        let c = mini(r#","quantity":"pressure""#);
        let e = Units::parse(UNITS, &c).unwrap_err();
        assert_eq!(e.code, "unit-mismatch");
    }

    #[test]
    fn units_rejects_unknown_quantity() {
        let c = mini(r#","quantity":"weight""#);
        let e = Units::parse(UNITS, &c).unwrap_err();
        assert_eq!(e.code, "bad-quantity");
    }

    #[test]
    fn units_rejects_bad_shapes() {
        let c = cat();
        let p = r#"{"version":1,"quantities":{"pressure":{"base":"mmHg","alts":{"kpa":{"label":"kPa","num":133322,"den":1000000,"add_x10":0,"digits":1}}}}}"#;
        for (name, bad) in [
            ("den0", p.replace("1000000", "0")),
            ("no-label", p.replace(r#""label":"kPa","#, "")),
            ("extra", p.replace(r#""digits":1"#, r#""digits":1,"x":1"#)),
            ("digits2", p.replace(r#""digits":1"#, r#""digits":2"#)),
            ("not-json", "{".to_string()),
        ] {
            let e = Units::parse(bad.as_bytes(), &c).unwrap_err();
            assert!(
                ["bad-json", "bad-field"].contains(&e.code),
                "{name}: {}",
                e.code
            );
        }
    }

    #[test]
    fn catalog_rejects_quantity_on_non_convertible_kinds() {
        let j = r#"{"version":1,"signals":[{"id":"st","kind":"state","unit":"","label":"S","color":"gray","placeholder":true,"map":{"0":"A"},"quantity":"pressure"}]}"#;
        assert!(Catalog::parse(j.as_bytes()).is_err());
    }
}

mod settings_tests {
    //! Settings Task 2 (2026-11-06): the validated per-device settings store.
    use crate::medical_catalog::Catalog;
    use crate::medical_settings::{Schema, SetError, Settings};
    use crate::medical_units::{UnitChoice, Units};

    const SIGNALS: &[u8] = include_bytes!("../.agents/nexusai/medical/signals.json");
    const UNITS: &[u8] = include_bytes!("../.agents/nexusai/medical/units.json");
    const SCHEMA: &[u8] = include_bytes!("../.agents/nexusai/medical/settings_schema.json");

    fn cat() -> Catalog {
        Catalog::parse(SIGNALS).unwrap()
    }
    fn schema() -> Schema {
        Schema::parse(SCHEMA).unwrap()
    }
    fn exists(n: &str) -> bool {
        ["normal", "demo", "icu", "ward"].contains(&n)
    }

    fn set(s: &mut Settings, k: &str, v: &str) -> Result<(), SetError> {
        s.set(k, v, &schema(), &cat(), &exists)
    }

    #[test]
    fn schema_parses_shipped_file() {
        let sc = schema();
        for k in [
            "units.pressure",
            "units.co2",
            "units.temperature",
            "units.glucose",
            "display.ecg_speed",
            "display.trend_window",
            "display.text",
            "display.contrast",
            "sim.scenario",
            "demo.scenario",
        ] {
            assert!(sc.spec(k).is_some(), "{k}");
        }
        assert!(Schema::parse(b"{").is_err());
    }

    #[test]
    fn schema_unit_values_match_units_table() {
        // Every non-base value of a units.<quantity> key must be an alt of that
        // quantity in units.json, or `unit_choice` would silently pick nothing.
        let c = cat();
        let u = Units::parse(UNITS, &c).unwrap();
        let sc = schema();
        for spec in sc.keys().iter().filter(|k| k.key.starts_with("units.")) {
            let q = u
                .quantity(&spec.key["units.".len()..])
                .unwrap_or_else(|| panic!("{}", spec.key));
            let base = spec.base.as_deref().unwrap();
            assert!(spec.values.iter().any(|v| v == base), "{}", spec.key);
            for v in spec.values.iter().filter(|v| v.as_str() != base) {
                assert!(q.alts.iter().any(|(k, _)| k == v), "{} {v}", spec.key);
            }
        }
    }

    #[test]
    fn settings_default_values() {
        let s = Settings::new();
        let sc = schema();
        assert_eq!(s.get("units.pressure", &sc), "mmhg");
        assert_eq!(s.get("display.trend_window", &sc), "1h");
        assert_eq!(s.get("sim.scenario", &sc), "normal");
        assert_eq!(s.get("demo.scenario", &sc), "");
        assert!(s.is_default("units.pressure"));
        assert_eq!(
            s.render_conf()
                .lines()
                .filter(|l| !l.starts_with('#'))
                .count(),
            0
        );
    }

    #[test]
    fn enum_rejects_unlisted_value_and_unknown_key() {
        let mut s = Settings::new();
        assert_eq!(
            set(&mut s, "units.pressure", "psi"),
            Err(SetError::BadValue)
        );
        assert_eq!(set(&mut s, "units.nope", "kpa"), Err(SetError::UnknownKey));
        assert_eq!(set(&mut s, "", "kpa"), Err(SetError::UnknownKey));
        assert_eq!(
            set(&mut s, "sim.scenario", "no_such"),
            Err(SetError::BadValue)
        );
        assert_eq!(
            set(&mut s, "demo.scenario", "no_such"),
            Err(SetError::BadValue)
        );
        assert!(set(&mut s, "demo.scenario", "").is_ok());
        assert!(set(&mut s, "demo.scenario", "icu").is_ok());
        assert!(set(&mut s, "units.pressure", "kpa").is_ok());
        assert_eq!(s.get("units.pressure", &schema()), "kpa");
        // Setting the default again drops the entry (conf stays minimal).
        set(&mut s, "units.pressure", "mmhg").unwrap();
        assert!(s.is_default("units.pressure"));
    }

    #[test]
    fn unit_choice_maps_keys_to_alts() {
        let mut s = Settings::new();
        set(&mut s, "units.pressure", "kpa").unwrap();
        set(&mut s, "units.temperature", "f").unwrap();
        let k = s.unit_choice(&schema());
        assert_eq!(
            k,
            UnitChoice::base()
                .with("pressure", "kpa")
                .with("temperature", "f")
        );
        assert_eq!(Settings::new().unit_choice(&schema()), UnitChoice::base());
    }

    #[test]
    fn limit_tighten_ok_widen_rejected() {
        let mut s = Settings::new();
        // spo2 has lo 90 (med) and 85 (high): the least-severe lo is 90.
        assert_eq!(
            set(&mut s, "limit.spo2.lo", "80"),
            Err(SetError::WouldWiden)
        );
        assert_eq!(
            set(&mut s, "limit.spo2.lo", "89.9"),
            Err(SetError::WouldWiden)
        );
        assert!(set(&mut s, "limit.spo2.lo", "92").is_ok());
        assert_eq!(s.limit_override("spo2", None), (Some(920), None));
        // hr has lo 50 / hi 120.
        assert_eq!(set(&mut s, "limit.hr.hi", "130"), Err(SetError::WouldWiden));
        assert!(set(&mut s, "limit.hr.hi", "110").is_ok());
        assert_eq!(set(&mut s, "limit.hr.lo", "110"), Err(SetError::BadValue)); // lo >= hi
        assert_eq!(
            set(&mut s, "limit.hr.lo", "60.5").map(|_| s.limit_override("hr", None)),
            Ok((Some(605), Some(1100)))
        );
        // Equal to the catalog baseline is allowed and stores nothing.
        let mut t = Settings::new();
        set(&mut t, "limit.spo2.lo", "90").unwrap();
        assert_eq!(t.limit_override("spo2", None), (None, None));
    }

    #[test]
    fn limit_value_must_be_a_plain_one_decimal_number() {
        let mut s = Settings::new();
        for bad in [
            "", "abc", "9e1", "92.55", "--92", "92,5", " 92", "0x5C", "1e999",
        ] {
            assert_eq!(
                set(&mut s, "limit.spo2.lo", bad),
                Err(SetError::BadValue),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn limit_group_part() {
        let mut s = Settings::new();
        // nibp has only per-part limits: map 65..110.
        assert_eq!(set(&mut s, "limit.nibp.lo", "70"), Err(SetError::NoLimit)); // part required
        assert_eq!(
            set(&mut s, "limit.nibp.map.lo", "60"),
            Err(SetError::WouldWiden)
        );
        assert!(set(&mut s, "limit.nibp.map.lo", "70").is_ok());
        assert_eq!(s.limit_override("nibp", Some("map")), (Some(700), None));
        assert_eq!(s.limit_override("nibp", None), (None, None));
        assert_eq!(
            set(&mut s, "limit.nibp.bogus.lo", "70"),
            Err(SetError::UnknownKey)
        );
        assert_eq!(
            set(&mut s, "limit.spo2.map.lo", "92"),
            Err(SetError::UnknownKey)
        );
    }

    #[test]
    fn limit_unknown_signal_or_no_catalog_limit() {
        let mut s = Settings::new();
        assert_eq!(
            set(&mut s, "limit.nosuch.lo", "1"),
            Err(SetError::UnknownSignal)
        );
        // bis has no catalog limit on the hi side in the shipped data? use a
        // signal with none at all: pleth is a wave and carries no limits.
        assert_eq!(set(&mut s, "limit.pleth.lo", "1"), Err(SetError::NoLimit));
        assert_eq!(
            set(&mut s, "limit.spo2.mid", "1"),
            Err(SetError::UnknownKey)
        );
        assert_eq!(set(&mut s, "limit.spo2", "1"), Err(SetError::UnknownKey));
    }

    #[test]
    fn spo2_override_raises_only_the_least_severe_tier() {
        // The override is a merge input, never a rewrite of the catalog tiers.
        let c = cat();
        let mut s = Settings::new();
        set(&mut s, "limit.spo2.lo", "92").unwrap();
        let sig = c.get("spo2").unwrap();
        assert_eq!(sig.limits[0].lo, Some(900));
        assert_eq!(sig.limits[1].lo, Some(850));
        assert_eq!(s.limit_override("spo2", None).0, Some(920));
    }

    #[test]
    fn conf_roundtrip_is_stable() {
        let mut s = Settings::new();
        set(&mut s, "units.pressure", "kpa").unwrap();
        set(&mut s, "display.text", "large").unwrap();
        set(&mut s, "limit.hr.hi", "110").unwrap();
        set(&mut s, "limit.hr.lo", "60").unwrap();
        set(&mut s, "limit.nibp.map.lo", "70").unwrap();
        let a = s.render_conf();
        let back = Settings::parse_conf(&a, &schema(), &cat(), &exists);
        assert_eq!(back.render_conf(), a);
        assert_eq!(back.get("units.pressure", &schema()), "kpa");
        assert_eq!(back.limit_override("hr", None), (Some(600), Some(1100)));
    }

    #[test]
    fn conf_with_widening_limit_ignored_on_load() {
        // Review Focus 3: a hand-edited file can never widen a limit.
        let text = "units.pressure=kpa\nlimit.spo2.lo=70\nlimit.hr.hi=200\nlimit.hr.lo=60\n";
        let s = Settings::parse_conf(text, &schema(), &cat(), &exists);
        assert_eq!(s.limit_override("spo2", None), (None, None));
        assert_eq!(s.limit_override("hr", None), (Some(600), None));
        assert_eq!(s.get("units.pressure", &schema()), "kpa");
    }

    #[test]
    fn garbage_conf_is_bounded_and_defaults() {
        // Review Focus 5.
        let sc = schema();
        let c = cat();
        let mut junk = String::new();
        for i in 0..5000 {
            junk.push_str(&format!("k{i}=v\n\0\0=\n===\nunits.pressure=psi\n"));
        }
        let s = Settings::parse_conf(&junk, &sc, &c, &exists);
        assert!(s.is_default("units.pressure"));
        assert!(s.render_conf().len() < 2048);
        // Duplicates: the first valid line wins.
        let d = Settings::parse_conf(
            "display.text=large\ndisplay.text=normal\n",
            &sc,
            &c,
            &exists,
        );
        assert_eq!(d.get("display.text", &sc), "large");
        // Comments, blanks, CRLF and spaces around '=' are tolerated or ignored, never fatal.
        let w = Settings::parse_conf("# c\r\n\r\nunits.glucose = mmol\r\n", &sc, &c, &exists);
        assert_eq!(w.get("units.glucose", &sc), "mmol");
    }

    #[test]
    fn reset_one_and_all() {
        let mut s = Settings::new();
        set(&mut s, "units.pressure", "kpa").unwrap();
        set(&mut s, "display.text", "large").unwrap();
        set(&mut s, "limit.hr.hi", "110").unwrap();
        assert_eq!(s.reset(Some("display.text")), 1);
        assert!(s.is_default("display.text"));
        assert_eq!(s.reset(Some("display.text")), 0);
        assert_eq!(s.reset(None), 2);
        assert_eq!(s.render_conf(), Settings::new().render_conf());
    }
}

mod display_units_tests {
    //! Settings Task 3 (2026-11-06): units are applied at the display boundary
    //! only.  Review Focus 1 and 2: a value is never printed with the other
    //! unit's label, and a unit switch never changes an alarm decision.
    use crate::medical_catalog::{Catalog, Prio, SignalKind};
    use crate::medical_units::{DisplayUnits, UnitChoice, UnitView, Units};
    use crate::vitals_bus::{
        alarm_text, bed_tile_lines, fmt_view, group_text, limit_note, trend_row_text,
        trend_units_line, units_line, violation, wave_range_text, Quality, Reading, Violation,
    };

    const SIGNALS: &[u8] = include_bytes!("../.agents/nexusai/medical/signals.json");
    const UNITS: &[u8] = include_bytes!("../.agents/nexusai/medical/units.json");

    fn setup() -> (Catalog, Units) {
        let c = Catalog::parse(SIGNALS).unwrap();
        let u = Units::parse(UNITS, &c).unwrap();
        (c, u)
    }

    fn all_alt() -> UnitChoice {
        UnitChoice::base()
            .with("pressure", "kpa")
            .with("co2", "kpa")
            .with("temperature", "f")
            .with("glucose", "mmol")
    }

    fn vio() -> Violation {
        Violation {
            prio: Prio::High,
            low: true,
            limit: 650,
        }
    }

    #[test]
    fn wave_latest_value_is_shown_in_the_display_unit() {
        // Final review 2026-11-06: the wave's `ui.get` value stayed canonical
        // while its range label and neighbours converted.
        let (c, u) = setup();
        let du = DisplayUnits::new(u, all_alt());
        let mut n = 0;
        for sig in c
            .signals
            .iter()
            .filter(|s| s.quantity.is_some() && s.range.1 > s.range.0)
        {
            if !matches!(sig.kind, SignalKind::Wave) {
                continue;
            }
            let view = du.view(sig);
            // The top of the range (i16::MAX) must read as the converted max.
            let top = crate::vitals_bus::wave_shown_text(i16::MAX, sig.range, &view);
            let want = crate::vitals_bus::fmt_x10(view.convert(sig.range.1), 1);
            assert_eq!(top, want, "{}", sig.id);
            n += 1;
        }
        assert!(n > 0, "no convertible wave in the catalog");
    }

    #[test]
    fn every_formatter_pairs_value_with_its_unit() {
        let (c, u) = setup();
        let du = DisplayUnits::new(u.clone(), all_alt());
        let mut converted = 0;
        for sig in c.signals.iter().filter(|s| s.quantity.is_some()) {
            let view = du.view(sig);
            assert!(view.is_converted(), "{}", sig.id);
            converted += 1;
            let label = view.label().to_string();
            let base = sig.unit.as_str();
            assert_ne!(label, base, "{}", sig.id);
            let texts = [
                alarm_text("X", 600, &view, vio()),
                limit_note("X", 600, &view, vio()),
                wave_range_text(sig.range, &view),
            ];
            for t in &texts {
                assert!(t.contains(&label), "{}: {t:?} lacks {label:?}", sig.id);
                assert!(
                    !t.contains(base),
                    "{}: {t:?} has base unit {base:?}",
                    sig.id
                );
            }
            // The table cells are drawn on the font-limited display, so the unit
            // line carries the sanitized label (`°F` -> `F`).
            let u_line = trend_units_line(&[view.clone()]).expect(&sig.id);
            assert!(
                u_line.contains(&crate::vitals_bus::display_safe(&label)),
                "{}",
                sig.id
            );
        }
        assert_eq!(converted, 21); // 17 mmHg (irrig_pressure 2026-12-06) + 3 C + 1 mg/dL
                                   // The base choice is the identity: no label noise, no table line.
        let id = DisplayUnits::new(u, UnitChoice::base());
        let abp = c.get("abp").unwrap();
        assert!(!id.view(abp).is_converted());
        assert_eq!(trend_units_line(&[id.view(abp)]), None);
    }

    #[test]
    fn alarm_text_exact_in_mmhg_and_kpa() {
        let (c, u) = setup();
        let abp = c.get("abp").unwrap();
        let base = DisplayUnits::new(u.clone(), UnitChoice::base()).view(abp);
        let kpa = DisplayUnits::new(u, UnitChoice::base().with("pressure", "kpa")).view(abp);
        // 60 mmHg < 65 mmHg  ==  8.0 kPa < 8.7 kPa.  The base text is the
        // pre-settings text byte for byte.
        assert_eq!(
            alarm_text("ABP MAP", 600, &base, vio()),
            "ABP MAP LOW 60 < 65"
        );
        assert_eq!(
            alarm_text("ABP MAP", 600, &kpa, vio()),
            "ABP MAP LOW 8.0 < 8.7 kPa"
        );
        assert_eq!(
            limit_note("ABP MAP", 600, &kpa, vio()),
            "ABP MAP 8.0 < 8.7 kPa"
        );
    }

    #[test]
    fn violation_is_unit_independent() {
        // The decision is made on canonical values and takes no view at all,
        // so a unit switch cannot move an alarm; only the text differs.
        let (c, u) = setup();
        let abp = c.get("abp").unwrap();
        let v = violation(&abp.limits, Some("map"), 600, None, None).expect("60 < 65");
        assert!(v.low && v.limit == 650);
        assert!(violation(&abp.limits, Some("map"), 650, None, None).is_none());
        assert!(violation(&abp.limits, Some("map"), 651, None, None).is_none());
        let kpa = DisplayUnits::new(u, UnitChoice::base().with("pressure", "kpa")).view(abp);
        // The displayed limit is the converted catalog limit, nothing else.
        assert_eq!(kpa.convert(v.limit), 87);
    }

    #[test]
    fn group_and_cell_formatters_convert() {
        let (c, u) = setup();
        let abp = c.get("abp").unwrap();
        let kpa =
            DisplayUnits::new(u.clone(), UnitChoice::base().with("pressure", "kpa")).view(abp);
        assert_eq!(
            group_text("bp", &[1200, 800, 930], &kpa),
            "16.0/10.7 (12.4)"
        );
        assert_eq!(fmt_view(1200, &kpa), "16.0");
        let f = DisplayUnits::new(u, UnitChoice::base().with("temperature", "f"))
            .view(c.get("temp_core").unwrap());
        assert_eq!(fmt_view(368, &f), "98.2");
        let row = trend_row_text("now", &[Some(368), None], &[f.clone(), f]);
        assert!(row.contains("98.2") && row.contains("---"), "{row:?}");
        assert_eq!(
            fmt_view(720, &UnitView::identity("bpm", 0)),
            "72",
            "identity view == fmt_x10"
        );
    }

    #[test]
    fn a_difference_scales_but_is_not_offset() {
        // A 1.0 C rise is a 1.8 F rise.  Converting the difference with the
        // absolute-value rule would add the +32 offset a second time.
        let (c, u) = setup();
        let f = DisplayUnits::new(u.clone(), UnitChoice::base().with("temperature", "f"))
            .view(c.get("temp_core").unwrap());
        assert_eq!(f.convert_delta(10), 18);
        assert_eq!(f.convert_delta(-10), -18);
        assert_eq!(f.convert(10), 338); // the absolute rule, for contrast
        let kpa = DisplayUnits::new(u, UnitChoice::base().with("pressure", "kpa"))
            .view(c.get("abp").unwrap());
        assert_eq!(kpa.convert_delta(100), kpa.convert(100)); // no offset to drop
        assert_eq!(UnitView::identity("bpm", 0).convert_delta(-37), -37);
    }

    #[test]
    fn table_head_adds_a_unit_line_only_when_something_is_converted() {
        let (c, u) = setup();
        let abp = c.get("abp").unwrap();
        let spo2 = c.get("spo2").unwrap();
        let none = DisplayUnits::new(u.clone(), UnitChoice::base());
        let kpa = DisplayUnits::new(u, UnitChoice::base().with("pressure", "kpa"));
        let labels = ["ABP", "SpO2"];
        assert_eq!(
            crate::vitals_bus::table_head(&labels, &[none.view(abp), none.view(spo2)]).len(),
            1
        );
        let two = crate::vitals_bus::table_head(&labels, &[kpa.view(abp), kpa.view(spo2)]);
        assert_eq!(two.len(), 2);
        assert!(two[1].contains("kPa"));
        // The unit sits in the converted column's cell, the %-column's is blank.
        assert_eq!(two[0].chars().count(), two[1].chars().count());
    }

    #[test]
    fn bed_tile_labels_a_converted_nibp() {
        let (c, u) = setup();
        let rd = |q, v| Reading {
            value: v,
            quality: q,
            origin: crate::vitals_bus::Origin::Sim,
            age_ms: 0,
        };
        let ok = |v| rd(Quality::Ok, v);
        let nibp = c.get("nibp").unwrap();
        let kpa =
            DisplayUnits::new(u.clone(), UnitChoice::base().with("pressure", "kpa")).view(nibp);
        let l = bed_tile_lines(1, ok(720), ok(980), (ok(0), [1200, 800, 930]), &kpa, None);
        assert!(l[1].contains("16.0/10.7 (12.4) kPa"), "{:?}", l[1]);
        let base = DisplayUnits::new(u, UnitChoice::base()).view(nibp);
        let l = bed_tile_lines(1, ok(720), ok(980), (ok(0), [1200, 800, 930]), &base, None);
        assert!(
            l[1].contains("NIBP 120/80 (93)") && !l[1].contains("mmHg"),
            "{:?}",
            l[1]
        );
    }

    #[test]
    fn record_text_is_self_describing_and_converted() {
        use crate::vitals_bus::{Bus, Origin};
        use crate::vitals_events::EventLog;
        use crate::vitals_trend::{record_text, Trend};
        let (c, u) = setup();
        let mut b = Bus::new(&c, 10);
        let mut t = Trend::new(&c);
        let temp = b.index("temp_core").unwrap();
        for k in 0..130u32 {
            let now = k * 5000;
            b.publish_numeric(temp, 368, Quality::Ok, Origin::Sim, now);
            t.sample(&b, &c, now);
        }
        let f = DisplayUnits::new(u.clone(), UnitChoice::base().with("temperature", "f"));
        let text = record_text(&c, &f, &t, &EventLog::new(), 60, 3, 650_000);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("NOT FOR PRIMARY MONITORING - SIMULATED - exported "));
        assert_eq!(
            lines[1],
            "units,pressure=mmHg,co2=mmHg,temperature=F,glucose=mg/dL"
        );
        let rows: Vec<&&str> = lines.iter().filter(|l| l.contains("98.2")).collect();
        assert_eq!(rows.len(), 3, "{text}");
        assert!(!text.contains("36.8"), "{text}");
        // Base units: the same data prints 36.8 and says C.
        let base = DisplayUnits::new(u, UnitChoice::base());
        let text = record_text(&c, &base, &t, &EventLog::new(), 60, 3, 650_000);
        assert!(text.contains("temperature=C") && text.contains("36.8") && !text.contains("98.2"));
    }

    #[test]
    fn units_line_names_every_quantity_in_its_current_unit() {
        let (_, u) = setup();
        let du = DisplayUnits::new(
            u.clone(),
            UnitChoice::base()
                .with("pressure", "kpa")
                .with("temperature", "f"),
        );
        assert_eq!(
            units_line(&du).as_deref(),
            Some("units,pressure=kPa,co2=mmHg,temperature=F,glucose=mg/dL")
        );
        assert_eq!(DisplayUnits::default().quantities().count(), 0);
        assert_eq!(units_line(&DisplayUnits::default()), None);
        let _ = SignalKind::Numeric;
    }
}

mod display_opts_tests {
    //! Settings Task 3 (2026-11-06): display options and the effective limit.
    use crate::medical_catalog::Catalog;
    use crate::medical_settings::{DisplayOpts, Schema, Settings};
    use crate::vitals_bus::{clinical_color, effective_wave_speed, merge_hi, merge_lo, violation};

    const SIGNALS: &[u8] = include_bytes!("../.agents/nexusai/medical/signals.json");
    const SCHEMA: &[u8] = include_bytes!("../.agents/nexusai/medical/settings_schema.json");

    fn exists(n: &str) -> bool {
        ["normal", "demo"].contains(&n)
    }

    fn opts(pairs: &[(&str, &str)]) -> DisplayOpts {
        let (c, sc) = (
            Catalog::parse(SIGNALS).unwrap(),
            Schema::parse(SCHEMA).unwrap(),
        );
        let mut s = Settings::new();
        for (k, v) in pairs {
            s.set(k, v, &sc, &c, &exists).unwrap();
        }
        DisplayOpts::from_settings(&s, &sc)
    }

    #[test]
    fn defaults_change_nothing() {
        let o = opts(&[]);
        assert_eq!(o, DisplayOpts::default());
        assert_eq!(o.ecg_speed_force_x100, None);
        assert_eq!(o.trend_window, "1h");
        assert!(!o.text_large && !o.high_contrast);
    }

    #[test]
    fn options_read_from_settings() {
        let o = opts(&[
            ("display.ecg_speed", "50"),
            ("display.trend_window", "8h"),
            ("display.text", "large"),
            ("display.contrast", "high"),
        ]);
        assert_eq!(o.ecg_speed_force_x100, Some(5000));
        assert_eq!(o.trend_window, "8h");
        assert!(o.text_large && o.high_contrast);
    }

    #[test]
    fn ecg_speed_applies_only_to_ecg_waves() {
        // Default: the document's own speed stands, ECG or not.
        assert_eq!(effective_wave_speed(2500, "ecg", None), 2500);
        assert_eq!(effective_wave_speed(5000, "ecg", None), 5000);
        // Forced 50: ECG waves only.
        assert_eq!(effective_wave_speed(2500, "ecg", Some(5000)), 5000);
        assert_eq!(effective_wave_speed(1250, "co2", Some(5000)), 1250);
        assert_eq!(effective_wave_speed(625, "resp", Some(5000)), 625);
    }

    #[test]
    fn trend_window_default_only_without_attr() {
        let o = opts(&[("display.trend_window", "8h")]);
        assert_eq!(o.window(None), "8h");
        assert_eq!(o.window(Some("15m")), "15m");
        assert_eq!(DisplayOpts::default().window(None), "1h");
    }

    #[test]
    fn med_color_high_contrast_distinct() {
        let lum = |c: u32| {
            let (r, g, b) = ((c >> 16) & 255, (c >> 8) & 255, c & 255);
            (299 * r + 587 * g + 114 * b) / 1000
        };
        let tokens = ["ecg", "spo2", "art", "pap", "cvp", "resp", "eeg"];
        let mut seen: Vec<u32> = Vec::new();
        for t in tokens {
            let c = clinical_color(t, true);
            assert!(lum(c) >= 128, "{t}: luminance {}", lum(c));
            assert!(!seen.contains(&c), "{t} collides");
            seen.push(c);
            // White is already full brightness; every other token must change,
            // and none may get dimmer.
            let normal = clinical_color(t, false);
            assert!(lum(c) >= lum(normal), "{t}: high is dimmer than normal");
            if t != "resp" {
                assert_ne!(c, normal, "{t}: high == normal");
            }
        }
        // Tokens that already share a colour keep sharing it.
        assert_eq!(clinical_color("pap", true), clinical_color("co2", true));
        assert_eq!(clinical_color("resp", true), clinical_color("temp", true));
        // Normal mode is the phase-1 palette, unchanged.
        assert_eq!(clinical_color("ecg", false), 0xFF00_E676);
        assert_eq!(clinical_color("nonsense", false), 0xFF9E_9E9E);
    }

    #[test]
    fn effective_limit_merge() {
        // Tighter wins; absent is neutral.
        assert_eq!(merge_lo(Some(91), Some(92)), Some(92));
        assert_eq!(merge_lo(Some(92), Some(91)), Some(92));
        assert_eq!(merge_lo(None, Some(92)), Some(92));
        assert_eq!(merge_lo(Some(92), None), Some(92));
        assert_eq!(merge_lo(None, None), None);
        assert_eq!(merge_hi(Some(110), Some(100)), Some(100));
        assert_eq!(merge_hi(None, Some(100)), Some(100));
        assert_eq!(merge_hi(Some(100), None), Some(100));
    }

    #[test]
    fn override_alarms_through_the_same_evaluation_path() {
        // spo2: catalog lo 90 (med) / 85 (high).  An operator lo of 92 makes
        // 91 alarm (at the lowest catalog tier's priority) and leaves the high
        // tier alone: 84 is still the HIGH alarm at 85.
        let c = Catalog::parse(SIGNALS).unwrap();
        let sig = c.get("spo2").unwrap();
        assert!(violation(&sig.limits, None, 910, None, None).is_none());
        let v = violation(&sig.limits, None, 910, Some(920), None).expect("91 < 92");
        assert!(v.low && v.limit == 920);
        let worst = violation(&sig.limits, None, 840, Some(920), None).expect("84");
        assert_eq!(worst.limit, 850);
        assert_eq!(worst.prio, crate::medical_catalog::Prio::High);
    }
}

mod config_cmd_tests {
    //! Settings Task 4 (2026-11-06): the `medical config` verb's pure parts.
    use crate::medical_settings::{config_error_detail, parse_config_args, ConfigCmd, SetError};

    #[test]
    fn config_command_parses() {
        assert_eq!(parse_config_args(""), ConfigCmd::Show);
        assert_eq!(parse_config_args("show"), ConfigCmd::Show);
        assert_eq!(parse_config_args("  show  "), ConfigCmd::Show);
        assert_eq!(
            parse_config_args("set units.pressure kpa"),
            ConfigCmd::Set {
                key: "units.pressure",
                value: "kpa"
            }
        );
        // Runs of blanks and tabs between tokens are fine.
        assert_eq!(
            parse_config_args("set \t limit.spo2.lo   92.5"),
            ConfigCmd::Set {
                key: "limit.spo2.lo",
                value: "92.5"
            }
        );
        assert_eq!(parse_config_args("reset"), ConfigCmd::Reset(None));
        assert_eq!(
            parse_config_args("reset display.text"),
            ConfigCmd::Reset(Some("display.text"))
        );
    }

    #[test]
    fn config_command_rejects_everything_else() {
        for bad in [
            "set",
            "set units.pressure",
            "set units.pressure kpa extra",
            "set a b c d",
            "reset a b",
            "show now",
            "frobnicate",
            "SET units.pressure kpa",
            "get units.pressure",
        ] {
            assert_eq!(parse_config_args(bad), ConfigCmd::Usage, "{bad:?}");
        }
    }

    #[test]
    fn every_refusal_has_a_plain_detail() {
        for e in [
            SetError::UnknownKey,
            SetError::BadValue,
            SetError::WouldWiden,
            SetError::UnknownSignal,
            SetError::NoLimit,
        ] {
            let d = config_error_detail(e.code());
            assert!(d.len() > 12 && !d.contains(e.code()), "{}: {d:?}", e.code());
        }
        assert!(config_error_detail("denied").contains("ModifyConfig"));
        assert!(config_error_detail("would-widen").contains("tightened"));
        // A storage fault code has no canned text: the caller prints the code.
        assert_eq!(config_error_detail("persist-failed"), "");
    }
}

mod settings_window_tests {
    //! Settings Task 5 (2026-11-06): the pure half of the settings window -
    //! how a submitted form becomes settings changes, and what the window
    //! starts with.
    use crate::medical_catalog::Catalog;
    use crate::medical_settings::{
        apply_all, form_changes, form_limit_key, parse_record, window_error, window_init_pairs,
        Schema, SetError, Settings,
    };

    const SIGNALS: &[u8] = include_bytes!("../.agents/nexusai/medical/signals.json");
    const SCHEMA: &[u8] = include_bytes!("../.agents/nexusai/medical/settings_schema.json");

    fn world() -> (Catalog, Schema) {
        (
            Catalog::parse(SIGNALS).unwrap(),
            Schema::parse(SCHEMA).unwrap(),
        )
    }
    fn exists(n: &str) -> bool {
        ["normal", "demo", "icu"].contains(&n)
    }
    fn rec(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn parse_record_reads_the_flat_form_object() {
        let r = parse_record(r#"{"units_pressure":"kpa","limit_value":"","note":"a\"b"}"#);
        assert_eq!(
            r,
            rec(&[
                ("units_pressure", "kpa"),
                ("limit_value", ""),
                ("note", "a\"b")
            ])
        );
        assert!(parse_record("not json").is_empty());
        assert!(parse_record("[1]").is_empty());
    }

    #[test]
    fn window_starts_from_the_current_settings() {
        // Every setting, defaults included: a `select` starts at its FIRST
        // option, which is not always the default (display.trend_window
        // defaults to 1h but lists 15m first), so a window that pre-set only
        // non-defaults would "change" those on an untouched Save (found in
        // QEMU, 2026-11-06).  Limits are edited one at a time, never pre-filled.
        let (c, sc) = world();
        let all = window_init_pairs(&Settings::new(), &sc);
        let get = |p: &[(String, String)], id: &str| {
            p.iter().find(|(k, _)| k == id).map(|(_, v)| v.clone())
        };
        assert_eq!(get(&all, "display_trend_window").as_deref(), Some("1h"));
        assert_eq!(get(&all, "units_pressure").as_deref(), Some("mmhg"));
        assert_eq!(get(&all, "sim_scenario").as_deref(), Some("normal"));
        assert_eq!(get(&all, "demo_scenario").as_deref(), Some(""));
        assert!(all.iter().all(|(k, _)| !k.starts_with("limit")));
        // A form made of exactly those values changes nothing.
        let untouched = form_changes(&all, &Settings::new(), &sc);
        assert!(untouched.is_empty(), "{untouched:?}");
        // With real settings the values follow them, and again nothing changes.
        let mut s = Settings::new();
        s.set("units.pressure", "kpa", &sc, &c, &exists).unwrap();
        s.set("display.trend_window", "8h", &sc, &c, &exists)
            .unwrap();
        s.set("demo.scenario", "icu", &sc, &c, &exists).unwrap();
        s.set("limit.spo2.lo", "92", &sc, &c, &exists).unwrap();
        let pairs = window_init_pairs(&s, &sc);
        assert_eq!(get(&pairs, "units_pressure").as_deref(), Some("kpa"));
        assert_eq!(get(&pairs, "display_trend_window").as_deref(), Some("8h"));
        assert_eq!(get(&pairs, "demo_scenario").as_deref(), Some("icu"));
        assert!(form_changes(&pairs, &s, &sc).is_empty());
    }

    #[test]
    fn form_changes_only_what_differs_from_the_current_settings() {
        let (c, sc) = world();
        let mut s = Settings::new();
        s.set("units.pressure", "kpa", &sc, &c, &exists).unwrap();
        // An untouched form (every widget at the current value) changes nothing.
        let same = rec(&[
            ("units_pressure", "kpa"),
            ("units_temperature", "c"),
            ("display_text", "normal"),
            ("sim_scenario", "normal"),
            ("demo_scenario", ""),
            ("limit_signal", ""),
            ("limit_bound", "lo"),
            ("limit_value", ""),
        ]);
        assert_eq!(form_changes(&same, &s, &sc), Vec::<(String, String)>::new());
        // One real change, an empty sim.scenario ignored, demo.scenario cleared.
        s.set("demo.scenario", "icu", &sc, &c, &exists).unwrap();
        let edit = rec(&[
            ("units_temperature", "f"),
            ("sim_scenario", ""),
            ("demo_scenario", ""),
        ]);
        assert_eq!(
            form_changes(&edit, &s, &sc),
            rec(&[("units.temperature", "f"), ("demo.scenario", "")])
        );
    }

    #[test]
    fn form_assembles_the_limit_key_from_signal_bound_and_value() {
        let (_, sc) = world();
        let s = Settings::new();
        let f = rec(&[
            ("limit_signal", " nibp.map "),
            ("limit_bound", "hi"),
            ("limit_value", " 105 "),
        ]);
        assert_eq!(
            form_changes(&f, &s, &sc),
            rec(&[("limit.nibp.map.hi", "105")])
        );
        assert_eq!(form_limit_key(&f).as_deref(), Some("limit.nibp.map.hi"));
        // A value with no signal, or a signal with no value, is not a change.
        let no_sig = rec(&[("limit_signal", ""), ("limit_value", "92")]);
        assert!(form_changes(&no_sig, &s, &sc).is_empty());
        let no_val = rec(&[("limit_signal", "spo2"), ("limit_value", "")]);
        assert!(form_changes(&no_val, &s, &sc).is_empty());
        // Reset targets the chosen signal's key (bound defaults to lo).
        assert_eq!(
            form_limit_key(&rec(&[("limit_signal", "spo2")])).as_deref(),
            Some("limit.spo2.lo")
        );
        assert_eq!(form_limit_key(&rec(&[("limit_signal", "")])), None);
    }

    #[test]
    fn medconfig_reject_leaves_window_and_file() {
        // Review Focus 4: a Save with one bad key applies NOTHING and the
        // settings (hence the file text) are exactly as before.
        let (c, sc) = world();
        let mut s = Settings::new();
        s.set("units.pressure", "kpa", &sc, &c, &exists).unwrap();
        let before = s.render_conf();
        let bad = rec(&[
            ("units.temperature", "f"),
            ("limit.spo2.lo", "70"),
            ("display.text", "large"),
        ]);
        let e = apply_all(&s, &bad, &sc, &c, &exists).unwrap_err();
        assert_eq!(e, ("limit.spo2.lo".to_string(), SetError::WouldWiden));
        assert_eq!(s.render_conf(), before, "the input must not be mutated");
        // The same form without the bad key applies all of it.
        let good = rec(&[("units.temperature", "f"), ("display.text", "large")]);
        let next = apply_all(&s, &good, &sc, &c, &exists).unwrap();
        assert_eq!(next.get("units.temperature", &sc), "f");
        assert_eq!(next.get("display.text", &sc), "large");
        assert_eq!(next.get("units.pressure", &sc), "kpa");
    }

    #[test]
    fn window_status_always_fits_a_label() {
        // `App::set` refuses text over 64 bytes or with control characters.
        for code in [
            "would-widen",
            "unknown-key",
            "bad-value",
            "unknown-signal",
            "no-limit",
            "denied",
            "persist-failed",
        ] {
            for key in ["limit.nibp.map.lo", "units.pressure", "x"] {
                let m = window_error(key, code);
                assert!(
                    m.len() <= 64 && m.is_ascii() && !m.chars().any(char::is_control),
                    "{m:?}"
                );
                assert!(m.contains(code), "{m:?}");
            }
        }
    }
}

mod settings_preset_tests {
    //! Settings Task 5: the settings window is data; these keep it honest
    //! against the schema it edits and against the screen it must fit.
    use crate::medical_settings::{widget_id, KeyKind, Schema};
    use crate::ui_layout;
    use crate::ui_markup::{parse, Handler, Kind};

    const NXUI: &str = include_str!("../.agents/nexusai/medical/presets/medical_settings.nxui");
    const MANIFEST: &str = include_str!("../.agents/nexusai/medical/presets/medical_settings.json");
    const SCHEMA: &[u8] = include_bytes!("../.agents/nexusai/medical/settings_schema.json");

    #[test]
    fn settings_window_widgets_match_the_schema() {
        let doc = parse(NXUI).expect("the settings window parses");
        let sc = Schema::parse(SCHEMA).unwrap();
        let find = |id: &str| doc.nodes.iter().find(|n| n.id == id);
        for spec in sc.keys() {
            if spec.kind == KeyKind::Limit {
                continue;
            }
            let id = widget_id(&spec.key);
            let n = find(&id).unwrap_or_else(|| panic!("no widget #{id} for {}", spec.key));
            match spec.kind {
                KeyKind::Enum => {
                    assert_eq!(n.kind, Kind::Select, "{id}");
                    let opts: Vec<&str> = n.attr("options").unwrap().split(',').collect();
                    let want: Vec<&str> = spec.values.iter().map(String::as_str).collect();
                    assert_eq!(
                        opts, want,
                        "{id}: options must be the schema's values, in order"
                    );
                }
                _ => assert_eq!(n.kind, Kind::Input, "{id}"),
            }
        }
        // The limit editor and the status line.
        assert_eq!(find("limit_signal").unwrap().kind, Kind::Input);
        assert_eq!(find("limit_value").unwrap().kind, Kind::Input);
        let b = find("limit_bound").unwrap();
        assert_eq!((b.kind, b.attr("options")), (Kind::Select, Some("lo,hi")));
        assert_eq!(find("status").unwrap().kind, Kind::Label);
        // Every widget the window has is accounted for (no orphan setting widget).
        let known = ["limit_signal", "limit_bound", "limit_value", "status"];
        for n in doc
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, Kind::Select | Kind::Input))
        {
            let ok = known.contains(&n.id.as_str())
                || sc.keys().iter().any(|k| widget_id(&k.key) == n.id);
            assert!(ok, "orphan widget #{}", n.id);
        }
    }

    #[test]
    fn settings_window_buttons_and_fit() {
        let doc = parse(NXUI).unwrap();
        let handlers: Vec<Option<Handler<'_>>> = doc
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.kind == Kind::Button)
            .map(|(i, _)| doc.handler(i))
            .collect();
        assert_eq!(
            handlers,
            vec![
                Some(Handler::MedConfig),
                Some(Handler::MedReset),
                Some(Handler::Quit)
            ]
        );
        // It is a plain app: no monitoring widget, hence no footer band.
        assert!(!ui_layout::has_monitoring(&doc));
        let l = ui_layout::layout(
            &doc,
            1280,
            720,
            ui_layout::Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        assert!(
            !l.overflow,
            "the settings window must fit 1280x720: {:?}",
            l.rects
        );
        // The label text the engine overwrites must fit what `App::set` allows.
        assert!(
            doc.nodes
                .iter()
                .find(|n| n.id == "status")
                .unwrap()
                .text
                .len()
                <= 64
        );
    }

    #[test]
    fn settings_family_is_not_routable_from_words() {
        let m: crate::json_lite::Value = crate::json_lite::parse(MANIFEST).unwrap();
        let fam = m
            .get("family")
            .and_then(crate::json_lite::Value::as_str)
            .unwrap();
        assert_eq!(fam, "settings");
        assert!(!crate::medical_route::routable_family(fam));
        assert!(!crate::medical_route::routable_family("form"));
        assert!(crate::medical_route::routable_family("monitoring"));
        assert!(crate::medical_route::routable_family("ultrasound"));
    }
}

mod scenario_setting_tests {
    //! Settings final-review fix (2026-11-06): `sim.scenario` / `demo.scenario`
    //! were stored but never read.  The decision is a pure function.
    use crate::medical_settings::{demo_scenario_choice, sim_scenario_choice};

    #[test]
    fn sim_start_without_name_uses_the_setting() {
        assert_eq!(sim_scenario_choice("", "icu_night"), "icu_night");
        assert_eq!(sim_scenario_choice("normal", "icu_night"), "normal");
    }

    #[test]
    fn demo_setting_overrides_manifest_only_when_non_empty() {
        assert_eq!(demo_scenario_choice("", "demo"), "demo");
        assert_eq!(demo_scenario_choice("hypotension", "demo"), "hypotension");
    }
}

mod settings_window_trust_tests {
    //! Final review fix (2026-11-06, Important 3): the settings window runs
    //! with its opener's authority, so only the seeded preset, unedited, may be
    //! one.  A user preset (writable under /var) or an AI edit may not.
    use crate::medical_settings::settings_window_allowed;

    #[test]
    fn only_the_unedited_seeded_preset_may_be_a_settings_window() {
        assert!(settings_window_allowed(
            "/etc/agentic/medical/presets",
            false
        ));
        assert!(!settings_window_allowed("/var/medical/presets", false));
        assert!(!settings_window_allowed(
            "/etc/agentic/medical/presets",
            true
        ));
        assert!(!settings_window_allowed(
            "/etc/agentic/medical/presets/",
            false
        ));
        assert!(!settings_window_allowed("", false));
    }
}

mod settings_audit_detail_tests {
    //! Final review fix (2026-11-06, Important 4): a form Save audits every key
    //! with `old->new`, and a refusal names the refused key.
    use crate::medical_catalog::Catalog;
    use crate::medical_settings::{audit_detail, audit_target, Schema, Settings};

    const SIGNALS: &[u8] = include_bytes!("../.agents/nexusai/medical/signals.json");
    const SCHEMA: &[u8] = include_bytes!("../.agents/nexusai/medical/settings_schema.json");

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, x)| (k.to_string(), x.to_string()))
            .collect()
    }

    #[test]
    fn form_detail_has_old_and_new_per_key() {
        let cat = Catalog::parse(SIGNALS).unwrap();
        let schema = Schema::parse(SCHEMA).unwrap();
        let mut s = Settings::default();
        s.set("units.pressure", "kpa", &schema, &cat, &|_| true)
            .unwrap();
        let p = pairs(&[("units.pressure", "mmhg"), ("display.text", "large")]);
        assert_eq!(
            audit_detail(&p, &s, &schema),
            "units.pressure:kpa->mmhg,display.text:normal->large"
        );
        assert_eq!(audit_target(&p), "units.pressure,display.text");
    }

    #[test]
    fn target_is_bounded() {
        let many: Vec<(String, String)> = (0..40)
            .map(|i| (format!("limit.some_signal_{i}.lo"), "1".to_string()))
            .collect();
        assert!(audit_target(&many).len() <= 120);
    }
}

mod signoff_tests {
    //! Clinical sign-off (2026-11-06): a limit may stop being a placeholder
    //! only under a well-formed, named sign-off record; everything else still
    //! fails closed (IEC 62304 / ISO 14971: no unreviewed alarm limit may look
    //! authoritative).
    use crate::medical_catalog::Catalog;

    const SO: &str = r#","signoff":{"signer":"A B, MD","date":"2026-11-06","scope":"alarm limits and required readings"}"#;

    fn doc(placeholder: &str, signoff: &str) -> String {
        format!(
            r#"{{"version":1{signoff},"signals":[{{"id":"hr","kind":"numeric","unit":"bpm","label":"HR","color":"ecg","placeholder":{placeholder}}}]}}"#
        )
    }
    fn code(j: &str) -> &'static str {
        Catalog::parse(j.as_bytes())
            .err()
            .expect("expected an error")
            .code
    }

    #[test]
    fn signed_catalog_accepts_non_placeholder() {
        let c = Catalog::parse(doc("false", SO).as_bytes()).unwrap();
        assert!(!c.get("hr").unwrap().placeholder);
        assert_eq!(c.signoff.unwrap().signer, "A B, MD");
    }

    #[test]
    fn unsigned_catalog_still_requires_placeholder_true() {
        assert_eq!(code(&doc("false", "")), "unsigned-limits");
        assert!(Catalog::parse(doc("true", "").as_bytes())
            .unwrap()
            .signoff
            .is_none());
    }

    #[test]
    fn placeholder_true_stays_valid_under_a_signoff() {
        // A signal added later and not yet reviewed can stay a placeholder.
        assert!(Catalog::parse(doc("true", SO).as_bytes()).is_ok());
    }

    #[test]
    fn malformed_signoff_is_rejected() {
        for bad in [
            r#","signoff":{"signer":"","date":"2026-11-06","scope":"x"}"#,
            r#","signoff":{"signer":"A","date":"6 Nov","scope":"x"}"#,
            r#","signoff":{"signer":"A","date":"2026-11-06","scope":""}"#,
            r#","signoff":{"signer":"A","date":"2026-11-06"}"#,
            r#","signoff":{"signer":"A","date":"2026-11-06","scope":"x","extra":1}"#,
            r#","signoff":"yes""#,
        ] {
            assert_eq!(code(&doc("false", bad)), "bad-signoff", "{bad}");
        }
    }
}

mod agent_access_tests {
    //! Agent wiring (2026-11-06): what a delegated (agent-origin) command may
    //! do with the medical verbs.  Settings stay human-only: an alarm limit or
    //! a unit changed by an AI is a clinical-safety action nobody signed off.
    use crate::medical_route::{agent_access, AgentAccess as A};

    #[test]
    fn reads_are_advisory() {
        assert_eq!(agent_access("vitals", ""), A::Advisory);
        assert_eq!(agent_access("vitals", "status"), A::Advisory);
        assert_eq!(agent_access("vitals", "show hr"), A::Advisory);
        assert_eq!(agent_access("monitor", "list"), A::Advisory);
        assert_eq!(agent_access("medical", "status"), A::Advisory);
        assert_eq!(agent_access("medical", ""), A::Advisory);
        assert_eq!(agent_access("medical", "config show"), A::Advisory);
        assert_eq!(agent_access("medical", "config"), A::Advisory);
    }

    #[test]
    fn display_and_record_actions_are_staged() {
        assert_eq!(agent_access("vitals", "sim start normal bed=2"), A::Staged);
        assert_eq!(agent_access("vitals", "sim stop"), A::Staged);
        assert_eq!(agent_access("vitals", "event bolus"), A::Staged);
        assert_eq!(agent_access("vitals", "export case01"), A::Staged);
        assert_eq!(agent_access("monitor", "anesthesia_or add cvp"), A::Staged);
        assert_eq!(agent_access("monitor", "pacu demo"), A::Staged);
        assert_eq!(agent_access("monitor", "last"), A::Staged);
        assert_eq!(agent_access("monitor", "save my_screen"), A::Staged);
    }

    #[test]
    fn settings_changes_and_the_settings_window_are_never_for_agents() {
        for (v, a) in [
            ("medical", "config set units.pressure kpa"),
            ("medical", "config set limit.hr.hi 110"),
            ("medical", "config reset"),
            ("medical", "config reset limit.hr.hi"),
            ("medical", "CONFIG SET units.co2 kpa"),
            ("monitor", "settings"),
            ("monitor", "medical_settings"),
        ] {
            assert_eq!(agent_access(v, a), A::Never, "{v} {a}");
        }
    }

    /// 2026-12-24: who may use patient records is an Admin's decision, also
    /// about the agent itself.
    #[test]
    fn agent_never_reaches_medical_app() {
        for a in [
            "app",
            "app list",
            "APP allow agent ask server=x",
            "app reset",
        ] {
            assert_eq!(agent_access("medical", a), A::Never, "{a}");
        }
    }

    /// 2026-12-24: the agent's own two forms, which its approval opens; the
    /// second changes something outside the device and keeps the full tier of
    /// a command nobody classified.
    #[test]
    fn the_agents_own_medical_forms() {
        assert_eq!(agent_access("medical", "ask x patient=1"), A::Staged);
        assert_eq!(
            agent_access("medical", "send prepare patient=1"),
            A::Unclassified
        );
        assert_eq!(agent_access("medical", "send prepared"), A::Never);
    }

    /// 2026-12-23: a result reaches a patient's record only by a clinician.
    #[test]
    fn agent_never_reaches_medical_send() {
        for a in [
            "send",
            "send status",
            "send list",
            "send help",
            "send on",
            "SEND Results ehr patient=1",
            "send retry 1",
            "send discard 1",
            "send test ehr",
            "send add hl7 ehr h:1",
            "send device 0011 x",
            "send frobnicate",
        ] {
            assert_eq!(agent_access("medical", a), A::Never, "{a}");
        }
    }

    #[test]
    fn device_protocols_are_readable_as_status_only() {
        for p in ["fhir", "hl7", "dicom", "ieee11073", "ieee"] {
            assert_eq!(agent_access("medical", p), A::Advisory, "{p}");
            assert_eq!(agent_access("medical", &format!("{p} status")), A::Advisory);
        }
        assert_eq!(agent_access("medstream", "status"), A::Advisory);
        assert_eq!(agent_access("vitals", "source list"), A::Advisory);
        // Received patient data, peers and switches never read as status.
        for (v, a) in [
            ("medical", "hl7 census"),
            ("medical", "hl7 orders"),
            ("medical", "hl7 results 5"),
            ("medical", "hl7 clear"),
            ("medical", "hl7 sample"),
            ("medical", "ieee11073 measurements"),
            ("medical", "ieee measurements clear"),
            ("medical", "ieee11073 connect host"),
            ("medical", "dicom ping host"),
            ("medical", "fhir ping https://host"),
            ("medical", "fhir observe"),
            ("medstream", "enable fhir"),
            ("medstream", "disable mllp"),
            ("medstream", "agent allow"),
            ("vitals", "source add"),
            ("vitals", "source confirm"),
            ("vitals", "source remove"),
            ("vitals", "source watch on"),
            ("vitals", "source"),
        ] {
            assert_eq!(agent_access(v, a), A::Unclassified, "{v} {a}");
        }
    }

    #[test]
    fn unknown_forms_fall_through_to_the_runtime_default() {
        assert_eq!(agent_access("vitals", "frobnicate"), A::Unclassified);
        assert_eq!(agent_access("medical", "dicom send"), A::Unclassified);
        assert_eq!(agent_access("ls", ""), A::Unclassified);
    }
}

mod monitor_surface_tests {
    //! Board request 2026-11-06: a monitoring screen is drawn on black, whatever
    //! the desktop theme.  The text colours are held to WCAG 2.x contrast
    //! ratios (the only quantitative standard for this; IEC 60601-1-8 fixes
    //! alarm colours and timing, not the background).
    use crate::vitals_bus::{monitor_surface_color, SurfaceRole};

    fn lum(c: u32) -> f64 {
        let f = |v: u32| {
            let s = f64::from(v) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f((c >> 16) & 255) + 0.7152 * f((c >> 8) & 255) + 0.0722 * f(c & 255)
    }
    fn ratio(a: u32, b: u32) -> f64 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn window_background_is_pure_black() {
        assert_eq!(monitor_surface_color(SurfaceRole::WindowBg), 0xFF00_0000);
    }

    #[test]
    fn text_roles_meet_wcag_aaa_on_black_and_hint_on_the_panel() {
        let bg = monitor_surface_color(SurfaceRole::WindowBg);
        let panel = monitor_surface_color(SurfaceRole::InputBg);
        for r in [SurfaceRole::Text, SurfaceRole::Hint, SurfaceRole::Accent] {
            let c = monitor_surface_color(r);
            assert!(ratio(c, bg) >= 7.0, "{r:?}: {:.2}", ratio(c, bg));
        }
        assert!(ratio(monitor_surface_color(SurfaceRole::Text), panel) >= 7.0);
        assert!(ratio(monitor_surface_color(SurfaceRole::Hint), panel) >= 4.5);
        // The panel is visibly separate from the black window.
        assert!(ratio(panel, bg) > 1.05);
    }

    #[test]
    fn the_clinical_tokens_stay_readable_on_black() {
        // Normal-contrast colours of every catalog colour token on black.
        let bg = monitor_surface_color(SurfaceRole::WindowBg);
        for tok in [
            "ecg", "spo2", "art", "pap", "cvp", "co2", "resp", "temp", "eeg",
        ] {
            let c = crate::vitals_bus::clinical_color(tok, false);
            assert!(ratio(c, bg) >= 4.5, "{tok}: {:.2}", ratio(c, bg));
        }
    }
}

// Screen fill (2026-11-07): `monitor anesthesia_or demo` used to leave the
// bottom of a taller screen empty because every widget has a fixed height.
mod fill_screen_tests {
    use super::{ui_layout, ui_markup};

    fn lay(preset: &str, w: i32, h: i32) -> (ui_markup::Doc, ui_layout::Layout) {
        let path = format!(
            "{}/.agents/nexusai/medical/presets/{preset}.nxui",
            env!("CARGO_MANIFEST_DIR")
        );
        let doc = ui_markup::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
        let l = ui_layout::layout_filled(
            &doc,
            w,
            h,
            ui_layout::Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        (doc, l)
    }

    fn bottom(doc: &ui_markup::Doc, l: &ui_layout::Layout, skip_root: bool) -> i32 {
        doc.nodes
            .iter()
            .zip(&l.rects)
            .skip(usize::from(skip_root))
            .map(|(_, r)| r.y + r.h)
            .max()
            .unwrap()
    }

    #[test]
    fn anesthesia_or_fills_the_height_above_the_footer() {
        for (w, h) in [(1280, 800), (1920, 1080), (1366, 768)] {
            let (doc, l) = lay("anesthesia_or", w, h);
            assert!(!l.overflow, "{w}x{h}");
            let want = h - ui_layout::FOOTER_H - ui_layout::PAD;
            let got = bottom(&doc, &l, true);
            assert!(
                (want - got).abs() <= 1,
                "{w}x{h}: ends at {got}, want {want}"
            );
        }
    }

    #[test]
    fn vitals_grid_and_waves_end_together_and_nothing_overlaps() {
        let (doc, l) = lay("anesthesia_or", 1920, 1080);
        let mut ends = Vec::new();
        for (n, r) in doc.nodes.iter().zip(&l.rects) {
            if matches!(n.kind, ui_markup::Kind::Col | ui_markup::Kind::Grid) {
                ends.push(r.y + r.h);
            }
        }
        assert_eq!(ends.len(), 2);
        assert!((ends[0] - ends[1]).abs() <= 1, "{ends:?}");
        let leaves: Vec<_> = doc
            .nodes
            .iter()
            .zip(&l.rects)
            .filter(|(n, _)| !n.kind.is_container())
            .map(|(_, r)| *r)
            .collect();
        for (i, a) in leaves.iter().enumerate() {
            for b in &leaves[i + 1..] {
                let apart =
                    a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
                assert!(apart, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn waves_share_the_extra_equally_and_the_alarm_bar_keeps_its_height() {
        let (doc, l) = lay("anesthesia_or", 1920, 1080);
        let hs = |k| -> Vec<i32> {
            doc.nodes
                .iter()
                .zip(&l.rects)
                .filter(|(n, _)| n.kind == k)
                .map(|(_, r)| r.h)
                .collect()
        };
        let waves = hs(ui_markup::Kind::Wave);
        assert_eq!(waves.len(), 5);
        assert!(waves.iter().all(|&h| h > 108), "{waves:?}");
        let (min, max) = (waves.iter().min().unwrap(), waves.iter().max().unwrap());
        assert!(max - min <= waves.len() as i32, "{waves:?}");
        assert_eq!(hs(ui_markup::Kind::AlarmBar), vec![40]);
    }

    #[test]
    fn a_screen_with_no_spare_height_is_unchanged() {
        let (doc, l) = lay("anesthesia_or", 1280, 720);
        assert!(!l.overflow);
        let natural = ui_layout::layout(
            &doc,
            1280,
            720,
            ui_layout::Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        assert_eq!(natural.rects, l.rects);
        assert!(bottom(&doc, &l, true) <= 720 - ui_layout::FOOTER_H);
    }
}

mod tile_text_scale_tests {
    use super::vitals_bus::{value_scales, value_scales_for};

    #[test]
    fn default_tiles_keep_their_scales() {
        assert_eq!(value_scales_for(false, 120), value_scales(false));
        assert_eq!(value_scales_for(true, 180), value_scales(true));
        // A tile smaller than the default never shrinks the list.
        assert_eq!(value_scales_for(false, 90), value_scales(false));
    }

    #[test]
    fn a_taller_tile_gets_proportionally_larger_text() {
        assert_eq!(value_scales_for(false, 204), vec![5, 4, 3, 2, 1]);
        assert_eq!(value_scales_for(false, 240)[0], 6);
        assert_eq!(value_scales_for(true, 270)[0], 7);
        assert_eq!(value_scales_for(false, 4000)[0], 8, "capped at 8");
    }
}

// ── Endoscopy demos (2026-11-07) ───────────────────────────────────────────

mod endo_demo_tests {
    use super::*;
    use endo_demo::{render, Style, H, LOOP_FRAMES, W};

    const ALL_STYLES: [Style; 7] = [
        Style::Gi,
        Style::Uro,
        Style::Gastro,
        Style::Colon,
        Style::Cysto,
        Style::Turbt,
        Style::Turp,
    ];

    /// Tests speak script ticks (0.2 s); a real frame is half a tick.
    fn findings(style: Style, n: u32) -> [Option<endo_demo::Finding>; endo_demo::MAX_FINDINGS] {
        endo_demo::findings(style, n * 2)
    }

    fn frame(style: Style, n: u32) -> Vec<u8> {
        let mut b = vec![0u8; W * H];
        render(&mut b, style, n * 2, 41);
        b
    }

    fn mean(b: &[u8], cx: i32, cy: i32, r: i32) -> i32 {
        let (mut s, mut c) = (0i64, 0i64);
        for y in (cy - r)..=(cy + r) {
            for x in (cx - r)..=(cx + r) {
                if (x - cx).pow(2) + (y - cy).pow(2) <= r * r
                    && (0..W as i32).contains(&x)
                    && (0..H as i32).contains(&y)
                {
                    s += i64::from(b[y as usize * W + x as usize]);
                    c += 1;
                }
            }
        }
        (s / c.max(1)) as i32
    }

    #[test]
    fn render_is_deterministic_and_round() {
        for st in ALL_STYLES {
            let a = frame(st, 123);
            assert_eq!(a, frame(st, 123), "same inputs, same frame");
            assert_ne!(a, frame(st, 124), "video moves");
            assert_eq!(a[0], 0, "corner is outside the circular field");
            assert!(mean(&a, 160, 120, 20) > 20, "centre of the field is lit");
        }
    }

    #[test]
    fn findings_follow_the_script_and_wrap() {
        let gi = |n| findings(Style::Gi, n);
        assert!(gi(10).iter().all(Option::is_none));
        let p = gi(150)[0].expect("polyp at 15 s");
        assert_eq!(p.label, "Polyp");
        assert!(
            gi(110)[0].unwrap().conf < gi(220)[0].unwrap().conf,
            "confidence ramps"
        );
        assert!(
            gi(110)[0].unwrap().r < gi(220)[0].unwrap().r,
            "grows as approached"
        );
        assert_eq!(gi(150), gi(150 + LOOP_FRAMES / 2), "loops");
        assert_eq!(gi(360)[1].unwrap().label, "Erosion");
        let uro = |n| findings(Style::Uro, n);
        assert_eq!(uro(60)[0].unwrap().label, "Ureteric orifice");
        assert_eq!(uro(250)[0].unwrap().label, "Papillary lesion");
        assert_eq!(uro(450)[0].unwrap().label, "Calculus");
        assert!(uro(5).iter().all(Option::is_none));
    }

    /// The five procedure screens each run their own script (2026-11-07).
    #[test]
    fn procedure_scripts_name_the_expected_findings_and_stages() {
        let stage = |st: Style, n: u32| endo_demo::stage(st, n * 2);
        let l = |st, n| findings(st, n)[0].map(|f| f.label);
        assert_eq!(l(Style::Gastro, 200), Some("Gastric ulcer"));
        assert_eq!(l(Style::Gastro, 300), Some("Polyp"));
        assert_eq!(stage(Style::Gastro, 5), "Oesophagus");
        assert_eq!(stage(Style::Gastro, 480), "Duodenum");
        assert_eq!(l(Style::Colon, 100), Some("Diverticulum"));
        assert_eq!(l(Style::Colon, 280), Some("Polyp"));
        assert_eq!(stage(Style::Colon, 480), "Caecum");
        assert_eq!(l(Style::Cysto, 60), Some("Ureteric orifice"));
        assert_eq!(l(Style::Cysto, 260), Some("Papillary tumour"));
        assert_eq!(stage(Style::Cysto, 5), "Urethra");
        // TURBT: the tumour shrinks while the loop resects it, then a bed.
        let r = |n| findings(Style::Turbt, n)[0].unwrap().r;
        assert!(r(120) > r(240), "tumour shrinks under the loop");
        assert_eq!(l(Style::Turbt, 300), Some("Resection bed"));
        assert_eq!(stage(Style::Turbt, 200), "Resecting");
        // TURP: two lateral lobes, then the landmark, then the bed.
        let lobes = findings(Style::Turp, 150);
        assert!(lobes[0].unwrap().cx < 160 && lobes[1].unwrap().cx > 160);
        assert_eq!(l(Style::Turp, 250), Some("Verumontanum"));
        assert_eq!(l(Style::Turp, 400), Some("Resection bed"));
        assert_eq!(stage(Style::Turp, 400), "Resecting");
        // The loop is drawn only while resecting.
        let with = frame(Style::Turbt, 200);
        assert!(with.iter().filter(|&&p| p == 250).count() > 20, "loop wire");
        assert_eq!(
            frame(Style::Turbt, 20)
                .iter()
                .filter(|&&p| p == 250)
                .count(),
            0
        );
    }

    /// Each palette selects its procedure for the overlay.
    #[test]
    fn every_non_gray_palette_names_a_style() {
        use endo_demo::Palette as P;
        assert_eq!(P::Gray.style(), None);
        for (p, st) in [
            (P::Gi, Style::Gi),
            (P::Uro, Style::Uro),
            (P::Gastro, Style::Gastro),
            (P::Colon, Style::Colon),
            (P::Cysto, Style::Cysto),
            (P::Turbt, Style::Turbt),
            (P::Turp, Style::Turp),
        ] {
            assert_eq!(p.style(), Some(st));
        }
    }

    /// The overlay box and the picture must agree: the lesion the finding
    /// names is where the pixels are different from the tissue around it.
    #[test]
    fn overlay_sits_on_the_drawn_lesion() {
        let b = frame(Style::Gi, 200);
        let f = findings(Style::Gi, 200)[0].unwrap();
        let inside = mean(&b, f.cx, f.cy, f.r / 2);
        let ring: i32 = [
            (f.r + 10, 0),
            (-(f.r + 10), 0),
            (0, f.r + 10),
            (0, -(f.r + 10)),
        ]
        .iter()
        .map(|(dx, dy)| mean(&b, f.cx + dx, f.cy + dy, 4))
        .sum::<i32>()
            / 4;
        assert!(
            inside > ring + 25,
            "polyp brighter than wall: {inside} vs {ring}"
        );

        let b = frame(Style::Uro, 450);
        let f = findings(Style::Uro, 450)[0].unwrap();
        assert!(mean(&b, f.cx, f.cy, 4) > 200, "calculus is hard bright");
        let b = frame(Style::Uro, 60);
        let f = findings(Style::Uro, 60)[0].unwrap();
        let slit = mean(&b, f.cx, f.cy, 2);
        let wall = mean(&b, f.cx + 3 * f.r, f.cy, 4);
        assert!(slit + 40 < wall, "orifice slit is dark: {slit} vs {wall}");
    }

    #[test]
    fn palettes_are_colour_and_monotonic() {
        use endo_demo::{colorize, Palette};
        let ch = |c: u32| ((c >> 16) & 255, (c >> 8) & 255, c & 255);
        for p in [Palette::Gi, Palette::Uro] {
            let (r, g, b) = ch(colorize(p, 200));
            assert!(r != g || g != b, "{p:?} is not gray");
            let (r0, ..) = ch(colorize(p, 20));
            assert!(r0 < r, "{p:?} brightens with luminance");
        }
        let (r, g, b) = ch(colorize(Palette::Gi, 180));
        assert!(r > g && g > b, "mucosa is red-dominant");
        let (r, g, b) = ch(colorize(Palette::Gray, 77));
        assert!(r == g && g == b);
    }

    #[test]
    fn scope_scenarios_publish_320x240_video_with_events() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        for (name, json) in [
            (
                "endoscopy_gi",
                &include_bytes!("../.agents/nexusai/medical/scenarios/endoscopy_gi.json")[..],
            ),
            (
                "uro_endoscopy",
                &include_bytes!("../.agents/nexusai/medical/scenarios/uro_endoscopy.json")[..],
            ),
            (
                "gastroscopy",
                &include_bytes!("../.agents/nexusai/medical/scenarios/gastroscopy.json")[..],
            ),
            (
                "colonoscopy",
                &include_bytes!("../.agents/nexusai/medical/scenarios/colonoscopy.json")[..],
            ),
            (
                "urethrocystoscopy",
                &include_bytes!("../.agents/nexusai/medical/scenarios/urethrocystoscopy.json")[..],
            ),
            (
                "turbt",
                &include_bytes!("../.agents/nexusai/medical/scenarios/turbt.json")[..],
            ),
            (
                "turp",
                &include_bytes!("../.agents/nexusai/medical/scenarios/turp.json")[..],
            ),
        ] {
            let sc = Scenario::parse(json).unwrap_or_else(|e| panic!("{name}: {}", e.detail));
            let mut bus = Bus::new(&cat, 10);
            let mut sim = Sim::new(sc, &cat, 0).unwrap();
            sim.advance(&mut bus, &cat, 150);
            let i = bus.index("scope").unwrap();
            let (f, q) = bus.frame(i, 150).expect("a frame");
            assert_eq!(q, Quality::Ok);
            assert_eq!((f.w as usize, f.h as usize), (W, H), "{name}");
            let seq1 = f.seq;
            // One frame per advance by design: tick at the GUI rate.
            for t in (200..=1150).step_by(50) {
                sim.advance(&mut bus, &cat, t);
            }
            let (f2, _) = bus.frame(i, 1150).unwrap();
            let got = f2.seq - seq1;
            assert!(
                (8..=11).contains(&got),
                "{name}: ~10 fps over 1 s, got {got}"
            );
        }
    }

    /// frame_no = seq - 1 is the contract the engine overlay relies on.
    #[test]
    fn first_published_frame_has_seq_one_and_is_frame_zero() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let sc = Scenario::parse(include_bytes!(
            "../.agents/nexusai/medical/scenarios/endoscopy_gi.json"
        ))
        .unwrap();
        let mut bus = Bus::new(&cat, 10);
        let mut sim = Sim::new(sc, &cat, 0).unwrap();
        sim.advance(&mut bus, &cat, 0);
        let i = bus.index("scope").unwrap();
        let (f, _) = bus.frame(i, 0).unwrap();
        assert_eq!(f.seq, 1);
        assert_eq!(
            f.data,
            frame(Style::Gi, 0),
            "frame 0 is what render(0) gives"
        );
    }

    #[test]
    fn presets_validate_and_use_the_scope_signal() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/.agents/nexusai/medical/presets"
        );
        for id in [
            "endoscopy_gi",
            "uro_endoscopy",
            "gastroscopy",
            "colonoscopy",
            "urethrocystoscopy",
            "turbt",
            "turp",
        ] {
            let src = std::fs::read_to_string(format!("{dir}/{id}.nxui")).unwrap();
            let doc = ui_markup::parse(&src).unwrap_or_else(|e| panic!("{id}: {}", e.message()));
            medical_policy::check(&doc, &cat, &[])
                .unwrap_or_else(|e| panic!("{id}: {}: {}", e.code, e.detail));
            assert!(src.contains("src=scope") && src.contains("ai=on"), "{id}");
            let m = json_lite::parse(&std::fs::read_to_string(format!("{dir}/{id}.json")).unwrap())
                .unwrap();
            assert_eq!(m.get("demo_scenario").and_then(|v| v.as_str()), Some(id));
        }
    }
}

// ── Operation controller demo (2026-11-07) ─────────────────────────────────

mod or_controller_tests {
    use super::*;

    const SC: &[u8] = include_bytes!("../.agents/nexusai/medical/scenarios/or_controller.json");

    /// The catalog is fully signed off (catalog_parses_shipped_file), so
    /// blood_loss ships WITHOUT an alarm limit: an allowable-blood-loss
    /// number is a clinical value that needs sign-off, not a demo default.
    #[test]
    fn blood_loss_is_a_signed_off_tally_without_an_invented_limit_and_is_required() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let s = cat.get("blood_loss").expect("blood_loss");
        assert!(!s.placeholder);
        assert!(s.limits.is_empty(), "no invented clinical limit");
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/.agents/nexusai/medical/presets"
        );
        let src = std::fs::read_to_string(format!("{dir}/or_controller.nxui")).unwrap();
        let doc = ui_markup::parse(&src).unwrap_or_else(|e| panic!("{}", e.message()));
        let man = json_lite::parse(
            &std::fs::read_to_string(format!("{dir}/or_controller.json")).unwrap(),
        )
        .unwrap();
        let req: Vec<String> = man
            .get("required")
            .and_then(|v| v.as_arr())
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        assert!(req.iter().any(|r| r == "blood_loss"));
        let req_refs: Vec<&str> = req.iter().map(String::as_str).collect();
        medical_policy::check(&doc, &cat, &req_refs)
            .unwrap_or_else(|e| panic!("{}: {}", e.code, e.detail));
    }

    #[test]
    fn demo_blood_loss_climbs_past_500_ml_then_the_loop_restarts() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let sc = Scenario::parse(SC).unwrap_or_else(|e| panic!("{}", e.detail));
        let mut bus = Bus::new(&cat, 10);
        let mut sim = Sim::new(sc, &cat, 0).unwrap();
        let i = cat
            .signals
            .iter()
            .position(|s| s.id == "blood_loss")
            .unwrap();
        let (mut at10, mut at55, mut at70) = (0, 0, 0);
        let mut t = 0u32;
        while t <= 70_000 {
            sim.advance(&mut bus, &cat, t);
            match t {
                10_000 => at10 = bus.numeric(i, t).value,
                55_000 => at55 = bus.numeric(i, t).value,
                70_000 => at70 = bus.numeric(i, t).value,
                _ => {}
            }
            t += 100;
        }
        assert!(at10 < 1000, "early in the case: {at10}");
        assert!(
            at55 > 5000,
            "past the 500 mL limit before the loop ends: {at55}"
        );
        assert!(at70 < 1000, "the demo loop restarts low: {at70}");
    }

    #[test]
    fn equipment_table_shows_a_connected_and_a_failed_device() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let sc = Scenario::parse(SC).unwrap();
        let mut bus = Bus::new(&cat, 10);
        let mut sim = Sim::new(sc, &cat, 0).unwrap();
        sim.advance(&mut bus, &cat, 100);
        let i = bus.index("devices").unwrap();
        let (rows, _) = bus.table(i, 100).expect("devices table");
        assert!(rows.len() >= 8);
        assert!(rows.iter().any(|r| r.2 == "ok"));
        assert!(
            rows.iter().any(|r| r.2 == "C" && r.1 == "NO SIGNAL"),
            "a failed device must be shown, not hidden: {rows:?}"
        );
    }

    #[test]
    fn checklist_is_a_form_with_the_three_phases_and_saves_under_var() {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/.agents/nexusai/medical/presets"
        );
        let src = std::fs::read_to_string(format!("{dir}/or_checklist.nxui")).unwrap();
        for phase in ["Sign in", "Time out", "Sign out"] {
            assert!(src.contains(&format!("heading \"{phase}\"")), "{phase}");
        }
        assert!(src.matches("check #").count() >= 15);
        assert!(src.contains("append:/var/medical/or_checklist.txt"));
        // A three-column form fits ~22 characters per check at the form's
        // text size; longer labels print over the next column (seen on the
        // QEMU screen 2026-11-07), and the layout test only checks boxes.
        for l in src
            .lines()
            .filter(|l| l.trim_start().starts_with("check #"))
        {
            let label = l.split('"').nth(1).unwrap();
            assert!(label.len() <= 22, "label too long for its column: {label}");
        }
    }
}

/// Safety link (2026-11-17, spec 2026-11-17-icu-monitor-safety-architecture-
/// design.md section 7): on the ICU monitor the safety MCU formats the
/// numbers and the host draws its strings verbatim, so the MCU-side ports in
/// `crates/nxsafe-link` must equal these kernel leaves bit for bit.  A
/// divergence would show a value on the bedside screen that differs from the
/// one the same build shows in simulator mode.
mod safety_link_parity {
    use super::medical_catalog::Catalog;
    use super::medical_units::{view_for, UnitChoice, Units};
    use super::vitals_bus;
    use nxsafe_link::{generated::QUANTITIES, text};

    #[test]
    fn fmt_x10_matches_kernel() {
        let mut b = [0u8; 16];
        for d in 0..=3u8 {
            for v in (-30_000..=30_000).chain([i32::MIN, i32::MIN + 1, i32::MAX]) {
                assert_eq!(
                    text::fmt_x10(v, d, &mut b),
                    vitals_bus::fmt_x10(v, d),
                    "v={v} d={d}"
                );
            }
        }
    }

    #[test]
    fn convert_matches_kernel() {
        let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let u = Units::parse(include_bytes!("../.agents/nexusai/medical/units.json"), &c).unwrap();
        for (sig, quantity, key) in [
            ("nibp", "pressure", "kpa"),
            ("temp_core", "temperature", "f"),
        ] {
            let view = view_for(
                c.get(sig).unwrap(),
                &u,
                &UnitChoice::base().with(quantity, key),
            );
            let alt = &QUANTITIES.iter().find(|q| q.name == quantity).unwrap().alts[0];
            assert!(view.is_converted());
            assert_eq!((view.label(), view.digits()), (alt.label, alt.digits));
            for v in (-30_000..=30_000).chain([i32::MIN, i32::MAX]) {
                assert_eq!(text::convert(v, alt), view.convert(v), "{quantity} v={v}");
            }
        }
    }

    /// Final review M-3: the generator rounds with exact decimals and the
    /// kernel parser through f32, so every generated value is compared with
    /// what `Catalog::parse` reads from the same file.
    #[test]
    fn generated_table_matches_the_parsed_catalog() {
        use nxsafe_link::generated::SIGNALS;
        let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        for def in SIGNALS.iter() {
            let sig = c.get(def.id).unwrap();
            assert_eq!(sig.stale_ms, def.stale_ms, "{}", def.id);
            assert_eq!(sig.limits.len(), def.limits.len(), "{}", def.id);
            for (k, g) in sig.limits.iter().zip(def.limits) {
                assert_eq!((k.lo, k.hi), (g.lo_x10, g.hi_x10), "{} limit", def.id);
                let part = k
                    .part
                    .as_deref()
                    .map(|p| def.parts.iter().position(|d| *d == p).unwrap() as u8);
                assert_eq!(part.unwrap_or(0xFF), g.part, "{} part", def.id);
            }
        }
    }

    /// Alarm core (2026-11-17): the MCU builds the alarm-bar text the host
    /// draws verbatim, so it must be the kernel's own wording.
    #[test]
    fn alarm_text_matches_kernel() {
        use super::medical_catalog::Prio;
        let c = Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let u = Units::parse(include_bytes!("../.agents/nexusai/medical/units.json"), &c).unwrap();
        let mut b = [0u8; 32];
        let mut compared = 0;
        for (id, choice, quantity) in [
            ("hr", UnitChoice::base(), None),
            ("spo2", UnitChoice::base(), None),
            ("nibp", UnitChoice::base(), None),
            (
                "nibp",
                UnitChoice::base().with("pressure", "kpa"),
                Some("pressure"),
            ),
            ("temp_core", UnitChoice::base(), None),
            (
                "temp_core",
                UnitChoice::base().with("temperature", "f"),
                Some("temperature"),
            ),
        ] {
            let sig = c.get(id).unwrap();
            let view = view_for(sig, &u, &choice);
            let alt = quantity.map(|q| &QUANTITIES.iter().find(|d| d.name == q).unwrap().alts[0]);
            for low in [true, false] {
                for value in (-50..=3000).step_by(7) {
                    for limit in [0, 365, 900, 1200] {
                        let v = vitals_bus::Violation {
                            prio: Prio::Med,
                            low,
                            limit,
                        };
                        let want = vitals_bus::alarm_text(&sig.label, value, &view, v);
                        if want.len() > 32 {
                            continue; // the wire cap; truncation has its own test
                        }
                        let got = text::alarm_text(
                            &sig.label, value, limit, low, sig.digits, alt, &mut b,
                        );
                        assert_eq!(got, want, "{id} low={low} value={value} limit={limit}");
                        compared += 1;
                    }
                }
            }
        }
        assert!(compared > 10_000, "{compared}");
    }

    #[test]
    fn display_safe_matches_kernel() {
        let mut b = [0u8; 16];
        for s in [
            "\u{b0}C",
            "\u{b0}F",
            "\u{b5}V",
            "\u{3bc}mol/L",
            "mL\u{b7}min",
            "mmHg",
            "bpm",
            "%",
            "kPa",
            "a.u.",
        ] {
            assert_eq!(text::display_safe(s, &mut b), vitals_bus::display_safe(s));
        }
    }
}

/// Safety link on a byte stream (2026-11-21, host-link slice Task 1): the
/// UART stand-in for the board's SPI link can start mid-frame and can carry
/// garbage, so the deframer must find frames again without trusting anything.
mod safety_stream_tests {
    use super::safety_stream::{encode, Deframer, MAX_STREAM};
    use nxsafe_link::frame::{self, Header, ADDR_HOST, ADDR_MCU, MAX_FRAME};

    fn frame_with(payload: &[u8], seq: u32) -> Vec<u8> {
        let h = Header {
            msg_type: 0x20,
            src: ADDR_HOST,
            dst: ADDR_MCU,
            tx_session: 7,
            rx_session: 9,
            seq,
            mcu_time_ms: 0,
        };
        let mut out = [0u8; MAX_FRAME];
        let n = frame::encode(&h, payload, &[0xAB; 16], &mut out).unwrap();
        out[..n].to_vec()
    }

    fn on_stream(f: &[u8]) -> Vec<u8> {
        let mut out = [0u8; MAX_STREAM];
        let n = encode(f, &mut out).unwrap();
        out[..n].to_vec()
    }

    fn drain(d: &mut Deframer) -> Vec<Vec<u8>> {
        let mut got = Vec::new();
        let mut buf = [0u8; MAX_FRAME];
        while let Some(n) = d.pop(&mut buf) {
            got.push(buf[..n].to_vec());
        }
        got
    }

    /// Pushes everything, draining as it goes (the caller's loop).
    fn feed(d: &mut Deframer, mut bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut got = Vec::new();
        while !bytes.is_empty() {
            let n = d.push(bytes);
            bytes = &bytes[n..];
            let before = got.len();
            got.extend(drain(d));
            assert!(n > 0 || got.len() > before, "deframer stalled");
        }
        got
    }

    #[test]
    fn a_whole_frame_comes_out_unchanged() {
        let f = frame_with(b"hello", 1);
        let mut d = Deframer::new();
        assert_eq!(feed(&mut d, &on_stream(&f)), vec![f]);
        assert_eq!(d.resyncs(), 0);
    }

    #[test]
    fn a_frame_split_into_single_bytes_comes_out_once() {
        let f = frame_with(&[0x55; 100], 2);
        let mut d = Deframer::new();
        let mut got = Vec::new();
        for b in on_stream(&f) {
            got.extend(feed(&mut d, &[b]));
        }
        assert_eq!(got, vec![f]);
    }

    #[test]
    fn two_frames_in_one_push_come_out_in_order() {
        let (a, b) = (frame_with(b"a", 1), frame_with(b"bb", 2));
        let mut bytes = on_stream(&a);
        bytes.extend(on_stream(&b));
        let mut d = Deframer::new();
        assert_eq!(feed(&mut d, &bytes), vec![a, b]);
    }

    #[test]
    fn garbage_before_a_frame_is_skipped() {
        let f = frame_with(b"x", 3);
        // Starts mid-frame: the tail of another frame, then a real one.
        let mut bytes = on_stream(&frame_with(&[0x4E; 40], 1))[17..].to_vec();
        bytes.extend(on_stream(&f));
        let mut d = Deframer::new();
        assert_eq!(feed(&mut d, &bytes), vec![f]);
        assert!(d.resyncs() > 0);
    }

    #[test]
    fn a_corrupted_frame_is_dropped_and_the_next_one_arrives() {
        let (bad, good) = (frame_with(b"bad", 1), frame_with(b"good", 2));
        let mut bytes = on_stream(&bad);
        bytes[20] ^= 0x01; // inside the frame: the CRC no longer matches
        bytes.extend(on_stream(&good));
        let mut d = Deframer::new();
        assert_eq!(feed(&mut d, &bytes), vec![good]);
    }

    #[test]
    fn an_impossible_length_does_not_stall_the_stream() {
        let f = frame_with(b"after", 4);
        // Length 0xFFFF followed by the magic: looks like a header, is not.
        let mut bytes = vec![0xFF, 0xFF, 0x4E, 0x58];
        bytes.extend(on_stream(&f));
        let mut d = Deframer::new();
        assert_eq!(feed(&mut d, &bytes), vec![f]);
    }

    #[test]
    fn a_megabyte_of_noise_is_survived_and_a_frame_still_arrives() {
        let mut noise = Vec::new();
        let mut x = 0x1234_5678u32;
        for _ in 0..1_000_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            noise.push(x as u8);
        }
        let f = frame_with(b"alive", 5);
        let mut d = Deframer::new();
        let _ = feed(&mut d, &noise);
        // Whatever the noise left half-read must be flushed by real traffic
        // within a bounded number of frames.
        let mut got = Vec::new();
        for _ in 0..4 {
            got.extend(feed(&mut d, &on_stream(&f)));
        }
        assert!(got.contains(&f));
    }

    #[test]
    fn encode_refuses_what_cannot_be_a_frame() {
        let mut out = [0u8; MAX_STREAM];
        assert!(encode(&[0u8; MAX_FRAME + 1], &mut out).is_none());
        assert!(encode(&frame_with(b"", 1), &mut out[..10]).is_none());
    }
}

/// Host end of the safety link (2026-11-21).  The model is tested against the
/// real alarm core in `tools/safety_mcu_emu/tests/host_link_tests.rs`; here
/// are the two facts that tie it to this crate's leaves.
mod safety_host_tests {
    use super::safety_host::{font_safe, group_text_strs};
    use super::vitals_bus::display_safe;

    /// The host reports a string as shown only when the font draws it as
    /// sent; that predicate must be exactly "display_safe changes nothing".
    #[test]
    fn font_safe_matches_display_safe() {
        for s in [
            "",
            "HR HI 130 bpm",
            "---",
            "38.5",
            "\u{b0}C",
            "37 \u{b0}C",
            "\u{b5}V",
            "\u{3bc}g/min",
            "kg\u{b7}m",
            "SpO2 LOW 86 < 90",
            "\u{e9}t\u{e9}",
        ] {
            assert_eq!(font_safe(s), display_safe(s) == s, "{s:?}");
        }
    }

    /// Same separators as `group_text`, so a device-driven NIBP tile reads
    /// like a simulated one.
    #[test]
    fn group_text_strs_uses_the_group_text_separators() {
        use super::medical_units::UnitView;
        use super::vitals_bus::group_text;
        let view = UnitView::identity("mmHg", 0);
        for layout in ["bp", "pair", "triple"] {
            assert_eq!(
                group_text_strs(layout, &["120", "80", "93"]),
                group_text(layout, &[1200, 800, 930], &view),
                "{layout}"
            );
        }
    }
}

// ---- demo video stream: pure leaf (2026-11-21) -----------------------------
mod demo_stream_fmt_tests {
    use super::demo_stream_fmt::*;

    #[test]
    fn res_parse_and_dims() {
        assert_eq!(Res::parse("4K").map(Res::dims), Some((3840, 2160)));
        assert_eq!(Res::parse("2k").map(Res::dims), Some((2560, 1440)));
        assert_eq!(Res::parse("1080p").map(Res::dims), Some((1920, 1080)));
        assert!(Res::parse("8k").is_none());
        assert!(parse_format("4k", "24").is_none());
        assert_eq!(
            parse_format("2160p", "60"),
            Some(Format {
                res: Res::P2160,
                fps: 60
            })
        );
    }

    #[test]
    fn fit_pillarboxes_4_3_into_16_9() {
        assert_eq!(
            fit(480, 360, 3840, 2160, false),
            Place {
                x: 480,
                y: 0,
                w: 2880,
                h: 2160
            }
        );
        assert_eq!(
            fit(480, 360, 1920, 1080, false),
            Place {
                x: 240,
                y: 0,
                w: 1440,
                h: 1080
            }
        );
        let c = fit(3840, 2160, 800, 600, true);
        assert_eq!((c.h, c.y), (600, 0));
        assert!(c.x < 0 && c.w > 800);
    }

    #[test]
    fn inner_maps_the_picture_into_the_pane() {
        let outer = fit(3840, 2160, 1280, 720, false);
        let pic = fit(480, 360, 3840, 2160, false);
        assert_eq!(
            inner(outer, 3840, 2160, pic),
            Place {
                x: 160,
                y: 0,
                w: 960,
                h: 720
            }
        );
    }

    #[test]
    fn pacer_holds_60_exactly_and_counts_drops() {
        let mut p = Pacer::new(60, 0);
        let mut n = 0;
        let mut t = 0u64;
        while t < 10_000_000 {
            if p.due(t) {
                n += 1;
            }
            t += 1_000;
        }
        assert_eq!(n, 600);
        assert_eq!(p.dropped, 0);
        assert!(p.due(t + 100_000)); // 6 periods late
        assert!(p.dropped >= 5);
        assert!(!p.due(t + 100_001));
    }

    #[test]
    fn meter_reports_tenths() {
        let mut m = FpsMeter::new();
        for i in 0..60u64 {
            m.note(i * 16_667);
        }
        assert_eq!(m.x10(999_999), 600);
        assert_eq!(m.x10(3_000_000), 0);
    }

    // Found by the QEMU run (2026-11-21): a steady 30 fps stream read
    // "31.0 fps" because the one-second window counted both of its edges.
    #[test]
    fn meter_reads_a_steady_rate_exactly() {
        for fps in [30u32, 60] {
            let mut m = FpsMeter::new();
            let mut last = 0;
            for i in 0..(2 * u64::from(fps)) {
                // The pacer's exact deadlines: k seconds / fps.
                last = i * 1_000_000 / u64::from(fps);
                m.note(last);
            }
            assert_eq!(m.x10(last), fps * 10, "{fps} fps");
        }
    }

    #[test]
    fn tag_text() {
        let f = Format {
            res: Res::P2160,
            fps: 60,
        };
        assert_eq!(tag(f, 587, Path::Overlay, false), "4K60  58.7 fps  DEMO");
        assert_eq!(
            tag(f, 410, Path::Simulated, false),
            "4K60 simulated  41.0 fps  DEMO"
        );
        assert_eq!(
            tag(f, 600, Path::Overlay, true),
            "4K60 (1080p source)  60.0 fps  DEMO"
        );
        assert_eq!((phases(30), phases(60)), (3, 6));
    }
}

// ---- demo video stream: sized / phased script render (2026-11-21) ----------
mod endo_sized_tests {
    use super::endo_demo::*;

    #[test]
    fn sized_render_at_320x240_is_byte_identical() {
        for style in [Style::Gi, Style::Uro, Style::Gastro, Style::Turp] {
            for f in [0u32, 7, 333, 1199] {
                let (mut a, mut b) = (vec![0u8; W * H], vec![0u8; W * H]);
                render(&mut a, style, f, 41);
                render_sized(&mut b, W, H, style, f, 0, 1, 41);
                assert_eq!(a, b, "{style:?} {f}");
                render_sized(&mut b, W, H, style, f, 0, 6, 41);
                assert_eq!(a, b, "phase 0 of 6, {style:?} {f}");
            }
        }
    }

    #[test]
    fn phases_are_new_content_between_two_frames() {
        let mut f0 = vec![0u8; 480 * 360];
        let mut mid = f0.clone();
        let mut f1 = f0.clone();
        render_sized(&mut f0, 480, 360, Style::Gi, 100, 0, 6, 41);
        render_sized(&mut mid, 480, 360, Style::Gi, 100, 3, 6, 41);
        render_sized(&mut f1, 480, 360, Style::Gi, 101, 0, 6, 41);
        assert_ne!(mid, f0);
        assert_ne!(mid, f1);
        // every one of the six phases is a different picture
        let mut prev = f0.clone();
        for p in 1..6 {
            let mut cur = vec![0u8; 480 * 360];
            render_sized(&mut cur, 480, 360, Style::Gi, 100, p, 6, 41);
            assert_ne!(cur, prev, "phase {p}");
            prev = cur;
        }
    }

    #[test]
    fn sized_render_is_the_script_picture_enlarged() {
        // 640x480 is exactly 2x: every output pixel equals its script pixel.
        let mut small = vec![0u8; W * H];
        let mut big = vec![0u8; 640 * 480];
        render(&mut small, Style::Colon, 250, 7);
        render_sized(&mut big, 640, 480, Style::Colon, 250, 0, 1, 7);
        for (oy, ox) in [(0usize, 0usize), (241, 321), (479, 639), (100, 500)] {
            assert_eq!(
                big[oy * 640 + ox],
                small[(oy / 2) * W + ox / 2],
                "{ox},{oy}"
            );
        }
        // a short buffer is left alone, like `render`
        let mut short = vec![9u8; 10];
        render_sized(&mut short, 480, 360, Style::Gi, 0, 0, 1, 1);
        assert!(short.iter().all(|&b| b == 9));
    }

    // 2026-11-23, board gate G0: the script render took 14 ms per frame on
    // one A55, so the board renders row tiles on the worker pool.  Tiles
    // must reproduce the whole-frame render byte for byte, whatever the cut.
    #[test]
    fn frame_rendered_in_row_tiles_equals_the_whole_frame() {
        for (w, h, style, f, p) in [
            (480usize, 360usize, Style::Gi, 305u32, 4u32),
            (640, 480, Style::Turbt, 150, 2),
            (320, 240, Style::Colon, 250, 0),
            (200, 100, Style::Uro, 40, 5),
        ] {
            let mut whole = vec![0u8; w * h];
            render_sized(&mut whole, w, h, style, f, p, 6, 41);
            for tile in [1usize, 7, 12, h] {
                let fr = Frame::new(w, h, style, f, p, 6, 41);
                let mut got = vec![0xAAu8; w * h];
                for (i, rows) in got.chunks_mut(tile * w).enumerate() {
                    fr.rows(rows, i * tile);
                }
                assert!(got == whole, "{w}x{h} tile {tile}");
            }
        }
        // rows past the frame, or a slice that is not whole rows, are left alone
        let fr = Frame::new(480, 360, Style::Gi, 0, 0, 1, 1);
        let mut past = vec![9u8; 480 * 2];
        fr.rows(&mut past, 359);
        assert!(past.iter().all(|&b| b == 9));
        let mut ragged = vec![9u8; 481];
        fr.rows(&mut ragged, 0);
        assert!(ragged.iter().all(|&b| b == 9));
    }

    #[test]
    fn drawn_box_sits_on_the_finding() {
        let f = (0..LOOP_FRAMES)
            .find(|&f| findings(Style::Gi, f)[0].is_some())
            .unwrap();
        let fi = findings(Style::Gi, f)[0].unwrap();
        let mut px = vec![0u32; 480 * 360];
        let mut spans = 0usize;
        draw_boxes(
            &mut px,
            480,
            0,
            0,
            480,
            360,
            Style::Gi,
            f,
            &mut |_, a, b| {
                assert!(a < b && b <= 480);
                spans += 1;
            },
        );
        assert!(spans > 0);
        let x = (fi.cx - fi.r).max(0) as usize * 480 / W;
        let y = fi.cy.clamp(0, H as i32 - 1) as usize * 360 / H;
        assert_eq!(px[y * 480 + x], 0xFFFF_C400);
        // the centre of the box is untouched: an outline, not a fill
        let cx = fi.cx.clamp(0, W as i32 - 1) as usize * 480 / W;
        assert_eq!(px[y * 480 + cx], 0);
        assert_eq!(lut(Palette::Gi)[200], colorize(Palette::Gi, 200));
        assert_eq!(lut(Palette::Uro)[0], 0xFF00_0000);
        assert_eq!(finding_labels(Style::Gi, f)[0], Some(fi.label));
        assert_eq!(finding_labels(Style::Gi, 0), [None; MAX_FINDINGS]);
    }

    /// Source-image integrity (2026-12-10): boxes land only inside the
    /// picture rectangle of a wider display buffer, offset by its origin,
    /// and nothing outside it is written.
    #[test]
    fn boxes_stay_inside_the_picture_rectangle() {
        let f = (0..LOOP_FRAMES)
            .find(|&f| findings(Style::Gi, f)[0].is_some())
            .unwrap();
        let (stride, rows) = (1000usize, 500usize);
        let (ox, oy, pw, ph) = (100usize, 50usize, 480usize, 360usize);
        let mut buf = vec![0u32; stride * rows];
        draw_boxes(
            &mut buf,
            stride,
            ox,
            oy,
            pw,
            ph,
            Style::Gi,
            f,
            &mut |y, a, b| {
                assert!(y >= oy && y < oy + ph && a >= ox && b <= ox + pw);
            },
        );
        let mut alone = vec![0u32; pw * ph];
        draw_boxes(
            &mut alone,
            pw,
            0,
            0,
            pw,
            ph,
            Style::Gi,
            f,
            &mut |_, _, _| {},
        );
        for y in 0..rows {
            for x in 0..stride {
                let inside = y >= oy && y < oy + ph && x >= ox && x < ox + pw;
                let want = if inside {
                    alone[(y - oy) * pw + x - ox]
                } else {
                    0
                };
                assert_eq!(buf[y * stride + x], want, "({x},{y})");
            }
        }
        // A rectangle wider than the stride writes nothing.
        let mut tiny = vec![0u32; 10 * 10];
        draw_boxes(&mut tiny, 10, 5, 0, 10, 10, Style::Gi, f, &mut |_, _, _| {
            panic!("wrote")
        });
    }
}

// ---- demo video stream: producer state machine + scenario key (2026-11-21) -
mod demo_stream_core_tests {
    use super::demo_stream_fmt::*;
    use super::vitals_sim::Scenario;

    const F4K60: Format = Format {
        res: Res::P2160,
        fps: 60,
    };

    #[test]
    fn core_renders_flips_and_measures_60() {
        let mut c = Core::new(F4K60, 0);
        let (mut t, mut renders, mut flips, mut busy_until) = (0u64, 0, 0, 0u64);
        while t < 2_000_000 {
            match c.step(t, t < busy_until, true) {
                Do::Render { .. } => {
                    renders += 1;
                    c.submitted(true, t);
                    busy_until = t + 9_000;
                }
                Do::Flip { .. } => flips += 1,
                Do::Nothing => {}
                Do::Abort => panic!("job aborted"),
            }
            t += 1_000;
        }
        assert!((119..=120).contains(&renders), "{renders}");
        assert!(renders - flips <= 1);
        assert_eq!(c.stats(t).shown_x10, 600);
        assert_eq!(c.stats(t).dropped, 0);
    }

    #[test]
    fn core_alternates_the_two_buffers() {
        let mut c = Core::new(F4K60, 0);
        let (mut t, mut busy_until) = (0u64, 0u64);
        let (mut backs, mut fronts) = (Vec::new(), Vec::new());
        while t < 100_000 {
            match c.step(t, t < busy_until, true) {
                Do::Render { back } => {
                    backs.push(back);
                    c.submitted(true, t);
                    busy_until = t + 9_000;
                }
                Do::Flip { to } => fronts.push(to),
                Do::Nothing => {}
                Do::Abort => panic!("job aborted"),
            }
            t += 1_000;
        }
        // Each frame is written to the buffer NOT on screen, then shown.
        assert_eq!(&backs[..4], &[1, 0, 1, 0]);
        assert_eq!(&fronts[..4], &[1, 0, 1, 0]);
    }

    #[test]
    fn core_drops_when_the_job_is_slower_than_the_period() {
        let mut c = Core::new(F4K60, 0);
        let (mut t, mut busy_until) = (0u64, 0u64);
        while t < 2_000_000 {
            if let Do::Render { .. } = c.step(t, t < busy_until, true) {
                c.submitted(true, t);
                busy_until = t + 25_000;
            }
            t += 1_000;
        }
        let s = c.stats(t);
        assert!(s.shown_x10 < 450 && s.shown_x10 > 250, "{}", s.shown_x10);
        assert!(s.dropped > 0);
    }

    #[test]
    fn foreign_rga_job_costs_a_drop_not_a_wait() {
        let mut c = Core::new(
            Format {
                res: Res::P1080,
                fps: 30,
            },
            0,
        );
        assert_eq!(c.step(0, true, true), Do::Nothing);
        assert_eq!(c.stats(0).dropped, 1);
    }

    #[test]
    fn refused_submit_is_a_drop_and_the_next_frame_still_renders() {
        let mut c = Core::new(F4K60, 0);
        assert!(matches!(c.step(0, false, true), Do::Render { .. }));
        c.submitted(false, 0);
        assert_eq!(c.stats(0).dropped, 1);
        assert_eq!(c.step(1_000, false, true), Do::Nothing); // not a flip
        assert!(matches!(c.step(17_000, false, true), Do::Render { .. }));
    }

    #[test]
    fn format_switch_never_flips_the_abandoned_frame() {
        let mut c = Core::new(
            Format {
                res: Res::P1080,
                fps: 60,
            },
            0,
        );
        assert!(c.bars_dirty(0) && c.bars_dirty(1) && !c.bars_dirty(0));
        assert!(matches!(c.step(0, false, true), Do::Render { .. }));
        c.submitted(true, 0);
        c.set_format(F4K60, 5_000);
        assert!(c.bars_dirty(0) && c.bars_dirty(1) && !c.bars_dirty(0));
        let (mut busy_until, mut rendered_after_switch) = (9_000u64, false);
        let mut flips = 0;
        for t in (5_000..60_000u64).step_by(1_000) {
            match c.step(t, t < busy_until, true) {
                Do::Render { .. } => {
                    rendered_after_switch = true;
                    c.submitted(true, t);
                    busy_until = t + 9_000;
                }
                Do::Flip { .. } => {
                    assert!(rendered_after_switch, "flipped the pre-switch frame at {t}");
                    flips += 1;
                }
                Do::Nothing => {}
                Do::Abort => panic!("job aborted"),
            }
        }
        assert!(flips >= 2);
        assert_eq!(c.stats(60_000).format, F4K60);
    }

    #[test]
    fn unlatched_flip_times_out_after_100_ms() {
        let mut c = Core::new(F4K60, 0);
        assert!(matches!(c.step(0, false, true), Do::Render { .. }));
        c.submitted(true, 0);
        assert!(matches!(c.step(10_000, false, false), Do::Flip { .. }));
        assert_eq!(c.step(50_000, false, false), Do::Nothing);
        assert!(matches!(c.step(120_000, false, false), Do::Render { .. }));
    }

    #[test]
    fn core_wait_is_the_time_to_the_next_deadline() {
        let mut c = Core::new(F4K60, 0);
        assert_eq!(c.wait_us(0), 0);
        assert!(matches!(c.step(0, false, true), Do::Render { .. }));
        c.submitted(true, 0);
        assert!(c.wait_us(1_000) <= 1_000); // a job in flight: look again soon
        assert!(matches!(c.step(9_000, false, true), Do::Flip { .. }));
        let _ = c.step(10_000, false, true);
        assert_eq!(c.wait_us(10_000), 6_666);
    }

    fn doc(stream: &str) -> String {
        format!(
            r#"{{"name":"x","seed":1,"signals":{{}},"frames":{{"scope":"endo_gi","us_frame":"us"}},{stream}}}"#
        )
    }

    #[test]
    fn scenario_stream_key() {
        let ok = doc(r#""stream":{"id":"scope","res":"4k","fps":60}"#);
        assert_eq!(
            Scenario::parse(ok.as_bytes()).unwrap().stream,
            Some(("scope".to_string(), F4K60))
        );
        let none = r#"{"name":"x","seed":1,"signals":{},"frames":{"scope":"endo_gi"}}"#;
        assert_eq!(Scenario::parse(none.as_bytes()).unwrap().stream, None);
        for bad in [
            r#""stream":{"id":"nope","res":"4k","fps":60}"#,
            r#""stream":{"id":"scope","res":"8k","fps":60}"#,
            r#""stream":{"id":"scope","res":"4k","fps":24}"#,
            r#""stream":{"id":"us_frame","res":"4k","fps":60}"#, // not a scope style
            r#""stream":{"res":"4k","fps":60}"#,
            r#""stream":"4k60""#,
        ] {
            assert_eq!(
                Scenario::parse(doc(bad).as_bytes()).unwrap_err().code,
                "bad-stream",
                "{bad}"
            );
        }
    }

    #[test]
    fn shipped_endoscopy_scenarios_stream_1080p30() {
        for (name, json) in [
            (
                "endoscopy_gi",
                &include_bytes!("../.agents/nexusai/medical/scenarios/endoscopy_gi.json")[..],
            ),
            (
                "uro_endoscopy",
                &include_bytes!("../.agents/nexusai/medical/scenarios/uro_endoscopy.json")[..],
            ),
            (
                "gastroscopy",
                &include_bytes!("../.agents/nexusai/medical/scenarios/gastroscopy.json")[..],
            ),
            (
                "colonoscopy",
                &include_bytes!("../.agents/nexusai/medical/scenarios/colonoscopy.json")[..],
            ),
            (
                "urethrocystoscopy",
                &include_bytes!("../.agents/nexusai/medical/scenarios/urethrocystoscopy.json")[..],
            ),
            (
                "turbt",
                &include_bytes!("../.agents/nexusai/medical/scenarios/turbt.json")[..],
            ),
            (
                "turp",
                &include_bytes!("../.agents/nexusai/medical/scenarios/turp.json")[..],
            ),
        ] {
            let sc = Scenario::parse(json).unwrap_or_else(|e| panic!("{name}: {}", e.code));
            let (id, f) = sc.stream.unwrap_or_else(|| panic!("{name}: no stream"));
            assert!(sc.frames.iter().any(|(fid, _)| fid == &id), "{name}");
            assert_eq!(
                f,
                Format {
                    res: Res::P1080,
                    fps: 30
                },
                "{name}"
            );
        }
    }
}

// ---- demo video stream: how the pane shows the stream (2026-11-21) ---------
mod demo_stream_pane_tests {
    use super::demo_stream_fmt::*;

    const YES: &dyn Fn(Place, Place) -> bool = &|_, _| true;
    const NO: &dyn Fn(Place, Place) -> bool = &|_, _| false;
    const FULL4K: Place = Place {
        x: 0,
        y: 0,
        w: 3840,
        h: 2160,
    };

    #[test]
    fn pane_decisions() {
        let plot = Place {
            x: 100,
            y: 80,
            w: 1280,
            h: 720,
        };
        let p = pane(Path::Overlay, true, (3840, 2160), plot, false, YES, YES);
        assert_eq!((p.kind, p.src, p.dst), (PaneKind::Overlay, FULL4K, plot));
        // Review Focus 1: anything over the pane -> the overlay is not used.
        let p = pane(Path::Overlay, false, (3840, 2160), plot, false, YES, YES);
        assert_eq!((p.kind, p.dst), (PaneKind::Blit, plot));
        // The overlay window cannot scale this far -> blit.
        let p = pane(Path::Overlay, true, (3840, 2160), plot, false, NO, YES);
        assert_eq!(p.kind, PaneKind::Blit);
        let p = pane(Path::Rga, true, (3840, 2160), plot, false, YES, YES);
        assert_eq!(p.kind, PaneKind::Blit);
        // Pane too small for RGA2's 8x: the small picture is blitted instead.
        let tiny = Place {
            x: 0,
            y: 0,
            w: 320,
            h: 180,
        };
        let p = pane(Path::Rga, true, (3840, 2160), tiny, false, YES, NO);
        assert_eq!((p.kind, p.dst), (PaneKind::BlitSmall, tiny));
        let p = pane(Path::Simulated, true, (3840, 2160), plot, false, YES, YES);
        assert_eq!(p.kind, PaneKind::Cpu);
    }

    #[test]
    fn pane_contain_letterboxes_and_cover_crops_the_source() {
        let p43 = Place {
            x: 10,
            y: 20,
            w: 800,
            h: 600,
        };
        // contain: the whole 16:9 frame, letterboxed inside the 4:3 plot.
        let p = pane(Path::Rga, true, (1920, 1080), p43, false, YES, YES);
        assert_eq!(
            (p.src, p.dst),
            (
                Place {
                    x: 0,
                    y: 0,
                    w: 1920,
                    h: 1080
                },
                Place {
                    x: 10,
                    y: 95,
                    w: 800,
                    h: 450
                }
            )
        );
        // cover: the plot is filled; the source loses its sides.
        let p = pane(Path::Rga, true, (1920, 1080), p43, true, YES, YES);
        assert_eq!(p.dst, p43);
        assert_eq!(
            p.src,
            Place {
                x: 240,
                y: 0,
                w: 1440,
                h: 1080
            }
        );
    }

    #[test]
    fn pointer_over_the_pane_counts_its_whole_cursor_image() {
        let plot = Place {
            x: 100,
            y: 100,
            w: 400,
            h: 300,
        };
        assert!(pointer_over(200, 200, 64, 128, plot));
        assert!(pointer_over(60, 50, 64, 128, plot)); // image reaches in
        assert!(!pointer_over(30, 50, 64, 128, plot));
        assert!(!pointer_over(500, 200, 64, 128, plot));
        assert!(!pointer_over(200, 400, 64, 128, plot));
    }
}

// ---- demo video stream: final-review fixes (2026-11-21) --------------------
mod demo_stream_review_tests {
    use super::demo_stream_fmt::*;

    const F4K60: Format = Format {
        res: Res::P2160,
        fps: 60,
    };

    /// Review I1: the buffer `front` names holds no picture of this run (or
    /// of this format) until the first frame has been flipped to; a pane must
    /// not show it - it is the previous run's last frame, or a 1080p frame
    /// about to be scaled as if it were 4K.
    #[test]
    fn front_is_not_valid_until_a_frame_of_this_format_was_flipped() {
        let mut c = Core::new(F4K60, 0);
        assert!(!c.front_valid());
        assert!(matches!(c.step(0, false, true), Do::Render { .. }));
        c.submitted(true, 0);
        assert!(!c.front_valid());
        assert!(matches!(c.step(9_000, false, true), Do::Flip { .. }));
        assert!(c.front_valid());
        // A format switch with a job in flight: that job is abandoned and
        // the old-format front must not be shown either.
        let _ = c.step(10_000, false, true);
        assert!(matches!(c.step(17_000, false, true), Do::Render { .. }));
        c.submitted(true, 17_000);
        c.set_format(
            Format {
                res: Res::P1080,
                fps: 60,
            },
            20_000,
        );
        assert!(!c.front_valid());
        let mut t = 21_000;
        let mut busy_until = 26_000;
        loop {
            match c.step(t, t < busy_until, true) {
                Do::Render { .. } => {
                    c.submitted(true, t);
                    busy_until = t + 9_000;
                }
                Do::Flip { .. } => break,
                _ => assert!(!c.front_valid(), "valid before the first new flip at {t}"),
            }
            t += 1_000;
            assert!(t < 200_000);
        }
        assert!(c.front_valid());
    }

    /// Review I4: a submitted RGA2 job that never finishes must not park the
    /// producer forever (every other RGA2 user would then spin on the busy
    /// bit): after 200 ms the core gives the job up, once.
    #[test]
    fn a_hung_job_is_aborted_after_200_ms() {
        let mut c = Core::new(F4K60, 0);
        assert!(matches!(c.step(0, false, true), Do::Render { .. }));
        c.submitted(true, 0);
        assert_eq!(c.step(150_000, true, true), Do::Nothing);
        assert_eq!(c.step(200_000, true, true), Do::Abort);
        assert!(c.stats(200_000).dropped >= 1);
        // The glue resets the engine; the core is ready for the next frame
        // and never flips the aborted one.
        assert!(matches!(c.step(201_000, false, true), Do::Render { .. }));
    }

    /// Review I2: `DEMO` and the measured rate must survive truncation, so
    /// the tag leads the title and the label and lesion names follow.
    #[test]
    fn title_leads_with_the_tag() {
        let tag = tag(F4K60, 587, Path::Rga, false);
        let t = title(&tag, "Gastroscopy", &[Some("Gastric ulcer"), None]);
        assert_eq!(t, "4K60  58.7 fps  DEMO   Gastroscopy  Gastric ulcer");
        assert!(title(&tag, "", &[None, None]).starts_with("4K60  58.7 fps  DEMO"));
    }

    /// Review I5: a sub-millisecond wait must still doze (the doze is what
    /// runs the service pump - SSH, the medical listeners, the safety link);
    /// rounding it down to 0 ms made the GUI loop spin.
    #[test]
    fn a_short_wait_still_dozes_one_millisecond() {
        assert_eq!(doze_ms(0), 0);
        assert_eq!(doze_ms(1), 1);
        assert_eq!(doze_ms(1_000), 1);
        assert_eq!(doze_ms(1_001), 2);
        assert_eq!(doze_ms(u64::MAX), u32::MAX);
    }
}

/// Degraded final review I-1 / I-4 (2026-11-27): every SHIPPED monitoring
/// preset, at every tier of the resolution ladder, with the storage-OFF
/// chrome: the footer text whole, the indicator and the alarm-limit label
/// present, no widget under the (possibly taller) footer, and the preset
/// still admitted (the chrome never makes a monitor that fits healthy
/// overflow — a degraded device must keep showing its monitor).
mod degraded_chrome_presets {
    use super::persistence_policy::{alarm_limits_label, indicator, indicator_short, PersistState};
    use super::ui_layout::{
        has_monitoring, layout_filled, layout_with_status, text_px, Metrics, Status, FOOTER_DEMO,
        FOOTER_SIM, FOOTER_TEXT,
    };
    use super::ui_markup;

    /// Review N-1 (2026-11-27): a dirty footer on the Python renderer fills the
    /// whole band, so the storage-OFF labels inside it must be queued after the
    /// footer node or a SIMULATED flip erases them.
    #[test]
    fn dirty_footer_requeues_the_status_labels_after_it() {
        let m = Metrics {
            char_w: 8,
            char_h: 16,
        };
        let worst = format!("{FOOTER_TEXT}{FOOTER_DEMO}{FOOTER_SIM}");
        let st = Status {
            full: indicator(PersistState::Degraded).unwrap(),
            short: indicator_short(PersistState::Degraded).unwrap(),
            alarm: alarm_limits_label(PersistState::Degraded, false),
        };
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/.agents/nexusai/medical/presets"
        );
        let mut in_band = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("nxui") {
                continue;
            }
            let doc = ui_markup::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            if !has_monitoring(&doc) {
                continue;
            }
            let (_, c) = layout_with_status(&doc, 640, 480, m, true, &worst, Some(st));
            let n = doc.nodes.len();
            let f = c.footer.unwrap();
            let want: Vec<usize> = std::iter::once(n)
                .chain(c.labels.iter().enumerate().filter_map(|(k, (_, r))| {
                    (r.y < f.y + f.h && f.y < r.y + r.h && r.x < f.x + f.w && f.x < r.x + r.w)
                        .then_some(n + 1 + k)
                }))
                .collect();
            in_band += want.len() - 1;
            assert_eq!(super::ui_layout::footer_dirty_nodes(n, &c), want);
        }
        assert!(in_band > 0, "no preset put a label in the footer band");
    }

    #[test]
    fn every_monitoring_preset_keeps_its_footer_and_fit_when_degraded() {
        let m = Metrics {
            char_w: 8,
            char_h: 16,
        };
        let worst = format!("{FOOTER_TEXT}{FOOTER_DEMO}{FOOTER_SIM}");
        let st = Status {
            full: indicator(PersistState::Degraded).unwrap(),
            short: indicator_short(PersistState::Degraded).unwrap(),
            alarm: alarm_limits_label(PersistState::Degraded, false),
        };
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/.agents/nexusai/medical/presets"
        );
        let mut checked = 0;
        let mut grew = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("nxui") {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let doc = ui_markup::parse(&src).unwrap();
            if !has_monitoring(&doc) {
                continue;
            }
            for (sw, sh) in [
                (640, 480),
                (1280, 720),
                (1366, 768),
                (1920, 1080),
                (1920, 1200),
                (2560, 1440),
                (3840, 2160),
            ] {
                let healthy = layout_filled(&doc, sw, sh, m);
                let (lay, c) = layout_with_status(&doc, sw, sh, m, true, &worst, Some(st));
                let name = path.file_name().unwrap().to_string_lossy();
                let f = c.footer.unwrap();
                assert_eq!(c.footer_text.unwrap().w, text_px(&worst, 1, m));
                let texts: Vec<&str> = c.labels.iter().map(|(t, _)| *t).collect();
                assert!(
                    texts.contains(&"ALARM LIMITS: DEFAULTS"),
                    "{name} {sw}x{sh}"
                );
                for (k, r) in lay.rects.iter().enumerate().skip(1) {
                    assert!(
                        r.w == 0 || r.h == 0 || r.y + r.h <= f.y || lay.overflow,
                        "{name} {sw}x{sh}: node {k} {r:?} under the footer {f:?}"
                    );
                }
                // Labels: on screen, clear of the title text, every widget
                // and the footer text.
                let title_w = text_px(&doc.nodes[0].text, 3, m);
                let ft = c.footer_text.unwrap();
                for (t, l) in &c.labels {
                    assert!(
                        l.x >= 0 && l.x + l.w <= sw && l.y + l.h <= sh,
                        "{name} {sw}x{sh} {t}"
                    );
                    let clear = |r: &super::ui_layout::Rect| {
                        r.w == 0
                            || r.h == 0
                            || l.x + l.w <= r.x
                            || r.x + r.w <= l.x
                            || l.y + l.h <= r.y
                            || r.y + r.h <= l.y
                    };
                    assert!(clear(&ft), "{name} {sw}x{sh}: {t} over the footer text");
                    let title = super::ui_layout::Rect {
                        x: 16,
                        y: 8,
                        w: title_w,
                        h: 48,
                    };
                    assert!(clear(&title), "{name} {sw}x{sh}: {t} over the title");
                    // An overflowing layout is refused by the admission gate
                    // (healthy too, `grew` below), so it is never drawn.
                    for (k, r) in lay.rects.iter().enumerate().skip(1) {
                        assert!(
                            lay.overflow || clear(r),
                            "{name} {sw}x{sh}: {t} over node {k}"
                        );
                    }
                }
                if lay.overflow && !healthy.overflow {
                    grew.push(format!("{name} {sw}x{sh}"));
                }
            }
            checked += 1;
        }
        assert!(checked >= 20, "only {checked} monitoring presets found");
        assert!(grew.is_empty(), "the degraded chrome overflows: {grew:?}");
    }
}

/// NXSS sensor stream protocol (2026-11-30): framing, descriptor checks
/// against the shipped catalog, scaling.  The byte stream is untrusted.
mod nxss_tests {
    use crate::medical_catalog::Catalog;
    use crate::nxss_proto::*;

    fn cat() -> Catalog {
        Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap()
    }

    fn chan(channel: u8, id: &str, kind: ChanKind, unit: &str, exp: i8, rate: u16) -> Channel {
        Channel {
            channel,
            id: id.into(),
            kind,
            unit: unit.into(),
            scale_exp: exp,
            rate_hz: rate,
            sample: SampleFmt::I16,
        }
    }

    fn oximeter() -> Descriptor {
        Descriptor {
            version: VERSION,
            vendor: "Acme".into(),
            model: "Ox1".into(),
            serial: "0001".into(),
            firmware: "1.0".into(),
            channels: vec![
                chan(0, "spo2", ChanKind::Numeric, "%", 0, 0),
                chan(1, "pleth", ChanKind::Wave, "a.u.", -3, 100),
            ],
        }
    }

    #[test]
    fn crc32c_known_answer() {
        // RFC 3720 B.4 check value.
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn frames_survive_garbage_split_reads_and_corruption() {
        let mut wire = vec![0x00, 0x4E, 0x13, 0x4E]; // noise incl. a lone SOF byte
        encode(MsgType::Status, 7, &[0, 2], &mut wire).unwrap();
        let mut bad = Vec::new();
        encode(MsgType::Data, 8, &[1, 2, 3], &mut bad).unwrap();
        let n = bad.len();
        bad[n - 1] ^= 0xFF; // CRC broken
        wire.extend_from_slice(&bad);
        encode(MsgType::Start, 9, &[], &mut wire).unwrap();

        let mut d = Deframer::new();
        let mut got = Vec::new();
        for b in &wire {
            d.feed(core::slice::from_ref(b), |ty, seq, p| {
                got.push((ty, seq, p.to_vec()))
            }); // one byte at a time
        }
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], (MsgType::Status, 7, vec![0u8, 2]));
        assert_eq!((got[1].0, got[1].1), (MsgType::Start, 9));
        assert!(d.dropped >= 1);
        assert!(encode(MsgType::Data, 0, &[0u8; MAX_PAYLOAD + 1], &mut Vec::new()).is_none());
    }

    #[test]
    fn deframer_never_panics_on_arbitrary_bytes() {
        let mut d = Deframer::new();
        let mut x = 0x1234_5678u32;
        let mut n = 0usize;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            // Bias towards SOF bytes so headers are reached.
            let b = match x & 7 {
                0 => 0x4E,
                1 => 0x58,
                _ => (x >> 8) as u8,
            };
            d.feed(&[b], |_, _, _| n += 1);
        }
        let _ = n;
    }

    #[test]
    fn descriptor_round_trips_and_binds_to_the_catalog() {
        let c = cat();
        let d = oximeter();
        let bytes = d.encode().unwrap();
        assert_eq!(Descriptor::parse(&bytes).unwrap(), d);
        // Truncated at every length and with a trailing byte: refused, no panic.
        for cut in 0..bytes.len() {
            assert!(Descriptor::parse(&bytes[..cut]).is_none(), "cut {cut}");
        }
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(Descriptor::parse(&extra).is_none());

        let b = bind(&d, &c).unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!(c.signals[b[0].slot].id, "spo2");
        assert_eq!(c.signals[b[1].slot].id, "pleth");
    }

    #[test]
    fn a_wrong_descriptor_is_refused_with_its_code() {
        let c = cat();
        let refusal = |f: &dyn Fn(&mut Descriptor)| {
            let mut d = oximeter();
            f(&mut d);
            bind(&d, &c).unwrap_err().code
        };
        assert_eq!(refusal(&|d| d.version = 9), "bad-version");
        assert_eq!(
            refusal(&|d| d.channels[0].id = "nosuch".into()),
            "unknown-input"
        );
        assert_eq!(refusal(&|d| d.channels[0].unit = "mmHg".into()), "bad-unit");
        assert_eq!(
            refusal(&|d| d.channels[0].kind = ChanKind::Wave),
            "bad-kind"
        );
        assert_eq!(refusal(&|d| d.channels[1].rate_hz = 50), "bad-rate");
        assert_eq!(refusal(&|d| d.channels[1].scale_exp = 7), "bad-scale");
        assert_eq!(refusal(&|d| d.channels[1].channel = 0), "dup-channel");
        assert_eq!(
            refusal(&|d| d.channels[1] = d.channels[0].clone()),
            "dup-channel"
        );
        assert_eq!(
            refusal(&|d| {
                d.channels[1] = d.channels[0].clone();
                d.channels[1].channel = 5;
            }),
            "dup-input"
        );
    }

    /// Found by the generated C project (2026-11-30): `temp_core` is `°C`
    /// in the catalog, which an ASCII description can never say, and `bis`
    /// has no unit, which a text field cannot carry.
    #[test]
    fn every_catalog_unit_has_an_ascii_wire_spelling() {
        assert_eq!(wire_unit("\u{b0}C"), "degC");
        assert_eq!(wire_unit("\u{b5}V"), "uV");
        assert_eq!(wire_unit("\u{3bc}S"), "uS");
        assert_eq!(wire_unit(""), "1");
        assert_eq!(wire_unit("mL/cmH2O"), "mL/cmH2O");
        let c = cat();
        let mut seen: Vec<(String, String)> = Vec::new();
        for s in &c.signals {
            let w = wire_unit(&s.unit);
            assert!(
                !w.is_empty()
                    && w.len() <= MAX_STR
                    && w.bytes()
                        .all(|b| (0x21..0x7F).contains(&b) && b != b',' && b != b'*'),
                "{}: unit {:?} -> {:?}",
                s.id,
                s.unit,
                w
            );
            // Two different catalog units never share a wire spelling.
            if let Some((u, _)) = seen.iter().find(|(u, x)| *x == w && *u != s.unit) {
                panic!("{:?} and {:?} both become {:?}", u, s.unit, w);
            }
            seen.push((s.unit.clone(), w));
        }
        // A sensor feeding a degree and a unit-less input binds, in both forms.
        let mut d = oximeter();
        d.channels = vec![
            chan(0, "temp_core", ChanKind::Numeric, "degC", -1, 0),
            chan(1, "bis", ChanKind::Numeric, "1", 0, 0),
        ];
        assert_eq!(bind(&d, &c).unwrap().len(), 2);
        d.channels[1].unit = String::new();
        assert_eq!(bind(&d, &c).unwrap_err().code, "bad-unit");
        assert!(matches!(
            crate::nxss_text::parse("NXC,1,bis,1,0"),
            Some(crate::nxss_text::TextMsg::Channel(_))
        ));
    }

    #[test]
    fn scaling_is_exact_rounded_and_never_wraps() {
        assert_eq!(to_x10(97, 0), Some(970));
        assert_eq!(to_x10(368, -1), Some(368));
        assert_eq!(to_x10(3675, -2), Some(368)); // half away from zero
        assert_eq!(to_x10(-3675, -2), Some(-368));
        assert_eq!(to_x10(3674, -2), Some(367));
        assert_eq!(to_x10(i32::MAX, 6), None);
        assert_eq!(to_x10(1, 7), None);
        // pleth range 0..1 (x10: 0..10), raw in 1/1000.
        assert_eq!(wave_i16(0, -3, (0, 10)), Some(i16::MIN));
        assert_eq!(wave_i16(1000, -3, (0, 10)), Some(i16::MAX));
        assert_eq!(wave_i16(500, -3, (0, 10)), Some(0)); // 32767.5 rounds up
        assert_eq!(wave_i16(99_999, -3, (0, 10)), Some(i16::MAX)); // clamps
        assert_eq!(wave_i16(-5, -3, (0, 10)), Some(i16::MIN));
        assert_eq!(wave_i16(1, 0, (10, 10)), None);
        // Agrees with the bus's inverse mapping at the ends.
        assert_eq!(
            crate::vitals_bus::wave_sample_x10(wave_i16(1000, -3, (0, 10)).unwrap(), (0, 10)),
            10
        );
    }

    #[test]
    fn data_and_status_are_length_checked() {
        let c = cat();
        let b = bind(&oximeter(), &c).unwrap();
        // channel 0, t=5, two i16 samples 97, 96.
        let p = [0u8, 5, 0, 0, 0, 2, 0, 97, 0, 96, 0];
        let (d, bound) = Data::parse(&p, &b).unwrap();
        assert_eq!((d.count, d.t_ms, bound.channel), (2, 5, 0));
        assert_eq!(d.raw(0, bound.sample), Some(97));
        assert_eq!(d.raw(1, bound.sample), Some(96));
        assert_eq!(d.raw(2, bound.sample), None);
        assert!(Data::parse(&p[..p.len() - 1], &b).is_none()); // short
        assert!(Data::parse(&[9, 0, 0, 0, 0, 1, 0, 1, 0], &b).is_none()); // unbound channel
        assert!(Data::parse(&[0, 0, 0, 0, 0, 0, 0], &b).is_none()); // empty

        assert_eq!(parse_status(&[0, 2]), Some((0, StatusCode::NoContact)));
        assert_eq!(
            parse_status(&[STATUS_DEVICE, 4]),
            Some((STATUS_DEVICE, StatusCode::LowBattery))
        );
        assert!(parse_status(&[0, 9]).is_none());
        assert!(parse_status(&[0]).is_none());
        assert!(status_allows_values(StatusCode::Ok));
        assert!(status_allows_values(StatusCode::LowBattery));
        assert!(!status_allows_values(StatusCode::NoContact));
        assert!(!status_allows_values(StatusCode::NotReady));
    }
}

/// NXSS end to end (2026-11-30): the emulated sensor through the host
/// session into a real bus, as `Origin::Sensor`.
mod nxss_session_tests {
    use crate::medical_catalog::Catalog;
    use crate::nxss_emu::Emu;
    use crate::nxss_host::{Phase, Publish, Session, LOST_MS};
    use crate::nxss_proto::{ChanKind, Descriptor, MsgType};
    use crate::vitals_bus::{violation_from, Bus, Origin, Quality};

    struct ToBus<'a> {
        bus: &'a mut Bus,
        now: u32,
        waves: usize,
    }
    impl Publish for ToBus<'_> {
        fn numeric(&mut self, slot: usize, x10: i32) {
            self.bus
                .publish_numeric(slot, x10, Quality::Ok, Origin::Sensor, self.now);
        }
        fn group(&mut self, slot: usize, parts: &[i32]) {
            self.bus
                .publish_group(slot, parts, Quality::Ok, Origin::Sensor, self.now);
        }
        fn wave(&mut self, slot: usize, samples: &[i16]) {
            self.waves += samples.len();
            self.bus
                .publish_wave(slot, samples, Quality::Ok, Origin::Sensor, self.now);
        }
        fn no_contact(&mut self, slot: usize, kind: ChanKind) {
            if kind == ChanKind::Numeric {
                self.bus
                    .publish_numeric(slot, 0, Quality::LeadOff, Origin::Sensor, self.now);
            }
        }
    }

    struct Rig {
        cat: Catalog,
        bus: Bus,
        host: Session,
        emu: Emu,
        waves: usize,
    }
    impl Rig {
        fn new() -> Rig {
            let cat =
                Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
            let bus = Bus::new(&cat, 10);
            Rig {
                cat,
                bus,
                host: Session::default(),
                emu: Emu::new(),
                waves: 0,
            }
        }
        /// Carry `to_emu` to the sensor and its answers back, then run both clocks.
        fn step(&mut self, now: u32, mut to_emu: Vec<u8>) {
            let mut to_host = Vec::new();
            self.host.tick(now, &mut to_emu);
            self.emu.on_bytes(&to_emu, &mut to_host);
            self.emu.tick(now, &mut to_host);
            self.deliver(now, &to_host);
        }
        fn deliver(&mut self, now: u32, to_host: &[u8]) {
            let mut out = ToBus {
                bus: &mut self.bus,
                now,
                waves: 0,
            };
            self.host.on_bytes(to_host, now, &self.cat, &mut out);
            self.waves += out.waves;
        }
        fn spo2(&self, now: u32) -> crate::vitals_bus::Reading {
            self.bus.numeric(self.bus.index("spo2").unwrap(), now)
        }
    }

    #[test]
    fn nothing_is_published_before_the_operator_confirms() {
        let mut r = Rig::new();
        let mut tx = Vec::new();
        r.host.start(0, &mut tx);
        r.step(0, tx);
        assert_eq!(r.host.phase(), Phase::Found);
        assert_eq!(r.host.descriptor().unwrap().model, "NXSS emulator");
        for t in (100..3000).step_by(100) {
            r.step(t, Vec::new());
        }
        assert_eq!(r.spo2(3000).quality, Quality::Disconnected);
        assert!(!r.bus.has_sensor());
    }

    #[test]
    fn confirmed_sensor_feeds_the_bus_as_sensor_origin_and_never_alarms() {
        let mut r = Rig::new();
        let mut tx = Vec::new();
        r.host.start(0, &mut tx);
        r.step(0, tx);
        let mut tx = Vec::new();
        assert!(r.host.confirm(10, &mut tx));
        r.emu.spo2 = 80; // below both shipped limits
        r.step(10, tx);
        for t in (100..=2000).step_by(100) {
            r.step(t, Vec::new());
        }
        assert_eq!(r.host.phase(), Phase::Streaming);
        let s = r.spo2(2000);
        assert_eq!(
            (s.value, s.quality, s.origin),
            (800, Quality::Ok, Origin::Sensor)
        );
        let i = r.bus.index("spo2").unwrap();
        assert!(violation_from(
            s.origin,
            &r.cat.signals[i].limits,
            None,
            s.value,
            None,
            None
        )
        .is_none());
        let pr = r.bus.numeric(r.bus.index("pr").unwrap(), 2000);
        assert_eq!((pr.value, pr.origin), (720, Origin::Sensor));
        // 100 Hz for 2 s, in 100 ms batches.
        assert!((200..=220).contains(&r.waves), "{}", r.waves);
        assert!(r.bus.has_sensor());
        assert_eq!(r.host.dropped_values, 0);
    }

    #[test]
    fn finger_off_shows_lead_off_and_an_unplugged_sensor_goes_stale() {
        let mut r = Rig::new();
        let mut tx = Vec::new();
        r.host.start(0, &mut tx);
        r.step(0, tx);
        let mut tx = Vec::new();
        r.host.confirm(10, &mut tx);
        r.step(10, tx);
        r.step(1100, Vec::new());
        assert_eq!(r.spo2(1100).quality, Quality::Ok);

        let mut to_host = Vec::new();
        r.emu.set_contact(false, &mut to_host);
        r.deliver(1200, &to_host);
        assert_eq!(r.spo2(1200).quality, Quality::LeadOff);
        for t in (1300..2500).step_by(100) {
            r.step(t, Vec::new());
        }
        assert_eq!(
            r.spo2(2500).quality,
            Quality::LeadOff,
            "no values while off"
        );

        let mut to_host = Vec::new();
        r.emu.set_contact(true, &mut to_host);
        r.deliver(2600, &to_host);
        r.step(3700, Vec::new());
        assert_eq!(r.spo2(3700).quality, Quality::Ok);

        // Unplugged: the host hears nothing more.
        let mut tx = Vec::new();
        r.host.tick(3700 + LOST_MS, &mut tx);
        assert_eq!(r.host.phase(), Phase::Lost);
        assert_eq!(r.spo2(10 * 60 * 1000).quality, Quality::Stale);
    }

    #[test]
    fn a_replugged_sensor_resumes_but_a_different_one_does_not() {
        let mut r = Rig::new();
        let mut tx = Vec::new();
        r.host.start(0, &mut tx);
        r.step(0, tx);
        let mut tx = Vec::new();
        r.host.confirm(10, &mut tx);
        r.step(10, tx);
        r.step(1100, Vec::new());
        assert_eq!(r.spo2(1100).quality, Quality::Ok);

        // Unplugged and powered up again: a fresh sensor, same identity.
        r.emu = Emu::new();
        r.emu.spo2 = 95;
        let mut t = 1100 + LOST_MS;
        let mut tx = Vec::new();
        r.host.tick(t, &mut tx); // -> Lost, hello
        assert_eq!(r.host.phase(), Phase::Lost);
        r.step(t, tx); // descriptor comes back
        t += 100;
        r.step(t, Vec::new()); // go
        assert_eq!(r.host.phase(), Phase::Streaming);
        for _ in 0..15 {
            t += 100;
            r.step(t, Vec::new());
        }
        assert_eq!(r.spo2(t).value, 950);

        // Now a different device answers on the same wire.
        t += LOST_MS;
        let mut tx = Vec::new();
        r.host.tick(t, &mut tx);
        assert_eq!(r.host.phase(), Phase::Lost);
        let mut other = Emu::descriptor();
        other.serial = "EMU-9999".into();
        let mut wire = Vec::new();
        crate::nxss_proto::encode(MsgType::Descriptor, 0, &other.encode().unwrap(), &mut wire)
            .unwrap();
        r.deliver(t, &wire);
        assert_eq!(r.host.phase(), Phase::Refused);
        assert_eq!(r.host.refusal().unwrap().code, "sensor-changed");
    }

    #[test]
    fn a_sensor_lying_about_a_unit_is_refused_and_feeds_nothing() {
        let mut r = Rig::new();
        let mut tx = Vec::new();
        r.host.start(0, &mut tx);
        let mut d: Descriptor = Emu::descriptor();
        d.channels[0].unit = "mmHg".into();
        let mut wire = Vec::new();
        crate::nxss_proto::encode(MsgType::Descriptor, 0, &d.encode().unwrap(), &mut wire).unwrap();
        r.deliver(5, &wire);
        assert_eq!(r.host.phase(), Phase::Refused);
        assert_eq!(r.host.refusal().unwrap().code, "bad-unit");
        let mut tx = Vec::new();
        assert!(!r.host.confirm(10, &mut tx));
        assert!(tx.is_empty());
    }
}

/// NXSS text lines (2026-11-30): a sensor written with `printf` reaches the
/// bus through the same session, checks and scaling as the binary form.
mod nxss_text_tests {
    use crate::medical_catalog::Catalog;
    use crate::nxss_host::{Phase, Publish, Session, Wire};
    use crate::nxss_proto::ChanKind;
    use crate::nxss_text::{checksum, encode_line, parse, LineReader, TextMsg};
    use crate::vitals_bus::{Bus, Origin, Quality};

    fn line(body: &str) -> Vec<u8> {
        let mut v = Vec::new();
        encode_line(body, &mut v);
        v
    }

    struct ToBus<'a>(&'a mut Bus, u32, usize);
    impl Publish for ToBus<'_> {
        fn numeric(&mut self, slot: usize, x10: i32) {
            self.0
                .publish_numeric(slot, x10, Quality::Ok, Origin::Sensor, self.1);
        }
        fn group(&mut self, slot: usize, parts: &[i32]) {
            self.0
                .publish_group(slot, parts, Quality::Ok, Origin::Sensor, self.1);
        }
        fn wave(&mut self, slot: usize, samples: &[i16]) {
            self.2 += samples.len();
            self.0
                .publish_wave(slot, samples, Quality::Ok, Origin::Sensor, self.1);
        }
        fn no_contact(&mut self, slot: usize, _: ChanKind) {
            self.0
                .publish_numeric(slot, 0, Quality::LeadOff, Origin::Sensor, self.1);
        }
    }

    #[test]
    fn lines_are_checksummed_bounded_and_resynchronise() {
        assert_eq!(checksum(b"NXE"), b'N' ^ b'X' ^ b'E');
        let mut wire = b"junk\r\n$NXD,0,97*00\r\n".to_vec(); // wrong checksum
        wire.extend(line("NXD,0,97"));
        wire.extend(b"$NXD,0,9"); // cut short by the next line
        wire.extend(line("NXE"));
        wire.extend(b"$");
        wire.extend(vec![b'1'; 600]); // too long
        wire.extend(b"\n");
        wire.extend(line("NXG"));
        let mut r = LineReader::new();
        let mut got = Vec::new();
        for b in &wire {
            r.feed(core::slice::from_ref(b), |s| got.push(s.to_string()));
        }
        assert_eq!(got, ["NXD,0,97", "NXE", "NXG"]);
        assert_eq!(r.dropped, 3);
        assert_eq!(
            parse("NXD,0,97"),
            Some(TextMsg::Data {
                channel: 0,
                values: "97"
            })
        );
        assert!(parse("NXD,0").is_none());
        assert!(parse("NXS,0,9").is_none());
        assert!(parse("NXQ,1").is_none());
        assert!(parse("NXE,1").is_none());
    }

    #[test]
    fn a_printf_sensor_reaches_the_bus() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let mut bus = Bus::new(&cat, 10);
        let mut host = Session::new(Wire::Text);
        let mut tx = Vec::new();
        host.start(0, &mut tx);
        assert_eq!(tx, line("NXH,1"));

        let mut rx = Vec::new();
        for l in [
            "NXI,1,Acme,Ox1,0001",
            "NXC,0,spo2,%,0",
            "NXC,1,nibp,mmHg,0",
            "NXC,2,pleth,a.u.,-3,100",
            "NXE",
        ] {
            rx.extend(line(l));
        }
        host.on_bytes(&rx, 1, &cat, &mut ToBus(&mut bus, 1, 0));
        assert_eq!(host.phase(), Phase::Found);
        assert_eq!(host.descriptor().unwrap().model, "Ox1");

        // Data before the operator confirmed is not published.
        host.on_bytes(&line("NXD,0,97"), 2, &cat, &mut ToBus(&mut bus, 2, 0));
        assert!(!bus.has_sensor());

        let mut tx = Vec::new();
        assert!(host.confirm(3, &mut tx));
        assert_eq!(tx, line("NXG"));
        let mut rx = Vec::new();
        for l in [
            "NXS,0,0",
            "NXS,1,0",
            "NXS,2,0",
            "NXD,0,97",
            "NXD,1,120,80,93",
            "NXD,2,0,250,500,750,1000",
        ] {
            rx.extend(line(l));
        }
        let mut out = ToBus(&mut bus, 10, 0);
        host.on_bytes(&rx, 10, &cat, &mut out);
        assert_eq!(out.2, 5);
        let spo2 = bus.numeric(bus.index("spo2").unwrap(), 10);
        assert_eq!(
            (spo2.value, spo2.quality, spo2.origin),
            (970, Quality::Ok, Origin::Sensor)
        );
        let mut bp = [0i32; 3];
        let r = bus.group(bus.index("nibp").unwrap(), 10, &mut bp);
        assert_eq!((bp, r.quality), ([1200, 800, 930], Quality::Ok));

        // A group with the wrong number of parts and a non-number are dropped whole.
        host.on_bytes(&line("NXD,1,120,80"), 11, &cat, &mut ToBus(&mut bus, 11, 0));
        host.on_bytes(&line("NXD,0,9x"), 11, &cat, &mut ToBus(&mut bus, 11, 0));
        assert_eq!(host.dropped_values, 2);
        assert_eq!(bus.numeric(bus.index("spo2").unwrap(), 11).value, 970);

        host.on_bytes(&line("NXS,0,2"), 12, &cat, &mut ToBus(&mut bus, 12, 0));
        assert_eq!(
            bus.numeric(bus.index("spo2").unwrap(), 12).quality,
            Quality::LeadOff
        );
    }

    /// Plug and play: the host does not know the form; it says hello in
    /// both and follows the sensor.
    #[test]
    fn the_wire_form_is_detected() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        // A text sensor.
        let mut bus = Bus::new(&cat, 10);
        let mut host = Session::new(Wire::Auto);
        let mut tx = Vec::new();
        host.start(0, &mut tx);
        assert!(
            tx.ends_with(&line("NXH,1")) && tx.starts_with(b"NX"),
            "hello in both forms"
        );
        let mut rx = b"\x00garbage".to_vec();
        for l in ["NXI,1,Acme,Ox1,0001", "NXC,0,spo2,%,0", "NXE"] {
            rx.extend(line(l));
        }
        // Delivered a byte at a time, as a UART would.
        for b in &rx {
            host.on_bytes(
                core::slice::from_ref(b),
                1,
                &cat,
                &mut ToBus(&mut bus, 1, 0),
            );
        }
        assert_eq!((host.phase(), host.wire()), (Phase::Found, Wire::Text));
        assert_eq!(host.dropped_frames(), 0);
        let mut tx = Vec::new();
        assert!(host.confirm(2, &mut tx));
        assert_eq!(
            tx,
            line("NXG"),
            "after detection only the sensor's form is used"
        );

        // A binary sensor (the emulator).
        let mut host = Session::new(Wire::Auto);
        let mut emu = crate::nxss_emu::Emu::new();
        let (mut tx, mut rx) = (Vec::new(), Vec::new());
        host.start(0, &mut tx);
        emu.on_bytes(&tx, &mut rx);
        host.on_bytes(&rx, 1, &cat, &mut ToBus(&mut bus, 1, 0));
        assert_eq!((host.phase(), host.wire()), (Phase::Found, Wire::Binary));
        // Starting again detects again.
        host.start(5, &mut Vec::new());
        assert_eq!(host.wire(), Wire::Auto);
    }

    #[test]
    fn a_text_sensor_with_a_wrong_unit_is_refused() {
        let cat =
            Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap();
        let mut bus = Bus::new(&cat, 10);
        let mut host = Session::new(Wire::Text);
        host.start(0, &mut Vec::new());
        let mut rx = line("NXI,1,Acme,Ox1,0001");
        rx.extend(line("NXC,0,spo2,percent,0"));
        rx.extend(line("NXE"));
        host.on_bytes(&rx, 1, &cat, &mut ToBus(&mut bus, 1, 0));
        assert_eq!(host.phase(), Phase::Refused);
        assert_eq!(host.refusal().unwrap().code, "bad-unit");
    }
}

/// Saved sensor binding (2026-11-30): strict file format and the
/// same-sensor rule for reconnecting after a reboot.
mod sensor_bind_tests {
    use crate::sensor_bind::Binding;

    fn b() -> Binding {
        Binding {
            transport: "emulator".into(),
            bed: 2,
            vendor: "NexusAI".into(),
            model: "NXSS emulator".into(),
            serial: "EMU-0001".into(),
            feeds: vec!["spo2".into(), "pr".into(), "pleth".into()],
        }
    }

    #[test]
    fn round_trips_and_rejects_anything_else() {
        let text = b().serialize().unwrap();
        assert_eq!(Binding::parse(&text).unwrap(), b());
        assert_eq!(Binding::parse("").unwrap_err(), "bad-magic");
        assert_eq!(Binding::parse("nxsources 2\n").unwrap_err(), "bad-magic");
        assert_eq!(
            Binding::parse(&text.replace("bed 2", "bed 9")).unwrap_err(),
            "bad-value"
        );
        assert_eq!(
            Binding::parse(&text.replace("bed 2", "bed x")).unwrap_err(),
            "bad-bed"
        );
        assert_eq!(
            Binding::parse(&text.replace("vendor", "vendr")).unwrap_err(),
            "bad-key"
        );
        assert_eq!(
            Binding::parse(&format!("{text}extra 1\n")).unwrap_err(),
            "truncated"
        );
        let cut = &text[..text.rfind("feeds").unwrap()];
        assert_eq!(Binding::parse(cut).unwrap_err(), "truncated");
        // Every prefix is rejected or equal: never a half-applied binding.
        for n in 0..text.len() {
            assert!(Binding::parse(&text[..n]).is_err(), "prefix {n}");
        }
        let mut bad = b();
        bad.model = "line\nbreak".into();
        assert!(bad.serialize().is_none());
        bad = b();
        bad.feeds.clear();
        assert!(bad.serialize().is_none());
    }

    #[test]
    fn only_the_confirmed_sensor_reconnects_by_itself() {
        let s = b();
        let feeds = s.feeds.clone();
        assert!(s.same_sensor("NexusAI", "NXSS emulator", "EMU-0001", &feeds));
        assert!(!s.same_sensor("NexusAI", "NXSS emulator", "EMU-0002", &feeds));
        assert!(!s.same_sensor("Other", "NXSS emulator", "EMU-0001", &feeds));
        assert!(!s.same_sensor("NexusAI", "NXSS emulator", "EMU-0001", &feeds[..2]));
    }
}

/// Sensor connection wizard (2026-11-30): pure state machine.
mod sensor_wizard_tests {
    use crate::sensor_wizard::{parse_answer, Act, Answer, PortInfo, Step, Wizard};

    fn port(name: &str, enabled: bool, needs: bool) -> PortInfo {
        PortInfo {
            name: name.into(),
            enabled,
            needs_enable: needs,
        }
    }
    fn says(a: &[Act]) -> String {
        a.iter()
            .filter_map(|x| match x {
                Act::Say(s) | Act::Ask(s) => Some(s.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn answers_are_lenient_and_cancel_always_works() {
        assert_eq!(parse_answer(" Yes! "), Answer::Yes);
        assert_eq!(parse_answer("N"), Answer::No);
        assert_eq!(parse_answer("CANCEL"), Answer::Cancel);
        assert_eq!(parse_answer("retry."), Answer::Retry);
        assert_eq!(parse_answer("maybe"), Answer::Other);
        let ports = [port("uart0", false, true), port("uart3", false, true)];
        for step_setup in 0..4 {
            let mut w = Wizard::default();
            w.start(&ports);
            if step_setup > 0 {
                w.reply("uart0", &ports);
            }
            if step_setup > 1 {
                w.reply("yes", &ports);
            }
            if step_setup > 2 {
                w.ran("bus enable uart0", true, &ports);
                w.scanned(true);
            }
            let a = w.reply("cancel", &ports);
            assert!(a.contains(&Act::End) && !w.active(), "step {step_setup}");
            assert!(a.contains(&Act::Run("vitals source cancel".into())));
        }
    }

    #[test]
    fn happy_path_enables_scans_and_connects_only_after_a_yes() {
        let ports = [port("uart0", false, true), port("uart3", false, true)];
        let mut w = Wizard::default();
        let a = w.start(&ports);
        assert!(says(&a).contains("uart0, uart3") && w.step == Step::Port);
        // A wrong port is asked again, a number picks by position.
        assert!(says(&w.reply("serial7", &ports)).contains("Please type one of"));
        let a = w.reply("2", &ports);
        assert_eq!(w.port, "uart3");
        let text = says(&a);
        assert!(text.contains("3.3 V") && text.contains("19200 baud") && text.contains("isolated"));
        assert!(
            text.contains("not known to this wizard"),
            "no invented pins"
        );
        // Not ready: asked again, nothing runs.
        let a = w.reply("hmm", &ports);
        assert!(a.iter().all(|x| matches!(x, Act::Ask(_))));
        // Ready: the port is enabled by the same command the operator would type.
        let a = w.reply("yes", &ports);
        assert!(a.contains(&Act::Run("bus enable uart3".into())));
        assert!(!a.iter().any(|x| matches!(x, Act::Scan(_))));
        let a = w.ran("bus enable uart3", true, &ports);
        assert_eq!(a, vec![Act::Scan("uart3".into())]);
        let a = w.scanned(true);
        assert!(says(&a).contains("UNVERIFIED SOURCE") && w.step == Step::Confirm);
        // Nothing but a yes connects.
        let a = w.reply("what?", &ports);
        assert!(a.iter().all(|x| matches!(x, Act::Ask(_))));
        let a = w.reply("yes", &ports);
        assert_eq!(a, vec![Act::Run("vitals source confirm".into())]);
        let a = w.ran("vitals source confirm", true, &ports);
        assert!(a.contains(&Act::End) && says(&a).contains("never raise an alarm") && !w.active());
    }

    #[test]
    fn already_enabled_port_is_scanned_at_once_and_a_no_connects_nothing() {
        let ports = [port("uart0", true, true)];
        let mut w = Wizard::default();
        let a = w.start(&ports); // one port: no question about it
        assert_eq!(w.port, "uart0");
        assert!(says(&a).contains("wired and powered"));
        assert_eq!(w.reply("yes", &ports), vec![Act::Scan("uart0".into())]);
        w.scanned(true);
        let a = w.reply("no", &ports);
        assert!(a.contains(&Act::Run("vitals source cancel".into())) && a.contains(&Act::End));
        assert!(!a
            .iter()
            .any(|x| *x == Act::Run("vitals source confirm".into())));
    }

    #[test]
    fn nothing_found_and_a_failed_enable_offer_a_retry() {
        let ports = [port("uart0", false, true)];
        let mut w = Wizard::default();
        w.start(&ports);
        w.reply("yes", &ports);
        let a = w.ran("bus enable uart0", false, &ports);
        assert_eq!(w.step, Step::Retry);
        assert!(says(&a).contains("could not be enabled"));
        let a = w.reply("retry", &ports);
        assert!(a.contains(&Act::Run("bus enable uart0".into())));
        w.ran("bus enable uart0", true, &ports);
        let a = w.scanned(false);
        assert!(says(&a).contains("TX and RX") && w.step == Step::Retry);
        assert_eq!(w.reply("no", &ports).last(), Some(&Act::End));
    }

    #[test]
    fn no_port_and_the_test_link() {
        let mut w = Wizard::default();
        let a = w.start(&[]);
        assert!(says(&a).contains("no sensor port") && a.contains(&Act::End) && !w.active());
        let mut w = Wizard::default();
        let a = w.start(&[port("uart", true, false)]);
        assert!(says(&a).contains("test link") && !says(&a).contains("3.3 V"));
    }
}

/// Sensor profiles (2026-12-01): the Rust parser, the Python mirror in
/// `tools/nxss_check.py` and the shared fixtures must agree.
mod sensor_profile_tests {
    use crate::sensor_profile::{find, parse};
    use crate::sensor_wizard::{Act, PortInfo, ProductInfo, Step, Wizard};

    const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sensor_profile");

    fn read(name: &str) -> String {
        std::fs::read_to_string(format!("{DIR}/{name}.json")).unwrap()
    }

    #[test]
    fn the_good_file_parses_and_every_bad_file_is_refused_with_its_code() {
        let list = parse(&read("good")).unwrap();
        assert_eq!(list.len(), 2);
        assert!(
            list[0].reviewed && list[0].signer == "Reviewer Name" && list[0].date == "2026-12-01"
        );
        assert!(!list[1].reviewed);
        assert_eq!(find(&list, "Acme", "Ox1").unwrap().id, "acme_ox1");
        assert!(find(&list, "Acme", "Other").is_none());

        let expected: std::collections::BTreeMap<String, String> =
            serde_like(&std::fs::read_to_string(format!("{DIR}/expected.json")).unwrap());
        assert!(expected.len() >= 13);
        for (name, code) in &expected {
            let e = parse(&read(name)).expect_err(name);
            assert_eq!(&e.code, code, "{name}");
        }
        // Every fixture on disk is listed (a new one cannot be forgotten).
        let on_disk = std::fs::read_dir(DIR)
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with("bad_"))
            .count();
        assert_eq!(on_disk, expected.len());
    }

    /// The expected-codes file is a flat string map; no JSON crate is mounted
    /// in this test crate.
    fn serde_like(text: &str) -> std::collections::BTreeMap<String, String> {
        let mut m = std::collections::BTreeMap::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split('"').collect();
            if parts.len() >= 4 {
                m.insert(parts[1].to_string(), parts[3].to_string());
            }
        }
        m
    }

    #[test]
    fn the_shipped_profile_list_is_valid() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/sensor_profiles.json"
        ))
        .unwrap();
        let list = parse(&text).unwrap();
        assert!(!list.is_empty());
        assert!(
            list.iter().all(|p| !p.reviewed),
            "nobody has signed a profile yet"
        );
    }

    fn product(label: &str, vendor: &str, model: &str, reviewed: bool) -> ProductInfo {
        ProductInfo {
            label: label.into(),
            vendor: vendor.into(),
            model: model.into(),
            steps: vec![
                "Join the grounds.".into(),
                "Use the sensor's own 3.3 V supply.".into(),
            ],
            reviewed,
            signer: if reviewed {
                "Reviewer".into()
            } else {
                String::new()
            },
            date: if reviewed {
                "2026-12-01".into()
            } else {
                String::new()
            },
        }
    }
    fn says(a: &[Act]) -> String {
        a.iter()
            .filter_map(|x| match x {
                Act::Say(s) | Act::Ask(s) => Some(s.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_wizard_shows_wiring_only_from_a_reviewed_profile() {
        let ports = [PortInfo {
            name: "uart0".into(),
            enabled: true,
            needs_enable: true,
        }];
        let mut w = Wizard::default();
        w.products = vec![
            product("Acme Ox1", "Acme", "Ox1", true),
            product("Draft T-1", "Draft Co", "T-1", false),
        ];
        let a = w.start(&ports);
        assert_eq!(w.step, Step::Product);
        assert!(
            says(&a).contains("1) Acme Ox1")
                && says(&a).contains("2) Draft T-1")
                && says(&a).contains("0) another")
        );
        // A wrong answer is asked again.
        assert!(says(&w.reply("seven", &ports)).contains("number from 0 to 2"));
        // Reviewed: its steps and who signed.
        let a = w.reply("1", &ports);
        let t = says(&a);
        assert!(
            t.contains("reviewed by Reviewer, 2026-12-01")
                && t.contains("1. Join the grounds.")
                && t.contains("3.3 V logic only")
        );
        // Back returns to the product list.
        assert!(says(&w.reply("back", &ports)).contains("which sensor product"));
        // Unreviewed: not shown, and it says why.
        let a = w.reply("2", &ports);
        let t = says(&a);
        assert!(
            t.contains("has not been reviewed")
                && !t.contains("Join the grounds")
                && t.contains("3.3 V logic only")
        );
        // Unsure: generic only.
        w.reply("back", &ports);
        let t = says(&w.reply("0", &ports));
        assert!(!t.contains("reviewed") && t.contains("not known to this wizard"));
    }

    #[test]
    fn a_different_sensor_than_the_chosen_product_is_called_out() {
        let ports = [PortInfo {
            name: "uart0".into(),
            enabled: true,
            needs_enable: true,
        }];
        let mut w = Wizard::default();
        w.products = vec![product("Acme Ox1", "Acme", "Ox1", true)];
        w.start(&ports);
        w.reply("1", &ports);
        w.reply("yes", &ports);
        let a = w.found("Other Co", "Z9");
        assert!(says(&a).contains("you chose Acme Ox1, but the sensor says it is Other Co Z9"));
        assert!(says(&a).contains("Connect this sensor") && w.step == Step::Confirm);
        // The right product: no warning.
        let mut w = Wizard::default();
        w.products = vec![product("Acme Ox1", "Acme", "Ox1", true)];
        w.start(&ports);
        w.reply("1", &ports);
        w.reply("yes", &ports);
        assert!(!says(&w.found("Acme", "Ox1")).contains("you chose"));
    }
}

/// `monitor <template> sources` (2026-12-01): what a screen names and what
/// feeds it.
mod monitor_sources_tests {
    use crate::medical_catalog::Catalog;
    use crate::monitor_sources::{feed_name, inputs, report, Feed, Status};
    use crate::ui_markup;

    fn cat() -> Catalog {
        Catalog::parse(include_bytes!("../.agents/nexusai/medical/signals.json")).unwrap()
    }
    fn preset(name: &str) -> ui_markup::Doc {
        let text = std::fs::read_to_string(format!(
            "{}/.agents/nexusai/medical/presets/{name}.nxui",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        ui_markup::parse(&text).unwrap()
    }

    #[test]
    fn a_screen_names_each_input_once_including_comma_lists() {
        let ids = inputs(&preset("icu_bedside"));
        for want in [
            "ecg_ii",
            "pleth",
            "hr",
            "spo2",
            "nibp",
            "rr",
            "infusion_1",
            "uo",
            "ebl",
        ] {
            assert!(ids.iter().any(|i| i == want), "{want} in {ids:?}");
        }
        assert_eq!(
            ids.len(),
            ids.iter().collect::<std::collections::BTreeSet<_>>().len()
        );
        // Quoted comma lists split: wave_stack src="eeg_f3,eeg_f4,...".
        let eeg = inputs(&preset("eeg_montage"));
        assert!(
            eeg.iter().any(|i| i == "eeg_f3") && eeg.iter().any(|i| i == "eeg_o2"),
            "{eeg:?}"
        );
        assert!(!eeg.iter().any(|i| i.contains('"') || i.contains(',')));
    }

    #[test]
    fn every_shipped_screen_names_catalog_inputs() {
        let c = cat();
        let dir = format!(
            "{}/.agents/nexusai/medical/presets",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut screens = 0;
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().and_then(|x| x.to_str()) != Some("nxui") {
                continue;
            }
            screens += 1;
            let doc = ui_markup::parse(&std::fs::read_to_string(&p).unwrap()).unwrap();
            let ids = inputs(&doc);
            // The names that are catalog inputs are the screen's signals; the
            // rest (an image or cine source) are not signals and are skipped.
            let sig = ids
                .iter()
                .filter(|i| c.signals.iter().any(|s| &s.id == *i))
                .count();
            assert!(sig > 0 || ids.is_empty(), "{}: {ids:?}", p.display());
        }
        assert!(screens >= 40, "{screens} screens");
    }

    #[test]
    fn the_report_says_what_is_connected_and_what_is_missing() {
        let ids: Vec<String> = ["hr", "spo2", "pleth", "photo"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let lines = report("icu_bedside", &ids, |id| match id {
            "hr" => Some(Status {
                feed: Feed::Simulator,
                quality: "ok",
            }),
            "spo2" => Some(Status {
                feed: Feed::Sensor,
                quality: "ok",
            }),
            "pleth" => Some(Status {
                feed: Feed::Nothing,
                quality: "disconnected",
            }),
            _ => None, // not a catalog input: skipped
        });
        let text = lines.join("\n");
        assert!(text.contains("shows 3 input(s)"), "{text}");
        assert!(
            text.contains("hr     simulator") && text.contains("spo2   sensor (UNVERIFIED)"),
            "{text}"
        );
        assert!(text.contains("pleth  nothing connected"), "{text}");
        assert!(text.contains("1 input(s) have no source: pleth"), "{text}");
        assert!(text.contains("vitals source wizard") && !text.contains("photo"));
        // Nothing missing: no instruction to connect anything.
        let ok = report("x", &["hr".to_string()], |_| {
            Some(Status {
                feed: Feed::SafetyMcu,
                quality: "ok",
            })
        });
        assert!(
            ok.join("\n").contains("every input has a source") && !ok.join("\n").contains("wizard")
        );
        assert_eq!(
            report("x", &["a".to_string()], |_| None),
            vec!["monitor: x names no signal inputs".to_string()]
        );
        assert_eq!(feed_name(Feed::Nothing), "nothing connected");
    }
}

/// Medical listener message channels (2026-12-06): the pure leaf behind
/// `mllp.open()` / `ieee11073.open()` / `dicom.open()`.
mod med_chan_tests {
    use crate::med_chan::*;

    #[test]
    fn discarding_counts_what_the_reader_did_not_get() {
        let mut r = Ring::new(4, 64);
        for _ in 0..3 {
            let _ = r.offer(Msg {
                conn: ConnId { slot: 0, gen: 1 },
                peer: [0; PEER_LEN],
                data: vec![1; 8],
            });
        }
        r.discard();
        assert!(r.is_empty());
        assert_eq!((r.dropped(), r.take_drop_burst()), (3, 3));
    }

    /// Security review 2026-12-12: the script file calls decide "is this
    /// the DICOM store" on path components, never on a string prefix.
    #[test]
    fn dicom_store_path_is_decided_on_components() {
        for inside in [
            "/rec/dicom",
            "/rec/dicom/",
            "/rec/dicom/1.2.3.dcm",
            "//rec//dicom//1.2.3.dcm",
            "/rec/./dicom/x",
            "/./rec/dicom",
        ] {
            assert!(is_dicom_store_path(inside), "{inside}");
        }
        for outside in [
            "",
            "/",
            "/rec",
            "/rec/",
            "/rec/dicomX",
            "/rec/dicom.bak/1.dcm",
            "/rec/video/dicom",
            "/var/rec/dicom",
            "rec/dicom/1.dcm",
            "/REC/DICOM",
        ] {
            assert!(!is_dicom_store_path(outside), "{outside}");
        }
        // The store and the directories above it never move from a script.
        for fixed in [
            "/",
            "//",
            "/rec",
            "/rec/",
            "/./rec",
            "/rec/dicom",
            "/rec//dicom/",
        ] {
            assert!(is_dicom_store_root_or_above(fixed), "{fixed}");
        }
        for free in [
            "",
            "rec",
            "/var",
            "/rec/video",
            "/rec/dicom/1.dcm",
            "/rec/dicomX",
        ] {
            assert!(!is_dicom_store_root_or_above(free), "{free}");
        }
    }

    fn msg(slot: u8, gen: u32, data: &[u8]) -> Msg {
        Msg {
            conn: ConnId { slot, gen },
            peer: [7u8; PEER_LEN],
            data: data.to_vec(),
        }
    }

    fn hold(data: &[u8], ok: &[u8], busy: &[u8], deadline_ms: u64) -> Hold {
        Hold {
            msg: msg(0, 1, data),
            ack_ok: ok.to_vec(),
            ack_busy: busy.to_vec(),
            deadline_ms,
        }
    }

    #[test]
    fn ring_bounds_and_drop_count() {
        let mut r = Ring::new(2, 10);
        assert_eq!(r.offer(msg(0, 1, b"aaaa")), Offer::Taken);
        assert_eq!(r.offer(msg(0, 1, b"bbbbbbb")), Offer::Full); // 4+7 > 10
        assert_eq!(r.offer(msg(0, 1, &[0u8; 11])), Offer::TooLarge);
        assert_eq!(r.dropped(), 1); // TooLarge is not a drop
        assert_eq!(r.offer(msg(0, 1, b"cc")), Offer::Taken);
        assert_eq!(r.offer(msg(0, 1, b"d")), Offer::Full); // message count
        assert_eq!(r.take_drop_burst(), 2);
        assert_eq!(r.take_drop_burst(), 0);
        assert_eq!(r.dropped(), 2);
        assert_eq!(r.front_len(), Some(4));
        assert_eq!(r.pop().unwrap().data, b"aaaa");
        assert_eq!(r.pop().unwrap().data, b"cc");
        assert_eq!(r.front_len(), None);
        assert!(r.pop().is_none());
        // Space is given back by pop.
        assert_eq!(r.offer(msg(0, 1, &[1u8; 10])), Offer::Taken);
        r.clear();
        assert!(r.pop().is_none());
        assert_eq!(r.len(), 0);
    }

    #[test]
    fn conn_id_round_trip_and_stale_gen() {
        let a = ConnId { slot: 2, gen: 7 };
        assert_eq!(ConnId::from_u64(a.to_u64()), Some(a));
        assert_ne!(a, ConnId { slot: 2, gen: 8 });
        // Bits above slot+gen are not a valid handle.
        assert_eq!(ConnId::from_u64(1 << 60), None);
    }

    #[test]
    fn zeroize_clears_and_empties() {
        let mut v = b"PHI".to_vec();
        zeroize(&mut v);
        assert!(v.is_empty());
    }

    #[test]
    fn hold_take_gives_ok_ack() {
        let mut h = HoldSlot::new();
        assert!(!h.is_pending());
        h.arm(hold(b"MSH", b"OK", b"BUSY", 5000));
        assert!(h.is_pending());
        assert_eq!(h.data_len(), Some(3));
        let (m, ack) = h.take().unwrap();
        assert_eq!(m.data, b"MSH");
        assert_eq!(ack, b"OK");
        assert!(!h.is_pending());
        assert!(h.take().is_none());
    }

    #[test]
    fn hold_expire_gives_busy_ack_and_zeroes() {
        let mut h = HoldSlot::new();
        h.arm(hold(b"MSH", b"OK", b"BUSY", 5000));
        assert!(matches!(h.expire(4999), HoldEvent::None));
        assert!(matches!(h.expire(5000), HoldEvent::SendAck(a) if a == b"BUSY"));
        assert!(!h.is_pending());
        assert!(matches!(h.expire(9000), HoldEvent::None));
    }

    #[test]
    fn hold_abandon_gives_busy_ack() {
        let mut h = HoldSlot::new();
        assert!(matches!(h.abandon(), HoldEvent::None));
        h.arm(hold(b"MSH", b"OK", b"BUSY", 5000));
        assert!(matches!(h.abandon(), HoldEvent::SendAck(a) if a == b"BUSY"));
        assert!(!h.is_pending());
    }

    #[test]
    fn hold_reset_gives_nothing() {
        let mut h = HoldSlot::new();
        h.arm(hold(b"MSH", b"OK", b"BUSY", 5000));
        h.reset();
        assert!(!h.is_pending());
        assert!(h.take().is_none());
    }

    // ── Task 2: outbound cursor + lock-step gate ────────────────────────

    #[test]
    fn outbuf_splits_64k_across_small_spaces() {
        let data: Vec<u8> = (0..65536u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut o = OutBuf::new();
        assert!(o.is_idle());
        assert!(o.load(data.clone()));
        assert!(!o.is_idle());
        // No room beyond the record overhead: nothing to send this poll.
        assert!(o.next_chunk(TLS_RECORD_OVERHEAD).is_none());
        let mut got = Vec::new();
        let mut rounds = 0;
        while let Some(c) = o.next_chunk(4096) {
            assert!(!c.is_empty());
            assert!(c.len() <= 4096 - TLS_RECORD_OVERHEAD);
            let n = c.len();
            got.extend_from_slice(c);
            o.advance(n);
            rounds += 1;
            assert!(rounds < 1000);
        }
        assert_eq!(got, data);
        assert!(o.is_idle());
    }

    #[test]
    fn outbuf_refuses_second_load() {
        let mut o = OutBuf::new();
        assert!(o.load(vec![1, 2, 3]));
        assert!(!o.load(vec![4]));
        o.reset();
        assert!(o.is_idle());
        assert!(o.load(vec![4]));
        // An empty message is nothing to send and leaves the cursor idle.
        let mut e = OutBuf::new();
        assert!(e.load(Vec::new()));
        assert!(e.is_idle());
    }

    #[test]
    fn send_gate_lock_step() {
        let mut g = SendGate::new();
        assert!(g.may_send());
        g.sent();
        assert!(!g.may_send());
        g.ack_seen();
        assert!(g.may_send());
        g.sent();
        g.reset();
        assert!(g.may_send());
    }

    // ── Task 3: what the MLLP listener does with a complete frame ───────

    /// Final review I-1 (2026-12-06): a script sent a message and left; the
    /// peer's ACK arrives with no reader.  It must clear the lock-step gate
    /// and get NO answer (an AA for an ACK loops between two endpoints).
    #[test]
    fn mllp_plan_peer_ack_after_the_reader_left_is_dropped() {
        let cap = MLLP_RECV_MAX;
        assert_eq!(
            mllp_plan(true, false, 10, true, true, cap),
            MllpPlan::DropAck
        );
        // No script ever sent on this connection: unchanged wire behaviour.
        assert_eq!(
            mllp_plan(true, false, 10, true, false, cap),
            MllpPlan::AckNow
        );
        // A non-ACK while awaiting is an ordinary message.
        assert_eq!(
            mllp_plan(true, false, 10, false, true, cap),
            MllpPlan::AckNow
        );
        // With a reader the ACK is still delivered.
        assert_eq!(
            mllp_plan(true, true, 10, true, true, cap),
            MllpPlan::DeliverNoAck
        );
    }

    /// Final review I-2 (2026-12-06): while a script APDU drains, inbound
    /// 11073 bytes are still taken out of the 4 KiB TLS buffer (which drops
    /// overflow silently) but never past the reassembly cap.
    #[test]
    fn phd_rx_take_keeps_reading_while_draining_but_never_past_the_cap() {
        assert_eq!(phd_rx_take(0, 100, 40, true), 40);
        assert_eq!(phd_rx_take(80, 100, 40, true), 20);
        assert_eq!(phd_rx_take(100, 100, 40, true), 0);
        // Idle: a full chunk, so the caller's overflow abort still fires.
        assert_eq!(phd_rx_take(80, 100, 40, false), 40);
        assert_eq!(phd_rx_take(100, 100, 40, false), 40);
    }

    #[test]
    fn mllp_plan_table() {
        let cap = MLLP_RECV_MAX;
        assert_eq!(
            mllp_plan(false, true, 10, false, false, cap),
            MllpPlan::AckNow
        );
        assert_eq!(
            mllp_plan(true, false, 10, false, false, cap),
            MllpPlan::AckNow
        );
        assert_eq!(
            mllp_plan(true, true, 10, true, false, cap),
            MllpPlan::DeliverNoAck
        );
        assert_eq!(
            mllp_plan(true, true, cap + 1, false, false, cap),
            MllpPlan::RefuseTooLarge
        );
        assert_eq!(
            mllp_plan(true, true, cap, false, false, cap),
            MllpPlan::Hold
        );
        assert_eq!(mllp_plan(true, true, 10, false, false, cap), MllpPlan::Hold);
        // No reader: an ACK frame is answered exactly as today.
        assert_eq!(
            mllp_plan(true, false, 10, true, false, cap),
            MllpPlan::AckNow
        );
        // MSH-9 "ACK" with or without trigger/structure components.
        assert!(msh9_is_ack("ACK"));
        assert!(msh9_is_ack("ACK^A01^ACK"));
        assert!(!msh9_is_ack("ORU^R01^ORU_R01"));
        assert!(!msh9_is_ack("ACKX"));
        assert!(!msh9_is_ack(""));
    }

    // ── Task 4: the saved operator switch ────────────────────────────────

    #[test]
    fn medstream_conf_round_trip() {
        let all = Switches {
            mllp: true,
            ieee11073: true,
            dicom: true,
            fhir: true,
            dicom_get: true,
            agent: true,
            smart: true,
            smart_only: true,
            hide_done_exams: true,
        };
        let some = Switches {
            mllp: true,
            dicom: true,
            smart: true,
            ..Switches::default()
        };
        assert_eq!(
            conf_render(some),
            "mllp=on\nieee11073=off\ndicom=on\nfhir=off\ndicom-get=off\nagent=off\nsmart=on\nsmart_only=off\nhide-done-exams=off\nend\n"
        );
        for s in [all, some, Switches::default()] {
            assert_eq!(conf_parse(&conf_render(s)), Some(s));
        }
        assert_eq!(conf_parse("mllp=on\n"), None); // cut short: no `end`
        assert_eq!(conf_parse("mllp=maybe\nend\n"), None);
        assert_eq!(conf_parse("bogus=on\nend\n"), None);
        // Cut at any byte: nothing may be half-applied.
        let text = conf_render(all);
        for n in 0..text.len() - 1 {
            assert_eq!(conf_parse(&text[..n]), None, "{n}");
        }
        // A switch the file does not name stays off.
        let off = Switches::default();
        assert_eq!(
            conf_parse("dicom=on\nend\n"),
            Some(Switches { dicom: true, ..off })
        );
        // A file saved before the `fhir` switch existed keeps its listeners
        // and leaves remote FHIR reads off.
        assert_eq!(
            conf_parse("mllp=on\nieee11073=on\ndicom=on\nend\n"),
            Some(Switches {
                mllp: true,
                ieee11073: true,
                dicom: true,
                ..off
            })
        );
        // One saved before the site's `agent` switch leaves the agent off.
        assert_eq!(
            conf_parse("fhir=on\nend\n"),
            Some(Switches { fhir: true, ..off })
        );
        // One saved before SMART (2026-12-23): five lines, SMART off.
        assert_eq!(
            conf_parse("mllp=off\nieee11073=off\ndicom=off\nfhir=on\nagent=on\nend\n"),
            Some(Switches {
                fhir: true,
                agent: true,
                ..off
            })
        );
        // Remote FHIR reads allowed earlier do not release images, and the
        // other way round.
        assert_eq!(
            conf_parse("dicom-get=on\nend\n"),
            Some(Switches {
                dicom_get: true,
                ..off
            })
        );
        assert_eq!(conf_parse("fhir=on\n"), None);
        assert_eq!(conf_parse(""), None);
    }

    #[test]
    fn medstream_switch_origin_rules() {
        use SwitchOrigin::{Agent, Person};
        let both = [(false, false), (false, true), (true, false), (true, true)];
        for (vendor, site) in both {
            // A person at the local console, whatever the agent settings.
            assert_eq!(switch_origin(true, false, false, vendor, site), Ok(Person));
            // Not the local console: nobody.
            for agent in [false, true] {
                assert!(switch_origin(false, agent, false, vendor, site).is_err());
                assert!(switch_origin(false, agent, true, vendor, site).is_err());
            }
            // A captured line that is not the agent's stays refused.
            assert!(switch_origin(true, false, true, vendor, site).is_err());
            // The agent: only with the vendor's signature AND the site's yes.
            for captured in [false, true] {
                let got = switch_origin(true, true, captured, vendor, site);
                if vendor && site {
                    assert_eq!(got, Ok(Agent));
                } else {
                    assert!(got.is_err());
                }
            }
        }
        // The two refusals name the missing half.
        assert!(switch_origin(true, true, true, false, true)
            .unwrap_err()
            .contains("vendor-signed"));
        assert!(switch_origin(true, true, true, true, false)
            .unwrap_err()
            .contains("no Admin has allowed"));
    }

    #[test]
    fn medstream_agent_never_carries_a_sign_in() {
        assert!(agent_line_ok("disable fhir"));
        assert!(!agent_line_ok("disable fhir --by a b 123456"));
        assert!(!agent_line_ok("disable fhir\t--by a b 123456"));
        // The operator's answer: exactly three words.
        assert_eq!(
            signin_command("medstream disable fhir", "  alice  s3cret 123456 ").as_deref(),
            Some("medstream disable fhir --by alice s3cret 123456")
        );
        assert_eq!(signin_command("medstream disable fhir", ""), None);
        assert_eq!(
            signin_command("medstream disable fhir", "alice s3cret"),
            None
        );
        assert_eq!(signin_command("medstream disable fhir", "a b c d"), None);
        assert_eq!(signin_command("medstream disable fhir", "no"), None);
        // No second `--by` smuggled in.
        assert_eq!(signin_command("medstream disable fhir", "--by a b"), None);
    }

    #[test]
    fn medstream_agent_permission_body() {
        assert!(agent_conf_parse("agent-switch=on\nend\n"));
        assert!(!agent_conf_parse("agent-switch=off\nend\n"));
        assert!(!agent_conf_parse("agent-switch=on\n")); // cut short
        assert!(!agent_conf_parse("agent-switch=on\nend\nmore\n"));
        assert!(!agent_conf_parse("agent-switch=ON\nend\n"));
        assert!(!agent_conf_parse("fhir=on\nend\n"));
        assert!(!agent_conf_parse(""));
    }

    // ── Task 5: 11073 send rule, DICOM notice ────────────────────────────

    #[test]
    fn phd_send_rules_and_dicom_notice() {
        assert!(phd_script_may_send(0xE700)); // PRST
        assert!(!phd_script_may_send(0xE200)); // AARQ
        assert!(!phd_script_may_send(0xE300)); // AARE
        assert!(!phd_script_may_send(0xE400)); // RLRQ
        assert!(!phd_script_may_send(0xE500)); // RLRE
        assert!(!phd_script_may_send(0xE600)); // ABRT
        assert_eq!(
            dicom_notice("/rec/dicom/1.2.3.dcm", "1.2.840", "1.2.3", 42),
            br#"{"path":"/rec/dicom/1.2.3.dcm","sop_class":"1.2.840","sop_instance":"1.2.3","size":42}"#
        );
    }
}

mod live_pane_tests {
    use super::live_pane::*;

    #[test]
    fn choose_table() {
        let ok = PathInputs {
            overlay_enabled: true,
            overlay_geometry_ok: true,
            covered: false,
            rga_present: true,
            has_pair: true,
        };
        assert_eq!(choose(&ok), Path::Overlay);
        assert_eq!(
            choose(&PathInputs {
                covered: true,
                ..ok
            }),
            Path::FbRga
        );
        assert_eq!(
            choose(&PathInputs {
                overlay_enabled: false,
                ..ok
            }),
            Path::FbRga
        );
        assert_eq!(
            choose(&PathInputs {
                overlay_geometry_ok: false,
                ..ok
            }),
            Path::FbRga
        );
        assert_eq!(
            choose(&PathInputs {
                overlay_enabled: false,
                rga_present: false,
                ..ok
            }),
            Path::FbCpu
        );
        assert_eq!(
            choose(&PathInputs {
                has_pair: false,
                ..ok
            }),
            Path::None
        );
        assert_eq!(Path::Overlay.label(), "overlay");
        assert_eq!(Path::FbRga.label(), "fb-rga");
        assert_eq!(Path::FbCpu.label(), "fb-cpu");
        assert_eq!(Path::None.label(), "none");
    }

    #[test]
    fn contain_letterboxes() {
        let pane = Rect {
            x: 0,
            y: 0,
            w: 800,
            h: 600,
        };
        let (dst, crop) = fit(3840, 2160, pane, false);
        assert_eq!((dst.x, dst.y, dst.w, dst.h), (0, 75, 800, 450));
        assert_eq!((crop.x, crop.y, crop.w, crop.h), (0, 0, 3840, 2160));
        // Tall source pillarboxes.
        let (dst, _) = fit(600, 800, pane, false);
        assert_eq!((dst.x, dst.y, dst.w, dst.h), (175, 0, 450, 600));
    }

    #[test]
    fn cover_maps_boxes() {
        let pane = Rect {
            x: 10,
            y: 20,
            w: 400,
            h: 300,
        };
        let (dst, crop) = fit(1920, 1080, pane, true);
        assert_eq!(dst, pane);
        assert_eq!((crop.y, crop.h), (0, 1080));
        assert_eq!((crop.w, crop.x), (1440, 240));
        // Box fully outside the crop is dropped; one straddling is clipped.
        assert_eq!(
            map_box(
                Rect {
                    x: 0,
                    y: 0,
                    w: 200,
                    h: 100
                },
                crop,
                dst
            ),
            None
        );
        let b = map_box(
            Rect {
                x: 240,
                y: 0,
                w: 1440,
                h: 1080,
            },
            crop,
            dst,
        )
        .unwrap();
        assert_eq!(
            b,
            Rect {
                x: 10,
                y: 20,
                w: 400,
                h: 300
            }
        );
        let half = map_box(
            Rect {
                x: 960,
                y: 540,
                w: 480,
                h: 270,
            },
            crop,
            dst,
        )
        .unwrap();
        assert_eq!(
            half,
            Rect {
                x: 10 + 200,
                y: 20 + 150,
                w: 133,
                h: 75
            }
        );
        let clipped = map_box(
            Rect {
                x: 100,
                y: 0,
                w: 240,
                h: 108,
            },
            crop,
            dst,
        )
        .unwrap();
        assert_eq!((clipped.x, clipped.w), (10, 27));
    }

    #[test]
    fn banner_table() {
        assert_eq!(banner(1000, Some(500), Some(900), true), Banner::None);
        assert_eq!(banner(1000, Some(499), Some(900), true), Banner::Paused);
        assert_eq!(banner(1000, None, Some(900), true), Banner::Paused);
        assert_eq!(banner(1000, Some(900), Some(499), true), Banner::NoSignal);
        assert_eq!(banner(1000, Some(900), None, true), Banner::NoSignal);
        assert_eq!(banner(1000, Some(900), Some(900), false), Banner::AiOff);
    }

    #[test]
    fn warning_text() {
        let (t, c) = warning(45);
        assert_eq!(t, "AI ON - PICTURE DELAYED 45 ms");
        assert_eq!(c, 0xFFFF_C400);
        assert_eq!(warning(100).1, 0xFFFF_C400);
        assert_eq!(warning(101).1, 0xFFD0_2020);
    }

    #[test]
    fn rate_meter_60() {
        let mut m = RateMeter::new();
        assert_eq!(m.fps_x10(0), 0);
        for k in 0..60u64 {
            m.tick(k * 1000 / 60 + 1);
        }
        assert_eq!(m.fps_x10(1000), 600);
        // Everything ages out.
        assert_eq!(m.fps_x10(3000), 0);
    }

    #[test]
    fn cover_or_move_forces_fb() {
        let a = Rect {
            x: 10,
            y: 20,
            w: 320,
            h: 180,
        };
        let mut f = OverlayFlip::new();
        // Off / covered before anything is shown: plain framebuffer.
        assert_eq!(f.step(false, a, true, true, 0), OverlayStep::Fb);
        // First pair: buffer 0, shown.
        assert_eq!(f.step(true, a, true, true, 0), OverlayStep::Show(0));
        // Next pair before the show latched: skipped, never written.
        assert_eq!(f.step(true, a, true, false, 0), OverlayStep::Skip);
        assert_eq!(f.step(true, a, false, false, 0), OverlayStep::Keep);
        // Latched: the other buffer is written.
        assert_eq!(f.step(true, a, true, true, 0), OverlayStep::Flip(1));
        assert_eq!(f.step(true, a, true, true, 0), OverlayStep::Flip(0));
        assert_eq!(f.step(true, a, false, true, 0), OverlayStep::Keep);
        // Covered: hidden once, then framebuffer.
        assert_eq!(f.step(false, a, true, true, 0), OverlayStep::Hide);
        assert!(!f.shown());
        assert_eq!(f.step(false, a, true, true, 0), OverlayStep::Fb);
        // Uncovered again: a fresh show.
        assert_eq!(f.step(true, a, true, true, 0), OverlayStep::Show(0));
        // Moved: hidden, this draw goes to the framebuffer.
        let b = Rect { x: 11, ..a };
        assert_eq!(f.step(true, b, true, true, 0), OverlayStep::Hide);
        assert_eq!(f.step(true, b, true, true, 0), OverlayStep::Show(0));
        // Resized: same.
        let c = Rect { w: 300, ..b };
        assert_eq!(f.step(true, c, false, true, 0), OverlayStep::Hide);
        // Hardware refusal resets.
        assert_eq!(f.step(true, c, true, true, 0), OverlayStep::Show(0));
        f.refused();
        assert!(!f.shown());
        assert_eq!(f.step(true, c, false, true, 0), OverlayStep::Fb);
    }

    #[test]
    fn unlatched_flip_is_bounded() {
        let a = Rect {
            x: 0,
            y: 0,
            w: 64,
            h: 36,
        };
        // By skips.
        let mut f = OverlayFlip::new();
        assert_eq!(f.step(true, a, true, true, 0), OverlayStep::Show(0));
        assert_eq!(f.step(true, a, true, false, 10), OverlayStep::Skip);
        assert_eq!(f.step(true, a, true, false, 20), OverlayStep::Skip);
        assert_eq!(f.step(true, a, true, false, 30), OverlayStep::Stuck);
        assert!(f.stuck() && !f.shown());
        // Latched off for the pane, even when usable again.
        assert_eq!(f.step(true, a, true, true, 40), OverlayStep::Fb);
        // By time, without new pairs.
        let mut f = OverlayFlip::new();
        assert_eq!(f.step(true, a, true, true, 1000), OverlayStep::Show(0));
        assert_eq!(f.step(true, a, false, false, 1100), OverlayStep::Keep);
        assert_eq!(f.step(true, a, false, false, 1101), OverlayStep::Stuck);
        // A latch in time resets the skip count.
        let mut f = OverlayFlip::new();
        assert_eq!(f.step(true, a, true, true, 0), OverlayStep::Show(0));
        assert_eq!(f.step(true, a, true, false, 5), OverlayStep::Skip);
        assert_eq!(f.step(true, a, true, false, 6), OverlayStep::Skip);
        assert_eq!(f.step(true, a, true, true, 7), OverlayStep::Flip(1));
        assert_eq!(f.step(true, a, true, false, 8), OverlayStep::Skip);
        assert_eq!(f.step(true, a, true, false, 9), OverlayStep::Skip);
        assert!(!f.stuck());
    }

    #[test]
    fn lag_counts_from_picture_on_screen() {
        let a = Rect {
            x: 0,
            y: 0,
            w: 64,
            h: 36,
        };
        let mut f = OverlayFlip::new();
        // Not shown: the framebuffer pair.
        assert_eq!(f.screen_capture_ms(500), 500);
        assert_eq!(f.step(true, a, true, true, 0), OverlayStep::Show(0));
        f.wrote(0, 100);
        // Show not latched yet: the older of fb and buffer 0.
        assert_eq!(f.screen_capture_ms(100), 100);
        // Skip: fb holds a newer pair (200), the screen still the old one.
        assert_eq!(f.step(true, a, true, false, 10), OverlayStep::Skip);
        assert_eq!(f.screen_capture_ms(200), 100);
        // Latched, flip to buffer 1 with the 200 pair, not latched: 100.
        assert_eq!(f.step(true, a, true, true, 20), OverlayStep::Flip(1));
        f.wrote(1, 200);
        assert_eq!(f.screen_capture_ms(200), 100);
        // Latched: the 200 pair is on screen.
        assert_eq!(f.step(true, a, false, true, 30), OverlayStep::Keep);
        assert_eq!(f.screen_capture_ms(200), 200);
        // Hidden: framebuffer again.
        assert_eq!(f.step(false, a, true, true, 40), OverlayStep::Hide);
        assert_eq!(f.screen_capture_ms(300), 300);
    }

    #[test]
    fn overlay_gate_fails_closed() {
        let ok = OverlayGate {
            enabled: true,
            sole_native_window: true,
            no_foreign_writes: true,
            screensaver: false,
            demo_stream: false,
            stuck: false,
            dst_ok: true,
        };
        assert!(overlay_allowed(&ok));
        assert!(!overlay_allowed(&OverlayGate::default()));
        for g in [
            OverlayGate {
                enabled: false,
                ..ok
            },
            OverlayGate {
                sole_native_window: false,
                ..ok
            },
            OverlayGate {
                no_foreign_writes: false,
                ..ok
            },
            OverlayGate {
                screensaver: true,
                ..ok
            },
            OverlayGate {
                demo_stream: true,
                ..ok
            },
            OverlayGate { stuck: true, ..ok },
            OverlayGate {
                dst_ok: false,
                ..ok
            },
        ] {
            assert!(!overlay_allowed(&g));
        }
    }

    #[test]
    fn overlay_dst_check() {
        let pane = Rect {
            x: 100,
            y: 50,
            w: 640,
            h: 360,
        };
        let d = Rect {
            x: 100,
            y: 95,
            w: 640,
            h: 270,
        };
        assert!(dst_ok(d, pane, 1920, 1080));
        assert!(!dst_ok(Rect { w: 0, ..d }, pane, 1920, 1080));
        assert!(!dst_ok(Rect { x: -1, ..d }, pane, 1920, 1080));
        // Off the mode.
        assert!(!dst_ok(d, pane, 700, 1080));
        assert!(!dst_ok(d, pane, 1920, 300));
        // Outside its pane.
        assert!(!dst_ok(Rect { x: 99, ..d }, pane, 1920, 1080));
        assert!(!dst_ok(Rect { w: 641, ..d }, pane, 1920, 1080));
        assert!(!dst_ok(Rect { y: 49, ..d }, pane, 1920, 1080));
        assert!(!dst_ok(Rect { h: 316, ..d }, pane, 1920, 1080));
        assert!(dst_ok(pane, pane, 1920, 1080));
    }
}

mod plan_repair_tests {
    //! 2026-12-22: a garbled vitals step takes the operator's own clause.
    use crate::medical_intent::repair_from_request;

    fn run(plan: &[(&str, Option<&str>)], asked: &[(&str, &str)]) -> Vec<(usize, String)> {
        let plan: Vec<_> = plan
            .iter()
            .map(|(t, c)| (t.to_string(), c.map(str::to_string)))
            .collect();
        let asked: Vec<_> = asked
            .iter()
            .map(|(t, c)| (t.to_string(), c.to_string()))
            .collect();
        repair_from_request(&plan, &asked)
    }

    #[test]
    fn a_garbled_step_takes_the_clause_the_plan_lacks() {
        let sim = ("vitals_sim", "vitals_sim start hypotension");
        let nibp = ("vitals_show", "vitals_show nibp");
        let hr = ("vitals_show", "vitals_show hr");
        assert_eq!(
            run(&[(sim.0, Some(sim.1)), ("vitals_show", None)], &[sim, nibp]),
            [(1, nibp.1.to_string())]
        );
        // One reading is right, the other garbled: only the missing one.
        assert_eq!(
            run(&[("vitals_show", None), (hr.0, Some(hr.1))], &[hr, nibp]),
            [(0, nibp.1.to_string())]
        );
    }

    #[test]
    fn nothing_is_guessed_when_the_counts_differ() {
        let nibp = ("vitals_show", "vitals_show nibp");
        let hr = ("vitals_show", "vitals_show hr");
        assert!(run(&[("vitals_show", None)], &[hr, nibp]).is_empty());
        assert!(run(&[("vitals_show", None), ("vitals_show", None)], &[hr]).is_empty());
        // Not asked for: a garbled simulator step stays garbled.
        assert!(run(&[("vitals_sim", None)], &[nibp]).is_empty());
        assert!(run(&[(nibp.0, Some(nibp.1)), ("vitals_show", None)], &[nibp]).is_empty());
    }
}
