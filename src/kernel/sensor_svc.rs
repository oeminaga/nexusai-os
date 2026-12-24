//! Sensor source service (2026-11-30, sensor sources): glue between an NXSS
//! session and the vitals bus.
//!
//! One source.  Transports:
//! * `emulator` - the in-kernel emulated sensor (`nxss_emu`), QEMU builds;
//! * `uart-text` / `uart-binary` - a real byte stream to an external sensor.
//!   Today that is the second PL011 of QEMU `virt` (feature
//!   `sensor-uart-qemu`, the bench); the board's header UART is the next
//!   transport and plugs into the same `Link`.
//!
//! The emulator is test equipment and is compiled out of every RK3588 image
//! (`not(soc-rk3588)`, like the USB loopbacks): constant made-up numbers
//! must never be reachable on a board that can stand next to a patient.
//!
//! Contract with the pump (same as `safety_link_svc::tick`): re-entry
//! guarded, `try_lock` only, no filesystem I/O, and the publish path does
//! not allocate on the host side.
//!
//! Compliance: binding or removing a source is a configuration change and
//! writes a chained `ConfigChange` audit row, resource `medical/sources`
//! (SOC 2 CC8.1, ISO 27001 A.8.32).  Readings are published as
//! `Origin::Sensor`: shown, never limit-checked (`vitals_bus::violation_from`).
#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use spin::Mutex;

use super::audit::{audit_log, AuditAction, AuditResult};
use super::nxss_host::{Phase, Publish, Session, Wire};
use super::nxss_proto::ChanKind;
use super::sensor_bind::{Binding, CONF_MAX_BYTES, CONF_PATH};
use super::vitals_bus::{Bus, Origin, Quality};

#[cfg(all(feature = "sensor-uart-qemu", feature = "safety-link-qemu"))]
compile_error!("sensor-uart-qemu and safety-link-qemu both use virt's second PL011; pick one");
#[cfg(all(feature = "sensor-uart-qemu", feature = "soc-rk3588"))]
compile_error!("sensor-uart-qemu is the QEMU bench transport; it must not be built for a board");

/// The byte stream to the sensor.
enum Link {
    #[cfg(not(feature = "soc-rk3588"))]
    Emulator(super::nxss_emu::Emu),
    /// QEMU `virt`'s second PL011.
    #[cfg(feature = "sensor-uart-qemu")]
    Uart,
    /// A header UART the operator enabled (`bus enable uart0|uart3`); the
    /// name is the `hw_bus` table's.
    #[cfg(all(target_os = "none", feature = "board-orangepi-5b"))]
    Header(&'static str),
    /// A saved binding whose transport this build does not have.
    None,
}

struct Svc {
    /// `Binding::transport` of this source (`<port>-<wire form>`).
    transport: String,
    bed: usize,
    host: Session,
    link: Link,
    /// Host -> sensor and sensor -> host scratch, kept to avoid per-tick
    /// allocations.
    tx: Vec<u8>,
    rx: Vec<u8>,
    /// Boot restore: the binding the operator confirmed before the reboot.
    /// The sensor that answers is connected without asking only when it is
    /// this one.
    expect: Option<Binding>,
    /// Why the source is not connected, for `vitals source list`.
    note: Option<&'static str>,
    /// Started by the watch (nobody asked): gives up quietly when the port
    /// is silent, announces once when a sensor answers.
    watch: bool,
    started: u32,
    announced: bool,
}

static SVC: Mutex<Option<Svc>> = Mutex::new(None);
static TICKING: AtomicBool = AtomicBool::new(false);
/// A source exists (searching, found or streaming): the pump drives it.
/// Lock-free so the pump's idle cost is one load.
static PUMPING: AtomicBool = AtomicBool::new(false);
/// A source is confirmed and may publish.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The bed of the confirmed source (valid while `ACTIVE`).
static BED: AtomicUsize = AtomicUsize::new(0);

/// The bed a confirmed sensor feeds, lock-free (the simulator asks before it
/// starts: one bed has one source).
pub fn bound_bed() -> Option<usize> {
    ACTIVE
        .load(Ordering::Acquire)
        .then(|| BED.load(Ordering::Acquire))
}

struct BusOut<'a> {
    bus: &'a mut Bus,
    now: u32,
}

impl Publish for BusOut<'_> {
    fn numeric(&mut self, slot: usize, x10: i32) {
        self.bus
            .publish_numeric(slot, x10, Quality::Ok, Origin::Sensor, self.now);
    }
    fn group(&mut self, slot: usize, parts: &[i32]) {
        self.bus
            .publish_group(slot, parts, Quality::Ok, Origin::Sensor, self.now);
    }
    fn wave(&mut self, slot: usize, samples: &[i16]) {
        self.bus
            .publish_wave(slot, samples, Quality::Ok, Origin::Sensor, self.now);
    }
    fn no_contact(&mut self, slot: usize, kind: ChanKind) {
        match kind {
            ChanKind::Numeric => {
                self.bus
                    .publish_numeric(slot, 0, Quality::LeadOff, Origin::Sensor, self.now);
            }
            ChanKind::Wave => {
                self.bus
                    .publish_wave(slot, &[], Quality::LeadOff, Origin::Sensor, self.now);
            }
            // A group has no contact state of its own; it goes stale.
            ChanKind::Group => {}
        }
    }
}

/// Publisher for the phases in which nothing may be published.
struct Nowhere;
impl Publish for Nowhere {
    fn numeric(&mut self, _: usize, _: i32) {}
    fn group(&mut self, _: usize, _: &[i32]) {}
    fn wave(&mut self, _: usize, _: &[i16]) {}
    fn no_contact(&mut self, _: usize, _: ChanKind) {}
}

fn record(action: &str, detail: &str, ok: bool) {
    let tag = alloc::format!("{action}:{detail}");
    let h = super::crypto::sha256(tag.as_bytes());
    audit_log(
        0,
        AuditAction::ConfigChange,
        "medical/sources",
        if ok {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        u32::from_be_bytes([h[0], h[1], h[2], h[3]]),
    );
}

/// What a found sensor says about itself, for the operator to confirm.
pub struct Found {
    pub vendor: String,
    pub model: String,
    pub serial: String,
    /// Catalog ids the sensor will feed.
    pub feeds: Vec<String>,
}

/// The sensor ports of this build that a scan tries, in order (`uart`,
/// `uart0`, `uart3`).  The emulator is test equipment and is never scanned.
pub fn ports() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    #[cfg(feature = "sensor-uart-qemu")]
    out.push(String::from("uart"));
    for b in super::hw_bus_policy::table() {
        if b.kind == super::hw_bus_policy::BusKind::Uart {
            out.push(String::from(b.name));
        }
    }
    out
}

/// Every name `vitals source add <name>` accepts, for the usage line.
pub fn transports() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    #[cfg(not(feature = "soc-rk3588"))]
    out.push(String::from("emulator"));
    out.extend(ports());
    out
}

/// Open the byte stream for `transport`.  Errors are operator-facing codes.
fn open_link(transport: &str) -> Result<(Link, Wire), &'static str> {
    #[cfg(not(feature = "soc-rk3588"))]
    if transport == "emulator" {
        return Ok((Link::Emulator(super::nxss_emu::Emu::new()), Wire::Binary));
    }
    // A bare port name is plug and play: the wire form is detected.  The
    // `-text` / `-binary` suffix pins it (a bench aid).
    let (port, wire) = match transport.rsplit_once('-') {
        Some((p, "text")) => (p, Wire::Text),
        Some((p, "binary")) => (p, Wire::Binary),
        _ => (transport, Wire::Auto),
    };
    #[cfg(feature = "sensor-uart-qemu")]
    if port == "uart" {
        crate::drivers::safety_uart::init();
        // Whatever a previous session left in the FIFO is not ours.
        let mut junk = [0u8; 64];
        while crate::drivers::safety_uart::read(&mut junk) == junk.len() {}
        return Ok((Link::Uart, wire));
    }
    #[cfg(all(target_os = "none", feature = "board-orangepi-5b"))]
    {
        use super::hw_bus_policy::{find_in, table, BusKind, Denial};
        if let Some(b) = find_in(table(), port).filter(|b| b.kind == BusKind::Uart) {
            // Enabled?  Also drops what the FIFO collected before now.
            let drained = super::hw_bus::uart(b.name, |p| {
                let mut junk = [0u8; 64];
                while p.read(&mut junk) == junk.len() {}
            });
            return match drained {
                Some(Ok(())) => Ok((Link::Header(b.name), wire)),
                Some(Err(Denial::Disabled)) => Err("bus-not-enabled"),
                Some(Err(_)) => Err("bus-refused"),
                None => Err("bus-busy"),
            };
        }
    }
    let _ = (port, wire);
    Err("no-such-sensor")
}

/// Start looking for a sensor on `transport`.  Nothing is published and
/// nothing is bound until `confirm`; the caller polls `search_state` while
/// the pump (or its own `tick` calls) drives the handshake.
pub fn search(transport: &str, bed: usize) -> Result<(), &'static str> {
    begin(transport, bed, None)
}

fn begin(transport: &str, bed: usize, expect: Option<Binding>) -> Result<(), &'static str> {
    if bed >= super::vitals::MAX_BEDS {
        return Err("bad-bed");
    }
    super::vitals::ensure_loaded()?;
    // The operator is looking: whatever was declined may be offered again.
    *DECLINED.lock() = None;
    let mut guard = SVC.lock();
    if ACTIVE.load(Ordering::Acquire) {
        return Err("source-already-bound");
    }
    install(&mut guard, transport, bed, expect, false)
}

fn install(
    slot: &mut Option<Svc>,
    transport: &str,
    bed: usize,
    expect: Option<Binding>,
    watch: bool,
) -> Result<(), &'static str> {
    let (link, wire) = open_link(transport)?;
    let mut svc = Svc {
        transport: String::from(transport),
        bed,
        host: Session::new(wire),
        link,
        tx: Vec::with_capacity(64),
        rx: Vec::with_capacity(4096),
        expect,
        note: None,
        watch,
        started: super::vitals::now_ms(),
        announced: false,
    };
    svc.host.start(svc.started, &mut svc.tx);
    *slot = Some(svc);
    PUMPING.store(true, Ordering::Release);
    Ok(())
}

// ── Watch: notice a sensor that was just plugged in ─────────────────────────
//
// While no source exists, the service says hello on one sensor port every
// `WATCH_MS`, in turn.  A sensor that answers is ANNOUNCED to the operator
// and held as found-but-unconfirmed; nothing is connected or published until
// `vitals source confirm`.
//
// OFF by default (security review 2026-11-30): the watch writes to, and
// reads away from, every enabled UART without being asked, and an enabled
// UART is not necessarily a sensor's.  The operator turns it on
// (`vitals source watch on`); the choice is saved, audited and restored at
// boot.  It only ever talks on ports the operator also enabled in `hw_bus`.

/// Pause between two probes, and how long one port is listened to.
const WATCH_MS: u32 = 2000;
const WATCH_LISTEN_MS: u32 = 1500;
static WATCH: AtomicBool = AtomicBool::new(false);
const WATCH_CONF: &str = "/etc/agentic/medical/sensor_watch.conf";
const WATCH_ON: &str = "watch on\n";
static WATCH_AT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Current pause; raised after a refusal so a broken sensor is not
/// announced every two seconds.
static WATCH_PAUSE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(WATCH_MS);
static WATCH_NEXT: AtomicUsize = AtomicUsize::new(0);
/// A line for the operator, printed by the main loop (never by the pump).
static NOTICE: Mutex<Option<String>> = Mutex::new(None);
/// `vendor|model|serial` the operator declined: not announced again until
/// the operator looks for a sensor on purpose.
static DECLINED: Mutex<Option<String>> = Mutex::new(None);

/// Operator choice.  Returns whether it was saved (it is in force for this
/// boot either way).  Console command path: filesystem I/O is allowed here.
pub fn set_watch(on: bool) -> bool {
    WATCH.store(on, Ordering::Release);
    let _ = super::fs::create_dir_path("/etc/agentic/medical");
    let saved = if on {
        super::fs::upsert_file_path(WATCH_CONF, WATCH_ON.as_bytes()).is_ok()
    } else {
        matches!(
            super::fs::delete_path(WATCH_CONF),
            Ok(()) | Err(super::fs::FsError::NotFound)
        )
    };
    record("watch", if on { "on" } else { "off" }, saved);
    saved
}

pub fn watching() -> bool {
    WATCH.load(Ordering::Acquire)
}

/// The pending operator notice, once.  Called from the main loop.
pub fn take_notice() -> Option<String> {
    NOTICE.try_lock()?.take()
}

fn identity(d: &super::nxss_proto::Descriptor) -> String {
    alloc::format!("{}|{}|{}", d.vendor, d.model, d.serial)
}

/// Pump, no source: start one probe if it is time.  No filesystem I/O (the
/// catalog must already be loaded) and only `try_lock`.
fn watch_probe(now: u32) {
    if !watching()
        || now.wrapping_sub(WATCH_AT.load(Ordering::Relaxed)) < WATCH_PAUSE.load(Ordering::Relaxed)
    {
        return;
    }
    WATCH_AT.store(now, Ordering::Relaxed);
    WATCH_PAUSE.store(WATCH_MS, Ordering::Relaxed);
    if super::vitals::try_with_catalog(|_| ()).is_none() {
        return;
    }
    let ports = ports();
    if ports.is_empty() {
        return;
    }
    let i = WATCH_NEXT.fetch_add(1, Ordering::Relaxed) % ports.len();
    let Some(mut guard) = SVC.try_lock() else {
        return;
    };
    if guard.is_none() && !ACTIVE.load(Ordering::Acquire) {
        // A port that is not enabled or busy is skipped silently.
        let _ = install(&mut guard, &ports[i], 0, None, true);
    }
}

/// Where a search stands.
pub enum Search {
    /// No answer yet.
    Searching,
    Found(Found),
    Refused(&'static str),
    /// No search is running.
    Idle,
}

pub fn search_state() -> Search {
    let guard = SVC.lock();
    let Some(svc) = guard.as_ref() else {
        return Search::Idle;
    };
    match svc.host.phase() {
        Phase::Hello => Search::Searching,
        Phase::Found => match svc.host.descriptor() {
            Some(d) => Search::Found(Found {
                vendor: d.vendor.clone(),
                model: d.model.clone(),
                serial: d.serial.clone(),
                feeds: d.channels.iter().map(|c| c.id.clone()).collect(),
            }),
            None => Search::Refused("no-descriptor"),
        },
        Phase::Refused => Search::Refused(svc.host.refusal().map_or("refused", |r| r.code)),
        Phase::Idle | Phase::Streaming | Phase::Lost => Search::Idle,
    }
}

/// Session state as the world model's `sensor.source` symbol, without
/// waiting; `None` while the service holds its lock.
pub fn world_source() -> Option<&'static str> {
    let guard = SVC.try_lock()?;
    let Some(svc) = guard.as_ref() else {
        return Some("none");
    };
    Some(match svc.host.phase() {
        Phase::Hello | Phase::Found => "pending",
        Phase::Streaming => "confirmed",
        Phase::Lost => "silent",
        Phase::Idle | Phase::Refused => "none",
    })
}

/// What `confirm` did.
pub struct Connected {
    pub bed: usize,
    /// The binding was written and will be restored after a reboot.  `false`
    /// = connected for this boot only (storage off, write refused).
    pub saved: bool,
}

/// The operator confirmed the sensor `search` found: bind it, start
/// streaming and save the binding.  From here the pump publishes.
pub fn confirm() -> Result<Connected, &'static str> {
    let (bed, binding) = {
        let mut guard = SVC.lock();
        let svc = guard.as_mut().ok_or("nothing-found")?;
        svc.start_streaming(super::vitals::now_ms())?
    };
    // Outside the lock and outside the pump: filesystem I/O.
    let saved = binding
        .as_ref()
        .and_then(Binding::serialize)
        .is_some_and(|text| {
            let _ = super::fs::create_dir_path("/etc/agentic/medical");
            super::fs::upsert_file_path(CONF_PATH, text.as_bytes()).is_ok()
        });
    let model = binding.map(|b| b.model).unwrap_or_default();
    record("add", &alloc::format!("{model}:bed{bed}"), true);
    if !saved {
        record("add", "persist-failed", false);
    }
    Ok(Connected { bed, saved })
}

/// Boot: start reconnecting the saved sensor.  Only the very sensor the
/// operator confirmed (same vendor, model, serial and inputs) is connected
/// without asking - `Svc::step` decides when it answers, which for a real
/// transport can be long after boot (the sensor is plugged in later).  A
/// different one waits for `vitals source add`.  Never halts boot.  Returns
/// the status note to print (`None` = nothing saved).
pub fn boot_restore() -> Option<String> {
    // The watch parses descriptions against the catalog and may not read the
    // filesystem from the pump: load it now on builds that have a port.
    if !ports().is_empty() {
        let _ = super::vitals::ensure_loaded();
        // The saved watch choice: on only for exactly the text we wrote.
        let mut w = [0u8; 16];
        if let Ok(n) = super::fs::read_file_path(WATCH_CONF, &mut w) {
            WATCH.store(&w[..n] == WATCH_ON.as_bytes(), Ordering::Release);
        }
    }
    let mut buf = alloc::vec![0u8; CONF_MAX_BYTES];
    let n = match super::fs::read_file_path(CONF_PATH, &mut buf) {
        Ok(n) => n,
        Err(super::fs::FsError::NotFound) => return None,
        Err(_) => {
            record("restore", "read-failed", false);
            return Some(String::from(
                "nexusai: sensor source not restored: read failed",
            ));
        }
    };
    let saved = match core::str::from_utf8(&buf[..n])
        .map_err(|_| "not-utf8")
        .and_then(Binding::parse)
    {
        Ok(b) => b,
        Err(why) => {
            record("restore", why, false);
            return Some(alloc::format!(
                "nexusai: sources.conf rejected ({why}); no sensor source connected"
            ));
        }
    };
    let what = alloc::format!(
        "{} {} serial {} on bed{}",
        saved.vendor,
        saved.model,
        saved.serial,
        saved.bed
    );
    let tag = alloc::format!("{}:bed{}", saved.model, saved.bed);
    let transport = saved.transport.clone();
    let bed = saved.bed;
    let outcome = begin(&transport, bed, Some(saved));
    record("restore", &tag, outcome.is_ok());
    Some(match outcome {
        Ok(()) => alloc::format!("nexusai: sensor source: waiting for {what}"),
        Err("no-such-sensor") => alloc::format!(
            "nexusai: sensor source not restored (this build has no {transport} transport)"
        ),
        Err(why) => alloc::format!("nexusai: sensor source not restored ({why})"),
    })
}

/// Forget a found-but-unconfirmed sensor (the operator said no) or stop a
/// search.
pub fn discard() {
    let mut guard = SVC.lock();
    if !ACTIVE.load(Ordering::Acquire) {
        // Declined: the watch must not offer this sensor again by itself.
        if let Some(d) = guard.as_ref().and_then(|s| s.host.descriptor()) {
            *DECLINED.lock() = Some(identity(d));
        }
        PUMPING.store(false, Ordering::Release);
        *guard = None;
    }
}

/// Unbind.  The bus keeps the last values, which go `Stale` by time, so the
/// screen shows `---`, never a frozen number.
pub fn remove() -> Result<usize, &'static str> {
    let mut guard = SVC.lock();
    let mut svc = guard.take().ok_or("no-source")?;
    PUMPING.store(false, Ordering::Release);
    ACTIVE.store(false, Ordering::Release);
    // Tell a real sensor to stop.
    svc.host.stop(&mut svc.tx);
    svc.link_io(super::vitals::now_ms());
    drop(guard);
    // Forget the saved binding too, or the next boot would reconnect it.
    match super::fs::delete_path(CONF_PATH) {
        Ok(()) | Err(super::fs::FsError::NotFound) => {}
        Err(_) => record("remove", "persist-failed", false),
    }
    record("remove", &alloc::format!("bed{}", svc.bed), true);
    Ok(svc.bed)
}

/// Emulated finger on / off (test equipment).
#[cfg(not(feature = "soc-rk3588"))]
pub fn emu_contact(on: bool) -> Result<(), &'static str> {
    let mut guard = SVC.lock();
    let svc = guard.as_mut().ok_or("no-source")?;
    let Svc { link, rx, .. } = svc;
    match link {
        Link::Emulator(emu) => {
            emu.set_contact(on, rx);
            Ok(())
        }
        _ => Err("not the emulator"),
    }
}

/// Emulated `SpO2` value (test equipment): proves a low value raises no alarm.
#[cfg(not(feature = "soc-rk3588"))]
pub fn emu_spo2(v: i16) -> Result<(), &'static str> {
    match &mut SVC.lock().as_mut().ok_or("no-source")?.link {
        Link::Emulator(emu) => {
            emu.spo2 = v;
            Ok(())
        }
        _ => Err("not the emulator"),
    }
}

/// Drive the source.  Cheap when there is none.
pub fn tick() {
    if TICKING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let now = super::vitals::now_ms();
    if PUMPING.load(Ordering::Acquire) {
        if let Some(mut guard) = SVC.try_lock() {
            let drop_it = guard.as_mut().is_some_and(|svc| {
                svc.step(now);
                svc.watch_outcome(now)
            });
            if drop_it {
                *guard = None;
                PUMPING.store(false, Ordering::Release);
            }
        }
    } else {
        watch_probe(now);
    }
    TICKING.store(false, Ordering::Release);
}

impl Svc {
    /// A watch probe: announce a sensor that answered, once; `true` = the
    /// probe is over and the slot is to be freed for the next port.
    fn watch_outcome(&mut self, now: u32) -> bool {
        if !self.watch || ACTIVE.load(Ordering::Acquire) {
            return false;
        }
        match self.host.phase() {
            Phase::Hello => now.wrapping_sub(self.started) >= WATCH_LISTEN_MS,
            Phase::Found => {
                if self.announced {
                    return false;
                }
                self.announced = true;
                let Some(d) = self.host.descriptor() else {
                    return true;
                };
                if DECLINED
                    .try_lock()
                    .is_some_and(|g| g.as_deref() == Some(identity(d).as_str()))
                {
                    return true;
                }
                let feeds: Vec<&str> = d.channels.iter().map(|c| c.id.as_str()).collect();
                if let Some(mut n) = NOTICE.try_lock() {
                    *n = Some(alloc::format!(
                        "vitals: sensor plugged in on {}: {} {} serial {}, feeds {}. Type 'vitals source confirm' to connect it or 'vitals source cancel'.",
                        self.transport,
                        d.vendor,
                        d.model,
                        d.serial,
                        feeds.join(" ")
                    ));
                }
                false
            }
            Phase::Refused => {
                if let (Some(mut n), Some(r)) = (NOTICE.try_lock(), self.host.refusal()) {
                    *n = Some(alloc::format!(
                        "vitals: a sensor on {} was refused: {} (see 'vitals source add {}')",
                        self.transport,
                        r.code,
                        self.transport
                    ));
                }
                // Do not announce the same broken sensor every two seconds.
                WATCH_AT.store(now, Ordering::Relaxed);
                WATCH_PAUSE.store(30_000, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    fn start_streaming(&mut self, now: u32) -> Result<(usize, Option<Binding>), &'static str> {
        if !self.host.confirm(now, &mut self.tx) {
            return Err("nothing-found");
        }
        BED.store(self.bed, Ordering::Release);
        ACTIVE.store(true, Ordering::Release);
        let binding = self.host.descriptor().map(|d| Binding {
            transport: self.transport.clone(),
            bed: self.bed,
            vendor: d.vendor.clone(),
            model: d.model.clone(),
            serial: d.serial.clone(),
            feeds: d.channels.iter().map(|c| c.id.clone()).collect(),
        });
        Ok((self.bed, binding))
    }

    /// Move `tx` to the sensor and what the sensor sent into `rx`.
    fn link_io(&mut self, now: u32) {
        let _ = now;
        match &mut self.link {
            #[cfg(not(feature = "soc-rk3588"))]
            Link::Emulator(emu) => {
                emu.on_bytes(&self.tx, &mut self.rx);
                emu.tick(now, &mut self.rx);
            }
            #[cfg(feature = "sensor-uart-qemu")]
            Link::Uart => {
                let _ = crate::drivers::safety_uart::write(&self.tx);
                let mut chunk = [0u8; 256];
                // Bounded per tick: a babbling sensor must not hold the pump.
                while self.rx.len() < 4096 {
                    let n = crate::drivers::safety_uart::read(&mut chunk);
                    self.rx.extend_from_slice(&chunk[..n]);
                    if n < chunk.len() {
                        break;
                    }
                }
            }
            #[cfg(all(target_os = "none", feature = "board-orangepi-5b"))]
            Link::Header(name) => {
                let (tx, rx) = (&self.tx, &mut self.rx);
                // `None` / `Err`: the bus is busy or was disabled under us.
                // Nothing moves; the session goes `no data` by itself.
                let _ = super::hw_bus::uart(name, |p| {
                    let _ = p.write(tx);
                    let mut chunk = [0u8; 64];
                    while rx.len() < 4096 {
                        let n = p.read(&mut chunk);
                        rx.extend_from_slice(&chunk[..n]);
                        if n < chunk.len() {
                            break;
                        }
                    }
                });
            }
            Link::None => {}
        }
        self.tx.clear();
    }

    fn step(&mut self, now: u32) {
        self.host.tick(now, &mut self.tx);
        self.link_io(now);
        if !self.rx.is_empty() {
            let Svc { host, rx, bed, .. } = self;
            // Values may reach the bus only from a confirmed sensor.  Before
            // that the bytes are parsed against the catalog and nothing is
            // published (and the bed's simulator is left alone).
            let delivered = if ACTIVE.load(Ordering::Acquire) {
                super::vitals::sensor_publish(*bed, now, |bus, cat| {
                    host.on_bytes(rx, now, cat, &mut BusOut { bus, now });
                })
            } else {
                super::vitals::try_with_catalog(|cat| host.on_bytes(rx, now, cat, &mut Nowhere))
                    .is_some()
            };
            // `false` = the vitals lock is held or the catalog is not loaded:
            // keep the bytes for the next tick (bounded).
            if delivered || rx.len() >= 4096 {
                rx.clear();
            }
        }
        // Boot restore: the saved sensor answered - or something else did.
        if self.expect.is_some() && self.host.phase() == Phase::Found {
            let same = match (self.expect.take(), self.host.descriptor()) {
                (Some(saved), Some(d)) => {
                    let feeds: Vec<String> = d.channels.iter().map(|c| c.id.clone()).collect();
                    saved.same_sensor(&d.vendor, &d.model, &d.serial, &feeds)
                }
                _ => false,
            };
            if same {
                let _ = self.start_streaming(now);
            } else {
                self.note =
                    Some("a different sensor answered; confirm it with 'vitals source add'");
                self.host.stop(&mut self.tx);
            }
        }
    }
}

/// `vitals source list` lines.
pub fn status_lines(out: &mut Vec<String>) {
    let guard = SVC.lock();
    let svc = guard
        .as_ref()
        .filter(|s| !(s.watch && s.host.phase() == Phase::Hello));
    let Some(svc) = svc else {
        out.push(String::from("vitals: no sensor source bound"));
        let ports = ports();
        if !ports.is_empty() {
            out.push(alloc::format!(
                "vitals: watching for a sensor on {}: {}",
                ports.join(" "),
                if watching() { "on" } else { "off" }
            ));
        }
        return;
    };
    let phase = match svc.host.phase() {
        Phase::Idle => "idle",
        Phase::Hello if svc.expect.is_some() => "waiting for the saved sensor",
        Phase::Hello => "searching",
        Phase::Found => "found (not confirmed)",
        Phase::Streaming => "streaming",
        Phase::Refused => "refused",
        Phase::Lost => "no data",
    };
    let who = match (svc.host.descriptor(), svc.expect.as_ref()) {
        (Some(d), _) => alloc::format!("{} {} serial {}", d.vendor, d.model, d.serial),
        (None, Some(b)) => alloc::format!("{} {} serial {}", b.vendor, b.model, b.serial),
        (None, None) => String::from("?"),
    };
    out.push(alloc::format!(
        "vitals: source {who} {} bed{} {phase} UNVERIFIED",
        svc.transport,
        svc.bed,
    ));
    if let Some(d) = svc.host.descriptor() {
        let feeds: Vec<&str> = d.channels.iter().map(|c| c.id.as_str()).collect();
        out.push(alloc::format!("vitals: source feeds {}", feeds.join(" ")));
    }
    if let Some(r) = svc.host.refusal() {
        out.push(alloc::format!("vitals: source refused: {}", r.code));
    }
    if let Some(n) = svc.note {
        out.push(alloc::format!("vitals: source: {n}"));
    }
    out.push(alloc::format!(
        "vitals: source dropped frames={} values={}",
        svc.host.dropped_frames(),
        svc.host.dropped_values
    ));
    // Bytes the polled receiver lost: more than a few means the baud is too
    // high for this screen (`bus enable <uart> freq=<lower baud>`).
    #[cfg(all(target_os = "none", feature = "board-orangepi-5b"))]
    if let Link::Header(name) = &svc.link {
        if let Some(Ok(n)) = super::hw_bus::uart(name, |p| p.overruns()) {
            out.push(alloc::format!(
                "vitals: source {name} receiver overruns={n}"
            ));
        }
    }
}
