//! Host emulator of the ICU monitor's safety MCU (2026-11-17).
//!
//! Spec: `docs/superpowers/specs/2026-11-17-safety-mcu-alarm-core-design.md`
//! section 4.8.  This is the test partner the kernel integration needs: the
//! REAL alarm core (`crates/nxsafe-core`), fed by the REAL vitals simulator
//! (`src/kernel/vitals_sim.rs`, mounted by `#[path]` exactly as the kernel's
//! host tests mount it).  It contains no alarm logic and no scenario playback
//! of its own; if either were re-implemented here, a test passing against the
//! emulator would say nothing about the device (the repo rule "never write a
//! replica").
//!
//! What the emulator adds is only what real drivers would: it reads each
//! table signal off the simulator's bus and hands it to the core, turns the
//! simulated heart and respiration rates into beat and breath events, and
//! plays a `Timeline` of things a scenario cannot express (beats stopping,
//! a probe coming off, key presses).

extern crate alloc;

// `vitals_sim` names the demo stream formats.
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/demo_stream_fmt.rs"]
mod demo_stream_fmt;
#[allow(dead_code, unused_imports, clippy::all)]
// `vitals_sim` names the demo stream formats.
#[allow(dead_code, unused_imports)]
#[path = "../../../src/kernel/demo_stream_fmt.rs"]
mod demo_stream_fmt;

#[path = "../../../src/kernel/endo_demo.rs"]
mod endo_demo;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/json_lite.rs"]
mod json_lite;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/medical_catalog.rs"]
mod medical_catalog;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/medical_units.rs"]
mod medical_units;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/vitals_bus.rs"]
mod vitals_bus;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/vitals_events.rs"]
mod vitals_events;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/vitals_sim.rs"]
mod vitals_sim;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/vitals_trend.rs"]
mod vitals_trend;

// The host end of the link and the UART stream framing (2026-11-21,
// host-link slice): the kernel's own leaves, mounted so the emulator's tests
// drive the real host model against the real alarm core, and so the emulator
// binary frames its stream with the code the kernel deframes it with.
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/safety_host.rs"]
pub mod safety_host;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "../../../src/kernel/safety_stream.rs"]
pub mod safety_stream;

pub mod timeline;

use hmac::{Hmac, Mac};
use medical_catalog::{Catalog, SignalKind};
use nxsafe_core::engine::{Core, Key};
use nxsafe_core::storage::{Storage, LOG_REC_LEN, SLOT_LEN};
use nxsafe_link::auth::Platform;
use nxsafe_link::endpoint::Identity;
use nxsafe_link::generated::TABLE;
use nxsafe_link::msg::{
    PART_NONE, QUALITY_DISCONNECTED, QUALITY_LEAD_OFF, QUALITY_OK, QUALITY_STALE, SIGNAL_NONE,
};
use nxsafe_link::table::Kind;
use sha2::Sha256;
use timeline::{Action, Timeline};
use vitals_bus::{Bus, Quality};
use vitals_sim::{Scenario, Sim};

/// The catalog the kernel ships; the table the core uses was generated from it.
pub const CATALOG_JSON: &[u8] = include_bytes!("../../../.agents/nexusai/medical/signals.json");

/// HMAC from the RustCrypto reference crates; nonces from a seeded counter.
/// Good for an emulator and for reproducible tests, NOT for a device (the
/// firmware supplies a hardware RNG).
pub struct HostPlatform {
    seed: [u8; 32],
    counter: u64,
}

impl HostPlatform {
    pub fn new(seed: [u8; 32]) -> HostPlatform {
        HostPlatform { seed, counter: 0 }
    }
}

impl Platform for HostPlatform {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
        for part in parts {
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    }

    fn nonce(&mut self) -> [u8; 16] {
        self.counter += 1;
        let full = self.hmac_sha256(&self.seed, &[b"nonce", &self.counter.to_le_bytes()]);
        let mut out = [0u8; 16];
        out.copy_from_slice(&full[..16]);
        out
    }
}

/// Settings and the alarm log held in RAM.
#[derive(Clone)]
pub struct MemStorage {
    pub slots: [[u8; SLOT_LEN]; 2],
    pub log: Vec<[u8; LOG_REC_LEN]>,
}

impl Default for MemStorage {
    fn default() -> Self {
        MemStorage {
            slots: [[0xFF; SLOT_LEN]; 2],
            log: Vec::new(),
        }
    }
}

impl Storage for MemStorage {
    fn read_slot(&mut self, slot: u8, out: &mut [u8; SLOT_LEN]) -> bool {
        match self.slots.get(usize::from(slot)) {
            Some(s) => {
                *out = *s;
                true
            }
            None => false,
        }
    }
    fn write_slot(&mut self, slot: u8, data: &[u8; SLOT_LEN]) {
        if let Some(s) = self.slots.get_mut(usize::from(slot)) {
            *s = *data;
        }
    }
    fn append_log(&mut self, rec: &[u8; LOG_REC_LEN]) {
        self.log.push(*rec);
    }
}

/// A table signal and where the simulator publishes it.
struct Mapped {
    table_idx: u16,
    catalog_idx: usize,
    kind: Kind,
    parts: usize,
    muted: bool,
}

/// Emits events at a rate read from a simulated numeric (beats from the
/// heart rate, breaths from the respiration rate).
struct Pacer {
    on: bool,
    catalog_idx: Option<usize>,
    next_ms: Option<u64>,
}

impl Pacer {
    /// True when an event is due at `now_ms`.  `rate_x10` is per minute.
    fn due(&mut self, rate_x10: Option<i32>, now_ms: u64) -> bool {
        let Some(rate) = rate_x10.filter(|r| *r > 0) else {
            self.next_ms = None; // nothing to pace from
            return false;
        };
        if !self.on {
            self.next_ms = None;
            return false;
        }
        let interval = 600_000 / u64::from(rate.unsigned_abs());
        match self.next_ms {
            Some(t) if now_ms < t => false,
            _ => {
                self.next_ms = Some(now_ms + interval.max(1));
                true
            }
        }
    }
}

pub struct Emu {
    core: Core<HostPlatform, MemStorage>,
    catalog: Catalog,
    bus: Bus,
    sim: Sim,
    map: Vec<Mapped>,
    beats: Pacer,
    breaths: Pacer,
    timeline: Timeline,
    next_event: usize,
}

fn wire_quality(q: Quality) -> u8 {
    match q {
        Quality::Ok => QUALITY_OK,
        Quality::Stale => QUALITY_STALE,
        Quality::Disconnected => QUALITY_DISCONNECTED,
        Quality::LeadOff => QUALITY_LEAD_OFF,
    }
}

impl Emu {
    /// `scenario_json` is a medical GUI scenario; `timeline` the alarm events
    /// layered over it.
    pub fn new(
        scenario_json: &[u8],
        timeline: Timeline,
        device_key: [u8; 32],
    ) -> Result<Emu, String> {
        Emu::with_storage(scenario_json, timeline, device_key, MemStorage::default())
    }

    pub fn with_storage(
        scenario_json: &[u8],
        timeline: Timeline,
        device_key: [u8; 32],
        storage: MemStorage,
    ) -> Result<Emu, String> {
        let catalog = Catalog::parse(CATALOG_JSON).map_err(|e| format!("catalog: {e:?}"))?;
        let scenario = Scenario::parse(scenario_json).map_err(|e| format!("scenario: {e:?}"))?;
        let sim = Sim::new(scenario, &catalog, 0).map_err(|e| format!("scenario: {e:?}"))?;
        let bus = Bus::new(&catalog, 1);
        let mut map = Vec::new();
        for (i, def) in TABLE.signals.iter().enumerate() {
            let catalog_idx = catalog
                .signals
                .iter()
                .position(|s| s.id == def.id)
                .ok_or(format!("table signal {} is not in the catalog", def.id))?;
            let agrees = matches!(
                (def.kind, catalog.signals[catalog_idx].kind),
                (Kind::Numeric, SignalKind::Numeric)
                    | (Kind::Group, SignalKind::Group)
                    | (Kind::Wave, SignalKind::Wave)
            );
            if !agrees {
                return Err(format!(
                    "{}: table and catalog disagree on its kind",
                    def.id
                ));
            }
            map.push(Mapped {
                table_idx: i as u16,
                catalog_idx,
                kind: def.kind,
                parts: def.parts.len(),
                muted: false,
            });
        }
        let position = |id: &str| catalog.signals.iter().position(|s| s.id == id);
        let core = Core::new(
            &TABLE,
            HostPlatform::new(device_key),
            storage,
            device_key,
            Identity {
                fw_version: 0x0001_0000,
                fw_hash: [0xE7; 32], // "emulator": there is no firmware image to hash
                catalog_digest: TABLE.digest,
            },
            0,
        );
        Ok(Emu {
            core,
            beats: Pacer {
                on: true,
                catalog_idx: position("hr"),
                next_ms: None,
            },
            breaths: Pacer {
                on: true,
                catalog_idx: position("rr"),
                next_ms: None,
            },
            catalog,
            bus,
            sim,
            map,
            timeline,
            next_event: 0,
        })
    }

    pub fn core(&mut self) -> &mut Core<HostPlatform, MemStorage> {
        &mut self.core
    }

    fn table_index(id: &str) -> u16 {
        if id.is_empty() {
            SIGNAL_NONE
        } else {
            TABLE.index_of(id).unwrap_or(SIGNAL_NONE)
        }
    }

    fn apply(&mut self, action: Action, now_ms: u64) {
        match action {
            Action::Beats(on) => self.beats.on = on,
            Action::Breaths(on) => self.breaths.on = on,
            Action::Tech {
                code,
                signal,
                active,
            } => self
                .core
                .technical(code, Self::table_index(&signal), active, now_ms),
            Action::Mute(id) | Action::Unmute(id) if TABLE.index_of(&id).is_none() => {
                let _ = id; // unknown signal: nothing to mute
            }
            Action::Mute(id) => self.set_muted(&id, true),
            Action::Unmute(id) => self.set_muted(&id, false),
            Action::AudioPause => self.core.key(Key::AudioPause, now_ms),
            Action::Confirm => self.core.key(Key::Confirm, now_ms),
        }
    }

    fn set_muted(&mut self, id: &str, muted: bool) {
        let idx = Self::table_index(id);
        for m in self.map.iter_mut().filter(|m| m.table_idx == idx) {
            m.muted = muted;
        }
    }

    /// One step at `now_ms`: advance the simulator, play due timeline events,
    /// feed the core what drivers would, and evaluate.  Call at a fixed rate
    /// (the tests use 10 ms).
    pub fn step(&mut self, now_ms: u64) {
        let sim_ms = now_ms as u32; // the simulator's clock is 32-bit and wraps
        self.sim.advance(&mut self.bus, &self.catalog, sim_ms);
        while let Some(event) = self.timeline.events.get(self.next_event) {
            if event.at_ms > now_ms {
                break;
            }
            let action = event.action.clone();
            self.next_event += 1;
            self.apply(action, now_ms);
        }
        for m in self.map.iter().filter(|m| !m.muted) {
            match m.kind {
                Kind::Numeric => {
                    let r = self.bus.numeric(m.catalog_idx, sim_ms);
                    self.core.measurement(
                        m.table_idx,
                        PART_NONE,
                        r.value,
                        wire_quality(r.quality),
                        now_ms,
                    );
                }
                Kind::Group => {
                    let mut values = [0i32; 3];
                    let r = self.bus.group(m.catalog_idx, sim_ms, &mut values);
                    for (part, value) in values.iter().enumerate().take(m.parts) {
                        self.core.measurement(
                            m.table_idx,
                            part as u8,
                            *value,
                            wire_quality(r.quality),
                            now_ms,
                        );
                    }
                }
                Kind::Wave => {} // the core does not interpret waveforms
            }
        }
        let rate = |bus: &Bus, idx: Option<usize>| {
            let r = bus.numeric(idx?, sim_ms);
            (r.quality == Quality::Ok).then_some(r.value)
        };
        let hr = rate(&self.bus, self.beats.catalog_idx);
        if self.beats.due(hr, now_ms) {
            self.core.beat(now_ms);
        }
        let rr = rate(&self.bus, self.breaths.catalog_idx);
        if self.breaths.due(rr, now_ms) {
            self.core.breath(now_ms);
        }
        self.core.tick(now_ms);
    }
}
