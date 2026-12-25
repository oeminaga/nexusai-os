//! Vitals kernel glue (2026-11-04, medical GUI phase 1, Task 7).
//!
//! Owns the one live signal catalog and, per bed (phase 2a Task 3: local +
//! `bed1`..`bed8`), a signal bus, optional simulator, 24 h trend and event
//! log; it is the only place that reads their data files from the device FS.
//! The pure pieces (`medical_catalog`, `vitals_bus`, `vitals_sim`) stay
//! host-tested leaves; this module only adds the lock, the file reads and
//! the monotonic clock.
//!
//! SP1 rule (AGENTS.md `smp-secondary-tasks`): all of this runs on core 0 -
//! the console verbs and the NXUI engine poll (`ui_engine`, MicroPython
//! thread) are the only callers - behind ONE `spin::Mutex`.  The lock is
//! never held across a call into MicroPython or into a framebuffer painter:
//! callers copy what they need inside `with_bus` and draw after it returns.
//! Lock order where both are taken: `ui_engine::ENGINES` then `VITALS`
//! (nothing takes them the other way round).
//!
//! The catalog is loaded once (first `vitals` verb or first monitoring
//! window) from the seeded `/etc/agentic/medical/signals.json`; a later
//! catalog change needs a reboot, which is also when the audited agentic
//! registry write path re-seeds it.

use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::medical_catalog::{Catalog, SignalKind};
use super::medical_intent::Lexicon;
use super::medical_units::{DisplayUnits, UnitChoice, Units, UNITS_MAX_BYTES};
pub use super::vitals_bus::valid_name;
use super::vitals_bus::{
    default_group_layout, fmt_view, fmt_x10, group_text, quality_name, wave_sample_x10, Bus,
    Origin, Quality,
};
use super::vitals_events::{valid_label, EventLog};
use super::vitals_sim::{self, Scenario, Sim};
use super::vitals_trend::Trend;

pub const SIGNALS_PATH: &str = "/etc/agentic/medical/signals.json";
pub const SCENARIO_DIR: &str = "/etc/agentic/medical/scenarios";
pub const UNITS_PATH: &str = "/etc/agentic/medical/units.json";

/// Mirrors `medical.signals_max_bytes` in `tools/agentic_schema.json` (the
/// host packer's cap): a catalog the packer would refuse is refused here too,
/// whichever path put it on the device.
pub const SIGNALS_MAX_BYTES: usize = 65_536;
/// Mirrors `medical.scenario_max_bytes` in `tools/agentic_schema.json`.
pub const SCENARIO_MAX_BYTES: usize = 8_192;
/// Seconds of waveform history per wave ring.  A window opened late, or a
/// GUI stall, reads at most this much back (`vitals_bus` skip count); 10 s
/// of the shipped catalog is ~25 KiB of `i16`.
const WAVE_SECONDS: u32 = 10;

/// Bed slots: 0 = the local bed, 1..=8 = `bed1`..`bed8` (phase 2a Task 3,
/// 2026-11-04).  Bed labels only - nothing here carries patient identity.
pub const MAX_BEDS: usize = 9;

/// One bed's live data.  The bus and event log exist from the moment the
/// slot does (bed 0 at `ensure_loaded`, others at their first sim start);
/// the 24 h trend (~70 KiB per series) is built only when a sim starts on
/// the bed (Global Constraint: trend memory only for beds with a source) and
/// kept after a stop so the history stays readable.
struct Bed {
    bus: Bus,
    trend: Option<Trend>,
    events: EventLog,
    sim: Option<(String, Sim)>,
}

impl Bed {
    fn new(cat: &Catalog) -> Bed {
        Bed {
            bus: Bus::new(cat, WAVE_SECONDS),
            trend: None,
            events: EventLog::new(),
            sim: None,
        }
    }
}

struct State {
    cat: Catalog,
    /// Display-unit table (settings design 2026-11-06); empty = base units only.
    units: Units,
    /// `MAX_BEDS` slots; bed 0 is always `Some` once loaded.
    beds: Vec<Option<Bed>>,
    /// Demo mode (Task 10, 2026-11-04): the running simulator was started by
    /// `monitor <preset> demo`, which therefore owns stopping it when the
    /// window closes, and the footer says `DEMO`.  Cleared by every other way
    /// the simulator changes hands (`sim_stop`, an operator `sim_start`), so a
    /// simulator the operator started or replaced is never stopped for them
    /// and never labelled as the unattended demo.  Local bed (0) only.
    demo: bool,
    /// The words→ops lexicon (phase 2b Task 3), loaded once like the catalog.
    lex: Option<Lexicon>,
    /// The last monitoring document this console showed (phase 2b Task 6):
    /// `monitor last` reopens it, `monitor save` writes it as a user preset.
    last_shown: Option<LastShown>,
}

/// What `monitor` last opened: the preset it came from, the exact document
/// source shown (possibly customised), and the source preset's manifest
/// bytes (a user-preset save inherits `family`/`required`/`demo_scenario`).
pub struct LastShown {
    pub preset: String,
    pub doc_src: String,
    pub manifest: Vec<u8>,
}

static VITALS: Mutex<Option<State>> = Mutex::new(None);

/// Monotonic milliseconds, wrapping: the same clock and truncation as the
/// NXUI engine's tick (`nexusai_gui_monotonic_us() / 1000`), so console
/// verbs and an open window advance one simulator consistently.
pub fn now_ms() -> u32 {
    let freq = crate::arch::aarch64::counter_frequency_hz();
    if freq == 0 {
        return 0;
    }
    let us = u128::from(crate::arch::aarch64::counter_value()) * 1_000_000 / u128::from(freq);
    #[allow(clippy::cast_possible_truncation)]
    let ms = (us / 1000) as u32;
    ms
}

/// Whole file, refused (not truncated) when larger than `cap`.
pub(crate) fn read_capped(path: &str, cap: usize) -> Result<Vec<u8>, &'static str> {
    let (_, size) = super::fs::stat_path(path).map_err(|_| "not-found")?;
    let size = usize::try_from(size).map_err(|_| "too-large")?;
    if size > cap {
        return Err("too-large");
    }
    let mut buf = alloc::vec![0u8; size];
    let n = super::fs::read_file_path(path, &mut buf).map_err(|_| "read-failed")?;
    buf.truncate(n);
    Ok(buf)
}

/// Load the catalog and allocate the bus, once.  The file is read and parsed
/// without the lock held (FS I/O can be slow on SD); a racing loader that
/// lost simply drops its copy.
pub fn ensure_loaded() -> Result<(), &'static str> {
    if VITALS.lock().is_some() {
        return Ok(());
    }
    let bytes = read_capped(SIGNALS_PATH, SIGNALS_MAX_BYTES).map_err(|e| match e {
        "too-large" => "signals.json too large",
        "not-found" => "signals.json missing",
        _ => "signals.json unreadable",
    })?;
    let cat = Catalog::parse(&bytes).map_err(|e| e.code)?;
    // A missing or invalid unit table is not fatal: every screen then shows
    // base units (never a guessed conversion).  `Units::parse` also refuses a
    // table that disagrees with the catalog's quantity tags.
    let units = read_capped(UNITS_PATH, UNITS_MAX_BYTES)
        .ok()
        .and_then(|b| Units::parse(&b, &cat).ok())
        .unwrap_or_default();
    let mut beds: Vec<Option<Bed>> = (0..MAX_BEDS).map(|_| None).collect();
    beds[0] = Some(Bed::new(&cat));
    let mut guard = VITALS.lock();
    if guard.is_none() {
        *guard = Some(State {
            cat,
            units,
            beds,
            demo: false,
            lex: None,
            last_shown: None,
        });
    }
    Ok(())
}

/// The lexicon rides the seed next to the catalog.
pub const LEXICON_PATH: &str = "/etc/agentic/medical/edit_lexicon.json";
/// Mirrors `medical.lexicon_max_bytes` in `tools/agentic_schema.json`.
pub const LEXICON_MAX_BYTES: usize = 16_384;

/// Load the edit lexicon once (after the catalog — the lexicon validates
/// against it).  Same read-outside-the-lock pattern as `ensure_loaded`.
pub fn ensure_lexicon() -> Result<(), &'static str> {
    ensure_loaded()?;
    if VITALS.lock().as_ref().is_some_and(|s| s.lex.is_some()) {
        return Ok(());
    }
    let bytes = read_capped(LEXICON_PATH, LEXICON_MAX_BYTES).map_err(|e| match e {
        "too-large" => "edit_lexicon.json too large",
        "not-found" => "edit_lexicon.json missing",
        _ => "edit_lexicon.json unreadable",
    })?;
    let mut guard = VITALS.lock();
    let Some(st) = guard.as_mut() else {
        return Err("catalog not loaded");
    };
    if st.lex.is_none() {
        let lex = Lexicon::parse(&bytes, &st.cat).map_err(|e| e.code)?;
        st.lex = Some(lex);
    }
    Ok(())
}

/// Borrow the lexicon + catalog; None when either is not loaded.
pub fn with_lexicon<R>(f: impl FnOnce(&Lexicon, &Catalog) -> R) -> Option<R> {
    let guard = VITALS.lock();
    let st = guard.as_ref()?;
    let lex = st.lex.as_ref()?;
    Some(f(lex, &st.cat))
}

/// Names of the installed simulator scenarios, sorted.
pub fn scenario_names() -> Vec<String> {
    let mut names = Vec::new();
    let Ok(Some(inode)) = super::fs::resolve_path(SCENARIO_DIR) else {
        return names;
    };
    let mut entries = alloc::vec![super::fs::DirListEntry::empty(); 128];
    let count = super::fs::list_dir(inode, &mut entries).unwrap_or(0);
    for e in entries.iter().take(count) {
        let name = core::str::from_utf8(&e.name[..usize::from(e.name_len)]).unwrap_or("");
        if let Some(n) = name.strip_suffix(".json") {
            names.push(String::from(n));
        }
    }
    names.sort();
    names
}

/// Phase 2b Task 6: true when any word of `text` is a monitoring route word
/// (lexicon `route_words`, data).  The chat-routing heuristic uses it to
/// keep "monitor the cpu load" on the chat path while "monitor recovery
/// room" stays on the verb.
pub fn lexicon_route_hit(text: &str) -> bool {
    if ensure_lexicon().is_err() {
        return false;
    }
    with_lexicon(|lex, _| {
        let lower = text.to_lowercase();
        lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| lex.route_words.iter().any(|r| r == w))
    })
    .unwrap_or(false)
}

/// Remember the document `monitor` just opened (before the blocking GUI run,
/// so `monitor save`/`monitor last` see it even while the window is up).
pub fn set_last_shown(preset: &str, doc_src: &str, manifest: &[u8]) {
    if let Some(st) = VITALS.lock().as_mut() {
        st.last_shown = Some(LastShown {
            preset: String::from(preset),
            doc_src: String::from(doc_src),
            manifest: manifest.to_vec(),
        });
    }
}

/// A copy of the last-shown entry.
pub fn last_shown() -> Option<LastShown> {
    VITALS.lock().as_ref().and_then(|st| {
        st.last_shown.as_ref().map(|l| LastShown {
            preset: l.preset.clone(),
            doc_src: l.doc_src.clone(),
            manifest: l.manifest.clone(),
        })
    })
}

/// Start (or restart) the simulator on `/etc/agentic/medical/scenarios/<name>.json`
/// on the local bed.  The bus is re-allocated so the previous scenario's
/// signals do not linger as stale-but-published values; open windows notice
/// the head going backwards and resynchronise.  `Err("no-such-scenario")`
/// for a missing or badly named scenario; a scenario that does not parse
/// returns its code.
pub fn sim_start(scenario: &str) -> Result<(), &'static str> {
    sim_start_owned(0, scenario, false)
}

/// `sim_start` on bed `bed` (0 = local, 1..=8).  The bed's seed is the
/// scenario seed + `bed`, so eight beds on one scenario differ (numeric
/// jitter and wave phase), and a fresh 24 h trend is built for it.
pub fn sim_start_bed(bed: usize, scenario: &str) -> Result<(), &'static str> {
    sim_start_owned(bed, scenario, false)
}

/// Start the local simulator on behalf of demo mode: like `sim_start`, but
/// the caller owns the run (`demo_active`, stop it with `sim_stop` on close).
pub fn demo_start(scenario: &str) -> Result<(), &'static str> {
    sim_start_owned(0, scenario, true)
}

fn sim_start_owned(bed: usize, scenario: &str, demo: bool) -> Result<(), &'static str> {
    if bed >= MAX_BEDS {
        return Err("no-such-bed");
    }
    // The safety MCU is the local bed's source while its link is up
    // (2026-11-21): a simulator on the same bus would put simulated numbers
    // beside device ones.  Other beds are unaffected.
    #[cfg(feature = "safety-link")]
    if bed == 0 && super::safety_link_svc::device_active() {
        return Err("device-source-active");
    }
    // Same rule for an operator-connected sensor (2026-11-30): one bed, one
    // source.  Remove the sensor first (`vitals source remove`).
    if super::sensor_svc::bound_bed() == Some(bed) {
        return Err("sensor-source-active");
    }
    ensure_loaded()?;
    if !valid_name(scenario) {
        return Err("no-such-scenario");
    }
    let path = alloc::format!("{SCENARIO_DIR}/{scenario}.json");
    let bytes = read_capped(&path, SCENARIO_MAX_BYTES).map_err(|e| match e {
        "not-found" => "no-such-scenario",
        "too-large" => "scenario too large",
        _ => "scenario unreadable",
    })?;
    let mut sc = Scenario::parse(&bytes).map_err(|e| e.code)?;
    sc.seed = vitals_sim::bed_seed(sc.seed, bed);
    let now = now_ms();
    // The ~1.4 MiB trend and the bus are allocated under the lock: there is
    // one caller per verb on core 0 and the allocator does not take VITALS,
    // and doing it outside would race a concurrent start on the same bed.
    let mut guard = VITALS.lock();
    let st = guard.as_mut().ok_or("not-loaded")?;
    let sim = Sim::new(sc, &st.cat, now).map_err(|e| e.code)?;
    // Drop the old trend first (~1.4 MiB): old + new alive together doubled
    // the peak allocation on the board (phase 2a Task 4, Task 3 review).
    if let Some(Some(old)) = st.beds.get_mut(bed) {
        old.trend = None;
    }
    let trend = Trend::new(&st.cat);
    let bus = Bus::new(&st.cat, WAVE_SECONDS);
    let cat = &st.cat;
    let slot = st.beds[bed].get_or_insert_with(|| Bed::new(cat));
    slot.bus = bus;
    slot.trend = Some(trend);
    slot.sim = Some((String::from(scenario), sim));
    // The event log is operator data and survives a restart (an Induction
    // entered before the sim came up still starts the case).
    if bed == 0 {
        st.demo = demo;
    }
    Ok(())
}

/// Stop the local simulator.  The bus keeps its last values, which go
/// `Stale` by time - the screen shows `---` / `NO SIGNAL`, never a frozen
/// number.
pub fn sim_stop() {
    sim_stop_bed(0);
}

/// Stop bed `bed`'s simulator (no-op for an unknown or idle bed).  Bus,
/// trend and event log stay; the trend stops sampling.
pub fn sim_stop_bed(bed: usize) {
    if let Some(st) = VITALS.lock().as_mut() {
        if let Some(Some(b)) = st.beds.get_mut(bed) {
            b.sim = None;
        }
        if bed == 0 {
            st.demo = false;
        }
    }
}

/// True while the running local simulator was started by demo mode.
pub fn demo_active() -> bool {
    VITALS
        .lock()
        .as_ref()
        .is_some_and(|st| st.demo && st.beds[0].as_ref().is_some_and(|b| b.sim.is_some()))
}

/// Name of the local bed's running scenario, if any.
pub fn sim_name() -> Option<String> {
    sim_name_bed(0)
}

/// Name of bed `bed`'s running scenario, if any.
pub fn sim_name_bed(bed: usize) -> Option<String> {
    VITALS.lock().as_ref().and_then(|st| {
        st.beds
            .get(bed)?
            .as_ref()?
            .sim
            .as_ref()
            .map(|(n, _)| n.clone())
    })
}

/// Bring every running bed up to `now_ms` (bounded catch-up is
/// `Sim::advance`'s), drain its scripted events into the bed's log, and
/// sample its trend right after (controller Ruling 3: the trend reads the
/// bus as the simulator just left it).  No-op when nothing is loaded.
pub fn advance(now_ms: u32) {
    if let Some(st) = VITALS.lock().as_mut() {
        let cat = &st.cat;
        for b in st.beds.iter_mut().flatten() {
            let Some((_, sim)) = b.sim.as_mut() else {
                continue;
            };
            sim.advance(&mut b.bus, cat, now_ms);
            for (label, t) in sim.take_events() {
                b.events.push(&label, t);
            }
            if let Some(t) = b.trend.as_mut() {
                t.sample(&b.bus, cat, now_ms);
            }
        }
    }
}

/// The demo video stream on offer (2026-11-21): the first bed whose running
/// scenario has a `stream` key.  One stream exists at a time (spec); with
/// several beds streaming, the lowest bed wins and the others show their
/// 10 fps bus frame as before.
pub fn stream_source() -> Option<super::demo_stream_hd::Source> {
    let guard = VITALS.lock();
    let st = guard.as_ref()?;
    st.beds.iter().enumerate().find_map(|(bed, b)| {
        let (_, sim) = b.as_ref()?.sim.as_ref()?;
        let (cat_idx, style, frame_no, format, seed) = sim.stream_source(&st.cat)?;
        Some(super::demo_stream_hd::Source {
            bed,
            cat_idx,
            style,
            frame_no,
            format,
            seed,
        })
    })
}

/// The device producer (2026-11-21, safety link): `f` publishes the safety
/// MCU's readings to the LOCAL bed's bus as `Origin::Device`, then the bed's
/// trend samples the bus.  Called from the service pump, so it never blocks
/// and never touches the filesystem: `false` when the catalog is not loaded
/// yet (nobody has opened a monitoring window or run a `vitals` verb) or the
/// lock is held; the caller retries.  A simulator still running on the local
/// bed is stopped: one bed has one source.
#[cfg(feature = "safety-link")]
pub fn device_publish(now_ms: u32, f: impl FnOnce(&mut Bus, &Catalog)) -> bool {
    let Some(mut guard) = VITALS.try_lock() else {
        return false;
    };
    let Some(st) = guard.as_mut() else {
        return false;
    };
    let cat = &st.cat;
    let Some(slot) = st.beds.get_mut(0) else {
        return false;
    };
    let bed = slot.get_or_insert_with(|| Bed::new(cat));
    if bed.sim.take().is_some() {
        st.demo = false;
    }
    f(&mut bed.bus, cat);
    bed.trend
        .get_or_insert_with(|| Trend::new(cat))
        .sample(&bed.bus, cat, now_ms);
    true
}

/// The operator-connected sensor producer (2026-11-30, sensor sources): `f`
/// publishes to bed `bed` as `Origin::Sensor` (the caller's duty; the GUI
/// then shows the values without limit checks and tags the screen
/// `UNVERIFIED SOURCE`).  Same contract as `device_publish`: called from the
/// service pump, never blocks, never touches the filesystem; `false` when
/// the catalog is not loaded, the lock is held or `bed` is out of range.  A
/// simulator running on that bed is stopped: one bed has one source.
#[allow(dead_code)] // first caller is the source service (plan step 4)
pub fn sensor_publish(bed: usize, now_ms: u32, f: impl FnOnce(&mut Bus, &Catalog)) -> bool {
    let Some(mut guard) = VITALS.try_lock() else {
        return false;
    };
    let Some(st) = guard.as_mut() else {
        return false;
    };
    let cat = &st.cat;
    let Some(slot) = st.beds.get_mut(bed) else {
        return false;
    };
    let b = slot.get_or_insert_with(|| Bed::new(cat));
    if b.sim.take().is_some() {
        st.demo = false;
    }
    f(&mut b.bus, cat);
    b.trend
        .get_or_insert_with(|| Trend::new(cat))
        .sample(&b.bus, cat, now_ms);
    true
}

/// Where each named input of bed `bed` gets its readings (`monitor <preset>
/// sources`).  `None` for a name that is not a catalog input; an input
/// nothing has published is `Feed::Nothing`.
pub fn feeds_of(
    bed: usize,
    ids: &[String],
) -> Vec<(String, Option<super::monitor_sources::Status>)> {
    use super::monitor_sources::{Feed, Status};
    let now = now_ms();
    // The simulator publishes when it is advanced (like `vitals show`).
    advance(now);
    let guard = VITALS.lock();
    let Some(st) = guard.as_ref() else {
        return ids.iter().map(|i| (i.clone(), None)).collect();
    };
    let bus = st.beds.get(bed).and_then(|b| b.as_ref()).map(|b| &b.bus);
    ids.iter()
        .map(|id| {
            let Some(idx) = st.cat.signals.iter().position(|s| s.id == *id) else {
                return (id.clone(), None);
            };
            let status = match bus.and_then(|b| b.origin(idx).map(|o| (b, o))) {
                None => Status {
                    feed: Feed::Nothing,
                    quality: "disconnected",
                },
                Some((b, o)) => {
                    let q = b.quality_any(idx, now);
                    Status {
                        feed: match o {
                            Origin::Sim => Feed::Simulator,
                            Origin::Device => Feed::SafetyMcu,
                            Origin::Sensor => Feed::Sensor,
                        },
                        quality: quality_name(q),
                    }
                }
            };
            (id.clone(), Some(status))
        })
        .collect()
}

/// The catalog without blocking (2026-11-30): for the sensor service's
/// handshake in the pump, which may not wait for the vitals lock.  `None`
/// when the lock is held or the catalog is not loaded; the caller retries.
pub fn try_with_catalog<R>(f: impl FnOnce(&Catalog) -> R) -> Option<R> {
    let guard = VITALS.try_lock()?;
    Some(f(&guard.as_ref()?.cat))
}

/// Beds that exist, by index, with who last fed each.
pub type BedSources = Vec<(usize, Option<Origin>)>;

/// Who last fed each bed that exists, and whether any bed has a record
/// (world model facts `vitals.source(*)`, `vitals.recorded`), without
/// waiting: `None` while the lock is held.  Never a value.  A bed fed by
/// more than one origin reports the least trusted one: a simulated reading
/// must never be summed up as a device's.
pub fn try_sources() -> Option<(BedSources, bool)> {
    let guard = VITALS.try_lock()?;
    let Some(st) = guard.as_ref() else {
        return Some((Vec::new(), false));
    };
    let mut recorded = false;
    let beds = st
        .beds
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            let b = b.as_ref()?;
            recorded |= b.trend.is_some();
            let has = |o: Origin| (0..st.cat.signals.len()).any(|s| b.bus.origin(s) == Some(o));
            let from = [Origin::Sim, Origin::Sensor, Origin::Device]
                .into_iter()
                .find(|o| has(*o));
            Some((i, from))
        })
        .collect();
    Some((beds, recorded))
}

/// Run `f` over the local bus and catalog under the lock; `None` before
/// `ensure_loaded` succeeded.  `f` must not draw or call into Python.
pub fn with_bus<R>(f: impl FnOnce(&Bus, &Catalog) -> R) -> Option<R> {
    let guard = VITALS.lock();
    let st = guard.as_ref()?;
    let b = st.beds[0].as_ref()?;
    Some(f(&b.bus, &st.cat))
}

/// Run `f` over bed `bed`'s bus, trend and event log; `None` for a bed that
/// never had a source (no trend exists - Global Constraint) or before
/// `ensure_loaded`.  Same no-draw / no-Python rule as `with_bus`.
pub fn with_bed<R>(
    bed: usize,
    f: impl FnOnce(&Bus, &Trend, &EventLog, &Catalog) -> R,
) -> Option<R> {
    let guard = VITALS.lock();
    let st = guard.as_ref()?;
    let b = st.beds.get(bed)?.as_ref()?;
    Some(f(&b.bus, b.trend.as_ref()?, &b.events, &st.cat))
}

/// One bed as the phase-2a widgets read it (2026-11-04, Task 6): the bus,
/// the 24 h trend when the bed has ever had a source, and the event log
/// (which exists without a trend - a `case_timer` or `events` on the local
/// bed works before any simulator starts; controller Ruling 4).
pub struct BedRef<'a> {
    pub bus: &'a Bus,
    pub trend: Option<&'a Trend>,
    pub events: &'a EventLog,
}

/// Run `f` over every bed (`None` = no slot: read as Disconnected, never as
/// another bed) for the engine's one-lock-per-poll refresh of trends,
/// tables, timers, pumps, fluids and the bed grid.  No heap: a stack array
/// of references.  Same no-draw / no-Python rule as `with_bus`.
pub fn with_beds<R>(f: impl FnOnce(&[Option<BedRef<'_>>; MAX_BEDS], &Catalog) -> R) -> Option<R> {
    let guard = VITALS.lock();
    let st = guard.as_ref()?;
    let beds: [Option<BedRef<'_>>; MAX_BEDS] = core::array::from_fn(|i| {
        st.beds.get(i).and_then(|b| b.as_ref()).map(|b| BedRef {
            bus: &b.bus,
            trend: b.trend.as_ref(),
            events: &b.events,
        })
    });
    Some(f(&beds, &st.cat))
}

/// Run `f` over every bed's bus at once (`None` = no slot for that bed, read
/// as Disconnected), for the engine's one-lock-per-poll refresh.  No heap:
/// the table is a stack array of references.
pub fn with_buses<R>(f: impl FnOnce(&[Option<&Bus>; MAX_BEDS], &Catalog) -> R) -> Option<R> {
    let guard = VITALS.lock();
    let st = guard.as_ref()?;
    let buses: [Option<&Bus>; MAX_BEDS] =
        core::array::from_fn(|i| st.beds.get(i).and_then(|b| b.as_ref()).map(|b| &b.bus));
    Some(f(&buses, &st.cat))
}

/// Append an operator event (`vitals event <label>`) to bed `bed`'s log,
/// stamped now.  The local bed always has a log; another bed only once a
/// sim has started on it (its slot exists).
pub fn push_event(bed: usize, label: &str) -> Result<(), &'static str> {
    if bed >= MAX_BEDS {
        return Err("no-such-bed");
    }
    if !valid_label(label) {
        return Err("bad-label");
    }
    ensure_loaded()?;
    let now = now_ms();
    let mut guard = VITALS.lock();
    let st = guard.as_mut().ok_or("not-loaded")?;
    let b = st.beds[bed].as_mut().ok_or("bed-not-running")?;
    b.events.push(label, now);
    Ok(())
}

/// Operator "NIBP now" on bed `bed`: the next advance publishes a cuff
/// reading.  No-op when the bed has no running simulator (a real cuff
/// interface is phase 3).
pub fn request_nibp(bed: usize) {
    let now = now_ms();
    if let Some(st) = VITALS.lock().as_mut() {
        if let Some(Some(b)) = st.beds.get_mut(bed) {
            if let Some((_, sim)) = b.sim.as_mut() {
                sim.request_nibp(now);
            }
        }
    }
}

/// Trend interval and depth of the exported anesthesia record: one row per
/// 5 min (60 samples at 5 s), up to the whole 24 h ring.
const RECORD_INTERVAL_SAMPLES: usize = 60;
const RECORD_ROWS: usize = 288;

/// Case name for a GUI export: `case<YYYYMMDD_HHMMSS>` (UTC) when the wall
/// clock is set, else `case<uptime_s>`.  The brief's `-` separator is not
/// in `valid_name`'s alphabet (`[a-z0-9_]`), so `_` stands in.
pub fn export_case_name() -> String {
    match super::wallclock::now_unix_secs() {
        Some(s) => {
            let c = super::time_civil::civil_from_unix(s);
            alloc::format!(
                "case{:04}{:02}{:02}_{:02}{:02}{:02}",
                c.year,
                c.month,
                c.day,
                c.hour,
                c.minute,
                c.second
            )
        }
        None => alloc::format!("case{}", now_ms() / 1000),
    }
}

/// Export bed `bed`'s anesthesia record to `/var/medical/records/<case>.txt`
/// (2026-11-06, phase 2a Task 8).  Returns the path.  Review Focus 5: the
/// name must pass `valid_name` (`bad-case-name`), the write goes through the
/// operator FS ACL (`acl-denied`, reported, never skipped), an existing file
/// is never overwritten (`exists`: two exports in one second must not
/// silently replace a record), and every outcome leaves a chained
/// `DATA_WRITE medical/records` audit row (SOC 2 CC7.2, HIPAA 164.312(b)):
/// Success carries the first four bytes of SHA-256 over the content, a
/// refusal after path validation is a Failure row.  The structured log
/// event carries the folder, the size and the FULL SHA-256 of the record,
/// never the case name: a person chose it (2026-12-24).  The record text
/// (and its SIMULATED/DEVICE banner, from the same lock hold) is built under
/// the vitals lock and written after it is released.
pub fn export(bed: usize, case: &str) -> Result<String, &'static str> {
    use super::audit::{audit_log, AuditAction, AuditResult};
    use super::vitals_bus::{record_path, RECORDS_DIR};
    let path = record_path(case).ok_or("bad-case-name")?;
    let fail = |why: &'static str| -> Result<String, &'static str> {
        audit_log(
            0,
            AuditAction::DataWrite,
            "medical/records",
            AuditResult::Failure,
            super::audit_path::path_hash(&path),
        );
        export_log(None, super::logging::LogOutcome::Failure, why);
        Err(why)
    };
    let now = now_ms();
    let du = display_units();
    let text = with_bed(bed, |_, trend, events, cat| {
        super::vitals_trend::record_text(
            cat,
            &du,
            trend,
            events,
            RECORD_INTERVAL_SAMPLES,
            RECORD_ROWS,
            now,
        )
    })
    .ok_or("no-record")?;
    if !super::fs_acl::write_allowed(&path) {
        // m-3 (2026-11-27): storage OFF is its own refusal, with its remedy.
        if super::fs_acl::persistence_refusal(&path).is_some() {
            return fail("storage-off");
        }
        return fail("acl-denied");
    }
    // `/var/medical` may not exist yet; AlreadyExists is the normal case,
    // anything else is a real fault and is reported.
    for dir in ["/var/medical", RECORDS_DIR] {
        match super::fs::create_dir_path(dir) {
            Ok(_) | Err(super::fs::FsError::AlreadyExists) => {}
            Err(_) => return fail("mkdir-failed"),
        }
    }
    if super::fs::stat_path(&path).is_ok() {
        return fail("exists");
    }
    if super::fs::upsert_file_path(&path, text.as_bytes()).is_err() {
        return fail("write-failed");
    }
    let d = super::crypto::sha256(text.as_bytes());
    audit_log(
        0,
        AuditAction::DataWrite,
        "medical/records",
        AuditResult::Success,
        u32::from_be_bytes([d[0], d[1], d[2], d[3]]),
    );
    // Reason is exactly the 64-hex digest: the log row caps `reason` at 64
    // characters, so no prefix fits beside the full SHA-256.
    let mut hex = String::with_capacity(64);
    for b in d {
        let _ = core::fmt::write(&mut hex, format_args!("{b:02x}"));
    }
    export_log(Some(text.len()), super::logging::LogOutcome::Success, &hex);
    Ok(path)
}

/// Structured log row for an export: target = the folder and the size, reason =
/// full SHA-256 of the record (success; `sha256sum` of a copy finds its row) or
/// the refusal code.  No content, and not the file's name, which can be a
/// patient's: this function is not given it.
fn export_log(size: Option<usize>, outcome: super::logging::LogOutcome, reason: &str) {
    let target = match size {
        Some(n) => alloc::format!("{}:size:{n}", super::vitals_bus::RECORDS_DIR),
        None => String::from(super::vitals_bus::RECORDS_DIR),
    };
    super::logging::log_event(super::logging::LogEvent {
        tick: u64::from(now_ms()),
        category: super::logging::LogCategory::Audit,
        actor: "operator",
        action: "medical.record.export",
        target: &target,
        outcome,
        reason,
    });
}

/// `(bed, scenario)` for every bed with a running simulator, bed order.
pub fn running_beds() -> Vec<(usize, String)> {
    let guard = VITALS.lock();
    let Some(st) = guard.as_ref() else {
        return Vec::new();
    };
    st.beds
        .iter()
        .enumerate()
        .filter_map(|(i, b)| Some((i, b.as_ref()?.sim.as_ref()?.0.clone())))
        .collect()
}

fn origin_name(o: Origin) -> &'static str {
    match o {
        Origin::Sim => "sim",
        Origin::Device => "device",
        Origin::Sensor => "sensor",
    }
}

/// `<id> <value|---> <unit> <quality>` for slot `i`.  Waves print the newest
/// sample in display units when `Ok` (controller Ruling 2).
fn line_at(bus: &Bus, cat: &Catalog, i: usize, now: u32, du: &DisplayUnits) -> Option<String> {
    let sig = cat.signals.get(i)?;
    let view = du.view(sig);
    let (value, q) = match sig.kind {
        SignalKind::Numeric => {
            let r = bus.numeric(i, now);
            (fmt_view(r.value, &view), r.quality)
        }
        // A state shows its mapped label when published (phase 3).
        SignalKind::State => {
            let r = bus.numeric(i, now);
            let v = sig
                .map
                .iter()
                .find(|(c, _)| *c == r.value)
                .map_or_else(|| fmt_x10(r.value, 0), |(_, l)| l.clone());
            (v, r.quality)
        }
        // A frame shows its geometry (phase 4).
        SignalKind::Frame => {
            let (f, q) = match bus.frame(i, now) {
                Some((f, q)) => (Some(alloc::format!("{}x{}", f.w, f.h)), q),
                None => (None, Quality::Disconnected),
            };
            (f.unwrap_or_default(), q)
        }
        // A table shows its row count (phase 3).
        SignalKind::Table => {
            let (rows, q) = bus.table(i, now).unwrap_or((&[], Quality::Disconnected));
            (alloc::format!("{} rows", rows.len()), q)
        }
        SignalKind::Group => {
            let mut vals = [0i32; 8];
            let r = bus.group(i, now, &mut vals);
            (
                group_text(default_group_layout(&sig.parts), &vals, &view),
                r.quality,
            )
        }
        SignalKind::Wave => {
            let mut one = [0i16; 1];
            let r = bus.wave_read(i, bus.wave_head(i).saturating_sub(1), &mut one);
            let v = if r.n == 1 {
                fmt_x10(view.convert(wave_sample_x10(one[0], sig.range)), 1)
            } else {
                String::new()
            };
            (v, bus.wave_quality(i, now))
        }
    };
    let value = if q == Quality::Ok && !value.is_empty() {
        value
    } else {
        String::from("---")
    };
    Some(alloc::format!(
        "{} {} {} {}",
        sig.id,
        value,
        view.label(),
        quality_name(q)
    ))
}

/// One `vitals show` line; `None` for an id the catalog does not have.
/// The loaded unit table (empty until the catalog loads or when `units.json`
/// is missing/invalid: base units only).
pub fn units_table() -> Units {
    let g = VITALS.lock();
    g.as_ref().map(|s| s.units.clone()).unwrap_or_default()
}

/// The unit table plus this device's unit settings, resolved once by whoever
/// is about to draw or export (a window reads it when it loads and keeps it).
/// Taken without holding the vitals lock across the settings read.
pub fn display_units() -> DisplayUnits {
    let units = units_table();
    let choice = match super::medical_config::snapshot() {
        Some((settings, schema)) => settings.unit_choice(&schema),
        None => UnitChoice::base(),
    };
    DisplayUnits::new(units, choice)
}

pub fn show_line(id: &str) -> Option<String> {
    let now = now_ms();
    advance(now);
    let du = display_units();
    with_bus(|bus, cat| {
        let i = bus.index(id)?;
        let line = line_at(bus, cat, i, now, &du)?;
        // Where the value comes from, as in `vitals status` (2026-12-22): a
        // plain question about "the patient" gets this line, and a simulated
        // number must never read as a measured one.
        Some(match bus.origin(i) {
            Some(o) => alloc::format!("{line} {}", origin_name(o)),
            None => line,
        })
    })
    .flatten()
}

/// `vitals status`: a header with the simulator state, then one line per
/// numeric/group signal that has been published (`hr 72 bpm ok sim`).
pub fn status_lines(out: &mut Vec<String>) {
    let now = now_ms();
    advance(now);
    let du = display_units();
    out.push(match sim_name() {
        Some(n) if demo_active() => alloc::format!("vitals: sim {n} running (demo)"),
        Some(n) => alloc::format!("vitals: sim {n} running"),
        None => String::from("vitals: sim off"),
    });
    // Other beds (phase 2a Task 3): one line per running bed; the signal
    // lines below stay the local bed's.
    for (bed, n) in running_beds() {
        if bed != 0 {
            out.push(alloc::format!("vitals: bed{bed} sim {n} running"));
        }
    }
    let before = out.len();
    let _ = with_bus(|bus, cat| {
        for (i, s) in cat.signals.iter().enumerate() {
            if s.kind == SignalKind::Wave {
                continue;
            }
            let (Some(o), Some(line)) = (bus.origin(i), line_at(bus, cat, i, now, &du)) else {
                continue;
            };
            out.push(alloc::format!("{line} {}", origin_name(o)));
        }
    });
    if out.len() == before {
        out.push(String::from(
            "vitals: no signals (vitals sim start <scenario>)",
        ));
    }
}
