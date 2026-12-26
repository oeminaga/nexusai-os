//! Recorder of device behaviour: `agent world devices` (2026-12-26).
//!
//! Glue over the pure leaf `world_device`.  OFF at boot and kept in RAM
//! only: a person switches it on for a measurement, and a restart ends it.
//! What it writes is states and counts; it never reads a measured value, a
//! patient, a message or a peer's name.  Nothing on the device reads the rows
//! back, and nothing in the alarm path knows they exist.
//!
//! The vocabulary is `assets/world/device_facts.json`, not under
//! `.agents/nexusai/`: the planner never sees these facts, and a file there
//! would stale the KV seed.

use super::fs;
use super::world_device::{self, Recorder};
use super::world_fact::{Snapshot, Value, Vocab};
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static FACTS: &str = include_str!("../../assets/world/device_facts.json");

pub const LOG_PATH: &str = "/var/log/world_devices.log";
pub const LOG_PREV_PATH: &str = "/var/log/world_devices.1.log";
/// Per generation, two are kept: at least 10 days of beats.
const LOG_ROTATE_BYTES: u64 = 8 * 1024 * 1024;
/// Rows wait in RAM this long: each append is a file-system commit.
const FLUSH_MS: u64 = 10_000;
const FLUSH_BYTES: usize = 4 * 1024;

static ON: AtomicBool = AtomicBool::new(false);
static LAST_PASS_MS: AtomicU64 = AtomicU64::new(0);
static MAX_GAP_MS: AtomicU64 = AtomicU64::new(0);

struct State {
    vocab: Vocab,
    rec: Recorder,
    sampled_ms: u64,
    flushed_ms: u64,
    buf: String,
    rows: u64,
    lost: u64,
}

static STATE: spin::Mutex<Option<State>> = spin::Mutex::new(None);

fn now_ms() -> u64 {
    super::wallclock::monotonic_ms()
}

/// From every service pass.  `fs_legal`: this caller is never inside a file
/// system call.  One atomic load when off.
pub fn tick(fs_legal: bool) {
    if !ON.load(Ordering::Acquire) {
        return;
    }
    let now = now_ms();
    let before = LAST_PASS_MS.swap(now, Ordering::Relaxed);
    MAX_GAP_MS.fetch_max(now.saturating_sub(before), Ordering::Relaxed);
    if !fs_legal {
        return;
    }
    let Some(mut guard) = STATE.try_lock() else {
        return;
    };
    let Some(st) = guard.as_mut() else {
        return;
    };
    if now.saturating_sub(st.sampled_ms) >= world_device::SAMPLE_MS {
        st.sampled_ms = now;
        // A busy source: look again next second rather than write a state
        // nobody saw.
        if let Some(snap) = snapshot(&st.vocab) {
            if let Some(ev) = st.rec.step(now, &snap) {
                st.buf.push_str(&world_device::format_row(now, ev, &snap));
                st.buf.push('\n');
                st.rows += 1;
                MAX_GAP_MS.store(0, Ordering::Relaxed);
            }
        }
    }
    if st.buf.len() >= FLUSH_BYTES || now.saturating_sub(st.flushed_ms) >= FLUSH_MS {
        flush(st, now);
    }
}

fn flush(st: &mut State, now: u64) {
    st.flushed_ms = now;
    if st.buf.is_empty() {
        return;
    }
    if matches!(fs::stat_path(LOG_PATH), Ok((_, size)) if size >= LOG_ROTATE_BYTES) {
        let _ = fs::delete_path(LOG_PREV_PATH);
        let _ = fs::rename_path(LOG_PATH, LOG_PREV_PATH);
    }
    if fs::resolve_path(LOG_PATH).ok().flatten().is_none() {
        let _ = fs::create_file_path(LOG_PATH, b"");
    }
    if fs::append_file_path(LOG_PATH, st.buf.as_bytes()).is_err() {
        st.lost += st.buf.lines().count() as u64;
    }
    st.buf.clear();
}

/// `None` while a source is locked.
fn snapshot(v: &Vocab) -> Option<Snapshot> {
    let mut s = Snapshot::new();
    let sym = |x: &str| Value::Sym(String::from(x));
    let mib = |n: u64| Value::Count(u32::try_from(n / (1024 * 1024)).unwrap_or(u32::MAX));

    let sensor = super::sensor_svc::world_source()?;
    let _ = s.set(v, "sensor.state", sym(sensor));
    let (beds, _) = super::vitals::try_sources()?;
    for (i, from) in beds {
        use super::vitals_bus::Origin;
        let key = if i == 0 {
            String::from("vitals.source(local)")
        } else {
            format!("vitals.source(bed{i})")
        };
        let from = match from {
            None => "none",
            Some(Origin::Sim) => "sim",
            Some(Origin::Sensor) => "sensor-unverified",
            Some(Origin::Device) => "device",
        };
        let _ = s.set(v, &key, sym(from));
    }
    #[cfg(feature = "safety-link")]
    let safety = if super::safety_link_svc::device_active() {
        "up"
    } else {
        "down"
    };
    #[cfg(not(feature = "safety-link"))]
    let safety = "absent";
    let _ = s.set(v, "safety.link", sym(safety));

    for (name, peer) in peers() {
        let (state, clients, received) = match peer {
            None => ("absent", 0, 0),
            Some((false, _, n)) => ("off", 0, n?),
            Some((true, 0, n)) => ("listening", 0, n?),
            Some((true, c, n)) => ("connected", c, n?),
        };
        let _ = s.set(v, &format!("peer({name}).state"), sym(state));
        let clients = u32::try_from(clients).unwrap_or(u32::MAX);
        let _ = s.set(v, &format!("peer({name}).clients"), Value::Count(clients));
        let received = u32::try_from(received).unwrap_or(u32::MAX);
        let _ = s.set(v, &format!("peer({name}).received"), Value::Count(received));
    }

    let camera = crate::drivers::camera::info().is_some();
    let _ = s.set(v, "camera.open", Value::Bool(camera));
    let link = if super::net::link_is_up() {
        "up"
    } else {
        "down"
    };
    let _ = s.set(v, "net.link", sym(link));
    let _ = s.set(
        v,
        "os.foreground",
        Value::Bool(super::svc::foreground_busy()),
    );
    let gap = u32::try_from(MAX_GAP_MS.load(Ordering::Relaxed)).unwrap_or(u32::MAX);
    let _ = s.set(v, "os.pump_gap_ms", Value::Count(gap));
    let heap = super::allocator::heap_stats();
    let used = heap.bytes_allocated.saturating_sub(heap.bytes_freed);
    let _ = s.set(v, "os.heap_used_mb", mib(used));
    let (_, _, used, total) = fs::capacity_summary();
    let _ = s.set(v, "fs.free_mb", mib(total.saturating_sub(used) as u64));
    Some(s)
}

/// Running, open connections, items received since boot (`None` = in use);
/// `None` = not in this build.
type Peer = Option<(bool, usize, Option<u64>)>;

fn peers() -> [(&'static str, Peer); 3] {
    #[cfg(feature = "mllp")]
    let hl7 = {
        use super::mllpd;
        Some((
            mllpd::is_running(),
            mllpd::active_conn_count(),
            mllpd::received_count(),
        ))
    };
    #[cfg(not(feature = "mllp"))]
    let hl7 = None;
    #[cfg(feature = "dicom")]
    let dicom = {
        use super::dicom_scp;
        Some((
            dicom_scp::is_running(),
            dicom_scp::active_conn_count(),
            Some(dicom_scp::total_stores()),
        ))
    };
    #[cfg(not(feature = "dicom"))]
    let dicom = None;
    #[cfg(feature = "ieee-11073")]
    let phd = {
        use super::ieee11073d;
        Some((
            ieee11073d::is_running(),
            ieee11073d::active_conn_count(),
            Some(ieee11073d::total_event_reports()),
        ))
    };
    #[cfg(not(feature = "ieee-11073"))]
    let phd = None;
    [("hl7", hl7), ("dicom", dicom), ("ieee11073", phd)]
}

fn switch(on: bool, out: &mut dyn FnMut(&str)) {
    use super::audit::{audit_log, AuditAction, AuditResult};
    if on == ON.load(Ordering::Acquire) {
        out(if on {
            "world: device recording is already on"
        } else {
            "world: device recording is already off"
        });
        return;
    }
    let now = now_ms();
    if on {
        let vocab = match Vocab::parse(FACTS) {
            Ok(v) => v,
            Err(e) => {
                out(&format!(
                    "world: device vocabulary unavailable ({})",
                    e.code()
                ));
                return;
            }
        };
        *STATE.lock() = Some(State {
            vocab,
            rec: Recorder::new(),
            sampled_ms: 0,
            flushed_ms: now,
            buf: String::new(),
            rows: 0,
            lost: 0,
        });
        LAST_PASS_MS.store(now, Ordering::Relaxed);
        MAX_GAP_MS.store(0, Ordering::Relaxed);
        ON.store(true, Ordering::Release);
        out("world: device recording on until switched off or restarted (states and counts, no measured values)");
    } else {
        ON.store(false, Ordering::Release);
        if let Some(mut st) = STATE.lock().take() {
            flush(&mut st, now);
            out(&format!(
                "world: device recording off, {} row(s), {} lost",
                st.rows, st.lost
            ));
        }
    }
    audit_log(
        0,
        AuditAction::ConfigChange,
        "world/devices",
        AuditResult::Success,
        u32::from(on),
    );
}

/// `agent world devices [on|off|export]`.  The caller has refused agent
/// origin for everything but the status.
pub fn cli(arg: Option<&str>, out: &mut dyn FnMut(&str)) {
    match arg {
        Some("on") => switch(true, out),
        Some("off") => switch(false, out),
        Some("export") => {
            if let Some(st) = STATE.lock().as_mut() {
                flush(st, now_ms());
            }
            let n = super::world_state::export_rows(
                &[LOG_PREV_PATH, LOG_PATH],
                world_device::ROW_TAG,
                out,
            );
            out(&format!("world: exported {n} device rows"));
        }
        None => {
            let (rows, lost) = STATE.lock().as_ref().map_or((0, 0), |s| (s.rows, s.lost));
            out(&format!(
                "world: device recording {}, {rows} row(s), {lost} lost, {LOG_PATH}",
                if ON.load(Ordering::Acquire) {
                    "on"
                } else {
                    "off"
                }
            ));
        }
        Some(_) => out("world: usage agent world devices [on|off|export]"),
    }
}
